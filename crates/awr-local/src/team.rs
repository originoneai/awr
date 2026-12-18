//! Project Hub reads only the navigation fields of a project's own Team binding.
use crate::{LocalProject, ProjectState};
use awr_core::{Error, Result};
use awr_store::LocalCompanionStore;
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;
use url::{Host, Url};

const BINDING: &str = ".awr/team-binding.json";
const SYNC_STATE: &str = ".awr/team-sync-state.json";

pub(crate) fn bound(root: &Path) -> bool {
    !matches!(root.join(BINDING).symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

pub(crate) fn personal_access_error() -> Error {
    Error::RuleViolation("Open this Team project from Project Hub to see current progress.".into())
}

pub fn require_personal_project(root: &Path) -> Result<()> {
    if bound(root) || awr_source::has_team_binding(root) {
        return Err(personal_access_error());
    }
    Ok(())
}

#[derive(Deserialize)]
struct Navigation {
    authority_mode: String,
    project_key: String,
    mcp_url: String,
    web_url: String,
    #[serde(default)]
    last_synced_at: Option<i64>,
    #[serde(default)]
    offline_cutoff_at: Option<i64>,
    #[serde(default)]
    offline: Option<bool>,
}

#[derive(Default, Deserialize)]
struct SyncStateFile {
    #[serde(default)]
    last_synced_at: Option<i64>,
    #[serde(default)]
    offline_cutoff_at: Option<i64>,
    #[serde(default)]
    offline: Option<bool>,
}

fn positive_timestamp(value: Option<i64>) -> Option<i64> {
    value.filter(|ts| *ts > 0)
}

fn max_timestamp(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (positive_timestamp(a), positive_timestamp(b)) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn read_companion_sync_timestamps(root: &Path) -> (Option<i64>, Option<i64>) {
    if !LocalCompanionStore::db_path(root).is_file() {
        return (None, None);
    }
    let Ok(store) = LocalCompanionStore::open(root) else {
        return (None, None);
    };
    let mut last_synced = store
        .get_meta("last_synced_at")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|ts| *ts > 0);
    let offline_cutoff = store
        .get_meta("offline_cutoff_at")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|ts| *ts > 0);
    if let Ok(bindings) = store.list_active_bindings() {
        for binding in bindings {
            last_synced = max_timestamp(last_synced, binding.last_published_at);
        }
    }
    if let Ok(receipts) = store.list_cached_receipts() {
        for receipt in receipts {
            last_synced = max_timestamp(last_synced, Some(receipt.recorded_at));
        }
    }
    (last_synced, offline_cutoff)
}

fn read_sync_state(root: &Path) -> SyncStateFile {
    let path = root.join(SYNC_STATE);
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return SyncStateFile::default();
    }
    awr_source::read_source_for_review(&path, 16 * 1024)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn destination(binding: Navigation) -> Option<String> {
    let key = binding.project_key;
    if binding.authority_mode != "team_server"
        || key.len() > 64
        || !key.as_bytes().first()?.is_ascii_alphanumeric()
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let endpoint = Url::parse(&binding.mcp_url).ok()?;
    let loopback = match endpoint.host()? {
        Host::Domain(host) => host == "localhost",
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    };
    if endpoint.scheme() != "https" && !(endpoint.scheme() == "http" && loopback) {
        return None;
    }
    // Match complete, project-specific routes. Never forward userinfo, tokens,
    // arbitrary paths, extra query parameters or a different service origin.
    let origin = endpoint.origin().ascii_serialization();
    if binding.mcp_url.trim_end_matches('/') != format!("{origin}/v1/projects/{key}/mcp") {
        return None;
    }
    [
        format!("{origin}/projects/{key}"),
        format!("{origin}/workbench?scope={key}"),
    ]
    .into_iter()
    .find(|url| *url == binding.web_url)
}

/// A broken binding still fences any historical personal database. Never use
/// a cached destination or a process-wide credential override for discovery.
pub(crate) fn refresh(entry: &mut LocalProject) -> bool {
    let path = entry.root.join(BINDING);
    let file = match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !entry.team => return false,
        metadata => metadata.is_ok_and(|m| m.is_file()),
    };
    entry.team = true;
    entry.project_id = None;
    entry.recent_progress = None;
    entry.pending_decisions_count = None;
    entry.name = entry
        .root
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    entry.issue = None;

    let raw_bytes = file
        .then(|| awr_source::read_source_for_review(&path, 64 * 1024).ok())
        .flatten();
    let parsed_nav = raw_bytes
        .as_deref()
        .and_then(|bytes| serde_json::from_slice::<Navigation>(bytes).ok());
    let partial_value = if parsed_nav.is_none() {
        raw_bytes
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
    } else {
        None
    };

    let binding_last_synced = parsed_nav
        .as_ref()
        .and_then(|n| positive_timestamp(n.last_synced_at))
        .or_else(|| {
            partial_value
                .as_ref()
                .and_then(|v| v.get("last_synced_at"))
                .and_then(Value::as_i64)
                .filter(|ts| *ts > 0)
        });
    let binding_offline_cutoff = parsed_nav
        .as_ref()
        .and_then(|n| positive_timestamp(n.offline_cutoff_at))
        .or_else(|| {
            partial_value
                .as_ref()
                .and_then(|v| v.get("offline_cutoff_at"))
                .and_then(Value::as_i64)
                .filter(|ts| *ts > 0)
        });
    let binding_offline = parsed_nav
        .as_ref()
        .and_then(|n| n.offline)
        .or_else(|| {
            partial_value
                .as_ref()
                .and_then(|v| v.get("offline"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(false);

    entry.team_web_url = parsed_nav.and_then(destination);
    entry.available = entry.team_web_url.is_some();
    entry.state = if entry.available {
        ProjectState::Connected
    } else {
        ProjectState::Attention
    };

    let sync_state = read_sync_state(&entry.root);
    let (companion_synced, companion_cutoff) = read_companion_sync_timestamps(&entry.root);
    let last_synced = max_timestamp(
        max_timestamp(binding_last_synced, sync_state.last_synced_at),
        companion_synced,
    );
    let explicit_cutoff = max_timestamp(
        max_timestamp(binding_offline_cutoff, sync_state.offline_cutoff_at),
        companion_cutoff,
    );
    let offline = !entry.available
        || binding_offline
        || sync_state.offline.unwrap_or(false)
        || explicit_cutoff.is_some();

    entry.last_synced_at = last_synced;
    entry.offline_cutoff_at = if offline {
        explicit_cutoff
            .or(last_synced)
            .or_else(|| positive_timestamp(Some(entry.last_used_at)))
            .or_else(|| positive_timestamp(Some(entry.last_seen_at)))
    } else {
        None
    };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_only_accepts_matching_team_routes_with_safe_transport() {
        let check = |origin: &str, web: &str| {
            destination(Navigation {
                authority_mode: "team_server".into(),
                project_key: "demo".into(),
                mcp_url: format!("{origin}/v1/projects/demo/mcp"),
                web_url: web.to_owned(),
                last_synced_at: None,
                offline_cutoff_at: None,
                offline: None,
            })
        };
        for origin in [
            "https://team.example",
            "http://localhost:8000",
            "http://127.0.0.1",
            "http://[::1]",
        ] {
            for route in ["/projects/demo", "/workbench?scope=demo"] {
                let web = format!("{origin}{route}");
                assert_eq!(check(origin, &web).as_ref(), Some(&web));
            }
        }
        for origin in [
            "http://team.example",
            "http://localhost.other",
            "ftp://team.example",
            "https://user:secret@team.example",
        ] {
            assert!(check(origin, &format!("{origin}/projects/demo")).is_none());
        }
        for web in [
            "javascript:alert(1)",
            "https://other.example/projects/demo",
            "https://team.example:8443/projects/demo",
            "https://team.example/projects/other",
            "https://team.example/projects/demo?token=private",
            "https://team.example/projects/demo#private",
            "https://team.example/workbench?scope=demo&next=elsewhere",
            "https://team.example/redirect",
            "https://secret@team.example/projects/demo",
            "https://team.example/projects/demo/../other",
        ] {
            assert!(check("https://team.example", web).is_none());
        }
    }

    #[test]
    fn offline_and_broken_team_bindings_expose_cutoff_while_preserving_fencing() {
        let root = std::env::temp_dir().join(format!("awr-team-offline-{}", awr_core::Id::new()));
        std::fs::create_dir_all(root.join(".awr")).unwrap();
        let root = root.canonicalize().unwrap();
        let make_entry = || LocalProject {
            key: "a".repeat(64),
            project_id: Some("legacy-id".into()),
            name: "legacy".into(),
            root: root.clone(),
            team: false,
            team_web_url: None,
            registered_at: 1000,
            last_used_at: 1_790_000_000_000,
            available: true,
            state: ProjectState::Connected,
            last_seen_at: 1_790_000_100_000,
            intake_requested: false,
            issue: None,
            registered: true,
            recent_progress: Some(crate::registry::LocalProjectProgress {
                total_works: 2,
                completed_works: 1,
                in_progress_works: 1,
                blocked_works: 0,
                ready_works: 0,
                active_work_title: Some("Old personal work".into()),
                summary: None,
            }),
            pending_decisions_count: Some(2),
            last_synced_at: None,
            offline_cutoff_at: None,
        };

        // 1. Broken binding: fenced, unavailable, cutoff falls back to last_used_at.
        std::fs::write(root.join(BINDING), b"{invalid").unwrap();
        let mut broken = make_entry();
        assert!(refresh(&mut broken));
        assert!(broken.team && !broken.available);
        assert_eq!(broken.state, ProjectState::Attention);
        assert!(broken.project_id.is_none());
        assert!(broken.recent_progress.is_none());
        assert!(broken.pending_decisions_count.is_none());
        assert_eq!(broken.offline_cutoff_at, Some(1_790_000_000_000));

        // 2. Valid binding + companion sync metadata + explicit offline flag: keeps Team URL and cutoff.
        let companion = LocalCompanionStore::open(&root).unwrap();
        companion
            .set_meta("last_synced_at", "1795500000000")
            .unwrap();
        drop(companion);
        std::fs::write(
            root.join(BINDING),
            serde_json::json!({
                "authority_mode": "team_server",
                "project_key": "demo",
                "mcp_url": "https://team.example/v1/projects/demo/mcp",
                "web_url": "https://team.example/projects/demo",
                "offline": true
            })
            .to_string(),
        )
        .unwrap();
        let mut offline = make_entry();
        assert!(refresh(&mut offline));
        assert!(offline.team && offline.available);
        assert_eq!(
            offline.team_web_url.as_deref(),
            Some("https://team.example/projects/demo")
        );
        assert_eq!(offline.last_synced_at, Some(1_795_500_000_000));
        assert_eq!(offline.offline_cutoff_at, Some(1_795_500_000_000));
        assert!(offline.recent_progress.is_none());

        // 3. Online binding without offline marker: last_synced_at preserved, offline_cutoff_at cleared.
        std::fs::write(
            root.join(BINDING),
            serde_json::json!({
                "authority_mode": "team_server",
                "project_key": "demo",
                "mcp_url": "https://team.example/v1/projects/demo/mcp",
                "web_url": "https://team.example/projects/demo"
            })
            .to_string(),
        )
        .unwrap();
        let mut online = make_entry();
        assert!(refresh(&mut online));
        assert_eq!(online.last_synced_at, Some(1_795_500_000_000));
        assert!(online.offline_cutoff_at.is_none());

        let _ = std::fs::remove_dir_all(&root);
    }
}
