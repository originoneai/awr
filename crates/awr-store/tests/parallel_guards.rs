mod support;
use awr_core::*;
use awr_store::{
    DirtyDraftAdmissionRequest, ParallelIntent, PersonalHandoffStatus, path_within_scope,
    write_scopes_overlap,
};
use support::Fixture;

fn work_with_paths(f: &Fixture, key: &str, status: &str, paths: Vec<&str>) -> WorkItem {
    WorkItem {
        spec_refs: vec![],
        definition: None,
        ordinary_completion: None,
        archived: false,
        meta: f.meta(key),
        title: format!("Work {key}"),
        kind: None,
        owner: Some("team".into()),
        required: true,
        raw_status: status.into(),
        status: WorkStatus::normalize(status),
        priority: None,
        milestone: None,
        score: None,
        evidence_level: None,
        summary: format!("Summary for {key}"),
        next_action: format!("Execute {key}"),
        blocker: None,
        acceptance: vec![],
        tags: vec![],
        paths: paths.into_iter().map(str::to_owned).collect(),
    }
}

fn draft(key: &str, agent: &str, claim: bool, ttl: Option<u64>) -> SessionDraft {
    SessionDraft {
        work_item_key: Some(key.into()),
        agent_id: agent.into(),
        provider: "fixture".into(),
        model: "test-model".into(),
        branch_id: None,
        claim,
        claim_ttl_ms: ttl,
    }
}

fn checkpoint_draft(next: &str) -> CheckpointDraft {
    CheckpointDraft {
        context_hash: "a".repeat(64),
        digest: "Recorded progress".into(),
        next_action: next.into(),
        open_loops: vec!["Verify follow-up".into()],
        changed_entities: vec!["src/api/mod.rs".into()],
    }
}

#[test]
fn containment_respects_segment_boundaries_and_case_folding() {
    assert!(path_within_scope("src/a", "src/a"));
    assert!(path_within_scope("src/a/b.rs", "src/a"));
    assert!(path_within_scope("src/Foo.rs", "src/foo.rs"));
    assert!(path_within_scope("SRC/API/Handler.rs", "src/api"));
    // Segment-boundary guard: src/ab must NEVER match scope src/a.
    assert!(!path_within_scope("src/ab", "src/a"));
    assert!(!path_within_scope("src/ab/file.rs", "src/a"));
    // Path traversal and absolute paths must be rejected.
    assert!(!path_within_scope("src/a/../secret.rs", "src/a"));
    assert!(!path_within_scope("/etc/passwd", "src/a"));

    assert!(write_scopes_overlap("src/a", "src/a/b"));
    assert!(write_scopes_overlap("src/Foo.rs", "src/foo.rs"));
    assert!(!write_scopes_overlap("src/a", "src/ab"));
    assert!(!write_scopes_overlap("src/alpha", "src/beta"));
    // Malformed scope fails closed.
    assert!(write_scopes_overlap("../escape", "src/a"));
}

#[test]
fn cross_client_and_cross_agent_write_scope_guards_and_parallel_intent() {
    let mut f = Fixture::new();
    f.commit(ProjectionBatch {
        work_items: vec![
            work_with_paths(&f, "W-A", "ready", vec!["src/api"]),
            work_with_paths(&f, "W-B", "ready", vec!["src/beta"]),
            work_with_paths(&f, "W-CASE", "ready", vec!["src/API/handler.rs"]),
            work_with_paths(&f, "W-ADJ", "ready", vec!["src/apiv2"]),
            work_with_paths(&f, "W-UNDECL-1", "ready", vec![]),
            work_with_paths(&f, "W-UNDECL-2", "ready", vec![]),
        ],
        ..Default::default()
    });
    let project = f.project.id;
    let rev = f.store.project(project).unwrap().project_revision;

    // CLI session claims W-A under agent "dev-1".
    let (s1, ev1) = f
        .store
        .start_session(project, rev, draft("W-A", "dev-1", true, None))
        .unwrap();
    assert!(s1.claim.is_some());

    // MCP session with the SAME agent_id cannot double-claim W-B without parallel_intent.
    let mcp = McpSessionBinding {
        client: "mcp-ide".into(),
        conversation: "conv-1".into(),
    };
    let err = f
        .store
        .start_bound_session(
            project,
            ev1.project_revision,
            draft("W-B", "dev-1", true, None),
            mcp.clone(),
        )
        .unwrap_err();
    assert_eq!(
        err.report().details.unwrap()["reason"],
        "agent_has_active_work"
    );

    // Explicit parallel_intent whose scope overlaps W-A (case-folded) is rejected.
    let overlap_err = f
        .store
        .start_session_with_parallel_intent(
            project,
            ev1.project_revision,
            draft("W-CASE", "dev-1", true, None),
            Some(mcp.clone()),
            None,
            None,
            Some(ParallelIntent {
                channel_id: "chan-overlap".into(),
                declared_scope: vec!["src/API/handler.rs".into()],
                budget_note: None,
            }),
            true,
        )
        .unwrap_err();
    assert_eq!(
        overlap_err.report().details.unwrap()["reason"],
        "write_scope_overlap"
    );

    // Explicit parallel_intent with a disjoint write scope is permitted across clients.
    let (s2, ev2) = f
        .store
        .start_session_with_parallel_intent(
            project,
            ev1.project_revision,
            draft("W-B", "dev-1", true, None),
            Some(mcp),
            None,
            None,
            Some(ParallelIntent {
                channel_id: "chan-beta".into(),
                declared_scope: vec!["src/beta".into()],
                budget_note: Some("isolated beta module".into()),
            }),
            true,
        )
        .unwrap();
    assert!(s2.claim.is_some());

    // Distinct agent B cannot claim W-CASE (overlaps W-A via case-folding + containment).
    let cross_agent_err = f
        .store
        .start_session(
            project,
            ev2.project_revision,
            draft("W-CASE", "dev-2", true, None),
        )
        .unwrap_err();
    assert_eq!(
        cross_agent_err.report().details.unwrap()["reason"],
        "write_scope_overlap"
    );

    // Distinct agent B CAN claim W-ADJ (`src/apiv2` is segment-disjoint from `src/api`).
    let (s3, ev3) = f
        .store
        .start_session(
            project,
            ev2.project_revision,
            draft("W-ADJ", "dev-2", true, None),
        )
        .unwrap();
    assert!(s3.claim.is_some());

    // Undeclared scope conservative serial fallback when enforce_scope_overlap is active.
    let (_u1, ev4) = f
        .store
        .start_session_with_parallel_intent(
            project,
            ev3.project_revision,
            draft("W-UNDECL-1", "dev-3", true, None),
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap();
    let serial_err = f
        .store
        .start_session_with_parallel_intent(
            project,
            ev4.project_revision,
            draft("W-UNDECL-2", "dev-4", true, None),
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap_err();
    let details = serial_err.report().details.unwrap();
    assert_eq!(details["reason"], "write_scope_overlap");
    assert_eq!(details["undeclared_fallback"], true);
    assert!(f.store.doctor().unwrap().ok);
}

#[test]
fn unsettled_execution_blocks_switching_even_after_claim_release() {
    let mut f = Fixture::new();
    f.commit(ProjectionBatch {
        work_items: vec![
            work_with_paths(&f, "W1", "ready", vec!["src/one"]),
            work_with_paths(&f, "W2", "ready", vec!["src/two"]),
        ],
        ..Default::default()
    });
    let project = f.project.id;
    let rev = f.store.project(project).unwrap().project_revision;

    let (s1, ev1) = f
        .store
        .start_session(project, rev, draft("W1", "worker-1", true, None))
        .unwrap();
    let claim1 = s1.claim.unwrap();
    let (exec, ev2) = f
        .store
        .register_execution(
            project,
            ev1.project_revision,
            s1.session.id,
            ExecutionIntent {
                operation_key: "op-unsettled".into(),
                purpose: "Run test command".into(),
                executor: ExecutorKind::ManagedLocal,
                command: vec!["cargo".into(), "test".into()],
                cwd: f.root.to_string_lossy().into_owned(),
                external_reference: None,
            },
        )
        .unwrap();
    let nonce = Id::new();
    let (_started_exec, ev3) = f
        .store
        .start_execution(
            project,
            ev2.project_revision,
            exec.id,
            WorkerIdentity {
                pid: 4242,
                port: 19999,
                nonce,
                child_pid: None,
            },
        )
        .unwrap();

    // Release the claim while the managed execution is still Starting/unsettled.
    let (_released, ev4) = f
        .store
        .release_claim(project, ev3.project_revision, s1.session.id, claim1.id)
        .unwrap();

    // Switching to W2 must STILL be blocked (even with parallel_intent) until E1 settles.
    let switch_err = f
        .store
        .start_session_with_parallel_intent(
            project,
            ev4.project_revision,
            draft("W2", "worker-1", true, None),
            None,
            None,
            None,
            Some(ParallelIntent {
                channel_id: "chan-two".into(),
                declared_scope: vec!["src/two".into()],
                budget_note: None,
            }),
            true,
        )
        .unwrap_err();
    assert_eq!(
        switch_err.report().details.unwrap()["reason"],
        "agent_has_unsettled_execution"
    );

    // Finish E1 -> switching to W2 is now permitted.
    let (_done, ev5) = f
        .store
        .finish_execution(
            project,
            ev4.project_revision,
            ExecutionResult {
                execution_id: exec.id,
                nonce,
                success: true,
                exit_code: Some(0),
                signal: None,
                error: None,
                finished_at: now_millis().unwrap(),
            },
        )
        .unwrap();
    let (s2, _) = f
        .store
        .start_session(
            project,
            ev5.project_revision,
            draft("W2", "worker-1", true, None),
        )
        .unwrap();
    assert!(s2.claim.is_some());
    assert!(f.store.doctor().unwrap().ok);
}

#[test]
fn monotonic_work_fence_blocks_evicted_checkpoints_and_executions() {
    let mut f = Fixture::new();
    f.commit(ProjectionBatch {
        work_items: vec![work_with_paths(&f, "W-FENCE", "ready", vec!["src/fence"])],
        ..Default::default()
    });
    let project = f.project.id;
    let work_id = f.store.work_identity(project, "W-FENCE").unwrap();
    let rev = f.store.project(project).unwrap().project_revision;
    assert_eq!(f.store.work_fence(project, work_id).unwrap(), 0);

    // Session 1 acquires a short-lived claim -> fence 1.
    let (s1, ev1) = f
        .store
        .start_session(project, rev, draft("W-FENCE", "agent-a", true, Some(200)))
        .unwrap();
    assert_eq!(f.store.work_fence(project, work_id).unwrap(), 1);

    // Checkpoint with matching fence 1 succeeds, and register an execution under fence 1.
    let (_cp1, ev2) = f
        .store
        .create_checkpoint_fenced(
            project,
            ev1.project_revision,
            s1.session.id,
            Some(1),
            checkpoint_draft("continue under fence 1"),
        )
        .unwrap();
    let (exec1, ev3) = f
        .store
        .register_execution(
            project,
            ev2.project_revision,
            s1.session.id,
            ExecutionIntent {
                operation_key: "op-fence-1".into(),
                purpose: "Fence 1 execution".into(),
                executor: ExecutorKind::ManagedLocal,
                command: vec!["echo".into(), "ok".into()],
                cwd: f.root.to_string_lossy().into_owned(),
                external_reference: None,
            },
        )
        .unwrap();

    // Wait for S1's claim to expire and let S2 reclaim -> fence 2.
    std::thread::sleep(std::time::Duration::from_millis(240));
    let (s2, ev4) = f
        .store
        .start_session(
            project,
            ev3.project_revision,
            draft("W-FENCE", "agent-b", true, None),
        )
        .unwrap();
    assert_eq!(f.store.work_fence(project, work_id).unwrap(), 2);

    // Evicted S1 cannot checkpoint (with OR without explicit expected_fence).
    let cp_err = f
        .store
        .create_checkpoint(
            project,
            ev4.project_revision,
            s1.session.id,
            checkpoint_draft("stale overwrite"),
        )
        .unwrap_err();
    assert_eq!(cp_err.report().details.unwrap()["reason"], "stale_fence");

    let fenced_cp_err = f
        .store
        .create_checkpoint_fenced(
            project,
            ev4.project_revision,
            s1.session.id,
            Some(1),
            checkpoint_draft("stale fenced overwrite"),
        )
        .unwrap_err();
    assert_eq!(
        fenced_cp_err.report().details.unwrap()["reason"],
        "stale_fence"
    );

    // Evicted S1 cannot start its previously registered execution under stale fence 1.
    let exec_err = f
        .store
        .start_execution(
            project,
            ev4.project_revision,
            exec1.id,
            WorkerIdentity {
                pid: 5151,
                port: 19001,
                nonce: Id::new(),
                child_pid: None,
            },
        )
        .unwrap_err();
    assert_eq!(exec_err.report().details.unwrap()["reason"], "stale_fence");

    // Live holder S2 checkpoints cleanly at fence 2.
    let (_cp2, _) = f
        .store
        .create_checkpoint_fenced(
            project,
            ev4.project_revision,
            s2.session.id,
            Some(2),
            checkpoint_draft("live fence 2 progress"),
        )
        .unwrap();
    assert!(f.store.doctor().unwrap().ok);
}

#[test]
fn admit_unclaimed_draft_preserves_paths_at_current_time_and_rejects_backdating() {
    let mut f = Fixture::new();
    f.commit(ProjectionBatch {
        work_items: vec![work_with_paths(&f, "W-DRAFT", "ready", vec!["src/draft"])],
        ..Default::default()
    });
    let project = f.project.id;
    let rev = f.store.project(project).unwrap().project_revision;

    // Backdated acquired_at must be strictly rejected.
    let backdated = DirtyDraftAdmissionRequest {
        work_item_key: "W-DRAFT".into(),
        agent_id: "drafter".into(),
        provider: "fixture".into(),
        model: "test-model".into(),
        branch_id: None,
        claim_ttl_ms: Some(60_000),
        dirty_paths: vec!["src/draft/edit.rs".into()],
        requested_acquired_at: Some(1_000),
        note: "Attempt to backdate local draft".into(),
    };
    assert!(matches!(
        f.store.admit_unclaimed_draft(project, rev, backdated),
        Err(Error::InvalidInput(_))
    ));

    // Out-of-scope dirty path must be rejected.
    let out_of_scope = DirtyDraftAdmissionRequest {
        work_item_key: "W-DRAFT".into(),
        agent_id: "drafter".into(),
        provider: "fixture".into(),
        model: "test-model".into(),
        branch_id: None,
        claim_ttl_ms: Some(60_000),
        dirty_paths: vec!["src/draftv2/leak.rs".into()],
        requested_acquired_at: None,
        note: "Segment boundary violation".into(),
    };
    assert!(matches!(
        f.store.admit_unclaimed_draft(project, rev, out_of_scope),
        Err(Error::RuleViolation(_))
    ));

    // Valid unclaimed draft admission succeeds at current timestamp and revision.
    let before_ts = now_millis().unwrap();
    let valid = DirtyDraftAdmissionRequest {
        work_item_key: "W-DRAFT".into(),
        agent_id: "drafter".into(),
        provider: "fixture".into(),
        model: "test-model".into(),
        branch_id: None,
        claim_ttl_ms: Some(60_000),
        dirty_paths: vec!["src/draft/edit.rs".into()],
        requested_acquired_at: None,
        note: "Admit local draft changes cleanly".into(),
    };
    let (admitted, ev) = f.store.admit_unclaimed_draft(project, rev, valid).unwrap();
    assert_eq!(admitted.admitted_revision, rev + 1);
    assert_eq!(ev.project_revision, rev + 1);
    assert!(admitted.admitted_at >= before_ts);
    assert_eq!(admitted.preserved_paths, vec!["src/draft/edit.rs"]);
    let claim = admitted.started.claim.unwrap();
    assert_eq!(claim.acquired_at, admitted.admitted_at);
    assert!(f.store.doctor().unwrap().ok);
}

#[test]
fn personal_two_phase_handoff_requires_inspection_receipt_and_transfers_atomically() {
    let mut f = Fixture::new();
    f.commit(ProjectionBatch {
        work_items: vec![work_with_paths(&f, "W-HO", "ready", vec!["src/handoff"])],
        ..Default::default()
    });
    let project = f.project.id;
    let work_id = f.store.work_identity(project, "W-HO").unwrap();
    let rev = f.store.project(project).unwrap().project_revision;

    let (sender, ev1) = f
        .store
        .start_session(project, rev, draft("W-HO", "alice", true, Some(600_000)))
        .unwrap();
    let sender_claim_id = sender.claim.as_ref().unwrap().id;
    let (receiver, ev2) = f
        .store
        .start_session(
            project,
            ev1.project_revision,
            draft("W-HO", "bob", false, None),
        )
        .unwrap();
    let (cp, ev3) = f
        .store
        .create_checkpoint(
            project,
            ev2.project_revision,
            sender.session.id,
            checkpoint_draft("Bob to finish tests"),
        )
        .unwrap();

    // Phase 1: propose handoff (sender claim remains active).
    let (proposed, ev4) = f
        .store
        .propose_handoff(
            project,
            ev3.project_revision,
            sender.session.id,
            receiver.session.id,
        )
        .unwrap();
    assert_eq!(proposed.status, PersonalHandoffStatus::Proposed);
    assert_eq!(proposed.checkpoint_id, cp.id);
    assert_eq!(
        f.store.claim(project, sender_claim_id).unwrap().status,
        "active"
    );

    // Second concurrent proposal while one is open must fail.
    assert!(matches!(
        f.store.propose_handoff(
            project,
            ev4.project_revision,
            sender.session.id,
            receiver.session.id,
        ),
        Err(Error::ClaimConflict(_))
    ));

    // Phase 2b WITHOUT Phase 2a inspection receipt must fail without disturbing sender claim.
    assert!(matches!(
        f.store.accept_handoff(
            project,
            ev4.project_revision,
            proposed.handoff_id,
            receiver.session.id,
            Id::new(),
            None,
        ),
        Err(Error::InvalidTransition(_))
    ));
    assert_eq!(
        f.store.claim(project, sender_claim_id).unwrap().status,
        "active"
    );

    // Phase 2a: inspect handoff to obtain consumption receipt.
    let (inspected, inspected_cp, ev5) = f
        .store
        .inspect_handoff(
            project,
            ev4.project_revision,
            proposed.handoff_id,
            receiver.session.id,
        )
        .unwrap();
    assert_eq!(inspected.status, PersonalHandoffStatus::Inspected);
    assert_eq!(inspected_cp.id, cp.id);
    let receipt_id = inspected.inspection_receipt_id.unwrap();
    assert!(inspected.consumption_digest.is_some());

    // Wrong receipt ID fails cleanly without mutating sender claim.
    assert!(matches!(
        f.store.accept_handoff(
            project,
            ev5.project_revision,
            proposed.handoff_id,
            receiver.session.id,
            Id::new(),
            None,
        ),
        Err(Error::InvalidInput(_))
    ));
    assert_eq!(
        f.store.claim(project, sender_claim_id).unwrap().status,
        "active"
    );

    // Phase 2b: accept with matching receipt transfers claim and bumps fence.
    let fence_before = f.store.work_fence(project, work_id).unwrap();
    let (accepted, transfer, ev6) = f
        .store
        .accept_handoff(
            project,
            ev5.project_revision,
            proposed.handoff_id,
            receiver.session.id,
            receipt_id,
            None,
        )
        .unwrap();
    assert_eq!(accepted.status, PersonalHandoffStatus::Accepted);
    assert_eq!(transfer.from_session.status, "incomplete");
    let transferred = transfer.transferred_claim.unwrap();
    assert_eq!(transferred.session_id, receiver.session.id);
    assert_eq!(
        f.store.claim(project, sender_claim_id).unwrap().status,
        "released"
    );
    assert!(f.store.work_fence(project, work_id).unwrap() > fence_before);
    assert_eq!(
        f.store
            .incoming_handoff(project, receiver.session.id)
            .unwrap()
            .unwrap()
            .id,
        cp.id
    );

    // Rejection path: receiver checkpoints, proposes to charlie, charlie rejects -> receiver keeps claim.
    let (_cp2, ev7) = f
        .store
        .create_checkpoint(
            project,
            ev6.project_revision,
            receiver.session.id,
            checkpoint_draft("Try handoff to charlie"),
        )
        .unwrap();
    let (charlie, ev8) = f
        .store
        .start_session(
            project,
            ev7.project_revision,
            draft("W-HO", "charlie", false, None),
        )
        .unwrap();
    let (p2, ev9) = f
        .store
        .propose_handoff(
            project,
            ev8.project_revision,
            receiver.session.id,
            charlie.session.id,
        )
        .unwrap();
    let (rejected, _) = f
        .store
        .reject_handoff(
            project,
            ev9.project_revision,
            p2.handoff_id,
            charlie.session.id,
            "missing benchmark evidence",
        )
        .unwrap();
    assert_eq!(rejected.status, PersonalHandoffStatus::Rejected);
    assert_eq!(
        f.store.claim(project, transferred.id).unwrap().status,
        "active"
    );
    assert!(f.store.doctor().unwrap().ok);
}
