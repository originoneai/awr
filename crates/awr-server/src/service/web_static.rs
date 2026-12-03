//! Optional same-origin static asset hosting for built Observer Web bundles (`AWR-TGA-002`).
//!
//! Serves static files from an operator-supplied `--web-dist` directory with strict path-traversal
//! and symlink-escape rejection, plus SPA fallback to `index.html` for browser navigation paths.
//! API prefixes (`/v1/*`, `/api/*`, `/oauth/*`, `/webhooks/*`) never fall back to `index.html`.

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderValue, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

const MAX_STATIC_ASSET_BYTES: u64 = 32 * 1024 * 1024;
const RESERVED_API_PREFIXES: &[&str] = &["v1", "api", "oauth", "webhooks"];

#[derive(Clone, Debug)]
pub struct WebStaticRoot {
    root: PathBuf,
    index_html: PathBuf,
}

impl WebStaticRoot {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let root = dir
            .canonicalize()
            .map_err(|_| format!("web-dist directory does not exist: {}", dir.display()))?;
        if !root.is_dir() {
            return Err(format!(
                "web-dist path is not a directory: {}",
                dir.display()
            ));
        }
        let index_html = root.join("index.html");
        let index_canonical = index_html.canonicalize().map_err(|_| {
            format!(
                "web-dist directory must contain index.html: {}",
                dir.display()
            )
        })?;
        if !index_canonical.is_file() || !index_canonical.starts_with(&root) {
            return Err(format!(
                "web-dist index.html must be a regular file inside {}",
                dir.display()
            ));
        }
        Ok(Self {
            root,
            index_html: index_canonical,
        })
    }

    pub fn fallback_router(self) -> Router {
        Router::new()
            .fallback(handle_static)
            .with_state(Arc::new(self))
    }
}

async fn handle_static(State(root): State<Arc<WebStaticRoot>>, request: Request<Body>) -> Response {
    let method = request.method().clone();
    if method != Method::GET && method != Method::HEAD {
        return json_error(
            StatusCode::METHOD_NOT_ALLOWED,
            "MethodNotAllowed",
            "static web assets only accept GET or HEAD",
        );
    }

    let raw_path = request.uri().path();
    let rel = match sanitize_request_path(raw_path) {
        Ok(rel) => rel,
        Err(()) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "InvalidPath",
                "invalid static asset path",
            );
        }
    };

    if let Some(first) = rel.components().next()
        && let Component::Normal(segment) = first
        && segment
            .to_str()
            .is_some_and(|name| RESERVED_API_PREFIXES.contains(&name))
    {
        return json_error(StatusCode::NOT_FOUND, "NotFound", "endpoint not found");
    }

    let is_root = rel.as_os_str().is_empty();
    let candidate = if is_root {
        root.index_html.clone()
    } else {
        root.root.join(&rel)
    };

    if let Ok(canonical) = candidate.canonicalize()
        && canonical.is_file()
    {
        if !canonical.starts_with(&root.root) {
            return json_error(
                StatusCode::FORBIDDEN,
                "Forbidden",
                "static asset path escapes web-dist root",
            );
        }
        return serve_file(&canonical, &rel, method == Method::HEAD).await;
    }

    // Missing paths with a file extension are missing assets, not SPA client routes.
    if !is_root && rel.extension().is_some() {
        return json_error(StatusCode::NOT_FOUND, "NotFound", "static asset not found");
    }

    serve_file(
        &root.index_html,
        Path::new("index.html"),
        method == Method::HEAD,
    )
    .await
}

fn sanitize_request_path(raw_path: &str) -> Result<PathBuf, ()> {
    if raw_path.contains('\0') || raw_path.contains('\\') {
        return Err(());
    }
    let lowered = raw_path.to_ascii_lowercase();
    if lowered.contains("%2e") || lowered.contains("%2f") || lowered.contains("%5c") {
        return Err(());
    }
    let trimmed = raw_path.trim_start_matches('/');
    let mut out = PathBuf::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." {
            return Err(());
        }
        out.push(segment);
    }
    Ok(out)
}

async fn serve_file(path: &Path, rel: &Path, head_only: bool) -> Response {
    let path_owned = path.to_path_buf();
    let loaded = tokio::task::spawn_blocking(move || -> Result<(u64, Vec<u8>), StatusCode> {
        let metadata = std::fs::metadata(&path_owned).map_err(|_| StatusCode::NOT_FOUND)?;
        if !metadata.is_file() {
            return Err(StatusCode::NOT_FOUND);
        }
        let len = metadata.len();
        if len > MAX_STATIC_ASSET_BYTES {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        let bytes = if head_only {
            Vec::new()
        } else {
            std::fs::read(&path_owned).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        };
        Ok((len, bytes))
    })
    .await;

    let (len, bytes) = match loaded {
        Ok(Ok(data)) => data,
        Ok(Err(StatusCode::NOT_FOUND)) => {
            return json_error(StatusCode::NOT_FOUND, "NotFound", "static asset not found");
        }
        Ok(Err(StatusCode::PAYLOAD_TOO_LARGE)) => {
            return json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "AssetTooLarge",
                "static asset exceeds serving limit",
            );
        }
        _ => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "AssetReadFailed",
                "failed to read static asset",
            );
        }
    };

    let content_type = content_type_for(path);
    let cache_control = if rel
        .components()
        .next()
        .is_some_and(|c| matches!(c, Component::Normal(s) if s == "assets"))
    {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };

    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    if let Ok(len_header) = HeaderValue::from_str(&len.to_string()) {
        headers.insert(header::CONTENT_LENGTH, len_header);
    }
    response
}

fn content_type_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("webmanifest") => "application/manifest+json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn json_error(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    (
        status,
        [
            ("content-type", "application/json"),
            ("cache-control", "no-store"),
        ],
        json!({"code": code, "message": message}).to_string(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tokio::net::TcpListener;

    async fn spawn(root: WebStaticRoot) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, root.fallback_router()).await;
        });
        format!("http://{addr}")
    }

    fn fixture_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("awr-web-static-{name}-{}", awr_core::Id::new()));
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(
            dir.join("index.html"),
            "<!doctype html><title>AWR Observer</title>",
        )
        .unwrap();
        fs::write(dir.join("assets/app.js"), "console.log('ok');").unwrap();
        dir
    }

    #[tokio::test]
    async fn serves_index_assets_and_spa_fallback_without_hijacking_api() {
        let dir = fixture_dir("serve");
        let base = spawn(WebStaticRoot::open(&dir).unwrap()).await;
        let client = reqwest::Client::new();

        let root_resp = client.get(format!("{base}/")).send().await.unwrap();
        assert_eq!(root_resp.status(), StatusCode::OK);
        assert_eq!(
            root_resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            root_resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-cache"
        );
        assert!(root_resp.text().await.unwrap().contains("AWR Observer"));

        let js_resp = client
            .get(format!("{base}/assets/app.js"))
            .send()
            .await
            .unwrap();
        assert_eq!(js_resp.status(), StatusCode::OK);
        assert_eq!(
            js_resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(
            js_resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(js_resp.text().await.unwrap(), "console.log('ok');");

        let spa_resp = client
            .get(format!("{base}/projects/awr/work/123"))
            .send()
            .await
            .unwrap();
        assert_eq!(spa_resp.status(), StatusCode::OK);
        assert!(spa_resp.text().await.unwrap().contains("AWR Observer"));

        let missing_asset = client
            .get(format!("{base}/assets/missing.css"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing_asset.status(), StatusCode::NOT_FOUND);

        for api_path in ["/v1/projects/awr/unknown", "/api/team/unknown"] {
            let api_resp = client
                .get(format!("{base}{api_path}"))
                .send()
                .await
                .unwrap();
            assert_eq!(api_resp.status(), StatusCode::NOT_FOUND);
            let body: serde_json::Value = api_resp.json().await.unwrap();
            assert_eq!(body["code"], "NotFound");
        }

        let post_resp = client.post(format!("{base}/")).send().await.unwrap();
        assert_eq!(post_resp.status(), StatusCode::METHOD_NOT_ALLOWED);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rejects_traversal_and_symlink_escape() {
        let dir = fixture_dir("escape");
        let outside = std::env::temp_dir().join(format!("awr-outside-{}.txt", awr_core::Id::new()));
        fs::write(&outside, "secret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, dir.join("assets/leak.txt")).unwrap();

        let base = spawn(WebStaticRoot::open(&dir).unwrap()).await;
        let client = reqwest::Client::new();

        assert!(sanitize_request_path("/../secret.txt").is_err());
        assert!(sanitize_request_path("/%2e%2e/secret.txt").is_err());
        assert!(sanitize_request_path("/assets/%2e%2e%2fsecret.txt").is_err());

        let encoded_traversal = client
            .get(format!("{base}/assets/%2e%2e%2fsecret.txt"))
            .send()
            .await
            .unwrap();
        assert_eq!(encoded_traversal.status(), StatusCode::BAD_REQUEST);

        #[cfg(unix)]
        {
            let symlink_resp = client
                .get(format!("{base}/assets/leak.txt"))
                .send()
                .await
                .unwrap();
            assert_eq!(symlink_resp.status(), StatusCode::FORBIDDEN);
        }

        let _ = fs::remove_file(&outside);
        let _ = fs::remove_dir_all(&dir);
    }
}
