//! Safe unbinding of a local workspace from a Team project (`awr team leave`).
//!
//! Guarantees:
//! - Default execution is a strictly read-only dry-run preview; `--accept` is
//!   required to apply filesystem or local companion state changes.
//! - Remote Team projects, work items, sessions, and audit history are never
//!   modified or deleted.
//! - Unsynced or unconfirmed local outbox commands block `--accept` unless the
//!   caller syncs first (`awr team sync-outbox`) or passes `--discard-unsynced`.
//! - Private local notes (`awr personal`) are preserved by default
//!   (`--keep-local-notes`, true by default) and migrated to unscoped personal
//!   notes on leave so they remain readable after unbinding.
//! - Only unshared managed credentials verified inside `<project>/.awr/team/`
//!   are removed; external credential paths are never deleted.

use std::fs;
use std::path::{Component, Path, PathBuf};

use awr_core::Error;
use awr_store::LocalCompanionStore;
use awr_store::companion::{OutboxState, TeamLeaveCompanionReport};
use clap::Args;
use serde::Serialize;
use serde_json::json;

use super::binding::{self, TeamBinding};
use crate::cli_failure::{CliFailure, CliResult};

const REMOTE_DATA_NOTICE: &str =
    "Remote Team projects, work items, sessions, and audit history are untouched.";

const UNSYNCED_OUTBOX_STATES: &[OutboxState] = &[
    OutboxState::Pending,
    OutboxState::InFlight,
    OutboxState::ManualCheck,
    OutboxState::Conflict,
    OutboxState::Expired,
];

#[derive(Debug, Args)]
pub struct LeaveArgs {
    /// Preview the leave plan without modifying local files or companion state (default when --accept is omitted).
    #[arg(long, conflicts_with = "accept")]
    pub dry_run: bool,
    /// Apply the leave plan: remove local Team binding and clean managed Team artifacts.
    #[arg(long)]
    pub accept: bool,
    /// Acknowledge and discard pending or unconfirmed local outbox commands instead of blocking leave.
    #[arg(long)]
    pub discard_unsynced: bool,
    /// Keep private local notes from `awr personal` (default: true; pass --keep-local-notes=false to remove Team-scoped notes).
    #[arg(
        long,
        default_value_t = true,
        default_missing_value = "true",
        num_args = 0..=1
    )]
    pub keep_local_notes: bool,
    /// Also purge this profile’s cached Team receipts and metadata in `.awr/local-companion.db`.
    #[arg(long)]
    pub purge_cache: bool,
}

#[derive(Debug, Clone, Serialize)]
struct UnsyncedOutboxSummary {
    request_id: String,
    op: String,
    work_id: String,
    state: OutboxState,
    semantic_summary: String,
}

#[derive(Debug, Clone, Serialize)]
struct PathDisposition {
    path: String,
    kind: &'static str,
    action: &'static str,
    reason: &'static str,
}

#[derive(Debug, Clone, Serialize)]
struct LeaveCompanionPlan {
    db_exists: bool,
    unsynced_outbox_count: usize,
    unsynced_outbox: Vec<UnsyncedOutboxSummary>,
    active_bindings_count: usize,
    cached_receipts_count: usize,
    team_scoped_notes_count: usize,
    unscoped_notes_count: usize,
    keep_local_notes: bool,
    purge_cache: bool,
}

#[derive(Debug, Clone)]
enum CredentialDisposition {
    ManagedPresent(PathBuf),
    ManagedMissing(PathBuf),
    ExternalPreserved(PathBuf),
}

pub fn run(project: &Path, args: &LeaveArgs, json_output: bool) -> CliResult<()> {
    let root = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());
    let binding_path = binding::binding_file_path(&root);
    let Some(binding) = binding::load_project_binding(&root)? else {
        return Err(Error::NotFound(format!(
            "no active Team binding found at {}; this workspace is already in personal mode",
            display_rel(&root, &binding_path)
        ))
        .into());
    };

    let companion_plan = inspect_companion(&root, &binding, args)?;
    let blocked_by_unsynced = companion_plan.unsynced_outbox_count > 0 && !args.discard_unsynced;

    let credential = classify_credential_file(&root, &binding.credential_file);
    let mut files_to_remove = vec![PathDisposition {
        path: display_rel(&root, &binding_path),
        kind: "team_binding",
        action: "remove",
        reason: "unbind local workspace from Team project",
    }];
    let mut preserved_paths = Vec::new();
    let mut managed_cred_path: Option<PathBuf> = None;

    match &credential {
        CredentialDisposition::ManagedPresent(path)
            if !profile_owns_credential(&root, &binding_path, &binding)
                || credential_may_be_shared(&root, &binding_path, path) =>
        {
            preserved_paths.push(PathDisposition {
                path: display_rel(&root, path),
                kind: "managed_credential",
                action: "preserve",
                reason: "another Team binding may still need this credential",
            });
        }
        CredentialDisposition::ManagedPresent(path) => {
            managed_cred_path = Some(path.clone());
            files_to_remove.push(PathDisposition {
                path: display_rel(&root, path),
                kind: "managed_credential",
                action: "remove",
                reason: "remove managed local Team credential inside .awr/team/",
            });
        }
        CredentialDisposition::ManagedMissing(path) => {
            preserved_paths.push(PathDisposition {
                path: display_rel(&root, path),
                kind: "managed_credential",
                action: "skip_missing",
                reason: "managed credential file is already absent",
            });
        }
        CredentialDisposition::ExternalPreserved(path) => {
            preserved_paths.push(PathDisposition {
                path: path.display().to_string(),
                kind: "external_credential",
                action: "preserve",
                reason: "credential is not a managed local token and will not be removed",
            });
        }
    }

    if !args.accept {
        let next_steps = build_preview_next_steps(blocked_by_unsynced, args);
        let payload = json!({
            "ok": !blocked_by_unsynced,
            "mode": "dry_run",
            "applied": false,
            "can_apply": !blocked_by_unsynced,
            "blocked_by_unsynced": blocked_by_unsynced,
            "remote_data_untouched": true,
            "remote_data_notice": REMOTE_DATA_NOTICE,
            "team_binding": binding.summary_json(),
            "companion": companion_plan,
            "files_to_remove": files_to_remove,
            "preserved_paths": preserved_paths,
            "next_steps": next_steps,
        });
        print_preview(
            &payload,
            &binding,
            &companion_plan,
            &files_to_remove,
            &preserved_paths,
            blocked_by_unsynced,
            &next_steps,
            json_output,
        );
        return Ok(());
    }

    if blocked_by_unsynced {
        return Err(CliFailure::client(
            "UnsyncedOutboxBlocked",
            "Refusing to leave Team project while unsynced or unconfirmed local outbox commands remain; run `awr team sync-outbox` first or re-run with `--discard-unsynced --accept`.",
            json!({
                "project_key": binding.project_key,
                "unsynced_outbox_count": companion_plan.unsynced_outbox_count,
                "unsynced_outbox": companion_plan.unsynced_outbox,
                "remote_data_untouched": true,
                "next_action": "Run `awr team sync-outbox` to reconcile pending commands, or pass `--discard-unsynced --accept` to acknowledge discarding them.",
            }),
        ));
    }

    // 1. Clean up scoped local companion state first (preserving private notes by default).
    let companion_report = if LocalCompanionStore::db_path(&root).is_file() {
        let store = binding::open_companion(&root, Some(&binding))?;
        Some(store.leave_team_profile(
            args.discard_unsynced,
            args.keep_local_notes,
            args.purge_cache,
        )?)
    } else {
        None
    };

    // 2. Only the companion cache has a profile key. Directory membership
    // establishes no ownership of other files, including other Team bindings.
    let mut removed_paths = Vec::new();
    if let Some(cred_path) = &managed_cred_path {
        if remove_regular_file_no_follow(cred_path)? {
            removed_paths.push(display_rel(&root, cred_path));
        }
    }
    // 3. Remove the Team binding file last so companion cleanup always matches the profile key.
    if binding_path.exists() {
        fs::remove_file(&binding_path).map_err(|e| {
            Error::Storage(format!(
                "failed to remove Team binding file {}: {e}",
                binding_path.display()
            ))
        })?;
        removed_paths.push(display_rel(&root, &binding_path));
    }

    remove_dir_if_empty(&root.join(".awr/team"));
    let next_steps = build_applied_next_steps(&root, &binding, companion_report.as_ref());
    let payload = json!({
        "ok": true,
        "mode": "apply",
        "applied": true,
        "authority_mode": "personal",
        "remote_data_untouched": true,
        "remote_data_notice": REMOTE_DATA_NOTICE,
        "left_project": binding.summary_json(),
        "removed_paths": removed_paths,
        "preserved_paths": preserved_paths,
        "companion": companion_report,
        "next_steps": next_steps,
    });
    print_applied(
        &payload,
        &binding,
        &removed_paths,
        &preserved_paths,
        companion_report.as_ref(),
        &next_steps,
        json_output,
    );
    Ok(())
}

fn inspect_companion(
    root: &Path,
    binding: &TeamBinding,
    args: &LeaveArgs,
) -> CliResult<LeaveCompanionPlan> {
    if !LocalCompanionStore::db_path(root).is_file() {
        return Ok(LeaveCompanionPlan {
            db_exists: false,
            unsynced_outbox_count: 0,
            unsynced_outbox: Vec::new(),
            active_bindings_count: 0,
            cached_receipts_count: 0,
            team_scoped_notes_count: 0,
            unscoped_notes_count: 0,
            keep_local_notes: args.keep_local_notes,
            purge_cache: args.purge_cache,
        });
    }
    let store = binding::open_companion(root, Some(binding))?;
    let unsynced_raw = store.list_outbox(Some(UNSYNCED_OUTBOX_STATES))?;
    let unsynced_outbox: Vec<UnsyncedOutboxSummary> = unsynced_raw
        .into_iter()
        .map(|entry| UnsyncedOutboxSummary {
            request_id: entry.request_id,
            op: entry.op,
            work_id: entry.work_id,
            state: entry.state,
            semantic_summary: entry.semantic_summary,
        })
        .collect();
    let active_bindings = store.list_active_bindings()?;
    let cached_receipts = store.list_cached_receipts()?;
    let team_notes = store.list_notes(None, None)?;
    let unscoped_notes_count = store.count_unscoped_notes()?;

    Ok(LeaveCompanionPlan {
        db_exists: true,
        unsynced_outbox_count: unsynced_outbox.len(),
        unsynced_outbox,
        active_bindings_count: active_bindings.len(),
        cached_receipts_count: cached_receipts.len(),
        team_scoped_notes_count: team_notes.len(),
        unscoped_notes_count,
        keep_local_notes: args.keep_local_notes,
        purge_cache: args.purge_cache,
    })
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

fn classify_credential_file(root: &Path, raw: &str) -> CredentialDisposition {
    let raw_path = PathBuf::from(raw);
    let candidate = if raw_path.is_absolute() {
        normalize_lexical(&raw_path)
    } else {
        normalize_lexical(&root.join(&raw_path))
    };
    let awr_dir = root.join(".awr");
    let team_dir = awr_dir.join("team");
    let normalized_team_dir = normalize_lexical(&team_dir);

    let inside_team_dir = candidate.parent() == Some(normalized_team_dir.as_path())
        && candidate.extension().is_some_and(|ext| ext == "token")
        && !raw_path.components().any(|c| c == Component::ParentDir)
        && !is_symlink(&awr_dir)
        && !is_symlink(&team_dir);

    if !inside_team_dir {
        return CredentialDisposition::ExternalPreserved(candidate);
    }

    match fs::symlink_metadata(&candidate) {
        Ok(meta) if meta.file_type().is_file() => CredentialDisposition::ManagedPresent(candidate),
        Ok(_) => CredentialDisposition::ExternalPreserved(candidate),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            CredentialDisposition::ManagedMissing(candidate)
        }
        Err(_) => CredentialDisposition::ExternalPreserved(candidate),
    }
}

/// A location under .awr/team is not enough to prove ownership. Older joins
/// and custom bindings can share a file with a profile outside this checkout.
fn profile_owns_credential(root: &Path, selected: &Path, binding: &TeamBinding) -> bool {
    let local = selected.strip_prefix(root).unwrap_or(selected);
    let Ok(hash) = super::join::credential_profile_hash(local, binding) else {
        return false;
    };
    binding.credential_file == format!(".awr/team/join-{hash}.token")
        || binding
            .credential_file
            .strip_prefix(&format!(".awr/team/offline-{hash}-"))
            .and_then(|rest| rest.strip_suffix(".token"))
            .is_some_and(|nonce| nonce.parse::<awr_core::Id>().is_ok())
}

/// Protect copied profiles in the two local binding directories without
/// following links, reading token files, or scanning the rest of the machine.
fn credential_may_be_shared(root: &Path, selected: &Path, token: &Path) -> bool {
    let selected = selected
        .canonicalize()
        .unwrap_or_else(|_| selected.to_owned());
    let may_use = |path: &Path| {
        if path == selected {
            return false;
        }
        let Ok(meta) = fs::symlink_metadata(path) else {
            return true;
        };
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            return true;
        }
        let Ok(bytes) = fs::read(path) else {
            return true;
        };
        // Only the path is needed, even when this is an older binding format.
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return true;
        };
        value["credential_file"].as_str().is_some_and(|raw| {
            let path = root.join(raw);
            path.canonicalize()
                .unwrap_or_else(|_| normalize_lexical(&path))
                == token
        })
    };
    let awr = root.join(".awr");
    for dir in [&awr, &awr.join("team")] {
        let Ok(mut entries) = fs::read_dir(dir) else {
            return true;
        };
        if entries.any(|entry| {
            let Ok(entry) = entry else { return true };
            let path = entry.path();
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            if extension.eq_ignore_ascii_case("token") || path == selected {
                return false;
            }
            if dir == &awr && !extension.eq_ignore_ascii_case("json") {
                return false;
            }
            // Preserve rather than reading arbitrary non-JSON files as credentials.
            !extension.eq_ignore_ascii_case("json") || may_use(&path)
        }) {
            return true;
        }
    }
    false
}

fn remove_regular_file_no_follow(path: &Path) -> CliResult<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(
                Error::Storage(format!("failed to inspect {}: {err}", path.display())).into(),
            );
        }
    };
    if !meta.file_type().is_file() {
        return Ok(false);
    }
    fs::remove_file(path)
        .map_err(|e| Error::Storage(format!("failed to remove {}: {e}", path.display())))?;
    Ok(true)
}

fn remove_dir_if_empty(dir: &Path) {
    if is_symlink(dir) || !dir.is_dir() {
        return;
    }
    if let Ok(mut iter) = fs::read_dir(dir) {
        if iter.next().is_none() {
            let _ = fs::remove_dir(dir);
        }
    }
}

fn display_rel(root: &Path, path: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(root) {
        rel.components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/")
    } else {
        path.display().to_string()
    }
}

fn build_preview_next_steps(blocked_by_unsynced: bool, args: &LeaveArgs) -> Vec<String> {
    if blocked_by_unsynced {
        return vec![
            "Run `awr team sync-outbox` to reconcile pending local commands with the Team server.".into(),
            "Or re-run with `awr team leave --discard-unsynced --accept` to acknowledge discarding unsynced local outbox entries.".into(),
        ];
    }
    let mut cmd = String::from("awr team leave --accept");
    if args.discard_unsynced {
        cmd.push_str(" --discard-unsynced");
    }
    if !args.keep_local_notes {
        cmd.push_str(" --keep-local-notes=false");
    }
    if args.purge_cache {
        cmd.push_str(" --purge-cache");
    }
    vec![
        format!("Run `{cmd}` to unbind this local workspace."),
        "If you want an audited Personal AWR snapshot before unbinding, run `awr team export-personal --output <DIR> --apply` first.".into(),
    ]
}

fn build_applied_next_steps(
    root: &Path,
    binding: &TeamBinding,
    report: Option<&TeamLeaveCompanionReport>,
) -> Vec<String> {
    let mut steps = Vec::new();
    if root.join(".awr/project.toml").is_file() {
        steps.push("Run `awr status` to work in Personal mode on this repository.".into());
    } else {
        steps.push(
            "Run `awr init` if you want to initialize local Personal AWR sources in this directory."
                .into(),
        );
    }
    if report.is_some_and(|r| r.preserved_notes_count > 0) {
        steps.push("Run `awr personal list` to view your preserved private local notes.".into());
    }
    steps.push(format!(
        "To reconnect later, run `awr team join {}`.",
        binding.mcp_url
    ));
    steps
}

#[allow(clippy::too_many_arguments)]
fn print_preview(
    payload: &serde_json::Value,
    binding: &TeamBinding,
    companion: &LeaveCompanionPlan,
    files_to_remove: &[PathDisposition],
    preserved_paths: &[PathDisposition],
    blocked_by_unsynced: bool,
    next_steps: &[String],
    json_output: bool,
) {
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(payload).expect("leave preview json")
        );
        return;
    }
    println!(
        "Dry-run preview: leave Team project '{}' ({})",
        binding.project_key, binding.mcp_url
    );
    println!("  Remote data:  {REMOTE_DATA_NOTICE}");
    println!(
        "  Local outbox: {} unsynced/unconfirmed entry(s){}",
        companion.unsynced_outbox_count,
        if blocked_by_unsynced {
            " [BLOCKED: sync first or pass --discard-unsynced]"
        } else {
            ""
        }
    );
    println!(
        "  Local notes:  {} Team-scoped, {} unscoped ({})",
        companion.team_scoped_notes_count,
        companion.unscoped_notes_count,
        if companion.keep_local_notes {
            "will preserve and migrate to personal notes"
        } else {
            "Team-scoped notes will be deleted (--keep-local-notes=false); unscoped notes kept"
        }
    );
    println!(
        "  Local cache:  {} cached receipt(s), {} active local binding(s) ({})",
        companion.cached_receipts_count,
        companion.active_bindings_count,
        if companion.purge_cache {
            "will purge (--purge-cache)"
        } else {
            "kept unless --purge-cache is passed"
        }
    );
    println!("  Files to remove on --accept:");
    for item in files_to_remove {
        println!("    - {} ({})", item.path, item.reason);
    }
    if !preserved_paths.is_empty() {
        println!("  Preserved paths:");
        for item in preserved_paths {
            println!("    - {} ({})", item.path, item.reason);
        }
    }
    for step in next_steps {
        println!("  Next: {step}");
    }
}

fn print_applied(
    payload: &serde_json::Value,
    binding: &TeamBinding,
    removed_paths: &[String],
    preserved_paths: &[PathDisposition],
    report: Option<&TeamLeaveCompanionReport>,
    next_steps: &[String],
    json_output: bool,
) {
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(payload).expect("leave applied json")
        );
        return;
    }
    println!(
        "Left Team project '{}' ({}). Local workspace is now unbound (personal mode).",
        binding.project_key, binding.mcp_url
    );
    println!("  Remote data: {REMOTE_DATA_NOTICE}");
    if !removed_paths.is_empty() {
        println!("  Removed:     {}", removed_paths.join(", "));
    }
    if !preserved_paths.is_empty() {
        for item in preserved_paths {
            println!("  Preserved:   {} ({})", item.path, item.reason);
        }
    }
    if let Some(r) = report {
        println!(
            "  Companion:   preserved_notes={}, migrated_notes={}, deleted_team_notes={}, discarded_outbox={}, deleted_receipts={}",
            r.preserved_notes_count,
            r.migrated_notes_count,
            r.deleted_team_notes_count,
            r.discarded_outbox_count,
            r.deleted_receipt_count
        );
    }
    for step in next_steps {
        println!("  Next: {step}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use awr_store::companion::OutboxEntryDraft;

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_bound_workspace(external_cred: bool) -> (TempDir, TeamBinding, PathBuf) {
        let dir = std::env::temp_dir().join(format!("awr-team-leave-unit-{}", awr_core::Id::new()));
        fs::create_dir_all(dir.join(".awr/team")).unwrap();
        let cred_path = if external_cred {
            let ext = dir.join("external-operator.token");
            fs::write(&ext, "tok-ext-123\n").unwrap();
            ext
        } else {
            let managed = dir.join(".awr/team/join-demo.token");
            fs::write(&managed, "tok-managed-123\n").unwrap();
            managed
        };
        let cred_ref = if external_cred {
            cred_path.display().to_string()
        } else {
            ".awr/team/join-demo.token".into()
        };
        let binding = TeamBinding {
            version: Some(1),
            authority_mode: "team_server".into(),
            project_id: Some("PRJ1".into()),
            project_key: "demo".into(),
            tenant_id: Some("tenant-a".into()),
            mcp_url: "https://team.example/v1/projects/demo/mcp".into(),
            web_url: Some("https://team.example/projects/demo".into()),
            actor_id: Some("alice".into()),
            client_id: Some("cli-alice".into()),
            credential_file: cred_ref,
            workstream_id: Some("WS1".into()),
            personal_history_revision: None,
        };
        super::super::join::write_binding_file(&dir.join(".awr/team-binding.json"), &binding)
            .unwrap();
        (TempDir(dir), binding, cred_path)
    }

    fn enqueue_pending(root: &Path, binding: &TeamBinding, req_id: &str) {
        let store = binding::open_companion(root, Some(binding)).unwrap();
        store
            .enqueue_outbox(&OutboxEntryDraft {
                request_id: req_id.into(),
                project_key: binding.project_key.clone(),
                actor_id: binding.actor_id.clone(),
                client_id: binding.client_id.clone(),
                work_id: "W-1".into(),
                session_id: Some("S-1".into()),
                op: "session.checkpoint".into(),
                semantic_summary: "pending checkpoint".into(),
                payload: json!({
                    "protocol_version": 1,
                    "request_id": req_id,
                    "op": "session.checkpoint",
                    "work_id": "W-1",
                }),
                expected_versions: json!({}),
                ttl_ms: None,
            })
            .unwrap();
    }

    #[test]
    fn dry_run_preview_does_not_mutate_binding_or_companion() {
        let (dir, _binding, cred) = temp_bound_workspace(false);
        let args = LeaveArgs {
            dry_run: true,
            accept: false,
            discard_unsynced: false,
            keep_local_notes: true,
            purge_cache: false,
        };
        run(&dir.0, &args, true).unwrap();
        assert!(dir.0.join(".awr/team-binding.json").is_file());
        assert!(cred.is_file());
        assert!(!LocalCompanionStore::db_path(&dir.0).exists());
    }

    #[test]
    fn accept_blocks_on_unsynced_outbox_unless_discard_unsynced_set() {
        let (dir, binding, cred) = temp_bound_workspace(false);
        enqueue_pending(&dir.0, &binding, "req-pending-1");

        let blocked = run(
            &dir.0,
            &LeaveArgs {
                dry_run: false,
                accept: true,
                discard_unsynced: false,
                keep_local_notes: true,
                purge_cache: false,
            },
            true,
        );
        assert!(blocked.is_err());
        assert!(dir.0.join(".awr/team-binding.json").is_file());
        assert!(cred.is_file());

        // Dry-run still succeeds to show the blocked preview plan.
        run(
            &dir.0,
            &LeaveArgs {
                dry_run: false,
                accept: false,
                discard_unsynced: false,
                keep_local_notes: true,
                purge_cache: false,
            },
            true,
        )
        .unwrap();

        // Explicit --discard-unsynced --accept succeeds and unbinds cleanly.
        run(
            &dir.0,
            &LeaveArgs {
                dry_run: false,
                accept: true,
                discard_unsynced: true,
                keep_local_notes: true,
                purge_cache: false,
            },
            true,
        )
        .unwrap();
        assert!(!dir.0.join(".awr/team-binding.json").exists());
        assert!(
            cred.exists(),
            "legacy credentials have no exclusive profile binding"
        );
    }

    #[test]
    fn accept_preserves_private_notes_and_external_credentials_even_with_purge_cache() {
        let (dir, binding, ext_cred) = temp_bound_workspace(true);
        let extra_cache = dir.0.join(".awr/team/cached-meta.json");
        fs::write(&extra_cache, "{}\n").unwrap();

        let store = binding::open_companion(&dir.0, Some(&binding)).unwrap();
        enqueue_pending(&dir.0, &binding, "cached");
        store
            .mark_outbox_committed("cached", Some("receipt-1"), Some("1"), &json!({"ok":true}))
            .unwrap();
        assert_eq!(store.list_cached_receipts().unwrap().len(), 1);
        store
            .add_note("My private idea", "Keep this safe", Some("W-1"), "note")
            .unwrap();
        store
            .upsert_binding("codex", "ext-1", "W-1", Some("S-1"), "gpt-5")
            .unwrap();

        run(
            &dir.0,
            &LeaveArgs {
                dry_run: false,
                accept: true,
                discard_unsynced: false,
                keep_local_notes: true,
                purge_cache: true,
            },
            true,
        )
        .unwrap();

        assert!(!dir.0.join(".awr/team-binding.json").exists());
        assert!(
            ext_cred.is_file(),
            "external credential must never be deleted"
        );
        assert!(
            extra_cache.exists(),
            "an unowned file cannot be identified as a profile cache by name"
        );

        assert!(store.list_cached_receipts().unwrap().is_empty());
        // After unbinding, personal mode opens unscoped companion and sees preserved note.
        let personal_store = LocalCompanionStore::open(&dir.0).unwrap();
        let notes = personal_store.list_notes(None, None).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].title, "My private idea");
        assert_eq!(notes[0].body, "Keep this safe");
    }

    #[test]
    fn accept_with_keep_local_notes_false_drops_only_team_scoped_notes() {
        let (dir, binding, _cred) = temp_bound_workspace(false);
        let unscoped = LocalCompanionStore::open(&dir.0).unwrap();
        unscoped
            .add_note("Preexisting personal note", "body", None, "note")
            .unwrap();
        let scoped = binding::open_companion(&dir.0, Some(&binding)).unwrap();
        scoped
            .add_note("Team scratch note", "body", Some("W-1"), "scratch")
            .unwrap();

        run(
            &dir.0,
            &LeaveArgs {
                dry_run: false,
                accept: true,
                discard_unsynced: false,
                keep_local_notes: false,
                purge_cache: false,
            },
            true,
        )
        .unwrap();

        let after = LocalCompanionStore::open(&dir.0).unwrap();
        let notes = after.list_notes(None, None).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].title, "Preexisting personal note");
    }
}
