use awr_core::{Id, SessionDraft};
use awr_runtime::{
    DEFAULT_PERSONAL_STALE_DAYS, Runtime, StaleReviewConfig, StatusScope,
    action_status_with_stale_threshold, inspect_organization,
};
use awr_source::{Manifest, index_project};
use awr_store::Store;
use std::fs;
use std::path::PathBuf;

const HOUR_MS: i64 = 60 * 60 * 1000;
const DAY_MS: i64 = 24 * HOUR_MS;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("awr-stale-threshold-{}", Id::new()));
        fs::create_dir_all(root.join(".awr")).unwrap();
        fs::write(
            root.join("work.yaml"),
            "goals:\n- id: G1\n  title: Keep work fresh\n  status: active\n  summary: Maintain timely reviews across active personal tasks.\n  success_criteria:\n  - Stale items surface for explicit review without automatic release\nmilestones:\n- id: M1\n  title: First milestone\n  status: active\nwork_items:\n- id: W-ACTIVE\n  title: Active claimed task\n  status: ready\n  goal: G1\n  priority: P1\n  milestone: M1\n  acceptance: [Verified]\n  next_action: Finish implementation\n- id: W-DONE\n  title: Finished task\n  status: completed\n  goal: G1\n  acceptance: [Verified]\n",
        )
        .unwrap();
        fs::write(
            root.join(".awr/project.toml"),
            "[project]\nname='StaleTest'\ncontext_profile='minimal'\n[[sources]]\ndomain='ledger'\nrole='primary'\npath='work.yaml'\nadapter='yaml-ledger-v1'\n",
        )
        .unwrap();
        let mut store = Store::open(&root.join(".awr/state.db")).unwrap();
        let indexed =
            index_project(&mut store, &root, &Manifest::load(&root).unwrap(), false).unwrap();
        assert!(indexed.ok, "{indexed:?}");
        Self(root)
    }

    fn store(&self) -> Store {
        Store::open(&self.0.join(".awr/state.db")).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn personal_stale_threshold_6d23h_vs_7d01h_surfaces_review_without_releasing_claims() {
    assert_eq!(DEFAULT_PERSONAL_STALE_DAYS, 7);
    assert!(StaleReviewConfig::new(0).is_err());

    let fixture = Fixture::new();
    let mut store = fixture.store();
    let project = store.project_by_root(&fixture.0).unwrap();

    // Start an active session and acquire a real claim on W-ACTIVE.
    let started = {
        let mut rt = Runtime::attach(&mut store, project.id).unwrap();
        rt.start_session(
            project.project_revision,
            SessionDraft {
                agent_id: "agent-personal".into(),
                provider: "local".into(),
                model: "test-model".into(),
                work_item_key: Some("W-ACTIVE".into()),
                branch_id: None,
                claim: true,
                claim_ttl_ms: Some(30 * DAY_MS as u64),
            },
        )
        .unwrap()
    };
    let claim = started.0.claim.expect("expected active claim on W-ACTIVE");
    let baseline_ms = claim.acquired_at;
    let project_after_claim = store.project(project.id).unwrap();
    let rev_before = project_after_claim.project_revision;
    let works = store.work_items(project.id).unwrap();
    let readiness = store.ready_work(project.id, None, baseline_ms).unwrap();
    let organization = inspect_organization(
        &store,
        &project_after_claim,
        None,
        None,
        true,
        &works,
        &readiness,
    )
    .unwrap();

    // At 6d 23h after last activity: NOT stale under default 7-day threshold.
    let at_6d23h = baseline_ms + 6 * DAY_MS + 23 * HOUR_MS;
    let status_6d23h = action_status_with_stale_threshold(
        &store,
        &project_after_claim,
        &StatusScope::default(),
        &works,
        &readiness,
        &organization,
        None,
        DEFAULT_PERSONAL_STALE_DAYS,
        Some(at_6d23h),
    )
    .unwrap();
    assert_eq!(status_6d23h["stale_pending_review"]["stale_after_days"], 7);
    assert_eq!(status_6d23h["stale_pending_review"]["count"], 0);
    assert_eq!(
        status_6d23h["stale_pending_review"]["automatic_release"],
        false
    );
    assert_eq!(
        status_6d23h["stale_pending_review"]["automatic_abandon"],
        false
    );

    // At 7d 01h after last activity: surfaced as stale_pending_review!
    let at_7d01h = baseline_ms + 7 * DAY_MS + HOUR_MS;
    let status_7d01h = action_status_with_stale_threshold(
        &store,
        &project_after_claim,
        &StatusScope::default(),
        &works,
        &readiness,
        &organization,
        None,
        DEFAULT_PERSONAL_STALE_DAYS,
        Some(at_7d01h),
    )
    .unwrap();
    assert_eq!(status_7d01h["stale_pending_review"]["count"], 1);
    assert_eq!(
        status_7d01h["stale_pending_review"]["automatic_release"],
        false
    );
    let stale_items = status_7d01h["stale_pending_review"]["items"]
        .as_array()
        .unwrap();
    assert_eq!(stale_items.len(), 1);
    assert_eq!(stale_items[0]["key"], "W-ACTIVE");
    assert_eq!(stale_items[0]["active_claim_count"], 1);
    assert_eq!(stale_items[0]["automatic_release"], false);
    assert_eq!(
        status_7d01h["current"][0]["stale_pending_review"], true,
        "unexpected action status payload: {status_7d01h:#}"
    );

    // Custom threshold: 10 days -> NOT stale at 7d01h; 3 days -> stale at 6d23h!
    let status_10d = action_status_with_stale_threshold(
        &store,
        &project_after_claim,
        &StatusScope::default(),
        &works,
        &readiness,
        &organization,
        None,
        10,
        Some(at_7d01h),
    )
    .unwrap();
    assert_eq!(status_10d["stale_pending_review"]["stale_after_days"], 10);
    assert_eq!(status_10d["stale_pending_review"]["count"], 0);

    let status_3d = action_status_with_stale_threshold(
        &store,
        &project_after_claim,
        &StatusScope::default(),
        &works,
        &readiness,
        &organization,
        None,
        3,
        Some(at_6d23h),
    )
    .unwrap();
    assert_eq!(status_3d["stale_pending_review"]["stale_after_days"], 3);
    assert_eq!(status_3d["stale_pending_review"]["count"], 1);

    // Invalid threshold (0 days) fails cleanly.
    assert!(
        action_status_with_stale_threshold(
            &store,
            &project_after_claim,
            &StatusScope::default(),
            &works,
            &readiness,
            &organization,
            None,
            0,
            Some(at_7d01h),
        )
        .is_err()
    );

    // Assert ZERO mutation: project revision and active claim remain completely intact!
    let project_after_reads = store.project(project.id).unwrap();
    assert_eq!(project_after_reads.project_revision, rev_before);
    let readiness_after = store.ready_work(project.id, None, at_7d01h).unwrap();
    let active_work = readiness_after
        .ready
        .iter()
        .chain(&readiness_after.blocked)
        .find(|w| w.work.item.meta.external_key == "W-ACTIVE")
        .unwrap();
    assert_eq!(active_work.active_claims.len(), 1);
    assert_eq!(active_work.active_claims[0].id, claim.id);
    assert_eq!(active_work.active_claims[0].status, "active");
}
