use awr_core::*;
use clap::Subcommand;
use serde_json::json;
use std::path::Path;

#[derive(Debug, Subcommand)]
pub enum RecoveryCommand {
    /// Inspect saved continuity and verify registered executions, or list resumable interrupted sessions when --session is omitted; never resumes, reruns or kills.
    Inspect {
        #[arg(long)]
        session: Option<Id>,
    },
}
pub fn run(root: &Path, command: &RecoveryCommand, json_output: bool) -> Result<()> {
    let (store, project) = crate::execution::read_state(root)?;
    let RecoveryCommand::Inspect { session } = command;
    let observed_at = now_millis()?;
    let Some(session_id) = session else {
        let interrupted =
            store.interrupted_sessions(project.id, project.current_branch_id, observed_at)?;
        let actual = store.project(project.id)?.project_revision;
        if actual != project.project_revision {
            return Err(Error::RevisionConflict {
                expected: project.project_revision,
                actual,
            });
        }
        let result = json!({
            "project_revision": project.project_revision,
            "branch_id": project.current_branch_id,
            "observed_at": interrupted.observed_at,
            "resumable_now": interrupted.resumable_now,
            "resumable_later": interrupted.resumable_later,
            "total": interrupted.total,
            "source_refresh_performed": false,
            "side_effects_performed": false,
            "next_step": "Use `awr recovery inspect --session <ID>` to verify a specific session, or `awr session resume --from-session <ID> ...` to continue a resumable session."
        });
        if json_output {
            println!("{}", serde_json::to_string_pretty(&result)?);
        } else {
            println!(
                "Interrupted sessions: {} ({} resumable now, {} resumable later)\nSource facts have not been refreshed by this read-only inspection.",
                interrupted.total,
                interrupted.resumable_now.len(),
                interrupted.resumable_later.len()
            );
            print_interrupted_group("Resumable now", &interrupted.resumable_now);
            print_interrupted_group("Resumable later", &interrupted.resumable_later);
            if interrupted.total > 0 {
                println!(
                    "Next: awr session resume --from-session <SESSION_ID> --agent <AGENT> --provider <PROVIDER> --model <MODEL> --expected-revision {}",
                    project.project_revision
                );
            }
        }
        return Ok(());
    };
    let session = store.session(project.id, *session_id)?;
    let work = session.work_item_id.ok_or_else(|| {
        Error::InvalidInput("recovery inspection requires a work-bound session".into())
    })?;
    let checkpoint = store.recovery_checkpoint(project.id, session.id)?;
    let interruption = store.session_interruption(project.id, session.id)?;
    let executions =
        awr_runtime::inspect_work_executions(&store, root, project.id, work, session.branch_id)?;
    let reports = executions
        .iter()
        .map(|e| store.latest_external_report(project.id, e.execution_id))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let findings = store.inspect_runtime(project.id, observed_at)?.findings;
    let actual = store.project(project.id)?.project_revision;
    if actual != project.project_revision {
        return Err(Error::RevisionConflict {
            expected: project.project_revision,
            actual,
        });
    }
    let mut result = json!({"session":session,"checkpoint":checkpoint,"executions":executions,"external_reports":reports,"runtime_findings":findings,"project_revision":project.project_revision,"all_execution_states_verified":executions.iter().all(|e|e.verified),"observed_at":observed_at,"source_refresh_performed":false,"side_effects_performed":false,"next_step":"Use doctor for read-only current-source and artifact diagnostics, then session resume to refresh sources and compile the successor context. Unknown executions and incomplete writes require explicit investigation before any retry."});
    if let Some(reason) = &interruption.interrupt_reason {
        result["interrupt_reason"] = json!(reason);
    }
    if let Some(resume_after) = interruption.resume_after {
        result["resume_after"] = json!(resume_after);
        result["resume_after_utc"] = json!(format_rfc3339_utc(resume_after));
        result["resumable_now"] = json!(resume_after <= observed_at);
    } else if session.status == "interrupted" {
        result["resumable_now"] = json!(true);
    }
    if json_output {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!(
            "Recovery inspection: session {}\nSaved checkpoint: {}\nSource facts have not been refreshed by this read-only inspection.",
            session.id,
            checkpoint
                .as_ref()
                .map(|c| c.id.to_string())
                .unwrap_or_else(|| "none".into())
        );
        if let Some(reason) = &interruption.interrupt_reason {
            println!("Interrupt reason: {reason}");
        }
        if let Some(resume_after) = interruption.resume_after {
            println!(
                "Resume after: {} ({})",
                format_rfc3339_utc(resume_after),
                if resume_after <= observed_at {
                    "resumable now"
                } else {
                    "resumable later"
                }
            );
        }
        if let Some(cp) = checkpoint {
            println!(
                "Saved next: {}\nOpen loops: {}",
                cp.next_action,
                serde_json::to_string(&cp.open_loops)?
            );
        }
        print!(
            "{}",
            awr_runtime::render_execution_observations(&executions)?
        );
    }
    Ok(())
}

pub(crate) fn print_interrupted_group(label: &str, items: &[InterruptedSessionSummary]) {
    if items.is_empty() {
        return;
    }
    println!("{label} ({}):", items.len());
    for item in items {
        let work = item.work_key.as_deref().unwrap_or("-");
        let priority = item
            .work_priority
            .as_deref()
            .map(|p| format!("[{p}] "))
            .unwrap_or_default();
        let reason = item
            .interrupt_reason
            .as_deref()
            .map(|r| format!(" reason={r}"))
            .unwrap_or_default();
        let after = item
            .resume_after_utc
            .as_deref()
            .map(|ts| format!(" resume_after={ts}"))
            .unwrap_or_default();
        let next = item
            .next_action
            .as_deref()
            .map(|n| public_summary(n, 90).unwrap_or_else(|_| SENSITIVE_CONTENT_WITHHELD.into()))
            .unwrap_or_else(|| "No saved next action".into());
        println!(
            "  {priority}{work}  session {}{reason}{after}  — {next}",
            item.session_id
        );
    }
}
