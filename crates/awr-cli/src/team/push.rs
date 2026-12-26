//! One-command Strategy A Personal -> Team push & initialization (`awr team push`).
//!
//! Closes the full Personal -> Team onboarding loop:
//! 1. Scans local Personal AWR sources (`GOALS.md`, `work-ledger.yaml`, etc.) and
//!    `.awr/state.db` read-only (never mutating local SQLite) to build a provenance-
//!    preserving Strategy A plan:
//!    - Unfinished Personal works (`draft`/`planned`/`ready`/`claimed`/`in_progress`/
//!      `blocked`) -> clean active Team definitions (`enabled` or `draft`), owned by
//!      the pushing human actor, with dependencies on already-completed Personal works
//!      resolved out of live gates.
//!    - Completed Personal works (`done`/`completed`) -> read-only historical baseline
//!      (`definition_state = archived`), never polluting "completed without review" alerts.
//!    - Cancelled Personal works -> `definition_state = cancelled`.
//! 2. Default mode (`--dry-run` / without `--apply`) previews the exact Strategy A
//!    mapping without touching local or remote state.
//! 3. With `--apply`:
//!    - Auto-creates the target Team project via `POST /v1/projects` (unless `--no-create`
//!      or the project already exists).
//!    - Atomically compiles and activates the initial Team ledger via
//!      `POST /v1/projects/{key}/bootstrap` (fail-closed if the project already has
//!      active contracts, idempotent on exact replay).
//!    - Auto-binds the local workspace (`.awr/team-binding.json`, `0600` credential
//!      file, `.gitignore`, `.awr/local-companion.db`) unless `--no-bind`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use awr_core::Error;
use clap::Args;
use serde::Serialize;
use serde_json::{Value, json};
use url::Url;

use super::binding::{TeamBinding, binding_file_path, validate_bearer_token};
use super::client::TeamClient;
use super::join::{
    credential_location, ensure_gitignore_entries, write_binding_file, write_credential_file,
};
use super::migrate::{
    MigrateArgs, MigrateStatusFilter, MigrationPlan, build_migration_plan, build_project_url,
    export_provenance_bundle, validate_request_id,
};
use crate::cli_failure::{CliFailure, CliResult};
use crate::remote::{load_profile, remote_name};

#[derive(Debug, Args)]
pub struct PushArgs {
    /// Target Team project key slug (defaults to local project key, --remote, or binding).
    #[arg(long)]
    pub key: Option<String>,
    /// Human-readable Team project title (defaults to local Personal project name).
    #[arg(long)]
    pub title: Option<String>,
    /// Target Team workstream key (defaults to 'main').
    #[arg(long)]
    pub workstream: Option<String>,
    /// Target Team workstream title when creating a new project (defaults to 'Main').
    #[arg(long)]
    pub workstream_title: Option<String>,
    /// Optional IANA time zone when creating a new project (e.g. 'Asia/Shanghai').
    #[arg(long)]
    pub time_zone: Option<String>,
    /// Optional tenant ID when the Team server hosts multiple tenants.
    #[arg(long)]
    pub tenant_id: Option<String>,
    /// Team server base URL (e.g. 'https://beta.awr.originoneai.com').
    #[arg(long)]
    pub team_url: Option<String>,
    /// Named remote profile to resolve Team endpoint and credential env.
    #[arg(long, value_parser = remote_name)]
    pub remote: Option<String>,
    /// Environment variable holding a valid Team Bearer credential (used with --team-url).
    #[arg(long, default_value = "AWR_TEAM_TOKEN")]
    pub token_env: String,
    /// Select specific Personal work item external keys (upstream dependencies included automatically).
    #[arg(long = "work", value_name = "KEY")]
    pub works: Vec<String>,
    /// Filter root selection by Personal status when --work is omitted (default: all).
    #[arg(long, value_enum, default_value_t = MigrateStatusFilter::All)]
    pub status: MigrateStatusFilter,
    /// Preview only (default when --apply is omitted). Never mutates local or remote state.
    #[arg(long)]
    pub dry_run: bool,
    /// Execute push: create project if needed, bootstrap initial Team snapshot, and bind locally.
    #[arg(long, conflicts_with = "dry_run")]
    pub apply: bool,
    /// Synchronize Personal tasks and statuses into an existing Team project (preserves Team-only
    /// tasks and protects tasks with active Team execution/reviews). Use with `--apply`.
    #[arg(long)]
    pub sync: bool,
    /// Skip automatic `POST /v1/projects` creation (require the target empty project to already exist).
    #[arg(long)]
    pub no_create: bool,
    /// Skip automatic local `.awr/team-binding.json` setup after bootstrap succeeds.
    #[arg(long)]
    pub no_bind: bool,
    /// Overwrite an existing `.awr/team-binding.json` when auto-binding.
    #[arg(long)]
    pub force_bind: bool,
    /// Reuse this ID for retries. Use a new ID for a new sync of previously submitted content.
    #[arg(long)]
    pub request_id: Option<String>,
    /// Write a deterministic read-only provenance bundle to a new or empty directory.
    #[arg(long, value_name = "DIR")]
    pub export_bundle: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
struct StrategyASummary {
    strategy: &'static str,
    active_works_count: usize,
    historical_baseline_count: usize,
    cancelled_works_count: usize,
    resolved_historical_dependencies: usize,
    goals_count: usize,
    status_breakdown: awr_source::PersonalStatusBreakdown,
}

fn validate_slug(raw: &str, label: &str) -> Result<String, Error> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 64
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_'))
    {
        return Err(Error::InvalidInput(format!(
            "{label} must be 1..64 ASCII letters, digits, '-' or '_' starting with a letter or digit"
        )));
    }
    Ok(trimmed.to_string())
}

fn sanitize_slug_from_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
        } else if matches!(lower, '-' | '_' | ' ' | '/' | '.')
            && !out.is_empty()
            && !out.ends_with('-')
        {
            out.push('-');
        }
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '_');
    if trimmed.is_empty() {
        "project".into()
    } else {
        trimmed.to_string()
    }
}

fn derive_service_base_url(url_str: &str) -> Result<Url, Error> {
    let parsed = Url::parse(url_str.trim())
        .map_err(|_| Error::InvalidInput("invalid Team server URL".into()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(Error::InvalidInput(
            "Team server URL must use http or https".into(),
        ));
    }
    let mut base = parsed;
    if let Some(idx) = base.path().find("/v1/projects/") {
        let prefix = base.path()[..idx].to_string();
        base.set_path(&prefix);
    }
    base.set_query(None);
    base.set_fragment(None);
    Ok(base)
}

fn is_historical_personal_status(status: &str) -> bool {
    awr_source::map_personal_status_for_team(status).is_historical
}

fn summarize_strategy_a(plan: &MigrationPlan) -> StrategyASummary {
    let mut active_works_count = 0usize;
    let mut historical_baseline_count = 0usize;
    let mut cancelled_works_count = 0usize;
    let mut historical_keys = BTreeSet::new();
    let mut status_breakdown = awr_source::PersonalStatusBreakdown::default();

    for work in &plan.selected_works {
        let mapping = awr_source::map_personal_status_for_team(&work.personal_status);
        status_breakdown.record(mapping);
        match mapping.definition_state {
            "archived" => {
                historical_baseline_count += 1;
                historical_keys.insert(work.key.as_str());
            }
            "cancelled" => {
                cancelled_works_count += 1;
                historical_keys.insert(work.key.as_str());
            }
            _ => {
                active_works_count += 1;
            }
        }
    }

    let mut resolved_historical_dependencies = 0usize;
    for work in &plan.selected_works {
        if is_historical_personal_status(&work.personal_status) {
            continue;
        }
        let mut seen = BTreeSet::new();
        for dep in &work.dependencies {
            if dep != &work.key
                && seen.insert(dep.as_str())
                && historical_keys.contains(dep.as_str())
            {
                resolved_historical_dependencies += 1;
            }
        }
    }

    StrategyASummary {
        strategy: "A_active_clean_historical_baseline",
        active_works_count,
        historical_baseline_count,
        cancelled_works_count,
        resolved_historical_dependencies,
        goals_count: plan.goals.len(),
        status_breakdown,
    }
}

fn extract_title_goal_id(title: &str) -> Option<&str> {
    let trimmed = title.trim();
    for sep in [":", "：", " - ", " — "] {
        if let Some((prefix, _)) = trimmed.split_once(sep) {
            let token = prefix.trim();
            if !token.is_empty()
                && token.len() <= 32
                && token.as_bytes()[0].is_ascii_alphabetic()
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                && token
                    .bytes()
                    .any(|b| b.is_ascii_digit() || matches!(b, b'-' | b'_'))
            {
                return Some(token);
            }
        }
    }
    None
}

fn normalize_bootstrap_goal_key(
    raw_key: &str,
    title: &str,
    referenced_goal_keys: &BTreeSet<String>,
    used_keys: &mut BTreeSet<String>,
) -> String {
    let trimmed = raw_key.trim();
    let candidate = if !trimmed.is_empty() && !trimmed.contains("://") && trimmed.len() <= 128 {
        trimmed.to_string()
    } else if let Some(prefix_id) = extract_title_goal_id(title) {
        prefix_id.to_string()
    } else if let Some((_, frag)) = trimmed.split_once('#') {
        let clean = frag.trim();
        if let Some(matched) = referenced_goal_keys
            .iter()
            .find(|rk| rk.eq_ignore_ascii_case(clean))
        {
            matched.clone()
        } else if !clean.is_empty() {
            clean.chars().take(96).collect()
        } else {
            sanitize_slug_from_name(title)
        }
    } else {
        sanitize_slug_from_name(title)
    };

    let base = if candidate.is_empty() {
        "goal".to_string()
    } else {
        candidate.chars().take(96).collect::<String>()
    };
    if used_keys.insert(base.clone()) {
        return base;
    }
    for suffix in 2..=9999 {
        let next = format!("{base}-{suffix}");
        if used_keys.insert(next.clone()) {
            return next;
        }
    }
    base
}

fn build_bootstrap_payload(plan: &MigrationPlan, request_id: &str, workstream_key: &str) -> Value {
    let referenced_goal_keys: BTreeSet<String> = plan
        .selected_works
        .iter()
        .flat_map(|w| w.goal_keys.iter().cloned())
        .collect();
    let mut used_goal_keys = BTreeSet::new();
    let goal_specs: Vec<awr_source::BootstrapGoalSpec> = plan
        .goals
        .iter()
        .map(|g| {
            let key = normalize_bootstrap_goal_key(
                &g.key,
                &g.title,
                &referenced_goal_keys,
                &mut used_goal_keys,
            );
            awr_source::BootstrapGoalSpec {
                key,
                title: g.title.clone(),
                status: g.status.clone(),
                success_criteria: g.success_criteria.clone(),
            }
        })
        .collect();
    let mut work_specs: Vec<awr_source::BootstrapWorkSpec> = plan
        .selected_works
        .iter()
        .map(|w| awr_source::BootstrapWorkSpec {
            key: w.key.clone(),
            title: w.title.clone(),
            personal_status: w.personal_status.clone(),
            workstream_key: None,
            acceptance: w.acceptance.clone(),
            dependencies: w.dependencies.clone(),
            goal_keys: w.goal_keys.clone(),
            scope_paths: Vec::new(),
            evidence_provenance_sha256s: w.evidence_provenance_sha256s.clone(),
            checkpoint_provenance_sha256s: w.checkpoint_provenance_sha256s.clone(),
        })
        .collect();
    let workstreams = if workstream_key == "main" {
        awr_source::derive_bootstrap_workstreams(
            &goal_specs,
            &mut work_specs,
            &std::collections::BTreeMap::new(),
        )
    } else {
        Vec::new()
    };

    json!({
        "protocol_version": 1,
        "request_id": request_id,
        "workstream_key": workstream_key,
        "source_project_key": plan.source_project_key,
        "provenance_sha256": plan.provenance_sha256,
        "workstreams": workstreams,
        "goals": goal_specs,
        "works": work_specs,
    })
}

struct PushTarget {
    base_url: Url,
    project_key: String,
    token: String,
    client: TeamClient,
}

fn resolve_push_target(root: &Path, args: &PushArgs, fallback_key: &str) -> CliResult<PushTarget> {
    if let Some(team_url) = args.team_url.as_deref() {
        let base_url = derive_service_base_url(team_url)?;
        let project_key = match args.key.as_deref() {
            Some(k) => validate_slug(k, "--key")?,
            None => validate_slug(fallback_key, "--key")?,
        };
        let token = std::env::var(&args.token_env).map_err(|_| {
            Error::InvalidInput(format!(
                "set {} to a nonempty valid Team Bearer credential",
                args.token_env
            ))
        })?;
        validate_bearer_token(&token)?;
        let query_url = build_project_url(&base_url, &project_key, "query")?;
        let command_url = build_project_url(&base_url, &project_key, "command")?;
        let suggest_url = build_project_url(&base_url, &project_key, "planning/suggest")?;
        let client =
            TeamClient::with_urls_and_token(query_url, command_url, suggest_url, token.clone())?;
        return Ok(PushTarget {
            base_url,
            project_key,
            token,
            client,
        });
    }
    if let Some(remote) = args.remote.as_deref() {
        let profile = load_profile(root, remote)?;
        let base_url = derive_service_base_url(&profile.endpoint)?;
        let project_key = match args.key.as_deref() {
            Some(k) => validate_slug(k, "--key")?,
            None => profile.project_key.clone(),
        };
        let token = std::env::var(&profile.credential_env).map_err(|_| {
            Error::InvalidInput(format!(
                "set {} to a nonempty valid Team Bearer credential",
                profile.credential_env
            ))
        })?;
        validate_bearer_token(&token)?;
        let query_url = build_project_url(&base_url, &project_key, "query")?;
        let command_url = build_project_url(&base_url, &project_key, "command")?;
        let suggest_url = build_project_url(&base_url, &project_key, "planning/suggest")?;
        let client =
            TeamClient::with_urls_and_token(query_url, command_url, suggest_url, token.clone())?;
        return Ok(PushTarget {
            base_url,
            project_key,
            token,
            client,
        });
    }
    if let Some(binding) = super::binding::load_project_binding(root)? {
        let base_url = derive_service_base_url(&binding.mcp_url)?;
        let project_key = match args.key.as_deref() {
            Some(k) => validate_slug(k, "--key")?,
            None => binding.project_key.clone(),
        };
        let token = binding.read_bearer_token(root)?;
        let query_url = build_project_url(&base_url, &project_key, "query")?;
        let command_url = build_project_url(&base_url, &project_key, "command")?;
        let suggest_url = build_project_url(&base_url, &project_key, "planning/suggest")?;
        let client =
            TeamClient::with_urls_and_token(query_url, command_url, suggest_url, token.clone())?;
        return Ok(PushTarget {
            base_url,
            project_key,
            token,
            client,
        });
    }
    Err(Error::InvalidInput(
        "pass --team-url, --remote <name>, or run inside a project with .awr/team-binding.json to --apply"
            .into(),
    )
    .into())
}

pub fn run(project_root: &Path, args: &PushArgs, json_output: bool) -> CliResult<()> {
    let root = project_root
        .canonicalize()
        .map_err(|e| Error::Storage(e.to_string()))?;

    let target_workstream = args
        .workstream
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("main")
        .to_string();
    validate_slug(&target_workstream, "--workstream")?;

    let migrate_args = MigrateArgs {
        works: args.works.clone(),
        status: args.status,
        workstream: Some(target_workstream.clone()),
        team_url: None,
        project_key: None,
        remote: None,
        token_env: args.token_env.clone(),
        dry_run: true,
        apply: false,
        offline: true,
        export_bundle: args.export_bundle.clone(),
        request_id: args.request_id.clone(),
    };
    let plan = build_migration_plan(&root, &migrate_args, &target_workstream, None)?;

    if let Some(bundle_dir) = args.export_bundle.as_deref() {
        export_provenance_bundle(&root, bundle_dir, &plan)?;
    }

    let summary = summarize_strategy_a(&plan);
    let suggested_key = args
        .key
        .as_deref()
        .map(|k| validate_slug(k, "--key"))
        .transpose()?
        .unwrap_or_else(|| sanitize_slug_from_name(&plan.source_project_key));
    let project_title = args
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&plan.project_name)
        .to_string();
    let request_id = match args.request_id.as_deref() {
        Some(raw) => validate_request_id(raw)?,
        None => format!(
            "{}-{}",
            if args.sync { "sync" } else { "bootstrap" },
            &plan.provenance_sha256[..16]
        ),
    };

    if !args.apply {
        let output = json!({
            "ok": plan.blockers.is_empty() && !plan.selected_works.is_empty(),
            "mode": if args.sync { "dry_run_sync" } else { "dry_run" },
            "sync": args.sync,
            "applied": false,
            "target_project_key": suggested_key,
            "target_project_title": project_title,
            "target_workstream": target_workstream,
            "request_id": request_id,
            "strategy_a": summary,
            "exported_bundle": args.export_bundle.as_ref().map(|p| p.display().to_string()),
            "plan": plan,
        });
        if json_output {
            println!("{output}");
        } else {
            println!(
                "Team push dry-run preview (Strategy A{}; read-only, pass --apply to execute)",
                if args.sync { " incremental sync" } else { "" }
            );
            println!(
                "  Target project   : {} (key: {})",
                project_title, suggested_key
            );
            println!("  Target workstream: {}", target_workstream);
            println!("  Request ID       : {}", request_id);
            println!("  Provenance SHA256: {}", plan.provenance_sha256);
            println!(
                "  Strategy A map   : {} active (planned={}, ready={}, in_progress={}, blocked={}, draft={}), {} historical baseline (archived), {} cancelled, {} goal(s)",
                summary.active_works_count,
                summary.status_breakdown.planned,
                summary.status_breakdown.ready,
                summary.status_breakdown.in_progress,
                summary.status_breakdown.blocked,
                summary.status_breakdown.draft,
                summary.historical_baseline_count,
                summary.cancelled_works_count,
                summary.goals_count,
            );
            if summary.resolved_historical_dependencies > 0 {
                println!(
                    "  Resolved deps    : {} dependency edge(s) on already-completed Personal tasks cleared from live gates",
                    summary.resolved_historical_dependencies
                );
            }
            if !plan.blockers.is_empty() {
                println!("  Blockers ({}):", plan.blockers.len());
                for b in &plan.blockers {
                    println!("    - [{}] {}", b.code, b.message);
                }
            }
        }
        return Ok(());
    }

    if !plan.blockers.is_empty() {
        let detail = plan
            .blockers
            .iter()
            .map(|b| format!("{}: {}", b.code, b.message))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(Error::RuleViolation(format!(
            "push blocked ({} blocker(s)): {detail}",
            plan.blockers.len()
        ))
        .into());
    }
    if plan.selected_works.is_empty() {
        return Err(Error::InvalidInput(
            "push selection matched 0 work items; adjust --work or --status".into(),
        )
        .into());
    }

    let target = resolve_push_target(&root, args, &suggested_key)?;
    let base_trimmed = target.base_url.as_str().trim_end_matches('/');

    // Step 1: Auto-create target project unless --no-create or already exists.
    let mut project_created = false;
    let mut created_project_id: Option<String> = None;
    let mut created_tenant_id: Option<String> = args.tenant_id.clone();

    if !args.no_create {
        let create_url = Url::parse(&format!("{base_trimmed}/v1/projects"))
            .map_err(|_| Error::InvalidInput("invalid Team projects endpoint URL".into()))?;
        let mut create_body = serde_json::Map::new();
        create_body.insert("protocol_version".into(), json!(1));
        create_body.insert("key".into(), json!(target.project_key));
        create_body.insert("title".into(), json!(project_title));
        create_body.insert("workstream_key".into(), json!(target_workstream));
        if let Some(ws_title) = args
            .workstream_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            create_body.insert("workstream_title".into(), json!(ws_title));
        }
        if let Some(tz) = args
            .time_zone
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            create_body.insert("time_zone".into(), json!(tz));
        }
        if let Some(tenant) = args
            .tenant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            create_body.insert("tenant_id".into(), json!(tenant));
        }
        match target
            .client
            .post_raw_url(&create_url, &Value::Object(create_body))
        {
            Ok(resp) => {
                project_created = true;
                created_project_id = resp
                    .pointer("/project/project_id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                if created_tenant_id.is_none() {
                    created_tenant_id = resp
                        .pointer("/project/tenant_id")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                }
            }
            Err(CliFailure::TeamRemote {
                ref report,
                status: Some(409),
            }) if report.get("code").and_then(Value::as_str) == Some("ProjectAlreadyExists") => {
                project_created = false;
            }
            Err(other) => return Err(other),
        }
    }

    // Step 2: Atomic Strategy A bootstrap (initial) or incremental personal sync (--sync).
    let endpoint = if args.sync {
        "sync-personal"
    } else {
        "bootstrap"
    };
    let apply_url = build_project_url(&target.base_url, &target.project_key, endpoint)?;
    let apply_payload = build_bootstrap_payload(&plan, &request_id, &target_workstream);
    let receipt = match target.client.post_raw_url(&apply_url, &apply_payload) {
        Ok(receipt) => receipt,
        Err(CliFailure::TeamRemote {
            ref report,
            status: Some(409),
        }) if !args.sync
            && report.get("code").and_then(Value::as_str) == Some("WritebackRefused") =>
        {
            return Err(Error::RuleViolation(
                "target Team project already has active work items; re-run with `--sync --apply` to update tasks and statuses incrementally while protecting active Team work"
                    .into(),
            )
            .into());
        }
        Err(other) => return Err(other),
    };

    if receipt["request_id"].as_str() != Some(&request_id) {
        return Err(CliFailure::invalid_team_response(
            "Team push receipt does not match the submitted request",
            200,
        ));
    }
    let replayed = receipt["replayed"]
        .as_bool()
        .ok_or_else(|| CliFailure::invalid_team_response("missing Team push replay status", 200))?;
    let snapshot_id = receipt["snapshot_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| CliFailure::invalid_team_response("missing Team push snapshot", 200))?;
    // Restoring earlier source content reuses its default request ID. Verify
    // the active snapshot without resubmitting a write under a new ID.
    let snapshot_current = if replayed {
        target
            .client
            .query_raw(&json!({
                "protocol_version": 1, "op": "sources.inspect", "limit": 1
            }))
            .ok()
            .and_then(|response| {
                response["source_snapshot_id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(|id| id == snapshot_id)
            })
    } else {
        None
    };
    let next_action = (replayed && snapshot_current != Some(true)).then_some(
        "To apply your local version again, repeat the push with --sync --apply and a new --request-id. Keep the original ID for retries.",
    );
    let workstream_id = receipt
        .get("workstream_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let owner_person_id = receipt
        .get("default_owner_person_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    // Step 3: Auto-bind local workspace unless --no-bind.
    let mut binding_written = false;
    let binding_path = binding_file_path(&root);
    if !args.no_bind && (!binding_path.is_file() || args.force_bind) {
        let mcp_url = format!("{base_trimmed}/v1/projects/{}/mcp", target.project_key);
        let web_url = format!("{base_trimmed}/workbench?scope={}", target.project_key);
        let mut binding = TeamBinding {
            version: Some(1),
            authority_mode: "team_server".into(),
            project_id: created_project_id.clone(),
            project_key: target.project_key.clone(),
            tenant_id: created_tenant_id.clone(),
            mcp_url,
            web_url: Some(web_url),
            actor_id: owner_person_id.clone(),
            client_id: None,
            credential_file: String::new(),
            workstream_id: workstream_id.clone(),
            personal_history_revision: None,
        };
        let local_path = binding_path.strip_prefix(&root).unwrap_or(&binding_path);
        binding.credential_file = credential_location(local_path, &binding)?;
        binding.validate()?;
        write_credential_file(&root.join(&binding.credential_file), &target.token)?;
        write_binding_file(&binding_path, &binding)?;
        let _ = awr_store::LocalCompanionStore::open(&root)?;
        let _ = ensure_gitignore_entries(&root)?;
        binding_written = true;
    }

    let workbench_url = format!("{base_trimmed}/workbench?scope={}", target.project_key);
    let output = json!({
        "ok": true,
        "mode": if args.sync { "sync" } else { "apply" },
        "sync": args.sync,
        "applied": !replayed,
        "replayed": replayed,
        "snapshot_current": snapshot_current,
        "next_action": next_action,
        "project_created": project_created,
        "binding_written": binding_written,
        "target_project_key": target.project_key,
        "workbench_url": workbench_url,
        "strategy_a": summary,
        "receipt": receipt,
    });

    if json_output {
        println!("{output}");
    } else if replayed {
        println!(
            "Replayed the previous receipt for Team project '{}'. No new changes were applied to Team.",
            target.project_key
        );
        println!(
            "  Original snapshot: {snapshot_id} ({})",
            match snapshot_current {
                Some(true) => "still active",
                Some(false) => "Team now uses a different snapshot",
                None => "could not verify the current Team snapshot",
            }
        );
        if let Some(action) = next_action {
            println!("  Next: {action}");
        }
    } else {
        println!(
            "{} Team project '{}' (Strategy A)",
            if args.sync {
                "Synchronized Personal status & tasks into"
            } else {
                "Pushed & initialized"
            },
            target.project_key
        );
        println!(
            "  Project created  : {}",
            if project_created {
                "yes"
            } else if args.sync {
                "existing project (incremental sync)"
            } else {
                "existing empty project"
            }
        );
        println!(
            "  Snapshot         : {} (rev {}, epoch {}, replayed={})",
            snapshot_id,
            receipt["project_revision"].as_str().unwrap_or("-"),
            receipt["authority_epoch"].as_str().unwrap_or("-"),
            replayed,
        );
        if args.sync {
            let skipped = receipt["skipped_live_team_works"]
                .as_array()
                .map(|a| a.len())
                .unwrap_or(0);
            println!(
                "  Sync summary     : {} added, {} updated, {} status updated, {} Team-only preserved, {} live-Team protected",
                receipt["added_works_count"].as_u64().unwrap_or(0),
                receipt["updated_works_count"].as_u64().unwrap_or(0),
                receipt["status_updated_count"].as_u64().unwrap_or(0),
                receipt["preserved_team_works_count"].as_u64().unwrap_or(0),
                skipped,
            );
        }
        println!(
            "  Tasks mapped     : {} active (planned={}, ready={}, in_progress={}, blocked={}, draft={}), {} historical baseline (archived), {} cancelled, {} goal(s)",
            receipt["active_works_count"].as_u64().unwrap_or(0),
            summary.status_breakdown.planned,
            summary.status_breakdown.ready,
            summary.status_breakdown.in_progress,
            summary.status_breakdown.blocked,
            summary.status_breakdown.draft,
            receipt["historical_baseline_count"].as_u64().unwrap_or(0),
            receipt["cancelled_works_count"].as_u64().unwrap_or(0),
            receipt["goals_count"].as_u64().unwrap_or(0),
        );
        if let Some(owner) = owner_person_id.as_deref() {
            println!("  Default owner    : {}", owner);
        }
    }
    if !json_output {
        println!(
            "  Local binding    : {}",
            if binding_written {
                binding_path.display().to_string()
            } else if args.no_bind {
                "skipped (--no-bind)".into()
            } else {
                format!("preserved existing ({})", binding_path.display())
            }
        );
        println!("  Web Workbench    : {}", workbench_url);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn write_personal_fixture(root: &Path) {
        fs::create_dir_all(root.join(".awr")).unwrap();
        fs::write(
            root.join(".awr/project.toml"),
            r#"[project]
name = "Local Demo App"
external_key = "local-demo"

[team]
enabled = true

[[sources]]
domain = "goal"
role = "primary"
path = "GOALS.md"
adapter = "markdown-heading-v1"

[[sources]]
domain = "ledger"
role = "primary"
path = "work-ledger.yaml"
adapter = "yaml-ledger-v1"
"#,
        )
        .unwrap();
        fs::write(
            root.join("GOALS.md"),
            "# G-1: Ship Alpha\n\n- status: active\n- success: Deliver core workflow\n",
        )
        .unwrap();
        fs::write(
            root.join("work-ledger.yaml"),
            r#"work_items:
  - id: W-DONE
    title: Finished in personal
    status: completed
    goal: G-1
    acceptance:
      - Unit tests pass
  - id: W-ACTIVE
    title: Current feature work
    status: in_progress
    goal: G-1
    depends_on:
      - W-DONE
    acceptance:
      - API works end-to-end
  - id: W-NEXT
    title: Follow up polish
    status: planned
    goal: G-1
    depends_on:
      - W-ACTIVE
      - W-DONE
    acceptance:
      - UI verified
"#,
        )
        .unwrap();
    }

    fn spawn_mock_team_server(
        create_conflict: bool,
    ) -> (String, thread::JoinHandle<Vec<(String, Value)>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut captured = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0u8; content_len];
                reader.read_exact(&mut body).unwrap();
                let parsed: Value = serde_json::from_slice(&body).unwrap();
                captured.push((path.clone(), parsed));

                let (status_line, reply) = if path == "/v1/projects" {
                    if create_conflict {
                        (
                            "409 Conflict",
                            json!({
                                "protocol_version": 1,
                                "code": "ProjectAlreadyExists",
                                "message": "project already exists"
                            }),
                        )
                    } else {
                        (
                            "200 OK",
                            json!({
                                "protocol_version": 1,
                                "project": {
                                    "key": "local-demo",
                                    "tenant_id": "tenant-1",
                                    "project_id": "01JPROJTEST000000000000001",
                                    "title": "Local Demo App"
                                },
                                "workstream_id": "01JWSTEST00000000000000001",
                                "workstream_key": "main",
                                "workstream_title": "Main",
                                "snapshot_id": "snap-0",
                                "coordinator_epoch": "epoch-0"
                            }),
                        )
                    }
                } else {
                    (
                        "200 OK",
                        json!({
                            "protocol_version": 1,
                            "request_id": captured.last().unwrap().1["request_id"],
                            "replayed": false,
                            "snapshot_id": "snap-1",
                            "authority_epoch": "2",
                            "project_revision": "2",
                            "workstream_id": "01JWSTEST00000000000000001",
                            "workstream_key": "main",
                            "goals_count": 1,
                            "active_works_count": 2,
                            "historical_baseline_count": 1,
                            "cancelled_works_count": 0,
                            "default_owner_person_id": "owner-human",
                            "resolved_historical_dependencies": 2,
                            "manifest_digest": "abc123"
                        }),
                    )
                };
                let bytes = serde_json::to_vec(&reply).unwrap();
                write!(
                    stream,
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                )
                .unwrap();
                stream.write_all(&bytes).unwrap();
            }
            captured
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn push_apply_creates_project_bootstraps_strategy_a_and_binds_workspace() {
        let dir = std::env::temp_dir().join(format!("awr-team-push-{}", awr_core::Id::new()));
        write_personal_fixture(&dir);
        let existing = dir.join(".awr/team/owner-human.token");
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        fs::write(&existing, "other-project").unwrap();
        let (base_url, handle) = spawn_mock_team_server(false);

        let env_name = format!("AWR_TEST_PUSH_TOKEN_{}", awr_core::Id::new());
        // SAFETY: unique env var name used strictly by this test.
        unsafe {
            std::env::set_var(
                &env_name,
                "awr1.owner.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            );
        }

        let args = PushArgs {
            key: Some("local-demo".into()),
            title: Some("Local Demo App".into()),
            workstream: Some("main".into()),
            workstream_title: None,
            time_zone: Some("Asia/Shanghai".into()),
            tenant_id: None,
            team_url: Some(base_url),
            remote: None,
            token_env: env_name.clone(),
            works: vec![],
            status: MigrateStatusFilter::All,
            dry_run: false,
            apply: true,
            sync: false,
            no_create: false,
            no_bind: false,
            force_bind: false,
            request_id: Some("req-1".into()),
            export_bundle: None,
        };
        run(&dir, &args, true).unwrap();

        unsafe {
            std::env::remove_var(&env_name);
        }

        let captured = handle.join().unwrap();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].0, "/v1/projects");
        assert_eq!(captured[0].1["key"], "local-demo");
        assert_eq!(captured[1].0, "/v1/projects/local-demo/bootstrap");
        assert_eq!(captured[1].1["works"].as_array().unwrap().len(), 3);
        assert_eq!(captured[1].1["goals"].as_array().unwrap().len(), 1);
        assert_eq!(captured[1].1["goals"][0]["key"], "G-1");
        assert!(dir.join(".awr/team-binding.json").is_file());
        let binding = super::super::binding::load_project_binding(&dir)
            .unwrap()
            .unwrap();
        let path = Path::new(".awr").join("team-binding.json");
        assert_eq!(
            binding.credential_file,
            credential_location(&path, &binding).unwrap()
        );
        assert!(dir.join(&binding.credential_file).is_file());
        assert_eq!(fs::read_to_string(existing).unwrap(), "other-project");
        let mut other = binding.clone();
        other.mcp_url = other.mcp_url.replace("/local-demo/", "/other-project/");
        assert_ne!(
            binding.credential_file,
            credential_location(&path, &other).unwrap()
        );
        let gitignore = fs::read_to_string(dir.join(".gitignore")).unwrap();
        assert!(gitignore.contains(".awr/team-binding.json"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn push_apply_falls_through_when_project_already_exists() {
        let dir =
            std::env::temp_dir().join(format!("awr-team-push-exists-{}", awr_core::Id::new()));
        write_personal_fixture(&dir);
        let (base_url, handle) = spawn_mock_team_server(true);

        let env_name = format!("AWR_TEST_PUSH_TOKEN_EX_{}", awr_core::Id::new());
        // SAFETY: unique env var name used strictly by this test.
        unsafe {
            std::env::set_var(
                &env_name,
                "awr1.owner.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            );
        }

        let args = PushArgs {
            key: Some("local-demo".into()),
            title: None,
            workstream: Some("main".into()),
            workstream_title: None,
            time_zone: None,
            tenant_id: None,
            team_url: Some(base_url),
            remote: None,
            token_env: env_name.clone(),
            works: vec![],
            status: MigrateStatusFilter::All,
            dry_run: false,
            apply: true,
            sync: false,
            no_create: false,
            no_bind: true,
            force_bind: false,
            request_id: Some("req-1".into()),
            export_bundle: None,
        };
        run(&dir, &args, true).unwrap();

        unsafe {
            std::env::remove_var(&env_name);
        }

        let captured = handle.join().unwrap();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].0, "/v1/projects");
        assert_eq!(captured[1].0, "/v1/projects/local-demo/bootstrap");
        assert!(!dir.join(".awr/team-binding.json").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn push_dry_run_is_read_only_and_classifies_strategy_a() {
        let dir = std::env::temp_dir().join(format!("awr-team-push-dry-{}", awr_core::Id::new()));
        write_personal_fixture(&dir);

        let args = PushArgs {
            key: Some("local-demo".into()),
            title: None,
            workstream: Some("main".into()),
            workstream_title: None,
            time_zone: None,
            tenant_id: None,
            team_url: None,
            remote: None,
            token_env: "AWR_TEAM_TOKEN".into(),
            works: vec![],
            status: MigrateStatusFilter::All,
            dry_run: true,
            apply: false,
            sync: false,
            no_create: false,
            no_bind: false,
            force_bind: false,
            request_id: None,
            export_bundle: None,
        };
        run(&dir, &args, true).unwrap();
        assert!(!dir.join(".awr/team-binding.json").exists());
        assert!(!dir.join(".awr/state.db").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn push_sync_apply_posts_to_sync_personal_endpoint() {
        let dir = std::env::temp_dir().join(format!("awr-team-push-sync-{}", awr_core::Id::new()));
        write_personal_fixture(&dir);
        let (base_url, handle) = spawn_mock_team_server(true);

        let env_name = format!("AWR_TEST_PUSH_SYNC_TOKEN_{}", awr_core::Id::new());
        // SAFETY: unique env var name used strictly by this test.
        unsafe {
            std::env::set_var(
                &env_name,
                "awr1.owner.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            );
        }

        let args = PushArgs {
            key: Some("local-demo".into()),
            title: None,
            workstream: Some("main".into()),
            workstream_title: None,
            time_zone: None,
            tenant_id: None,
            team_url: Some(base_url),
            remote: None,
            token_env: env_name.clone(),
            works: vec![],
            status: MigrateStatusFilter::All,
            dry_run: false,
            apply: true,
            sync: true,
            no_create: false,
            no_bind: true,
            force_bind: false,
            request_id: Some("sync-req-1".into()),
            export_bundle: None,
        };
        run(&dir, &args, true).unwrap();

        unsafe {
            std::env::remove_var(&env_name);
        }

        let captured = handle.join().unwrap();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].0, "/v1/projects");
        assert_eq!(captured[1].0, "/v1/projects/local-demo/sync-personal");
        assert_eq!(captured[1].1["works"].as_array().unwrap().len(), 3);
        let _ = fs::remove_dir_all(&dir);
    }
}
