use crate::cli_failure::CliResult;
use crate::git_hooks::git_head_sha;
use crate::query::QueryProject;
use awr_context::{BootstrapRequest, bootstrap};
use awr_core::*;
use awr_runtime::Runtime;
use awr_store::LocalCompanionStore;
use clap::Args;
use serde_json::{Value, json};
use std::path::Path;
use std::str::FromStr;

#[derive(Debug, Args)]
pub struct FinishArgs {
    /// Work item key to close (auto-resolved from active session or companion binding if omitted).
    #[arg(long)]
    pub work: Option<String>,
    /// Active session ID (auto-resolved if omitted).
    #[arg(long)]
    pub session: Option<String>,
    /// Concise summary of what was accomplished and verified.
    #[arg(long)]
    pub summary: String,
    /// Optional explicit completion/closure reason (defaults to --summary).
    #[arg(long)]
    pub reason: Option<String>,
    /// Preview the closure plan without mutating state or contacting Team.
    #[arg(long)]
    pub dry_run: bool,
}

pub fn run_with_git_root(
    project: &Path,
    git_root: &Path,
    args: &FinishArgs,
    json_output: bool,
) -> CliResult<()> {
    let root = project
        .canonicalize()
        .map_err(|e| Error::Storage(e.to_string()))?;
    let git_dir = git_root.canonicalize().unwrap_or_else(|_| root.clone());
    if args.summary.trim().is_empty() {
        return Err(Error::InvalidInput("--summary must be nonempty".into()).into());
    }
    let head_sha = git_head_sha(&git_dir);
    if let Some(team_binding) = crate::team::binding::load_project_binding(&root)? {
        return run_team_finish(&root, args, &team_binding, head_sha, json_output);
    }
    run_personal_finish(&root, args, head_sha, json_output).map_err(Into::into)
}

fn run_team_finish(
    root: &Path,
    args: &FinishArgs,
    team_binding: &crate::team::binding::TeamBinding,
    head_sha: Option<String>,
    json_output: bool,
) -> CliResult<()> {
    let companion_exists = LocalCompanionStore::db_path(root).is_file();
    let store = if companion_exists {
        Some(LocalCompanionStore::open(root)?)
    } else {
        None
    };

    let matched_binding = if let Some(store) = &store {
        let active = store.list_active_bindings()?;
        active.into_iter().find(|b| {
            let work_ok = args.work.as_deref().is_none_or(|w| b.work_ref == w);
            let sess_ok = args.session.as_deref().is_none_or(|s| {
                b.remote_session_id.as_deref() == Some(s) || b.external_session == s
            });
            work_ok && sess_ok
        })
    } else {
        None
    };

    let work_ref = args
        .work
        .clone()
        .or_else(|| matched_binding.as_ref().map(|b| b.work_ref.clone()))
        .ok_or_else(|| {
            Error::NotFound(
                "no active local companion binding found; pass --work <WORK> or run `awr client bind` first"
                    .into(),
            )
        })?;

    let target_session = args
        .session
        .clone()
        .or_else(|| {
            matched_binding
                .as_ref()
                .and_then(|b| b.remote_session_id.clone())
        })
        .or_else(|| matched_binding.as_ref().map(|b| b.external_session.clone()));

    let reason = args.reason.clone().unwrap_or_else(|| args.summary.clone());
    let req_id = format!("awr-finish-{}", Id::new());
    let digest_summary = match &head_sha {
        Some(sha) => format!("{} (commit: {sha})", args.summary),
        None => args.summary.clone(),
    };
    let next_action = args
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Finished and closed via awr finish");
    let artifacts: Vec<(&str, &str)> = head_sha
        .as_deref()
        .map(|sha| vec![("git_commit", sha)])
        .unwrap_or_default();
    let ckpt_input = crate::team::workflow::TeamCheckpointInput {
        request_id: &req_id,
        work_id: &work_ref,
        session_id: target_session.as_deref(),
        next_action,
        open_loops: &[],
        phase: "ready_for_review",
        summary: &digest_summary,
        artifacts: &artifacts,
    };

    if args.dry_run {
        let payload = crate::team::workflow::build_dry_run_checkpoint_command(
            team_binding.workstream_id.as_deref(),
            &ckpt_input,
        );
        let session_label = target_session.as_deref().unwrap_or("<from work.recovery>");
        let preview = json!({
            "ok": true,
            "authority_mode": "team_connected",
            "dry_run": true,
            "published": false,
            "work": work_ref,
            "session_id": session_label,
            "commit_sha": head_sha,
            "summary": args.summary,
            "reason": reason,
            "team_project": team_binding.project_key,
            "payload": payload,
        });
        print_output(
            &preview,
            &format!(
                "Dry run (team_connected: {})\nWork: {}\nSession: {}\nCommit: {}\nSummary: {}",
                team_binding.project_key,
                work_ref,
                session_label,
                head_sha.as_deref().unwrap_or("none"),
                args.summary
            ),
            json_output,
        )?;
        return Ok(());
    }

    let (resolved_session, remote_response) =
        crate::team::submit_binding_checkpoint(root, team_binding, &ckpt_input)?;
    let published_ref = match &head_sha {
        Some(sha) => format!("{req_id}@{sha}"),
        None => req_id.clone(),
    };
    let updated_binding = if let (Some(store), Some(binding)) = (&store, &matched_binding) {
        let updated = store.mark_binding_finished(
            &binding.client,
            &binding.external_session,
            &resolved_session,
            &published_ref,
        )?;
        let _ = store.record_hook_event(
            &binding.client,
            &binding.external_session,
            "Finish",
            Some(&work_ref),
            &format!(
                "Published final checkpoint {published_ref}: {}",
                args.summary
            ),
        );
        Some(updated)
    } else {
        None
    };

    let result = json!({
        "ok": true,
        "authority_mode": "team_connected",
        "dry_run": false,
        "published": true,
        "closure_status": "published",
        "work": work_ref,
        "session_id": resolved_session,
        "commit_sha": head_sha,
        "summary": args.summary,
        "request_id": req_id,
        "binding": updated_binding,
        "remote_response": remote_response,
    });
    print_output(
        &result,
        &format!(
            "Finished (team_connected: {})\nWork: {}\nSession: {}\nCommit: {}\nRequest: {}\nSummary: {}",
            team_binding.project_key,
            work_ref,
            resolved_session,
            head_sha.as_deref().unwrap_or("none"),
            req_id,
            args.summary
        ),
        json_output,
    )?;
    Ok(())
}

fn resolve_personal_session(
    db: &QueryProject,
    work_arg: Option<&str>,
    session_arg: Option<&str>,
) -> Result<(Session, Option<WorkItem>)> {
    let project = db.project.id;
    let active_sessions: Vec<Session> = db
        .store
        .sessions(project, true, 1000)?
        .into_iter()
        .filter(|s| s.branch_id == db.project.current_branch_id)
        .collect();

    let session = if let Some(raw_id) = session_arg {
        let id = Id::from_str(raw_id)
            .map_err(|_| Error::InvalidInput(format!("invalid session ID: {raw_id}")))?;
        let s = db.store.session(project, id)?;
        if s.status != "active" {
            return Err(Error::InvalidTransition(format!(
                "session {} is already {}",
                s.id, s.status
            )));
        }
        s
    } else if let Some(work_key) = work_arg {
        let target_work = db.store.work_item(project, work_key)?.item;
        let matching: Vec<Session> = active_sessions
            .into_iter()
            .filter(|s| s.work_item_id == Some(target_work.meta.id))
            .collect();
        pick_best_session(db, matching, Some(work_key))?
    } else {
        pick_best_session(db, active_sessions, None)?
    };

    let work = match session.work_item_id {
        Some(work_id) => {
            let item = db.store.work_item_by_id(project, work_id)?.item;
            if let Some(work_key) = work_arg {
                if item.meta.external_key != work_key {
                    return Err(Error::InvalidInput(format!(
                        "session {} is bound to {}, not {work_key}",
                        session.id, item.meta.external_key
                    )));
                }
            }
            Some(item)
        }
        None => match work_arg {
            Some(work_key) => Some(db.store.work_item(project, work_key)?.item),
            None => None,
        },
    };
    Ok((session, work))
}

fn pick_best_session(
    db: &QueryProject,
    sessions: Vec<Session>,
    work_hint: Option<&str>,
) -> Result<Session> {
    if sessions.is_empty() {
        return Err(Error::NotFound(match work_hint {
            Some(w) => format!("no active session found for work {w}"),
            None => "no active session found; start a session or pass --work / --session".into(),
        }));
    }
    if sessions.len() == 1 {
        return Ok(sessions.into_iter().next().unwrap());
    }
    let now = now_millis()?;
    let claimed: Vec<Session> = sessions
        .into_iter()
        .filter(|s| {
            db.store
                .session_claims(db.project.id, s.id)
                .map(|claims| {
                    claims.iter().any(|c| {
                        c.status == "active"
                            && c.released_at.is_none()
                            && c.expires_at.is_none_or(|exp| exp > now)
                    })
                })
                .unwrap_or(false)
        })
        .collect();
    if claimed.len() == 1 {
        return Ok(claimed.into_iter().next().unwrap());
    }
    Err(Error::InvalidInput(
        "multiple active sessions exist; pass --session <SESSION_ID> or --work <WORK>".into(),
    ))
}

fn try_build_completion_input(
    db: &QueryProject,
    root: &Path,
    work: &WorkItem,
    session: &Session,
    head_sha: &str,
) -> std::result::Result<CompletionInput, Vec<String>> {
    // 1. Prefer an explicit .awr/completion-input.json if present and valid for this work + HEAD.
    let candidate_path = root.join(".awr/completion-input.json");
    if candidate_path.is_file() {
        if let Ok(bytes) = awr_source::read_capped(&candidate_path, 64 * 1024) {
            if let Ok(input) = serde_json::from_slice::<CompletionInput>(&bytes) {
                if input.source_sha == head_sha && input.validate(work).is_ok() {
                    return Ok(input);
                }
            }
        }
    }

    // 2. Otherwise inspect verified (>= LocallyVerified) evidence bound to this work at HEAD.
    let mut blockers = Vec::new();
    if work.acceptance.is_empty() {
        blockers.push("work item declares no acceptance criteria".into());
        return Err(blockers);
    }
    let assessments = db
        .store
        .evidence_for_work(
            db.project.id,
            &work.meta.external_key,
            Some(head_sha),
            session.branch_id,
        )
        .unwrap_or_default();
    let verified_keys: Vec<String> = assessments
        .iter()
        .filter(|a| {
            a.currency == EvidenceCurrency::Current
                && verification_rank(a.evidence.item.level).is_some_and(|r| r >= 2)
        })
        .map(|a| a.evidence.item.external_key.clone())
        .collect();

    if verified_keys.is_empty() {
        blockers.push(format!(
            "no locally_verified evidence bound to commit {head_sha} for {}",
            work.meta.external_key
        ));
        for criterion in &work.acceptance {
            blockers.push(format!("acceptance pending verification: {criterion}"));
        }
        return Err(blockers);
    }

    // Check completion check gate before attempting completion.
    if let Ok(Some(gate)) = awr_runtime::completion_check_gate(
        &db.store,
        root,
        &CheckGateRequest {
            work: work.meta.external_key.clone(),
            branch: session.branch_id,
            session: Some(session.id),
            source_sha: head_sha.to_owned(),
            check_waiver: None,
        },
    ) {
        if gate.would_refuse {
            blockers.push("completion check gate has unmet checks".into());
            return Err(blockers);
        }
    }

    let input = CompletionInput {
        version: 1,
        source_sha: head_sha.to_owned(),
        minimum_level: EvidenceLevel::LocallyVerified,
        acceptance: work
            .acceptance
            .iter()
            .map(|c| AcceptanceEvidenceRequest {
                criterion: c.clone(),
                evidence: verified_keys.clone(),
            })
            .collect(),
        required_evidence: vec![],
        check_waiver: None,
    };
    if let Err(err) = input.validate(work) {
        blockers.push(err.to_string());
        return Err(blockers);
    }
    Ok(input)
}

fn run_personal_finish(
    root: &Path,
    args: &FinishArgs,
    head_sha: Option<String>,
    json_output: bool,
) -> Result<()> {
    let mut db = QueryProject::open(root)?;
    let project = db.project.id;
    let (session, work) =
        resolve_personal_session(&db, args.work.as_deref(), args.session.as_deref())?;
    let work_key = work.as_ref().map(|w| w.meta.external_key.clone());
    let reason = args.reason.clone().unwrap_or_else(|| args.summary.clone());

    if args.dry_run {
        let preview = json!({
            "ok": true,
            "authority_mode": "personal",
            "dry_run": true,
            "work": work_key,
            "session_id": session.id,
            "commit_sha": head_sha,
            "summary": args.summary,
            "reason": reason,
            "planned_actions": [
                "record final session checkpoint",
                "record finish_summary evidence note",
                "attempt work completion if gates are satisfied, otherwise end session and report remaining blockers"
            ]
        });
        return print_output(
            &preview,
            &format!(
                "Dry run (personal)\nWork: {}\nSession: {}\nCommit: {}\nSummary: {}",
                work_key.as_deref().unwrap_or("none"),
                session.id,
                head_sha.as_deref().unwrap_or("none"),
                args.summary
            ),
            json_output,
        );
    }

    // 1. Record final checkpoint on the active session.
    let context_hash = match db.store.latest_checkpoint(project, session.id)? {
        Some(ckpt) => ckpt.context_hash,
        None => {
            bootstrap(
                &mut db.store,
                root,
                &BootstrapRequest {
                    work_item_key: work_key.clone(),
                    session_id: Some(session.id),
                    agent_id: Some(session.agent_id.clone()),
                    token_budget: 5000,
                },
            )?
            .context_hash
        }
    };
    let digest = match &head_sha {
        Some(sha) => format!("{} (commit: {sha})", args.summary),
        None => args.summary.clone(),
    };
    let rev = db.store.project(project)?.project_revision;
    let (checkpoint, _) = Runtime::attach(&mut db.store, project)?.checkpoint(
        rev,
        session.id,
        CheckpointDraft {
            context_hash,
            digest,
            next_action: "Closed via awr finish".into(),
            open_loops: vec![],
            changed_entities: work_key.iter().cloned().collect(),
        },
    )?;

    // 2. Record a concise finish_summary evidence note binding HEAD SHA if present.
    let evidence_id = if let Some(ref wk) = work_key {
        let rev = db.store.project(project)?.project_revision;
        let (ev, _) = Runtime::attach(&mut db.store, project)?.record_evidence(
            rev,
            EvidenceDraft {
                external_key: format!("finish-{}", Id::new()),
                work_item_key: Some(wk.clone()),
                evidence_type: "finish_summary".into(),
                level: EvidenceLevel::Implemented,
                summary: args.summary.clone(),
                locator: head_sha
                    .as_ref()
                    .map(|s| format!("git://{s}"))
                    .unwrap_or_else(|| "project://awr-finish".into()),
                sha256: None,
                source_sha: head_sha.clone(),
                command: Some("awr finish".into()),
                scope: vec![wk.clone()],
                branch_id: session.branch_id,
                verified_at: Some(now_millis()?),
            },
        )?;
        Some(ev.id)
    } else {
        None
    };

    // 3. Attempt completion if all gates & verified evidence are satisfied; otherwise end session cleanly.
    let mut completed = false;
    let mut remaining_blockers: Vec<String> = Vec::new();
    let mut final_session_status = "ended".to_string();
    let mut closed_claim_ids = json!([]);

    if let Some(ref w) = work {
        if w.status == WorkStatus::InProgress {
            match &head_sha {
                Some(sha) => match try_build_completion_input(&db, root, w, &session, sha) {
                    Ok(input) => {
                        let rev = db.store.project(project)?.project_revision;
                        match awr_runtime::complete_work(
                            &mut db.store,
                            root,
                            &awr_runtime::CompleteWorkRequest {
                                target: w.meta.external_key.clone(),
                                session_id: session.id,
                                expected_revision: rev,
                                reason: reason.clone(),
                                input,
                                end_session: true,
                            },
                        ) {
                            Ok(report) if report.failure.is_none() => {
                                completed = true;
                                if let Some(end) = &report.session_end {
                                    final_session_status = end.status.to_string();
                                }
                            }
                            Ok(report) => {
                                if let Some(err) = report.failure {
                                    remaining_blockers.push(err.to_string());
                                }
                            }
                            Err(err) => {
                                remaining_blockers.push(err.to_string());
                            }
                        }
                    }
                    Err(blockers) => {
                        remaining_blockers.extend(blockers);
                    }
                },
                None => {
                    remaining_blockers.push(
                        "no git HEAD commit SHA available; commit changes before completing work"
                            .into(),
                    );
                }
            }
        } else if w.status == WorkStatus::Completed {
            completed = true;
        } else {
            remaining_blockers.push(format!(
                "work {} is in status {:?}, not in_progress",
                w.meta.external_key, w.status
            ));
        }
    }

    // Ensure session is cleanly ended and no orphaned active claim remains.
    let current_session = db.store.session(project, session.id)?;
    if current_session.status == "active" {
        let rev = db.store.project(project)?.project_revision;
        let (ended, event) = Runtime::attach(&mut db.store, project)?.end_session(
            rev,
            session.id,
            SessionOutcome::Ended,
        )?;
        final_session_status = ended.status;
        closed_claim_ids = event.payload["closed_claim_ids"].clone();
    }

    let closure_status = if completed {
        "completed"
    } else if work.is_some() {
        "awaiting_verification"
    } else {
        "session_ended"
    };

    let final_rev = db.store.project(project)?.project_revision;
    let payload = json!({
        "ok": true,
        "authority_mode": "personal",
        "dry_run": false,
        "closure_status": closure_status,
        "work": work_key,
        "session_id": session.id,
        "session_status": final_session_status,
        "closed_claim_ids": closed_claim_ids,
        "commit_sha": head_sha,
        "summary": args.summary,
        "checkpoint_id": checkpoint.id,
        "evidence_id": evidence_id,
        "remaining_blockers": remaining_blockers,
        "project_revision": final_rev,
    });

    let mut text = format!(
        "Closure: {closure_status}\nWork: {}\nSession: {} ({final_session_status})\nCommit: {}\nCheckpoint: {}\nRevision: {final_rev}",
        work_key.as_deref().unwrap_or("none"),
        session.id,
        head_sha.as_deref().unwrap_or("none"),
        checkpoint.id,
    );
    if !remaining_blockers.is_empty() {
        text.push_str("\nRemaining blockers:");
        for b in &remaining_blockers {
            text.push_str(&format!("\n  - {b}"));
        }
    }
    print_output(&payload, &text, json_output)
}

fn print_output(value: &Value, text: &str, json_output: bool) -> Result<()> {
    if json_output {
        println!("{}", serde_json::to_string_pretty(value)?);
    } else {
        println!("{text}");
    }
    Ok(())
}
