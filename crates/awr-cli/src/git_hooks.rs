use awr_core::{Error, Result, WorkStatus, is_source_sha};
use awr_store::{LocalCompanionStore, Store};
use clap::Subcommand;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MARKER_START: &str = "# >>> AWR MANAGED HOOK START >>>";
const MARKER_END: &str = "# <<< AWR MANAGED HOOK END <<<";

#[derive(Debug, Subcommand)]
pub enum GitHooksCommand {
    /// Preview or install AWR-managed post-commit and pre-push git hooks.
    Install {
        /// Make the pre-push hook block pushes (exit 1) when unclosed work exists.
        #[arg(long)]
        strict: bool,
        /// Apply the reviewed hook installation (omit to preview).
        #[arg(long)]
        accept: bool,
    },
    /// Preview or remove AWR-managed marker blocks from git hooks.
    Uninstall {
        /// Apply the reviewed hook removal (omit to preview).
        #[arg(long)]
        accept: bool,
    },
    /// Execute an AWR git hook handler (`post-commit` or `pre-push`).
    Run {
        /// Hook name: `post-commit` or `pre-push`.
        #[arg(value_parser = ["post-commit", "pre-push"])]
        hook: String,
        /// For `pre-push`: exit 1 instead of warning when unclosed/unpublished work exists.
        #[arg(long)]
        strict: bool,
    },
}

fn git_cmd(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}

pub(crate) fn git_head_sha(root: &Path) -> Option<String> {
    let output = git_cmd(root)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    is_source_sha(&sha).then_some(sha)
}

pub(crate) fn git_head_short(root: &Path) -> Option<String> {
    let output = git_cmd(root)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let short = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!short.is_empty()).then_some(short)
}

pub(crate) fn git_has_uncommitted_changes(root: &Path) -> bool {
    let Ok(output) = git_cmd(root).args(["status", "--porcelain"]).output() else {
        return false;
    };
    output.status.success() && !String::from_utf8_lossy(&output.stdout).trim().is_empty()
}

fn resolve_hooks_dir(root: &Path) -> Result<PathBuf> {
    let output = git_cmd(root)
        .args(["rev-parse", "--git-path", "hooks"])
        .output()
        .map_err(|e| Error::Storage(format!("running git rev-parse: {e}")))?;
    if !output.status.success() {
        return Err(Error::InvalidInput(
            "not a git repository; cannot locate .git/hooks".into(),
        ));
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if raw.is_empty() {
        return Err(Error::InvalidInput(
            "git did not report a hooks directory".into(),
        ));
    }
    let path = PathBuf::from(raw);
    Ok(if path.is_absolute() {
        path
    } else {
        root.join(path)
    })
}

fn managed_block(hook: &str, strict: bool) -> String {
    match hook {
        "post-commit" => format!(
            "{MARKER_START}\nif command -v awr >/dev/null 2>&1; then\n  awr --project \"$(git rev-parse --show-toplevel)\" client git-hooks run post-commit || true\nfi\n{MARKER_END}"
        ),
        "pre-push" if strict => format!(
            "{MARKER_START}\nif command -v awr >/dev/null 2>&1; then\n  awr --project \"$(git rev-parse --show-toplevel)\" client git-hooks run pre-push --strict || exit $?\nfi\n{MARKER_END}"
        ),
        "pre-push" => format!(
            "{MARKER_START}\nif command -v awr >/dev/null 2>&1; then\n  awr --project \"$(git rev-parse --show-toplevel)\" client git-hooks run pre-push || true\nfi\n{MARKER_END}"
        ),
        _ => String::new(),
    }
}

fn upsert_marker_block(existing: Option<&str>, block: &str) -> (String, &'static str) {
    match existing {
        None => (format!("#!/bin/sh\n\n{block}\n"), "create"),
        Some(content) => {
            if let (Some(start), Some(end_rel)) =
                (content.find(MARKER_START), content.find(MARKER_END))
            {
                if start < end_rel {
                    let end = end_rel + MARKER_END.len();
                    let mut updated = String::with_capacity(content.len() + block.len());
                    updated.push_str(&content[..start]);
                    updated.push_str(block);
                    updated.push_str(&content[end..]);
                    if !updated.ends_with('\n') {
                        updated.push('\n');
                    }
                    let action = if updated == content {
                        "unchanged"
                    } else {
                        "update"
                    };
                    return (updated, action);
                }
            }
            let mut updated = content.to_owned();
            if !updated.is_empty() && !updated.ends_with('\n') {
                updated.push('\n');
            }
            if !updated.is_empty() && !updated.ends_with("\n\n") {
                updated.push('\n');
            }
            updated.push_str(block);
            updated.push('\n');
            (updated, "append")
        }
    }
}

fn remove_marker_block(content: &str) -> Option<String> {
    let start = content.find(MARKER_START)?;
    let end_rel = content.find(MARKER_END)?;
    if start >= end_rel {
        return None;
    }
    let mut end = end_rel + MARKER_END.len();
    if content[end..].starts_with('\n') {
        end += 1;
    }
    let mut before = &content[..start];
    if before.ends_with("\n\n") {
        before = &before[..before.len() - 1];
    }
    let mut remaining = String::with_capacity(content.len());
    remaining.push_str(before);
    remaining.push_str(&content[end..]);
    Some(remaining)
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_mode(perms.mode() | 0o111);
    fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> Result<()> {
    Ok(())
}

pub fn run(
    root: &Path,
    checkout: &Path,
    command: &GitHooksCommand,
    json_output: bool,
) -> Result<()> {
    match command {
        GitHooksCommand::Install { strict, accept } => install(root, *strict, *accept, json_output),
        GitHooksCommand::Uninstall { accept } => uninstall(root, *accept, json_output),
        GitHooksCommand::Run { hook, strict } => {
            if hook == "post-commit" {
                run_post_commit(root, checkout, json_output)
            } else {
                run_pre_push(root, checkout, *strict, json_output)
            }
        }
    }
}

fn install(root: &Path, strict: bool, accept: bool, json_output: bool) -> Result<()> {
    let hooks_dir = resolve_hooks_dir(root)?;
    let mut entries = Vec::new();
    for hook in ["post-commit", "pre-push"] {
        let path = hooks_dir.join(hook);
        let existing = if path.is_file() {
            Some(fs::read_to_string(&path)?)
        } else {
            None
        };
        let block = managed_block(hook, strict);
        let (next_content, action) = upsert_marker_block(existing.as_deref(), &block);
        if accept && action != "unchanged" {
            fs::create_dir_all(&hooks_dir)?;
            fs::write(&path, &next_content)?;
            set_executable(&path)?;
        }
        entries.push(json!({
            "hook": hook,
            "path": path,
            "action": action,
            "strict": hook == "pre-push" && strict,
            "applied": accept && action != "unchanged",
        }));
    }
    let payload = json!({
        "ok": true,
        "accepted": accept,
        "strict": strict,
        "hooks_dir": hooks_dir,
        "hooks": entries,
    });
    if json_output {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else if accept {
        println!(
            "Installed AWR git hooks in {} (pre-push mode: {}).",
            hooks_dir.display(),
            if strict { "strict" } else { "warn" }
        );
    } else {
        println!(
            "Preview: AWR git hooks for {} (pre-push mode: {}). Re-run with --accept to install.",
            hooks_dir.display(),
            if strict { "strict" } else { "warn" }
        );
    }
    Ok(())
}

fn uninstall(root: &Path, accept: bool, json_output: bool) -> Result<()> {
    let hooks_dir = resolve_hooks_dir(root)?;
    let mut entries = Vec::new();
    for hook in ["post-commit", "pre-push"] {
        let path = hooks_dir.join(hook);
        if !path.is_file() {
            entries.push(json!({
                "hook": hook,
                "path": path,
                "action": "absent",
                "applied": false,
            }));
            continue;
        }
        let existing = fs::read_to_string(&path)?;
        let Some(remaining) = remove_marker_block(&existing) else {
            entries.push(json!({
                "hook": hook,
                "path": path,
                "action": "unchanged",
                "applied": false,
            }));
            continue;
        };
        let trimmed = remaining.trim();
        let delete_file = trimmed.is_empty() || trimmed == "#!/bin/sh";
        let action = if delete_file {
            "delete"
        } else {
            "remove_block"
        };
        if accept {
            if delete_file {
                let _ = fs::remove_file(&path);
            } else {
                fs::write(&path, &remaining)?;
            }
        }
        entries.push(json!({
            "hook": hook,
            "path": path,
            "action": action,
            "applied": accept,
        }));
    }
    let payload = json!({
        "ok": true,
        "accepted": accept,
        "hooks_dir": hooks_dir,
        "hooks": entries,
    });
    if json_output {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else if accept {
        println!(
            "Removed AWR-managed git hook blocks from {}.",
            hooks_dir.display()
        );
    } else {
        println!(
            "Preview: remove AWR-managed git hook blocks from {}. Re-run with --accept to apply.",
            hooks_dir.display()
        );
    }
    Ok(())
}

fn detect_active_personal_work(root: &Path) -> Option<(String, String)> {
    let db_path = crate::source::runtime_dir(root, false)
        .ok()?
        .join("state.db");
    if !db_path.is_file() {
        return None;
    }
    let store = Store::open_readonly(&db_path).ok()?;
    let project = store.project_by_root(root).ok()?;
    let sessions = store.sessions(project.id, true, 100).ok()?;
    for s in sessions {
        if s.branch_id != project.current_branch_id {
            continue;
        }
        let Some(work_id) = s.work_item_id else {
            continue;
        };
        if let Ok(work) = store.work_item_by_id(project.id, work_id) {
            if !matches!(
                work.item.status,
                WorkStatus::Completed | WorkStatus::Cancelled
            ) {
                return Some((work.item.meta.external_key, s.id.to_string()));
            }
        }
    }
    None
}

fn run_post_commit(root: &Path, checkout: &Path, json_output: bool) -> Result<()> {
    let head_sha = git_head_sha(checkout);
    let head_short = git_head_short(checkout);
    let team_binding = crate::team::binding::load_project_binding(root)
        .ok()
        .flatten();
    let companion_exists = LocalCompanionStore::db_path(root).is_file();

    let mut active_work: Option<String> = None;
    let mut companion_recorded = false;

    if team_binding.is_some() || companion_exists {
        if let Ok(store) = crate::team::binding::open_companion(root, team_binding.as_ref()) {
            let active = store.list_active_bindings().unwrap_or_default();
            if let [first] = active.as_slice() {
                active_work = Some(first.work_ref.clone());
            }
            let summary = match (&head_sha, &active_work) {
                (Some(sha), Some(w)) => format!("Git post-commit recorded HEAD {sha} for {w}"),
                (Some(sha), None) => format!("Git post-commit recorded HEAD {sha}"),
                (None, Some(w)) => format!("Git post-commit observed for {w}"),
                (None, None) => "Git post-commit observed".into(),
            };
            let _ = store.record_hook_event(
                "git",
                "post-commit",
                "GitPostCommit",
                active_work.as_deref(),
                &summary,
            );
            companion_recorded = true;
        }
    }

    if active_work.is_none() && team_binding.is_none() {
        if let Some((work_key, _)) = detect_active_personal_work(root) {
            active_work = Some(work_key);
        }
    }

    let finish_cmd = match &active_work {
        Some(work) => format!("awr finish --work {work} --summary \"<brief summary>\""),
        None => "awr finish --summary \"<brief summary>\"".to_string(),
    };

    let payload = json!({
        "ok": true,
        "hook": "post-commit",
        "commit_sha": head_sha,
        "commit_short": head_short,
        "active_work": active_work,
        "companion_recorded": companion_recorded,
        "reminder": format!("When ready to close this work, run: {finish_cmd}"),
        "finish_command": finish_cmd,
    });
    if json_output {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        let sha_label = head_short.as_deref().unwrap_or("HEAD");
        println!("AWR post-commit ({sha_label}): when ready to close, run:\n  {finish_cmd}");
    }
    Ok(())
}

fn run_pre_push(root: &Path, checkout: &Path, strict: bool, json_output: bool) -> Result<()> {
    let head_sha = git_head_sha(checkout);
    let team_binding = crate::team::binding::load_project_binding(root)
        .ok()
        .flatten();

    let mut unclosed_work: Option<String> = None;
    let mut remediation: Option<String> = None;
    let mut reason_detail: Option<String> = None;

    if team_binding.is_some() {
        if LocalCompanionStore::db_path(root).is_file() {
            if let Ok(store) = crate::team::binding::open_companion(root, team_binding.as_ref()) {
                let active = store.list_active_bindings().unwrap_or_default();
                for binding in active {
                    let unpublished = match (&head_sha, &binding.last_published_ref) {
                        (Some(sha), Some(pub_ref)) => !pub_ref.contains(sha),
                        (_, None) => true,
                        (None, Some(_)) => binding
                            .last_published_at
                            .is_none_or(|ts| binding.updated_at > ts),
                    };
                    if unpublished {
                        unclosed_work = Some(binding.work_ref.clone());
                        remediation = Some(format!(
                            "awr finish --work {} --summary \"<brief summary>\" (or awr team publish-checkpoint --client {} --external-session {})",
                            binding.work_ref, binding.client, binding.external_session
                        ));
                        reason_detail = Some(format!(
                            "Team work {} has unpublished/unclosed local progress",
                            binding.work_ref
                        ));
                        break;
                    }
                }
            }
        }
    } else if let Some((work_key, session_id)) = detect_active_personal_work(root) {
        unclosed_work = Some(work_key.clone());
        remediation = Some(format!(
            "awr finish --work {work_key} --summary \"<brief summary>\""
        ));
        reason_detail = Some(format!(
            "Active AWR session {session_id} on {work_key} has not been closed"
        ));
    }

    if let (Some(work), Some(cmd), Some(detail)) = (unclosed_work, remediation, reason_detail) {
        if strict {
            return Err(Error::RuleViolation(format!(
                "AWR pre-push blocked (--strict): {detail}. Run:\n  {cmd}"
            )));
        }
        let payload = json!({
            "ok": true,
            "hook": "pre-push",
            "strict": false,
            "warning": true,
            "active_work": work,
            "commit_sha": head_sha,
            "detail": detail,
            "remediation": cmd,
        });
        if json_output {
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            println!("AWR pre-push warning: {detail}.\n  Run: {cmd}");
        }
        return Ok(());
    }

    let payload = json!({
        "ok": true,
        "hook": "pre-push",
        "strict": strict,
        "warning": false,
        "commit_sha": head_sha,
    });
    if json_output {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    }
    Ok(())
}
