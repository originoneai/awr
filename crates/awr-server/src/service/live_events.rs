use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use serde_json::json;
use tokio::sync::{broadcast, mpsc};
use tokio_stream::wrappers::ReceiverStream;

use crate::service::ProjectBinding;
use crate::service::web::WebSessionStore;

const BUS_CAPACITY: usize = 256;
const CLIENT_BUFFER: usize = 32;
pub(crate) const DEFAULT_SSE_KEEPALIVE: Duration = Duration::from_secs(15);

/// Non-sensitive invalidation signal broadcast when a project mutates.
///
/// Carries only routing keys, committed revision metadata, and high-level
/// operation metadata — never task contents, credentials, or cross-tenant
/// identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectChangeSignal {
    pub tenant_id: String,
    pub project_key: String,
    pub op: String,
    pub work_id: Option<String>,
    pub project_revision: Option<String>,
    pub source_snapshot_id: Option<String>,
    pub emitted_at_ms: u64,
}

#[derive(Clone)]
pub(crate) struct LiveEventBus {
    tx: broadcast::Sender<ProjectChangeSignal>,
}

impl Default for LiveEventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveEventBus {
    pub(crate) fn new() -> Self {
        let (tx, _) = broadcast::channel(BUS_CAPACITY);
        Self { tx }
    }

    pub(crate) fn publish(
        &self,
        project: &ProjectBinding,
        op: impl Into<String>,
        work_id: Option<&str>,
    ) {
        self.publish_with_revision(project, op, work_id, None, None);
    }

    pub(crate) fn publish_with_revision(
        &self,
        project: &ProjectBinding,
        op: impl Into<String>,
        work_id: Option<&str>,
        project_revision: Option<&str>,
        source_snapshot_id: Option<&str>,
    ) {
        let signal = ProjectChangeSignal {
            tenant_id: project.tenant_id.clone(),
            project_key: project.key.clone(),
            op: op.into(),
            work_id: work_id.map(str::to_owned),
            project_revision: project_revision
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
            source_snapshot_id: source_snapshot_id
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
            emitted_at_ms: now_ms(),
        };
        let _ = self.tx.send(signal);
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<ProjectChangeSignal> {
        self.tx.subscribe()
    }
}

fn non_empty_str(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Extract committed `project_revision` and `source_snapshot_id` from any
/// committed Team write response envelope (commands, updates, planning, access).
pub(crate) fn extract_revision_metadata(
    value: &serde_json::Value,
) -> (Option<String>, Option<String>) {
    let revision = non_empty_str(value.pointer("/receipt/committed_project_revision"))
        .or_else(|| non_empty_str(value.get("committed_project_revision")))
        .or_else(|| non_empty_str(value.pointer("/receipt/project_revision")))
        .or_else(|| non_empty_str(value.get("project_revision")))
        .or_else(|| non_empty_str(value.pointer("/result/committed_project_revision")))
        .or_else(|| non_empty_str(value.pointer("/result/project_revision")))
        .or_else(|| non_empty_str(value.pointer("/data/committed_project_revision")))
        .or_else(|| non_empty_str(value.pointer("/data/project_revision")));
    let snapshot = non_empty_str(value.pointer("/receipt/source_snapshot_id"))
        .or_else(|| non_empty_str(value.get("source_snapshot_id")))
        .or_else(|| non_empty_str(value.pointer("/result/activated_snapshot_id")))
        .or_else(|| non_empty_str(value.pointer("/result/source_snapshot_id")))
        .or_else(|| non_empty_str(value.pointer("/data/source_snapshot_id")));
    (revision, snapshot)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) fn format_sse_ready(project_key: &str) -> Bytes {
    let payload = json!({ "project": project_key });
    Bytes::from(format!("event: ready\ndata: {payload}\n\n"))
}

pub(crate) fn format_sse_change(signal: &ProjectChangeSignal) -> Bytes {
    let payload = json!({
        "project": signal.project_key,
        "op": signal.op,
        "work_id": signal.work_id,
        "project_revision": signal.project_revision,
        "source_snapshot_id": signal.source_snapshot_id,
        "at_ms": signal.emitted_at_ms,
    });
    Bytes::from(format!("event: change\ndata: {payload}\n\n"))
}

pub(crate) fn format_sse_resync(project_key: &str) -> Bytes {
    let payload = json!({
        "project": project_key,
        "op": "resync",
        "work_id": serde_json::Value::Null,
        "project_revision": serde_json::Value::Null,
        "source_snapshot_id": serde_json::Value::Null,
        "at_ms": now_ms(),
    });
    Bytes::from(format!("event: change\ndata: {payload}\n\n"))
}

pub(crate) fn format_sse_revoked() -> Bytes {
    Bytes::from_static(b"event: revoked\ndata: {\"reason\":\"session_revoked\"}\n\n")
}

/// Build an authenticated, tenant-and-project-scoped SSE byte stream.
///
/// The background feeder terminates immediately when the client disconnects
/// or when the backing web session expires or is revoked.
pub(crate) fn build_project_sse_stream(
    web_sessions: Arc<WebSessionStore>,
    live_events: LiveEventBus,
    session_id: String,
    tenant_id: String,
    project_key: String,
    keepalive_interval: Duration,
) -> ReceiverStream<Result<Bytes, Infallible>> {
    let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(CLIENT_BUFFER);
    let mut sub = live_events.subscribe();
    tokio::spawn(async move {
        if tx.send(Ok(format_sse_ready(&project_key))).await.is_err() {
            return;
        }
        let mut keepalive = tokio::time::interval(keepalive_interval);
        keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Consume the immediate first tick so we wait one full interval before keepalive.
        keepalive.tick().await;

        loop {
            tokio::select! {
                _ = tx.closed() => break,
                _ = keepalive.tick() => {
                    if web_sessions.get_live(&session_id).await.is_none() {
                        let _ = tx.send(Ok(format_sse_revoked())).await;
                        break;
                    }
                    if tx.send(Ok(Bytes::from_static(b": keepalive\n\n"))).await.is_err() {
                        break;
                    }
                }
                recv = sub.recv() => {
                    match recv {
                        Ok(signal) => {
                            if signal.tenant_id != tenant_id || signal.project_key != project_key {
                                continue;
                            }
                            if web_sessions.get_live(&session_id).await.is_none() {
                                let _ = tx.send(Ok(format_sse_revoked())).await;
                                break;
                            }
                            if tx.send(Ok(format_sse_change(&signal))).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if web_sessions.get_live(&session_id).await.is_none() {
                                let _ = tx.send(Ok(format_sse_revoked())).await;
                                break;
                            }
                            if tx.send(Ok(format_sse_resync(&project_key))).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });
    ReceiverStream::new(rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::web::WebSession;
    use tokio_stream::StreamExt;

    fn sample_binding(key: &str, tenant_id: &str) -> ProjectBinding {
        ProjectBinding {
            key: key.into(),
            tenant_id: tenant_id.into(),
            project_id: format!("proj-{key}"),
        }
    }

    #[tokio::test]
    async fn sse_stream_filters_by_tenant_and_project_and_closes_on_revocation() {
        let sessions = Arc::new(WebSessionStore::default());
        let now = now_ms();
        sessions
            .insert(WebSession {
                id: "ws_live_1".into(),
                connection_id: WebSession::reference("ws_live_1"),
                tenant_id: "tenant-a".into(),
                actor_id: "alice".into(),
                client_id: "web".into(),
                bearer: "awr1.alice.tok".into(),
                created_at_ms: now,
                expires_at_ms: now + 60_000,
                last_seen_ms: now,
                revoked: false,
            })
            .await
            .unwrap();

        let bus = LiveEventBus::new();
        let mut stream = build_project_sse_stream(
            sessions.clone(),
            bus.clone(),
            "ws_live_1".into(),
            "tenant-a".into(),
            "demo".into(),
            Duration::from_millis(60),
        );

        let first = stream.next().await.unwrap().unwrap();
        let first_text = std::str::from_utf8(&first).unwrap();
        assert!(first_text.starts_with("event: ready\n"));
        assert!(first_text.contains("\"project\":\"demo\""));

        // Different tenant and different project must never leak onto this stream.
        bus.publish(
            &sample_binding("demo", "tenant-b"),
            "claim.acquire",
            Some("W-9"),
        );
        bus.publish(
            &sample_binding("other", "tenant-a"),
            "claim.acquire",
            Some("W-8"),
        );
        bus.publish_with_revision(
            &sample_binding("demo", "tenant-a"),
            "review.decide",
            Some("W-1"),
            Some("42"),
            Some("snap-42"),
        );

        let second = stream.next().await.unwrap().unwrap();
        let second_text = std::str::from_utf8(&second).unwrap();
        assert!(second_text.starts_with("event: change\n"));
        assert!(second_text.contains("\"op\":\"review.decide\""));
        assert!(second_text.contains("\"work_id\":\"W-1\""));
        assert!(second_text.contains("\"project_revision\":\"42\""));
        assert!(second_text.contains("\"source_snapshot_id\":\"snap-42\""));
        assert!(!second_text.contains("tenant-b"));
        assert!(!second_text.contains("W-8"));

        // Revoking the session closes the stream with an explicit revoked event.
        assert!(sessions.revoke("ws_live_1").await.unwrap());
        let mut saw_revoked = false;
        while let Some(Ok(frame)) = stream.next().await {
            let text = std::str::from_utf8(&frame).unwrap();
            if text.starts_with("event: revoked\n") {
                saw_revoked = true;
                break;
            }
        }
        assert!(
            saw_revoked,
            "revoked session must emit event: revoked and terminate"
        );
        assert!(stream.next().await.is_none());
    }

    #[test]
    fn extract_revision_metadata_reads_all_committed_response_shapes() {
        let (rev, snap) = extract_revision_metadata(&json!({
            "replayed": false,
            "receipt": {
                "committed_project_revision": "17",
                "source_snapshot_id": "snap-1"
            }
        }));
        assert_eq!(rev.as_deref(), Some("17"));
        assert_eq!(snap.as_deref(), Some("snap-1"));

        let (rev, snap) = extract_revision_metadata(&json!({
            "project_revision": "21"
        }));
        assert_eq!(rev.as_deref(), Some("21"));
        assert_eq!(snap, None);

        let (rev, snap) = extract_revision_metadata(&json!({
            "result": {
                "project_revision": "29",
                "activated_snapshot_id": "snap-29"
            }
        }));
        assert_eq!(rev.as_deref(), Some("29"));
        assert_eq!(snap.as_deref(), Some("snap-29"));
    }
}
