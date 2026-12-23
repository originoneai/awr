//! Production HTTPS transport for Gitea / Forgejo REST API v1. Performs bounded
//! GETs only to operator-mapped HTTPS origins with redirects and proxies disabled.

use super::gitea::GiteaError;
use std::time::{Duration, Instant};
use url::Url;
use zeroize::Zeroizing;

#[derive(Clone, Debug)]
pub struct GiteaResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Trusted operator extension for synthetic fixtures or a managed HTTP transport.
/// This is not an RPC input and cannot grant connector or repository authority.
pub trait GiteaTransport: Send + Sync {
    fn get(
        &self,
        url: &Url,
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<GiteaResponse, GiteaError>;
}

pub(super) struct GiteaHttpsTransport {
    agent: ureq::Agent,
    credential: Option<Zeroizing<String>>,
}

impl GiteaHttpsTransport {
    pub(super) fn new(credential: Option<Zeroizing<String>>) -> Result<Self, GiteaError> {
        if credential.as_ref().is_some_and(|s| {
            s.is_empty() || s.len() > 4096 || !s.bytes().all(|b| b.is_ascii_graphic())
        }) {
            return Err(GiteaError::InvalidConfiguration);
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
        })
    }
}

fn map_ureq_error(e: ureq::Error) -> GiteaError {
    match e {
        ureq::Error::Timeout(_) => GiteaError::TimedOut,
        ureq::Error::BodyExceedsLimit(_) => GiteaError::OutputLimit,
        _ => GiteaError::ProviderUnavailable,
    }
}

pub(super) fn check_deadline(started: Instant, timeout: Duration) -> Result<(), GiteaError> {
    if started.elapsed() >= timeout {
        Err(GiteaError::TimedOut)
    } else {
        Ok(())
    }
}

impl GiteaTransport for GiteaHttpsTransport {
    fn get(
        &self,
        url: &Url,
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<GiteaResponse, GiteaError> {
        let started = Instant::now();
        let mut request = self
            .agent
            .get(url.as_str())
            .header("Accept", "application/json");
        if let Some(secret) = &self.credential {
            request = request.header("Authorization", format!("token {}", secret.as_str()));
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
                    .get("x-ratelimit-remaining")
                    .is_some_and(|v| v == "0"))
        {
            return Err(GiteaError::RateLimited);
        }
        // Never read non-200 error bodies into diagnostics.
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
        Ok(GiteaResponse { status, body })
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
                    "https://localhost:{}/api/v1/repos/acme/demo",
                    address.port()
                ))
                .unwrap(),
                certificate,
                requests,
                stop,
                task: Some(task),
            }
        }

        fn trusted(&self) -> GiteaHttpsTransport {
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
            GiteaHttpsTransport {
                agent,
                credential: Some(Zeroizing::new("gitea-synthetic-token".into())),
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
    fn gitea_https_transport_sends_token_auth_and_blocks_redirects_and_error_bodies() {
        let server = Server::start(200, "Content-Type: application/json\r\n", "{}");
        let resp = server
            .trusted()
            .get(&server.url, Duration::from_secs(2), 1024)
            .unwrap();
        assert_eq!(resp.status, 200);
        let req = String::from_utf8_lossy(&server.requests.lock().unwrap()[0]).to_lowercase();
        assert!(req.contains("authorization: token gitea-synthetic-token"));

        let redir = Server::start(
            302,
            "Location: https://elsewhere.invalid/secret\r\n",
            "sensitive-gitea-error",
        );
        let resp2 = redir
            .trusted()
            .get(&redir.url, Duration::from_secs(2), 1024)
            .unwrap();
        assert_eq!(resp2.status, 302);
        assert!(resp2.body.is_empty());

        let limited = Server::start(429, "", "rate-limit-secret");
        assert_eq!(
            limited
                .trusted()
                .get(&limited.url, Duration::from_secs(2), 1024)
                .err(),
            Some(GiteaError::RateLimited)
        );
    }
}
