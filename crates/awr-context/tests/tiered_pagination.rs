use awr_context::*;
use awr_core::*;
use awr_source::{Manifest, index_project};
use awr_store::Store;
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

struct ContextFixture {
    root: PathBuf,
    store: Store,
    project: Id,
}

impl ContextFixture {
    fn new(rules_md: &str, extra_decisions: usize) -> Self {
        let root = std::env::temp_dir().join(format!("awr-tiered-ctx-{}", Id::new()));
        fs::create_dir_all(root.join(".awr")).unwrap();
        fs::create_dir_all(root.join("decisions")).unwrap();
        let manifest = r#"[project]
name = "Tiered Context"
external_key = "tiered-context"

[[sources]]
domain = "ledger"
role = "primary"
path = "work.yaml"
adapter = "yaml-ledger-v1"

[[sources]]
domain = "rules"
role = "primary"
path = "rules.md"
adapter = "markdown-rules-v1"

[[sources]]
domain = "decisions"
role = "supporting"
path = "decisions"
adapter = "markdown-directory-v1"
"#;
        fs::write(root.join(".awr/project.toml"), manifest).unwrap();
        fs::write(
            root.join("work.yaml"),
            r#"goals:
  - id: G-1
    title: Deliver reliable 3-tier context compilation
    status: active
    success_criteria:
      - Context kernel validates every pack
      - Hard-constraint pagination pins exact source version
work_items:
  - id: W-1
    title: Implement 3-tier context pagination
    status: in_progress
    goal: G-1
    next_action: Verify paginated reads and write readiness guard
    acceptance:
      - Tier 1 hard constraints remain intact
      - Historical executions move out of Tier 1
"#,
        )
        .unwrap();
        fs::write(root.join("rules.md"), rules_md).unwrap();
        for i in 0..extra_decisions {
            fs::write(
                root.join(format!("decisions/adr-{i:02}.md")),
                format!(
                    "---\naffected_keys: [W-1]\n---\n\n# Decision {i:02}\n\nStatus: accepted\n\n## Decision\n\nRecord architectural detail number {i:02} with extended context payload: {}\n",
                    "context-detail ".repeat(40)
                ),
            )
            .unwrap();
        }
        let mut store = Store::open(&root.join(".awr/state.db")).unwrap();
        let indexed =
            index_project(&mut store, &root, &Manifest::load(&root).unwrap(), false).unwrap();
        assert!(indexed.ok, "{indexed:?}");
        Self {
            root,
            store,
            project: indexed.project_id,
        }
    }

    fn rev(&self) -> Revision {
        self.store.project(self.project).unwrap().project_revision
    }
}

impl Drop for ContextFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn historical_succeeded_executions_and_older_decisions_move_to_tier2_under_budget() {
    let rules = "# Hard rule {#R-1 severity=hard scope=project value=*}\n\nAlways validate context with the kernel.\n";
    // 7 accepted decisions: 5 most recent stay in Tier1, 2 older move to Tier2.
    let mut f = ContextFixture::new(rules, 7);
    let session = f
        .store
        .start_session(
            f.project,
            f.rev(),
            SessionDraft {
                work_item_key: Some("W-1".into()),
                agent_id: "agent-1".into(),
                provider: "test".into(),
                model: "test".into(),
                branch_id: None,
                claim: true,
                claim_ttl_ms: None,
            },
        )
        .unwrap()
        .0
        .session;

    // Register one succeeded historical execution and one failed active execution.
    let (succeeded_exec, _) = f
        .store
        .register_execution(
            f.project,
            f.rev(),
            session.id,
            ExecutionIntent {
                operation_key: "hist-ok".into(),
                purpose: format!("Historical succeeded build {}", "log ".repeat(60)),
                executor: ExecutorKind::ManagedLocal,
                command: vec!["true".into()],
                cwd: ".".into(),
                external_reference: None,
            },
        )
        .unwrap();
    let nonce_ok = Id::new();
    f.store
        .start_execution(
            f.project,
            f.rev(),
            succeeded_exec.id,
            WorkerIdentity {
                nonce: nonce_ok,
                pid: 42,
                port: 4242,
                child_pid: None,
            },
        )
        .unwrap();
    f.store
        .finish_execution(
            f.project,
            f.rev(),
            ExecutionResult {
                execution_id: succeeded_exec.id,
                nonce: nonce_ok,
                finished_at: now_millis().unwrap() + 10,
                success: true,
                exit_code: Some(0),
                signal: None,
                error: None,
            },
        )
        .unwrap();

    let (failed_exec, _) = f
        .store
        .register_execution(
            f.project,
            f.rev(),
            session.id,
            ExecutionIntent {
                operation_key: "cur-fail".into(),
                purpose: "Current failed verification check".into(),
                executor: ExecutorKind::ManagedLocal,
                command: vec!["false".into()],
                cwd: ".".into(),
                external_reference: None,
            },
        )
        .unwrap();
    let nonce_fail = Id::new();
    f.store
        .start_execution(
            f.project,
            f.rev(),
            failed_exec.id,
            WorkerIdentity {
                nonce: nonce_fail,
                pid: 43,
                port: 4243,
                child_pid: None,
            },
        )
        .unwrap();
    f.store
        .finish_execution(
            f.project,
            f.rev(),
            ExecutionResult {
                execution_id: failed_exec.id,
                nonce: nonce_fail,
                finished_at: now_millis().unwrap() + 10,
                success: false,
                exit_code: Some(1),
                signal: None,
                error: Some("test assertion failed".into()),
            },
        )
        .unwrap();

    // Full budget compile: verify kernel digest, tiers, and provenance.
    let full = compile_context(
        &mut f.store,
        &f.root,
        &ContextRequest {
            work_item_key: Some("W-1".into()),
            session_id: Some(session.id),
            token_budget: 16_000,
            ..Default::default()
        },
    )
    .unwrap();
    let pack = full.work_context.as_ref().unwrap();
    assert!(pack.kernel_pack_digest.starts_with("sha256:"));
    assert!(!full.source_provenances.is_empty());
    assert!(!pack.provenances.is_empty());

    // Failed execution stays in Tier1HardConstraints; succeeded historical execution is Tier2TaskContext.
    let succeeded_sel = pack
        .selected_chunks
        .iter()
        .find(|c| c.key == format!("execution:{}", succeeded_exec.id))
        .expect("succeeded execution present under full budget");
    assert!(!succeeded_sel.required);
    assert_eq!(succeeded_sel.tier, ContextTier::Tier2TaskContext);

    let failed_sel = pack
        .selected_chunks
        .iter()
        .find(|c| c.key == format!("execution:{}", failed_exec.id))
        .expect("failed execution present");
    assert!(failed_sel.required);
    assert_eq!(failed_sel.tier, ContextTier::Tier1HardConstraints);

    // Exactly 5 decisions in Tier1, 2 older decisions in Tier2.
    let tier1_decisions = pack
        .selected_chunks
        .iter()
        .filter(|c| {
            c.section == ContextSection::Decisions && c.tier == ContextTier::Tier1HardConstraints
        })
        .count();
    let tier2_decisions = pack
        .selected_chunks
        .iter()
        .filter(|c| {
            c.section == ContextSection::Decisions && c.tier == ContextTier::Tier2TaskContext
        })
        .count();
    assert_eq!(tier1_decisions, RECENT_DECISIONS_TIER1_LIMIT);
    assert_eq!(tier2_decisions, 2);

    // Under a tight budget just above required_tokens, Tier2 historical executions & older
    // decisions are dropped gracefully instead of returning BudgetExceeded!
    let tight_budget = pack.required_tokens + 20;
    let tight = compile_context(
        &mut f.store,
        &f.root,
        &ContextRequest {
            work_item_key: Some("W-1".into()),
            session_id: Some(session.id),
            token_budget: tight_budget,
            ..Default::default()
        },
    )
    .unwrap();
    let tight_pack = tight.work_context.unwrap();
    assert!(tight_pack.token_estimate <= tight_budget);
    assert!(
        tight_pack
            .omitted_chunks
            .iter()
            .any(|o| o.tier == ContextTier::Tier2TaskContext)
    );
    assert!(
        tight_pack
            .rendered_context
            .contains("Current failed verification check")
    );
}

#[test]
fn detects_contradictions_between_opposing_hard_rules_and_surfaces_in_tier1() {
    let rules = r#"# Rule A {#R-ALLOW severity=hard scope=project value=*}

Deployment pipelines must always enable telemetry uploads.

# Rule B {#R-FORBID severity=hard scope=project value=*}

Deployment pipelines must not enable telemetry uploads.
"#;
    let mut f = ContextFixture::new(rules, 0);
    let report = compile_context(
        &mut f.store,
        &f.root,
        &ContextRequest {
            work_item_key: Some("W-1".into()),
            token_budget: 8_000,
            ..Default::default()
        },
    )
    .unwrap();

    assert!(
        !report.contradictions.is_empty(),
        "expected opposing hard rules to produce a SourceContradiction"
    );
    let c = &report.contradictions[0];
    assert!(c.topic.contains("rule_conflict"));
    assert!(c.claim_a.contains("R-ALLOW") || c.claim_b.contains("R-ALLOW"));
    assert!(c.claim_a.contains("R-FORBID") || c.claim_b.contains("R-FORBID"));
    assert!(!c.required_decision.is_empty());

    let pack = report.work_context.as_ref().unwrap();
    assert_eq!(pack.contradictions.len(), report.contradictions.len());
    assert!(
        pack.rendered_context
            .contains("SOURCE CONTRADICTIONS DETECTED")
    );
}

#[test]
fn version_pinned_hard_constraint_pagination_and_write_readiness_guard() {
    let mut rules = String::new();
    for i in 0..10 {
        rules.push_str(&format!(
            "# Mandatory Constraint {i} {{#R-{i:02} severity=hard scope=project value=*}}\n\nConstraint {i:02} requires strict invariant enforcement across modules: {}\n\n",
            "mandatory-policy-clause ".repeat(35)
        ));
    }
    let mut f = ContextFixture::new(&rules, 0);
    let req = ContextRequest {
        work_item_key: Some("W-1".into()),
        token_budget: 450,
        ..Default::default()
    };

    // Standard compile_context remains backwards-compatible and refuses tight budget.
    assert!(matches!(
        compile_context(&mut f.store, &f.root, &req),
        Err(Error::BudgetExceeded { .. })
    ));

    // Paginated compilation succeeds, returns multiple pages, and marks writes blocked until complete.
    let page0 = compile_context_paginated(&mut f.store, &f.root, &req, 0, None).unwrap();
    assert_eq!(page0.page_index, 0);
    assert!(
        page0.total_pages >= 2,
        "expected multi-page split, got {}",
        page0.total_pages
    );
    assert!(page0.writes_blocked_until_complete);
    assert!(page0.pinned_version_digest.starts_with("sha256:"));
    assert!(!page0.page_chunks.is_empty());
    assert!(
        page0
            .page_chunks
            .iter()
            .all(|c| c.tier == ContextTier::Tier1HardConstraints && c.required)
    );

    // Guard blocks writes when only page 0 has been consumed.
    assert!(matches!(
        WriteReadinessGuard::verify_all_pages_consumed(
            &[page0.receipt()],
            page0.total_pages,
            &page0.pinned_version_digest,
        ),
        Err(Error::ContextIncomplete(_))
    ));

    // Consume all remaining pages pinned to exact same version digest.
    let mut receipts = vec![page0.receipt()];
    let mut seen_keys: BTreeSet<String> = page0
        .page_chunks
        .iter()
        .map(|c| format!("{:?}:{}", c.section, c.key))
        .collect();
    for idx in 1..page0.total_pages {
        let page = compile_context_paginated(
            &mut f.store,
            &f.root,
            &req,
            idx,
            Some(&page0.pinned_version_digest),
        )
        .unwrap();
        assert_eq!(page.page_index, idx);
        assert_eq!(page.total_pages, page0.total_pages);
        assert_eq!(page.pinned_version_digest, page0.pinned_version_digest);
        assert!(page.writes_blocked_until_complete);
        for chunk in &page.page_chunks {
            assert!(
                seen_keys.insert(format!("{:?}:{}", chunk.section, chunk.key)),
                "chunk duplicated across pages: {}",
                chunk.key
            );
        }
        receipts.push(page.receipt());
    }
    // Every hard rule R-00..R-09 appeared across the paginated hard constraints.
    for i in 0..10 {
        let needle = format!("R-{i:02}");
        assert!(
            seen_keys
                .iter()
                .any(|k| k.starts_with("Rules:") && k.contains(&needle)),
            "missing hard rule {needle} in {seen_keys:?}"
        );
    }

    // WriteReadinessGuard now permits writes when all pages match the pinned version.
    let verdict = WriteReadinessGuard::verify_all_pages_consumed(
        &receipts,
        page0.total_pages,
        &page0.pinned_version_digest,
    )
    .unwrap();
    assert!(verdict.writes_allowed);
    assert!(verdict.missing_pages.is_empty());
    assert_eq!(verdict.consumed_pages.len(), page0.total_pages);

    // Mutate a hard rule on disk: pinned version check rejects stale pagination immediately!
    let mutated_rules = format!(
        "{rules}\n# Extra {{#R-99 severity=hard scope=project value=*}}\n\nNew constraint.\n"
    );
    fs::write(f.root.join("rules.md"), mutated_rules).unwrap();
    assert!(matches!(
        compile_context_paginated(
            &mut f.store,
            &f.root,
            &req,
            1,
            Some(&page0.pinned_version_digest),
        ),
        Err(Error::SourceConflict(_))
    ));

    // Guard also blocks writes if mixed-version receipts are submitted.
    let fresh_page0 = compile_context_paginated(&mut f.store, &f.root, &req, 0, None).unwrap();
    assert_ne!(
        fresh_page0.pinned_version_digest,
        page0.pinned_version_digest
    );
    let mut mixed = receipts.clone();
    mixed[0] = fresh_page0.receipt();
    assert!(matches!(
        WriteReadinessGuard::verify_all_pages_consumed(
            &mixed,
            page0.total_pages,
            &page0.pinned_version_digest,
        ),
        Err(Error::SourceConflict(_))
    ));
}

#[test]
fn persisted_context_page_receipts_block_store_writes_until_all_same_version_pages_consumed() {
    let mut rules = String::new();
    for i in 0..10 {
        rules.push_str(&format!(
            "# Mandatory Constraint {i} {{#R-{i:02} severity=hard scope=project value=*}}\n\nConstraint {i:02} requires strict invariant enforcement across modules: {}\n\n",
            "mandatory-policy-clause ".repeat(35)
        ));
    }
    let mut f = ContextFixture::new(&rules, 0);
    let session = f
        .store
        .start_session(
            f.project,
            f.rev(),
            SessionDraft {
                work_item_key: Some("W-1".into()),
                agent_id: "agent-page".into(),
                provider: "test".into(),
                model: "test".into(),
                branch_id: None,
                claim: true,
                claim_ttl_ms: None,
            },
        )
        .unwrap()
        .0
        .session;
    let work_id = f.store.work_item(f.project, "W-1").unwrap().item.meta.id;

    // 1. Legacy non-paginated session without a multi-page manifest is NOT blocked.
    assert!(
        enforce_paginated_write_readiness(
            &mut f.store,
            Some(&f.root),
            f.project,
            work_id,
            session.id
        )
        .unwrap()
        .is_none()
    );

    // 2. Paginated read of page 0 only persists manifest + page 0 receipt and blocks writes!
    let req = ContextRequest {
        work_item_key: Some("W-1".into()),
        session_id: Some(session.id),
        token_budget: 450,
        ..Default::default()
    };
    let page0 = compile_context_paginated(&mut f.store, &f.root, &req, 0, None).unwrap();
    assert!(page0.total_pages >= 2);
    assert!(page0.write_readiness.is_none());

    // Both `enforce_paginated_write_readiness` AND direct `Store::create_checkpoint` reject writes!
    let gate_err = enforce_paginated_write_readiness(
        &mut f.store,
        Some(&f.root),
        f.project,
        work_id,
        session.id,
    )
    .unwrap_err();
    assert_eq!(gate_err.code(), "ContextIncomplete", "{gate_err:?}");

    let raw_hash = page0
        .pinned_version_digest
        .strip_prefix("sha256:")
        .unwrap()
        .to_owned();
    let store_err = f
        .store
        .create_checkpoint(
            f.project,
            f.rev(),
            session.id,
            CheckpointDraft {
                context_hash: raw_hash.clone(),
                digest: "Attempt before reading page 1".into(),
                next_action: "Should fail".into(),
                open_loops: vec![],
                changed_entities: vec![],
            },
        )
        .unwrap_err();
    assert_eq!(store_err.code(), "ContextIncomplete", "{store_err:?}");

    // 3. Read all remaining pages at the exact same pinned version -> writes now succeed!
    for idx in 1..page0.total_pages {
        let p = compile_context_paginated(
            &mut f.store,
            &f.root,
            &req,
            idx,
            Some(&page0.pinned_version_digest),
        )
        .unwrap();
        if idx + 1 == page0.total_pages {
            assert!(p.write_readiness.as_ref().is_some_and(|v| v.writes_allowed));
        }
    }
    let verdict = enforce_paginated_write_readiness(
        &mut f.store,
        Some(&f.root),
        f.project,
        work_id,
        session.id,
    )
    .unwrap()
    .expect("verdict present for multi-page session");
    assert!(verdict.writes_allowed);

    let (ckpt, _) = f
        .store
        .create_checkpoint(
            f.project,
            f.rev(),
            session.id,
            CheckpointDraft {
                context_hash: raw_hash,
                digest: "Checkpoint after consuming all hard-constraint pages".into(),
                next_action: "Proceed".into(),
                open_loops: vec![],
                changed_entities: vec![],
            },
        )
        .unwrap();
    assert_eq!(ckpt.session_id, session.id);

    // 4. Schema v14 compatibility remains intact (verify_open / open_existing succeeds cleanly).
    let reopened = Store::open_existing(&f.root.join(".awr/state.db")).unwrap();
    assert!(
        reopened
            .context_page_state(f.project, work_id, session.id)
            .unwrap()
            .is_some()
    );
}
