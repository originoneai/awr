/**
 * Synthetic demonstration project for the Project map: 20 work items that cover every visual state (done, in progress with a
 * live claim, stalled, blocked, ready, waiting, draft, cancelled with a chain stuck behind it), two lanes, a cross-lane
 * dependency, sessions and health findings. It is built from catalog texts so the demo reads in the selected UI language,
 * has a fixed clock, and is a valid snapshot like any other. Demo mode and the tests use it; it never touches a project.
 */
(function (root) {
  'use strict';

  const commonJS = typeof module !== 'undefined' && module.exports;
  const snapshotLib = commonJS ? require('./snapshot.js') : root.AWR_PROJECT_MAP.snapshot;

  const GENERATED_AT = '2026-01-15T00:00:00Z';
  const GENERATED_MS = Date.parse(GENERATED_AT);
  const DAY = 86400000;
  const HOUR = 3600000;

  /** @returns {{snapshot: object, config: object}} */
  function buildDemo(t) {
    const node = (key, name, status, deps = [], o = {}) => ({
      key, id: `demo-id-${key}`, title: t(`map.demo.${name}`), status, ready: false, archived: false, milestone: o.milestone || null,
      priority: o.priority || null,
      goals: key.startsWith('DEMO-C-') || key.includes('/') || !o.milestone ? [] : (o.milestone === 'M2' ? ['DEMO-G-TWO'] : ['DEMO-G-ONE']),
      owner: o.owner || null,
      blocker: o.blockerText || (o.blocker ? t(`map.demo.${o.blocker}`) : null),
      next_action: o.next_action || null,
      waits: [],
      claims: o.claim ? [{ id: `claim-${key}`, agent_id: o.claim, session_id: `sess-${o.claim}`, acquired_at: GENERATED_MS - DAY, expires_at: GENERATED_MS + 3 * HOUR }] : [],
      diagnostics: (o.cancelled || []).map((k) => ({ code: 'dependency_not_completed', detail: 'required dependency has source status cancelled', work_item_key: k })),
      last_event_at: o.idle === undefined ? null : GENERATED_MS - Math.round(o.idle * DAY), _deps: deps,
    });
    const stuck = { cancelled: ['DEMO-A-011'] };
    // github-pr-snapshot-v1 identities and next_action/blocker strings mirror the adapter mapping.
    const pr = {
      draft: { next_action: 'Mark the pull request ready for review.' },
      waiting: { blockerText: 'Waiting for review.', next_action: 'Wait for review.' },
      changes: { next_action: 'Address the review feedback.' },
      approved: { blockerText: 'Approved; waiting for a maintainer to merge.', next_action: 'Wait for merge.' },
    };
    const nodes = [
      node('DEMO-A-001', 'a001', 'completed', [], { milestone: 'M1', priority: 'P2' }),
      node('DEMO-A-002', 'a002', 'completed', ['DEMO-A-001'], { milestone: 'M1', priority: 'P2' }),
      node('DEMO-A-003', 'a003', 'completed', ['DEMO-A-001'], { milestone: 'M2', priority: 'P2' }),
      node('DEMO-A-004', 'a004', 'in_progress', ['DEMO-A-002', 'DEMO-A-003'], { milestone: 'M1', priority: 'P1', owner: 'demo-agent-1', claim: 'demo-agent-1', idle: 1 }),
      node('DEMO-A-005', 'a005', 'planned', ['DEMO-A-004'], { milestone: 'M1', priority: 'P1' }),
      node('DEMO-A-006', 'a006', 'planned', ['DEMO-A-005'], { milestone: 'M2', priority: 'P2' }),
      node('DEMO-A-007', 'a007', 'planned', ['DEMO-A-003'], { milestone: 'M2', priority: 'P2' }),
      node('DEMO-A-008', 'a008', 'blocked', ['DEMO-A-003'], { milestone: 'M2', priority: 'P0', blocker: 'a008_blocker' }),
      node('DEMO-A-009', 'a009', 'in_progress', [], { milestone: 'M1', priority: 'P1', owner: 'demo-agent-2', idle: 20 }),
      node('DEMO-A-010', 'a010', 'draft'),
      node('DEMO-A-011', 'a011', 'cancelled', ['DEMO-A-001'], { milestone: 'M1', priority: 'P3' }),
      node('DEMO-A-012', 'a012', 'planned', ['DEMO-A-011', 'DEMO-A-002'], { milestone: 'M1', priority: 'P1', ...stuck }),
      node('DEMO-A-013', 'a013', 'planned', ['DEMO-A-012'], { milestone: 'M2', priority: 'P2', ...stuck }),
      node('DEMO-A-014', 'a014', 'planned', ['DEMO-A-013', 'DEMO-A-007'], { milestone: 'M2', priority: 'P2', ...stuck }),
      node('DEMO-B-001', 'b001', 'completed', [], { milestone: 'M1', priority: 'P2' }),
      node('DEMO-B-002', 'b002', 'in_progress', ['DEMO-B-001'], { milestone: 'M1', priority: 'P1', owner: 'demo-agent-3', claim: 'demo-agent-3', idle: 0.2 }),
      node('DEMO-B-003', 'b003', 'planned', ['DEMO-B-002', 'DEMO-A-002'], { milestone: 'M2', priority: 'P2' }),
      node('DEMO-B-004', 'b004', 'planned', [], { milestone: 'M2', priority: 'P3' }),
      node('DEMO-C-001', 'c001', 'planned'),
      node('DEMO-C-002', 'c002', 'completed'),
      node('example-org/widgets#101', 'pr_draft', 'draft', [], { ...pr.draft, owner: 'octocat', priority: 'P2' }),
      node('example-org/widgets#102', 'pr_waiting', 'blocked', [], { ...pr.waiting, owner: 'octocat', priority: 'P1' }),
      node('example-org/widgets#103', 'pr_changes', 'in_progress', [], { ...pr.changes, owner: 'octocat', priority: 'P1', idle: 0.5 }),
      node('example-org/widgets#104', 'pr_approved', 'blocked', [], { ...pr.approved, owner: 'octocat', priority: 'P0' }),
      node('example-org/widgets#105', 'pr_merged', 'completed', [], { owner: 'octocat', priority: 'P2' }),
      node('example-org/widgets#106', 'pr_cancelled', 'cancelled', [], { owner: 'octocat', priority: 'P3' }),
    ].sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0));
    const edges = nodes.flatMap((n) => n._deps.map((d) => ({ dependent: n.key, prerequisite: d, required: true })))
      .sort((a, b) => (a.dependent < b.dependent ? -1 : a.dependent > b.dependent ? 1 : a.prerequisite < b.prerequisite ? -1 : a.prerequisite > b.prerequisite ? 1 : 0));
    for (const n of nodes) delete n._deps;
    const sessions = [
      { id: 'sess-demo-agent-1', agent_id: 'demo-agent-1', work_key: 'DEMO-A-004', status: 'active', started_at: GENERATED_MS - DAY, last_event_at: GENERATED_MS - DAY, last_checkpoint_id: null },
      { id: 'sess-demo-agent-3', agent_id: 'demo-agent-3', work_key: 'DEMO-B-002', status: 'active', started_at: GENERATED_MS - Math.round(DAY / 2), last_event_at: GENERATED_MS - Math.round(DAY / 5), last_checkpoint_id: 'cp-1' },
    ];
    const findings = [
      { code: 'active_session', severity: 'info', object_kind: 'session', object_id: 'sess-demo-agent-1', message: 'Session is active' },
      { code: 'expired_claim', severity: 'warning', object_kind: 'claim', object_id: 'claim-old', message: 'Active claim expired' },
      { code: 'orphan_session', severity: 'error', object_kind: 'session', object_id: 'sess-old', message: 'Bound work item is terminal' },
    ];
    const content = {
      schema: snapshotLib.SCHEMA, version: snapshotLib.VERSION,
      project: { key: 'demo-project', name: t('map.demo.project'), id: 'demo-id', revision: 100 },
      basis: {
        work_graph: { graph_fingerprint: `sha256:${'0'.repeat(64)}`, node_count: nodes.length, edge_count: edges.length },
        nav: { protocol: 'awr-mainline-nav', schema_version: 1, freshness_basis: 'last_recorded_source_state' },
        milestones_resolved: ['M1', 'M2'], events: { through_revision: 100, count: 0, pages: 0, source: 'demo' },
        sessions: { count: sessions.length, truncated: false }, goals: { truncated: false },
      },
      nodes, edges,
      goals: [{ id: 'DEMO-G-ONE', title: t('map.demo.goal_one'), status: 'active' }, { id: 'DEMO-G-TWO', title: t('map.demo.goal_two'), status: 'active' }],
      sessions, doctor: { ok: false, findings },
      unavailable: snapshotLib.UNAVAILABLE.filter((u) => u.field !== 'node.goal' && u.field !== 'node.priority' && u.field !== 'node.milestone').map((u) => ({ field: u.field, reason: u.reason })),
    };
    const config = {
      version: 1, stale_days: 7, project_goal: t('map.demo.project_goal'),
      overview: {
        match_order: ['ALPHA', 'BETA', 'GITHUB'], default_lane: 'GAMMA',
        lanes: [
          { id: 'ALPHA', name: t('map.demo.lane_a'), tag: 'DEMO-A', color: '#3b82f6', key_regex: '^DEMO-A-' },
          { id: 'BETA', name: t('map.demo.lane_b'), tag: 'DEMO-B', color: '#8b5cf6', key_regex: '^DEMO-B-' },
          { id: 'GAMMA', name: t('map.demo.lane_c'), tag: 'DEMO-C', color: '#22a06b', key_regex: '^DEMO-C-' },
          { id: 'GITHUB', name: t('map.demo.lane_pr'), tag: 'PR', color: '#0ea5c6', key_regex: '^example-org/widgets#' },
        ],
      },
      mainline_panels: [{ lane: 'ALPHA' }, { lane: 'BETA', keep_done: true }, { lane: 'GITHUB' }],
      explore_lanes: [
        { goal: 'DEMO-G-ONE', name: t('map.demo.explore_one'), color: '#3b82f6', milestones: ['M1'] },
        { goal: 'DEMO-G-TWO', name: t('map.demo.explore_two'), color: '#8b5cf6', milestones: ['M2'] },
      ],
    };
    return { snapshot: snapshotLib.seal(content, GENERATED_AT), config };
  }

  /** Demo action card: the live viewer does not call the CLI in demonstration mode. */
  function workPrepare(key, t) {
    return {
      ok: false,
      command: `awr work prepare ${key} --response-view action`,
      error: { code: 'ContextIncomplete', message: 'resolve required context gaps before execution' },
      data: {
        version: 1,
        ok: false,
        work: { external_key: key },
        guidance: {
          when: t('map.prepare.demo_when'),
          basis: t('map.prepare.demo_basis'),
          next_action: t('map.prepare.demo_next'),
          recheck: t('map.prepare.demo_recheck'),
        },
        response_view: { version: 1, view: 'action' },
      },
    };
  }

  /** Demo assess card: the live viewer does not call the CLI in demonstration mode. */
  function workAssess(key) {
    return {
      ok: true,
      command: `awr work assess ${key}`,
      data: {
        version: 1,
        work: key,
        decision: {
          version: 1,
          mode: 'undetermined',
          reasons: [{ code: 'unresolved_dependencies', basis: 'source_projection', reference: key }],
          unknown_observations: ['single_outcome', 'bounded_scope'],
          reevaluation_signals: [],
          required_actions: ['preserve_identity_intent_scope_and_current_state', 'assess_unknown_management_facts'],
          completion_policy: 'unchanged_source_policy',
          execution_admission: 'not_granted_by_management_classification',
        },
        observation_basis: 'host_assertion_not_independently_verified',
        admission_gaps: ['goal_context_missing'],
        record_required: true,
        next_action: 'repair_required_context_before_execution',
      },
    };
  }

  /** Demo priority overlay: the live viewer does not call the CLI in demonstration mode. */
  function workShow(key) {
    return {
      ok: true,
      command: `awr work show ${key}`,
      data: { work: { external_key: key, priority: 'P1' } },
    };
  }

  /** Demo daily queues: the live viewer does not call the CLI in demonstration mode. */
  function statusAction(t) {
    const item = (key, name, next) => ({ key, title: t(`map.demo.${name}`), next_action: next, codes: [] });
    const current = [item('DEMO-A-004', 'a004', 'Prepare the selected work; continue only with its owned session or explicitly resume it')];
    const ready = [item('DEMO-B-004', 'b004', 'Prepare required context, then acquire an owned session before execution')];
    const waiting = [item('DEMO-A-005', 'a005', 'Continue the unfinished prerequisite; recheck its source state')];
    const blocked = [item('DEMO-A-008', 'a008', 'Inspect the cited current gap or selected completed work and its original evidence')];
    return {
      ok: true,
      command: 'awr status --view action',
      data: {
        view: 'action',
        schema_version: 1,
        current_total: 1,
        ready_count: 1,
        waiting_count: 1,
        blocked_count: 1,
        current,
        ready,
        waiting,
        blocked,
        omissions: { current: 0, ready: 0, waiting: 0, blocked: 0 },
        guidance: {
          when: 'Current work can be continued',
          basis: 'Source structure, dependencies and recorded claims',
          next_action: 'Prepare the selected work; continue only with its owned session or explicitly resume it',
          recheck: 'Source, ownership, wait or execution outcome changes',
        },
        count_basis: 'source status; queue buckets are navigation, not execution authorization or completion proof',
      },
    };
  }

  const api = { buildDemo, workPrepare, workAssess, workShow, statusAction, GENERATED_AT };
  if (commonJS) module.exports = api;
  else {
    root.AWR_PROJECT_MAP = root.AWR_PROJECT_MAP || {};
    root.AWR_PROJECT_MAP.demo = api;
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
