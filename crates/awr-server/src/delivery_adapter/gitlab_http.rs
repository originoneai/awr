//! Production HTTPS transport for GitLab REST API v4. Performs bounded GETs only
//! to operator-mapped HTTPS origins with redirects and environment proxies disabled.

use super::gitlab::{GitLabAuthScheme, GitLabError};
use std::time::{Duration, Instant};
use url::Url;
use zeroize::Zeroizing;

#[derive(Clone, Debug)]
pub struct GitLabResponse {
    pub status: u16,
    pub body: Vec<u8>,
    /// Parsed `X-Next-Page` pagination header when present and non-empty.
    pub next_page: Option<u32>,
}

/// Trusted operator extension for synthetic fixtures or a managed HTTP transport.
/// This is not an RPC input and cannot grant connector or repository authority.
pub trait GitLabTransport: Send + Sync {
    fn get(
        &self,
        url: &Url,
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<GitLabResponse, GitLabError>;
}

pub(super) struct GitLabHttpsTransport {
    agent: ureq::Agent,
    credential: Option<Zeroizing<String>>,
    auth_scheme: GitLabAuthScheme,
}

impl GitLabHttpsTransport {
    pub(super) fn new(
        credential: Option<Zeroizing<String>>,
        auth_scheme: GitLabAuthScheme,
    ) -> Result<Self, GitLabError> {
        if credential.as_ref().is_some_and(|s| {
            s.is_empty() || s.len() > 4096 || !s.bytes().all(|b| b.is_ascii_graphic())
        }) {
            return Err(GitLabError::InvalidConfiguration);
        }
        let config = ureq::Agent::config_builder()
            .https_only(true)
            .proxy(None)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .user_agent("AWR-delivery-observer/1")
            .build();
        Ok(Self {
            agent: config.into(),
            credential,
            auth_scheme,
        })
    }
}

fn map_ureq_error(e: ureq::Error) -> GitLabError {
    match e {
        ureq::Error::Timeout(_) => GitLabError::TimedOut,
        ureq::Error::BodyExceedsLimit(_) => GitLabError::OutputLimit,
        _ => GitLabError::ProviderUnavailable,
    }
}

pub(super) fn check_deadline(started: Instant, timeout: Duration) -> Result<(), GitLabError> {
    if started.elapsed() >= timeout {
        Err(GitLabError::TimedOut)
    } else {
        Ok(())
    }
}

fn parse_next_page(header: Option<&ureq::http::HeaderValue>) -> Result<Option<u32>, GitLabError> {
    let Some(value) = header else {
        return Ok(None);
    };
    let text = value
        .to_str()
        .map_err(|_| GitLabError::InvalidResponse)?
        .trim();
    if text.is_empty() {
        return Ok(None);
    }
    let page = text
        .parse::<u32>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or(GitLabError::InvalidResponse)?;
    Ok(Some(page))
}

impl GitLabTransport for GitLabHttpsTransport {
    fn get(
        &self,
        url: &Url,
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<GitLabResponse, GitLabError> {
        let started = Instant::now();
        let mut request = self
            .agent
            .get(url.as_str())
            .header("Accept", "application/json");
        if let Some(secret) = &self.credential {
            request = match self.auth_scheme {
                GitLabAuthScheme::PrivateToken => request.header("PRIVATE-TOKEN", secret.as_str()),
                GitLabAuthScheme::Bearer => {
                    request.header("Authorization", format!("Bearer {}", secret.as_str()))
                }
            };
        }
        check_deadline(started, timeout)?;
        let mut response = request
            .config()
            .timeout_global(Some(timeout))
            .timeout_resolve(Some(timeout))
            .timeout_connect(Some(timeout))
            .build()
            .call()
            .map_err(map_ureq_error)?;
        check_deadline(started, timeout)?;
        let status = response.status().as_u16();
        if status == 429
            || (status == 403
                && response
                    .headers()
                    .get("ratelimit-remaining")
                    .or_else(|| response.headers().get("x-ratelimit-remaining"))
                    .is_some_and(|v| v == "0"))
        {
            return Err(GitLabError::RateLimited);
        }
        let next_page = if status == 200 {
            parse_next_page(response.headers().get("x-next-page"))?
        } else {
            None
        };
        // Provider error bodies may contain tokens, user content or raw server diagnostics.
        // Never read or attach non-200 bodies to the finite adapter error enum.
        let body = if status == 200 {
            response
                .body_mut()
                .with_config()
                .limit(max_bytes as u64)
                .read_to_vec()
                .map_err(map_ureq_error)?
        } else {
            Vec::new()
        };
        check_deadline(started, timeout)?;
        Ok(GitLabResponse {
            status,
            body,
            next_page,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread,
    };

    struct Server {
        url: Url,
        certificate: Vec<u8>,
        requests: Arc<Mutex<Vec<Vec<u8>>>>,
        stop: Arc<AtomicBool>,
        task: Option<thread::JoinHandle<()>>,
    }

    impl Server {
        fn start(status: u16, headers: &str, body: &str) -> Self {
            let key = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            let certificate = key.cert.der().to_vec();
            let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![key.cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(key.signing_key.serialize_der().into()),
            )
            .unwrap();
            let tls = Arc::new(tls);
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stopped = stop.clone();
            let seen = requests.clone();
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
                body.len()
            );
            let body = body.as_bytes().to_vec();
            let task = thread::spawn(move || {
                while !stopped.load(Ordering::Acquire) {
                    let Ok((socket, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(2));
                        continue;
                    };
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    socket
                        .set_write_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let connection = rustls::ServerConnection::new(tls.clone()).unwrap();
                    let mut stream = rustls::StreamOwned::new(connection, socket);
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 512];
                    while request.len() < 8192 && !request.ends_with(b"\r\n\r\n") {
                        let count = stream.read(&mut buffer).unwrap_or(0);
                        if count == 0 {
                            break;
                        }
                        request.extend_from_slice(&buffer[..count]);
                    }
                    if request.ends_with(b"\r\n\r\n") {
                        seen.lock().unwrap().push(request);
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.write_all(&body);
                        let _ = stream.flush();
                    }
                }
            });
            Self {
                url: Url::parse(&format!(
                    "https://localhost:{}/api/v4/projects/42",
                    address.port()
                ))
                .unwrap(),
                certificate,
                requests,
                stop,
                task: Some(task),
            }
        }

        fn trusted(&self, scheme: GitLabAuthScheme) -> GitLabHttpsTransport {
            let root = ureq::tls::Certificate::from_der(&self.certificate).to_owned();
            let agent = ureq::Agent::config_builder()
                .https_only(true)
                .proxy(None)
                .max_redirects(0)
                .max_redirects_will_error(false)
                .http_status_as_error(false)
                .tls_config(
                    ureq::tls::TlsConfig::builder()
                        .root_certs(vec![root].into())
                        .build(),
                )
                .build()
                .into();
            GitLabHttpsTransport {
                agent,
                credential: Some(Zeroizing::new("glpat-synthetic-test-secret".into())),
                auth_scheme: scheme,
            }
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(task) = self.task.take() {
                task.join().unwrap();
            }
        }
    }

    #[test]
    fn gitlab_https_transport_sends_private_token_and_bearer_headers_and_parses_next_page() {
        let server = Server::start(
            200,
            "Content-Type: application/json\r\nX-Next-Page: 2\r\n",
            "{}",
        );
        let resp = server
            .trusted(GitLabAuthScheme::PrivateToken)
            .get(&server.url, Duration::from_secs(2), 1024)
            .unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.next_page, Some(2));
        let first = String::from_utf8_lossy(&server.requests.lock().unwrap()[0]).to_lowercase();
        assert!(first.contains("private-token: glpat-synthetic-test-secret"));

        let resp2 = server
            .trusted(GitLabAuthScheme::Bearer)
            .get(&server.url, Duration::from_secs(2), 1024)
            .unwrap();
        assert_eq!(resp2.status, 200);
        let second = String::from_utf8_lossy(&server.requests.lock().unwrap()[1]).to_lowercase();
        assert!(second.contains("authorization: bearer glpat-synthetic-test-secret"));
    }

    #[test]
    fn gitlab_https_transport_blocks_redirects_plaintext_and_error_bodies() {
        for status in [302, 401, 403, 500] {
            let server = Server::start(
                status,
                "Location: https://elsewhere.invalid/leak\r\n",
                "sensitive-gitlab-error-body",
            );
            let resp = server
                .trusted(GitLabAuthScheme::PrivateToken)
                .get(&server.url, Duration::from_secs(2), 1024)
                .unwrap();
            assert_eq!(resp.status, status);
            assert!(resp.body.is_empty());
            assert_eq!(server.requests.lock().unwrap().len(), 1);
        }
        let rate_limited = Server::start(429, "", "too-many-requests-sensitive");
        assert_eq!(
            rate_limited
                .trusted(GitLabAuthScheme::PrivateToken)
                .get(&rate_limited.url, Duration::from_secs(2), 1024)
                .err(),
            Some(GitLabError::RateLimited)
        );
        let client = GitLabHttpsTransport::new(None, GitLabAuthScheme::PrivateToken).unwrap();
        let mut plaintext = rate_limited.url.clone();
        plaintext.set_scheme("http").unwrap();
        assert!(
            client
                .get(&plaintext, Duration::from_secs(2), 1024)
                .is_err()
        );
    }
}
