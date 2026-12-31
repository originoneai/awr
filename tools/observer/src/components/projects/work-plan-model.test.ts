import { deriveProjectOverview } from './project-overview-model';
import { describe, expect, it } from 'vitest';
import type { PlanningCandidatesData, TeamOverviewResponse } from '../../lib/types';
import { demoOverviewModelResponse } from '../../test-fixtures/overview-model';
import { myWorkInput } from '../../test-fixtures/workbench';
import type { ProjectListModel } from './project-list-model';
import { asWorkPlanFilter, deriveWorkPlan, WORK_PLAN_FILTERS } from './work-plan-model';

const NOW = Date.UTC(2026, 10, 19, 12, 0, 0);
const DAY = 86_400_000;

function makeOverview(overrides: Partial<TeamOverviewResponse> = {}): TeamOverviewResponse {
  return {
    ok: true,
    project: 'P-001',
    workstreams: [
      { id: 'WS-001', external_key: 'WS-001', title: '前端' },
      { id: 'WS-002', external_key: 'WS-002', title: '后端' },
      { id: 'WS-003', external_key: 'WS-003', title: '验证' },
    ],
    works: [
      { key: 'T-103', title: '订单页面联调', status: 'claimed', owner_person: '林悦', agent: null, next_step: '等接口第 3 版通过复核', detail_loaded: false, workstream_id: 'WS-001', contract_hash: 'c1' },
      { key: 'T-107', title: '订单列表分页', status: 'completed', owner_person: '林悦', agent: null, next_step: '没有下一步', detail_loaded: false, workstream_id: 'WS-001', contract_hash: 'c2' },
      { key: 'T-114', title: '错误提示文案', status: 'claimed', owner_person: '林悦', agent: null, next_step: '提交复核', detail_loaded: false, workstream_id: 'WS-001', contract_hash: 'c3' },
      { key: 'T-101', title: '订单查询接口', status: 'completed', owner_person: '陈宇', agent: null, next_step: '没有下一步', detail_loaded: false, workstream_id: 'WS-002', contract_hash: 'c4' },
      { key: 'T-102', title: '接口第 3 版：提交与错误反馈', status: 'claimed', owner_person: '陈宇', agent: null, next_step: '等许宁复核', detail_loaded: false, workstream_id: 'WS-002', contract_hash: 'c5' },
      { key: 'T-105', title: '登录异常处理', status: 'claimed', owner_person: '陈宇', agent: null, next_step: '周宁决定返工还是接受现状', detail_loaded: false, workstream_id: 'WS-002', contract_hash: 'c6' },
      { key: 'T-106', title: '业务验收', status: 'planned', owner_person: '许宁', agent: null, next_step: '等订单页面联调', detail_loaded: false, workstream_id: 'WS-003', contract_hash: 'c7' },
    ],
    coverage: {
      scope: { status: 'succeeded', enumerated: 7, truncated: false, next_cursor: null },
      streams: [
        { workstream_id: 'WS-001', status: 'succeeded', works_enumerated: 3, works_total: 3, truncated: false, next_cursor: null, read_at_unix_ms: NOW },
        { workstream_id: 'WS-002', status: 'succeeded', works_enumerated: 3, works_total: 3, truncated: false, next_cursor: null, read_at_unix_ms: NOW },
        { workstream_id: 'WS-003', status: 'succeeded', works_enumerated: 1, works_total: 1, truncated: false, next_cursor: null, read_at_unix_ms: NOW },
      ],
      works_enumerated: 7,
      works_total: 7,
      succeeded: 3,
      failed: 0,
      truncated: false,
    },
    freshness: {
      report_received: { status: 'not_measured' },
      authoritative: { status: 'measured', at_unix_ms: NOW },
      page_read: { status: 'measured', at_unix_ms: NOW },
    },
    ...overrides,
  };
}

function makeModel(overrides: Partial<ProjectListModel> = {}): ProjectListModel {
  const input = myWorkInput({
    options: {
      nowUnixMs: NOW,
      stalledAfterDays: 1,
      views: { me: { personId: 'M-002', projectId: 'P-001' } },
    },
    members: {
      coverage: 'complete',
      items: [
        { personId: 'M-001', displayName: '周宁' },
        { personId: 'M-002', displayName: '林悦' },
        { personId: 'M-003', displayName: '陈宇' },
        { personId: 'M-004', displayName: '许宁' },
      ],
    },
    tasks: {
      coverage: 'complete',
      items: [
        { id: 'T-103', title: '订单页面联调', projectId: 'P-001', ownerPersonId: 'M-002', agentName: 'Claude 桌面', agentActive: true, started: true, acceptance: [{ evidence: [] }], report: { completed: false, reportedAtUnixMs: NOW - 60_000 }, submittedResultAtUnixMs: null, integrated: false, externalWait: null, commitments: [] },
        { id: 'T-107', title: '订单列表分页', projectId: 'P-001', ownerPersonId: 'M-002', started: true, agentActive: false, acceptance: [{ evidence: [{ passed: true, current: true }] }], report: { completed: true, reportedAtUnixMs: NOW - 3 * DAY }, submittedResultAtUnixMs: NOW - 3 * DAY, verifiedAtUnixMs: NOW - 3 * DAY, integrated: true, externalWait: null, commitments: [] },
        { id: 'T-114', title: '错误提示文案', projectId: 'P-001', ownerPersonId: 'M-002', started: true, agentActive: false, acceptance: [{ evidence: [] }], report: { completed: true, reportedAtUnixMs: NOW - DAY }, submittedResultAtUnixMs: null, integrated: false, externalWait: null, commitments: [] },
        { id: 'T-101', title: '订单查询接口', projectId: 'P-001', ownerPersonId: 'M-003', started: true, agentActive: false, acceptance: [{ evidence: [{ passed: true, current: true }] }], report: { completed: true, reportedAtUnixMs: NOW - 5 * DAY }, submittedResultAtUnixMs: NOW - 5 * DAY, verifiedAtUnixMs: NOW - 5 * DAY, integrated: true, externalWait: null, commitments: [] },
        { id: 'T-102', title: '接口第 3 版：提交与错误反馈', projectId: 'P-001', ownerPersonId: 'M-003', started: true, agentActive: false, acceptance: [{ evidence: [{ passed: true, current: true }] }], report: { completed: false, reportedAtUnixMs: NOW - 2 * DAY }, submittedResultAtUnixMs: NOW - 2 * DAY, integrated: false, externalWait: null, commitments: [] },
        { id: 'T-105', title: '登录异常处理', projectId: 'P-001', ownerPersonId: 'M-003', started: true, agentActive: false, acceptance: [{ evidence: [{ passed: false, current: true }] }], report: { completed: false, reportedAtUnixMs: NOW - 2 * DAY }, submittedResultAtUnixMs: NOW - 2 * DAY, integrated: false, externalWait: null, commitments: [] },
        { id: 'T-106', title: '业务验收', projectId: 'P-001', ownerPersonId: 'M-004', started: false, agentActive: false, acceptance: [{ evidence: [] }], report: null, submittedResultAtUnixMs: null, integrated: false, externalWait: null, commitments: [] },
      ],
    },
    dependencies: {
      coverage: 'complete',
      items: [
        { id: 'D-1', consumerTaskId: 'T-103', providerTaskId: 'T-102', satisfied: false, sinceUnixMs: NOW - 2 * DAY },
        { id: 'D-2', consumerTaskId: 'T-106', providerTaskId: 'T-103', satisfied: false, sinceUnixMs: NOW - 2 * DAY },
      ],
    },
    reviewRounds: {
      coverage: 'complete',
      items: [
        { id: 'R-107', taskId: 'T-107', roundIndex: 1, current: true, state: 'approved', independent: true, authorPersonId: 'M-002', reviewerPersonId: 'M-004' },
        { id: 'R-101', taskId: 'T-101', roundIndex: 2, current: true, state: 'approved', independent: true, authorPersonId: 'M-003', reviewerPersonId: 'M-004' },
        { id: 'R-102', taskId: 'T-102', roundIndex: 1, current: true, state: 'open', independent: true, authorPersonId: 'M-003', reviewerPersonId: 'M-004', openedAtUnixMs: NOW - 2 * DAY },
        { id: 'R-105', taskId: 'T-105', roundIndex: 1, current: true, state: 'rejected', independent: true, authorPersonId: 'M-003', reviewerPersonId: 'M-004', openedAtUnixMs: NOW - 2 * DAY },
      ],
    },
    decisions: { coverage: 'complete', items: [] },
    handoffs: { coverage: 'complete', items: [] },
    approvals: {
      coverage: 'complete',
      items: [
        {
          id: 'plan:PC-001',
          kind: 'plan-approval',
          recipientPersonId: 'M-002',
          projectId: 'P-001',
          title: '“完善异常恢复”拆成了 4 件事',
          sinceUnixMs: NOW - 3 * 3_600_000,
        },
      ],
    },
    activity: { coverage: 'complete', items: [] },
  });
  const base = demoOverviewModelResponse(input) as unknown as ProjectListModel;
  return {
    ...base,
    project: 'P-001',
    input: {
      ...base.input,
      tasks: {
        ...base.input.tasks,
        items: (base.input.tasks.items ?? []).map((task) => ({ ...task, projectId: 'P-001' })),
      },
      approvals: {
        ...base.input.approvals,
        items: (base.input.approvals.items ?? []).map((approval) => ({ ...approval, projectId: 'P-001' })),
      },
    },
    ...overrides,
  };
}

function reviewPlanFixture() {
  const model = makeModel();
  const task = {
    ...model.input.tasks.items![0], workstreamId: 'WS-001', contractHash: 'c1',
    runtimeState: 'completed', phase: 'ready_for_review', integrated: true,
    executionHealth: {
      state: 'completed', reason: 'recorded_completion', needs_attention: false,
      wait_review_due: false, wait_since_unix_ms: null,
    },
  };
  const round = {
    taskId: task.id, current: true, roundIndex: 2, state: 'approved',
    reviewerRole: 'simulated_member_reviewer' as const,
  };
  model.input.tasks = { coverage: 'complete', items: [task] };
  model.input.dependencies = { coverage: 'complete', items: [] };
  model.input.reviewRounds = { coverage: 'complete', items: [round] };
  model.input.activity = { coverage: 'partial', reason: 'permission-restricted', items: [] };
  model.freshness.authoritative = { status: 'not_measured' };
  const work = { ...makeOverview().works[0], status: 'completed', next_step: 'Queue the next review' };
  const overview = makeOverview({ works: [work] });
  const plan = (grouped = true) => deriveWorkPlan({ projectKey: 'P-001', overview: grouped ? overview : undefined, model });
  return { model, task, work, overview, round, plan };
}

function pickupPlanFixture() {
  const model = makeModel();
  const overview = makeOverview();
  overview.workstreams = overview.workstreams.slice(0, 1);
  overview.works = overview.works.slice(0, 3);
  overview.coverage.scope.enumerated = 1;
  overview.coverage.streams = overview.coverage.streams.slice(0, 1);
  overview.coverage.succeeded = 1;
  overview.coverage.works_enumerated = overview.coverage.works_total = 3;
  overview.freshness.authoritative = {
    status: 'measured', coordinator_epoch: 'epoch', source_snapshot_id: 'scope', project_revision: '8',
  };
  model.input.options.views = { me: { projectId: model.project, personId: 'M-004' } };
  model.input.activity = { coverage: 'partial', reason: 'permission-restricted', items: [] };
  model.coverage.activity = { status: 'partial', reason: 'permission-restricted', missing: [] };
  model.freshness.authoritative = { status: 'not_measured' };
  model.input.dependencies = { coverage: 'complete', items: [] };
  model.input.reviewRounds = { coverage: 'complete', items: [] };
  const reports = ['not_reported_by_client', 'client_capability_unknown', 'no_session']
    .map(reason => ({ value: null, reason }));
  const tasks = overview.works.map((work, index) => {
    const started = index < 2;
    const owner = model.input.members.items![index + 1];
    const runtimeState = started ? 'claimed' : null;
    Object.assign(work, {
      status: runtimeState ?? 'unknown', owner_person: owner.displayName, next_step: null,
      observation_summary: {
        version: 1, owner: { value: { person_id: owner.personId, display_name: owner.displayName }, reason: null },
        runtime: { value: runtimeState, reason: started ? null : 'no_runtime' },
        execution: { value: started ? { session_state: 'active' } : null, reason: started ? null : 'no_session' },
        report: reports[index],
        outcome: { value: null, reason: 'no_reported_outcome' },
        completion: { value: null, reason: 'no_completion' },
      },
    });
    return {
      ...model.input.tasks.items!.at(-1)!, id: work.key, title: work.title, ownerPersonId: owner.personId,
      workstreamId: work.workstream_id, contractHash: work.contract_hash, definitionState: 'enabled',
      started, runtimeState, agentActive: started, report: null,
      executionHealth: started ? {
        state: 'unknown', reason: 'awaiting_progress_report', needs_attention: false,
        wait_review_due: false, wait_since_unix_ms: null,
      } : undefined,
    };
  });
  model.input.tasks = { coverage: 'complete', items: tasks };
  const plan = () => deriveWorkPlan({ projectKey: model.project, overview, model, activeFilter: 'open' });
  return { model, overview, task: tasks[0], work: overview.works[0], report: reports[0], plan };
}

function unassignedPlanFixture() {
  const model = makeModel();
  const overview = makeOverview();
  const task = model.input.tasks.items!.at(-1)!;
  const work = overview.works.at(-1)!;
  const owner = { value: null, reason: 'unassigned' };
  Object.assign(work, { owner_person: null, observation_summary: { version: 1, owner } });
  Object.assign(task, { ownerPersonId: null, workstreamId: work.workstream_id, contractHash: work.contract_hash });
  const plane = { status: 'measured' as const, source_snapshot_id: 'current', coordinator_epoch: 'epoch', project_revision: '8' };
  model.freshness.authoritative = { ...plane };
  overview.freshness.authoritative = { ...plane };
  model.input.options.views = { me: { projectId: model.project, personId: 'M-002' } };
  const row = () => deriveWorkPlan({ projectKey: model.project, model, overview }).allTasks.at(-1)!;
  return { model, overview, task, work, owner, row };
}

function structuredWaitFixture(phase = 'waiting_dependency') {
  const fixture = reviewPlanFixture();
  const { task, work, overview, round } = fixture;
  task.phase = phase;
  task.runtimeState = work.status = 'claimed';
  task.integrated = false;
  const report = { completed: false, reportedAtUnixMs: NOW - 100, nextAction: 'Check the proposed refund policy' };
  task.report = report;
  Object.assign(task.executionHealth, { state: 'waiting', reason: 'structured_wait', wait_since_unix_ms: NOW - 120 });
  Object.assign(round, { id: 'refund-review', decidedAtUnixMs: NOW - 50 });
  overview.freshness.authoritative = {
    status: 'measured', coordinator_epoch: 'epoch', project_revision: '18', source_snapshot_id: 'scope',
  };
  const summary = {
    version: 1,
    runtime: { value: work.status, as_of_unix_ms: NOW },
    phase: { value: task.phase },
    report: { value: { contract_matches_current: true, stale: false }, as_of_unix_ms: report.reportedAtUnixMs },
    next_action: { value: report.nextAction },
  };
  Object.assign(work, { observation_summary: summary });
  return { ...fixture, summary, report };
}

function makePlanningCandidates(): PlanningCandidatesData {
  return {
    items: [
      {
        candidate_id: 'PC-001',
        state: 'drafting',
        draft_revision: 1,
        author: { display_name: '陈宇的 Agent' },
        updated_at_unix_ms: Date.UTC(2026, 10, 19, 9, 10, 0),
        baseline: { matches_current: true },
        current_diff: {
          counts: { added: 4, removed: 0, changed: 0, unchanged: 0 },
          items: [
            { work_id: 'PW-001', title: '网络中断后恢复未提交的表单', kind: 'added' },
            { work_id: 'PW-002', title: '提交超时后的自动重试', kind: 'added' },
            { work_id: 'PW-003', title: '重试几次由谁来定', kind: 'added' },
            { work_id: 'PW-004', title: '异常恢复的验收场景', kind: 'added' },
          ],
        },
        approval: { value: null, reason: 'not_approved' },
        publication: { value: null, reason: 'not_published' },
        activation: { value: null, reason: 'not_activated' },
        rejection: { value: null, reason: 'not_rejected' },
      },
    ],
    total: 1,
    next_cursor: null,
    as_of: { at_unix_ms: NOW },
  };
}

describe('deriveWorkPlan', () => {
  it.each(['integrating', 'blocked'])('shows a current rejection over prior approval during %s', (phase) => {
    const { model, task, work, plan } = reviewPlanFixture();
    work.status = 'unclaimed';
    Object.assign(task, {
      runtimeState: 'unclaimed', started: false, integrated: false, integrationRejected: true, phase,
      report: { completed: false, reportedAtUnixMs: NOW - 100, nextAction: 'Wait for review' },
    });
    Object.assign(task.executionHealth, phase === 'blocked'
      ? { state: 'waiting', reason: 'structured_wait' }
      : { state: 'progressing', reason: 'recent_progress_report' });
    const row = () => plan().allTasks[0];
    expect(row()).toMatchObject({
      status: 'waiting', outcome: 'integration-rejected', highlighted: true, nextStep: null, awaitingProgress: false,
    });
    expect(plan().filters.open.items).toHaveLength(1);
    expect(plan().filters.done.count).toBe(0);
    work.status = 'completed';
    expect(row().outcome).toBeNull();
    work.status = 'unclaimed';
    const integration = { current_binding: true, state: 'confirmed' };
    Object.assign(work, { observation_summary: { outcome: { value: { integration } } } });
    expect(row().outcome).toBeNull();
    integration.state = 'rejected';
    expect(row().outcome).toBe('integration-rejected');
    work.contract_hash = 'other';
    expect(row().outcome).toBeNull();
    work.contract_hash = 'c1';
    model.freshness.authoritative.status = 'stale';
    expect(row().outcome).toBeNull();
    model.freshness.authoritative.status = 'measured';
    Object.assign(task.executionHealth, { state: 'recovery', needs_attention: true });
    expect(row()).toMatchObject({ outcome: null, attention: 'recovery' });
    task.runtimeState = work.status = 'completed';
    Object.assign(task.executionHealth, { state: 'completed', reason: 'recorded_completion' });
    expect(row().outcome).toBe('recorded');
    Object.assign(task, { completionVerified: true });
    expect(row()).toMatchObject({ status: 'verified', outcome: null });
  });

  it.each([true, false])('keeps group counts for a recorded simulated completion (grouped: %s)', (grouped) => {
    const { plan, task } = reviewPlanFixture();
    Object.assign(task, { simulatedCompletion: true, phase: 'waiting_dependency', report: { completed: false } });
    const result = plan(grouped);
    expect(result.allTasks[0]).toMatchObject({ status: 'claimed', outcome: 'recorded', nextStep: null, attention: null });
    expect(result.visibleGroups[0].counts).toEqual({ reported: 1, verified: 0, notStarted: 0, inProgress: 0 });
    expect(result.filters.claimed.items).toHaveLength(1);
    expect(result.filters.done.items).toEqual([]);
  });

  it.each([true, false])('shows a recorded completion without changing verification or counts (grouped: %s)', (grouped) => {
    const { plan, task } = reviewPlanFixture();
    const result = plan(grouped);
    expect(result.allTasks[0]).toMatchObject({ status: 'unknown', outcome: 'recorded', nextStep: null, attention: null });
    expect(result.filters.done.items).toEqual([]);
    expect(result.visibleGroups[0].counts).toBeNull();
    expect(result.derived?.tasks[0].verification.independentReviewApproved).not.toBe(true);
    Object.assign(task, { completionVerified: true });
    expect(plan(grouped).allTasks[0]).toMatchObject({ status: 'verified', outcome: null, nextStep: null });
  });

  it('requires a current runtime fact in the same scope and keeps conflicting review outcomes', () => {
    const { model, task, work, round, plan } = reviewPlanFixture();
    model.ordering = 'incomparable';
    expect(plan().allTasks[0].outcome).toBeNull();
    delete model.ordering;
    for (const status of ['failed', 'stale'] as const) {
      model.freshness.authoritative.status = status;
      expect(plan().allTasks[0].outcome).toBeNull();
    }
    model.freshness.authoritative.status = 'measured';
    work.contract_hash = 'old';
    expect(plan().allTasks[0].outcome).toBeNull();
    work.contract_hash = 'c1';
    for (const state of ['open', 'rejected', 'invalidated']) {
      round.state = state;
      expect(plan().allTasks[0].outcome).toBeNull();
    }
    model.input.reviewRounds = { coverage: 'complete', items: [] };
    expect(plan().allTasks[0].outcome).toBe('recorded');
    task.runtimeState = 'claimed';
    expect(plan().allTasks[0].outcome).toBeNull();
  });

  it('retires a review instruction only with an unambiguous current approval and preserves other waits', () => {
    const { model, task, work, round, plan } = reviewPlanFixture();
    task.runtimeState = work.status = 'claimed';
    task.integrated = false;
    Object.assign(task.executionHealth, { state: 'waiting', reason: 'reported_ready', needs_attention: true, wait_review_due: true });
    const older = { ...round, roundIndex: 1, state: 'rejected' };
    model.input.reviewRounds = { coverage: 'complete', items: [round, older] };
    expect(plan().allTasks[0]).toMatchObject({ outcome: 'approved', nextStep: null, attention: null });
    task.executionHealth.reason = 'structured_wait';
    expect(plan().allTasks[0]).toMatchObject({ outcome: 'approved', nextStep: null, attention: null });
    task.executionHealth.reason = 'reported_ready';
    expect(plan().filters.done.items).toEqual([]);

    const later = { ...round, roundIndex: 3, state: 'open' };
    for (const rounds of [[round, later], [round, { ...later, roundIndex: 2 }], [round, { ...later, current: null }], [{ ...round, current: false }]]) {
      model.input.reviewRounds = { coverage: 'complete', items: rounds };
      expect(plan().allTasks[0]).toMatchObject({ outcome: null, nextStep: work.next_step, attention: 'reported_ready' });
    }
    model.input.reviewRounds = { coverage: 'partial', items: [round], reason: 'truncated' };
    expect(plan().allTasks[0].outcome).toBeNull();
    model.input.reviewRounds = { coverage: 'complete', items: [round] };
    task.phase = 'waiting_dependency';
    task.executionHealth.reason = 'structured_wait';
    expect(plan().allTasks[0].outcome).toBeNull();
    task.executionHealth.reason = 'reported_dependency';
    work.next_step = 'Wait for inventory';
    expect(plan().allTasks[0]).toMatchObject({ outcome: null, nextStep: work.next_step, attention: 'dependency_due' });
  });

  it('uses a disclosed same-task owner when the grouped read has no record, without overriding denial or removal', () => {
    const { model, task, work, plan } = reviewPlanFixture();
    model.input.members = { coverage: 'unread', reason: 'permission-restricted' };
    Object.assign(task, { ownerLabel: { id: 'M-002', displayName: 'Jamie' } });
    const owner = { value: null, reason: 'not_recorded' };
    Object.assign(work, { owner_person: null, observation_summary: { owner } });
    expect(plan().allTasks[0]).toMatchObject({ ownerId: 'M-002', ownerName: 'Jamie' });
    work.contract_hash = 'old';
    expect(plan().allTasks[0].ownerName).toBeNull();
    work.contract_hash = 'c1';
    for (const reason of ['unassigned', 'permission_restricted', 'unknown']) {
      owner.reason = reason;
      expect(plan().allTasks[0]).toMatchObject({ ownerId: null, ownerName: null });
    }
  });

  it('distinguishes an explicit current unassignment from an absent or withheld owner', () => {
    const { owner, row, work } = unassignedPlanFixture();
    expect(row()).toMatchObject({ ownerId: null, ownerName: null, ownerUnassigned: true });
    for (const reason of ['not_recorded', 'permission_restricted', 'unknown']) {
      owner.reason = reason;
      expect(row().ownerUnassigned).toBe(false);
    }
    Object.assign(work, { observation_summary: { version: 1 } });
    expect(row().ownerUnassigned).toBe(false);
  });

  it.each<[string, (fixture: ReturnType<typeof unassignedPlanFixture>) => void]>([
    ['missing model owner', ({ task }) => { delete task.ownerPersonId; }],
    ['recorded owner', ({ task }) => { task.ownerPersonId = 'M-002'; }],
    ['conflicting runtime', ({ task }) => { task.runtimeState = 'claimed'; }],
    ['duplicate work', ({ overview, work }) => { overview.works.push({ ...work }); }],
    ['other contract', ({ work }) => { work.contract_hash = 'previous'; }],
    ['missing stream', ({ task }) => { delete task.workstreamId; }],
    ['other viewer', ({ overview }) => { overview.identity = { actor_id: 'viewer', role: 'member', person_id: 'M-003' }; }],
    ['other revision', ({ model }) => { model.freshness.authoritative.project_revision = '9'; }],
    ['other snapshot', ({ overview }) => { overview.freshness.authoritative.source_snapshot_id = 'previous'; }],
    ['stale list', ({ overview }) => { overview.freshness.authoritative.status = 'stale'; }],
    ['unmeasured model', ({ model }) => { model.freshness.authoritative = { status: 'not_measured' }; }],
    ['restricted tasks', ({ model }) => { model.input.tasks = { coverage: 'unread', reason: 'permission-restricted' }; }],
    ['partial scope', ({ overview }) => { overview.coverage.scope.truncated = true; }],
    ['historical owner', ({ work }) => { Object.assign(work, { historical_responsibility: { provenance: 'historical', name: 'Taylor' } }); }],
    ['archived task', ({ task }) => { task.definitionState = 'archived'; }],
    ['malformed unassignment', ({ owner }) => { Object.assign(owner, { value: { person_id: 'M-002' } }); }],
  ])('does not assert an unassignment with %s', (_reason, change) => {
    const fixture = unassignedPlanFixture();
    change(fixture);
    expect(fixture.row().ownerUnassigned).toBe(false);
  });

  it('withholds stale grouped owner names after unassignment or a narrowed task read', () => {
    const { model, task, work, plan } = reviewPlanFixture();
    Object.assign(work, { observation_summary: { owner: { value: { person_id: 'M-002', display_name: 'Jamie' } } } });
    Object.assign(task, { ownerPersonId: null });
    expect(plan().allTasks[0]).toMatchObject({ ownerId: null, ownerName: null });
    model.input.tasks = { coverage: 'unread', reason: 'permission-restricted' };
    expect(plan().allTasks[0]).toMatchObject({ ownerId: null, ownerName: null });
  });

  it('keeps the current report with its status while independent reads refresh', () => {
    const { model, task, work, overview, plan } = reviewPlanFixture();
    model.input.reviewRounds = { coverage: 'complete', items: [] };
    task.runtimeState = work.status = 'claimed';
    task.integrated = false;
    task.phase = 'implementing';
    Object.assign(task.executionHealth, { state: 'progressing', reason: 'recent_progress_report' });
    work.next_step = 'Wait for the price list';
    Object.assign(work, { observation_summary: { version: 1 } });
    const report = { completed: false, reportedAtUnixMs: NOW - 1_000, nextAction: 'Check the invoice total' };
    task.report = report;
    const row = () => plan().allTasks[0];
    expect(row()).toMatchObject({ status: 'running', nextStep: report.nextAction });
    expect(plan(false).allTasks[0].nextStep).toBe(report.nextAction);

    // No replacement instruction must not resurrect a wait, even with limited activity access.
    task.report = { completed: false, reportedAtUnixMs: NOW };
    expect(row().nextStep).toBeNull();
    task.report = null;
    expect(row().nextStep).toBeNull();
    task.report = report;
    task.phase = 'waiting_dependency';
    Object.assign(task.executionHealth, { state: 'waiting', reason: 'structured_wait' });
    const measurement = { status: 'measured' as const, coordinator_epoch: 'epoch', source_snapshot_id: 'scope' };
    model.freshness.authoritative = { ...measurement, project_revision: '17' };
    overview.freshness.authoritative = { ...measurement, project_revision: '18' };
    expect(row()).toMatchObject({ status: 'unknown', nextStep: null, agentActive: null });
    report.nextAction = 'Wait for the delivery date';
    model.freshness.authoritative.project_revision = '18';
    expect(row()).toMatchObject({ status: 'waiting', nextStep: report.nextAction });
    overview.freshness.authoritative.source_snapshot_id = 'other';
    expect(row()).toMatchObject({ status: 'unknown', nextStep: null });
  });

  it('uses a legacy action only when the old format omits the field', () => {
    const { model, task, work, overview, plan } = reviewPlanFixture();
    model.input.reviewRounds = { coverage: 'complete', items: [] };
    task.runtimeState = work.status = 'claimed';
    expect(plan().allTasks[0].nextStep).toBe(work.next_step);
    task.report = { stale: true };
    expect(plan().allTasks[0].nextStep).toBeNull();
    task.report = { nextAction: null };
    expect(plan().allTasks[0].nextStep).toBeNull();
    task.report = null;
    expect(plan().allTasks[0].nextStep).toBeNull();
    task.report = { nextAction: 'Review the mockup' };
    work.workstream_id = 'WS-002';
    expect(plan().allTasks[0]).toMatchObject({ status: 'unknown', nextStep: null });
    overview.project = 'P-002';
    expect(plan().allTasks[0]).toMatchObject({ workstreamId: '__ungrouped__', nextStep: task.report.nextAction });
  });

  it('does not carry next steps across stale, restricted or mismatched reads', () => {
    const { model, task, work, plan } = reviewPlanFixture();
    task.runtimeState = work.status = 'claimed';
    model.input.reviewRounds = { coverage: 'complete', items: [] };
    task.report = { nextAction: 'Compare the invoices' };
    work.next_step = 'Wait for a quote';
    const next = () => plan().allTasks[0].nextStep;
    model.ordering = 'incomparable';
    expect(next()).toBeNull();
    delete model.ordering;
    model.freshness.authoritative.status = 'failed';
    expect(next()).toBeNull();
    model.freshness.authoritative.status = 'not_measured';
    work.contract_hash = 'other';
    expect(next()).toBeNull();
    work.contract_hash = 'c1';
    model.input.tasks = { coverage: 'partial', reason: 'permission-restricted', items: [task] };
    expect(next()).toBeNull();
    model.input.tasks = { coverage: 'unread', reason: 'permission-restricted' };
    expect(next()).toBeNull();
  });

  it('keeps active handoff instructions unless a later review superseded the report', () => {
    const { model, task, work, round, plan } = reviewPlanFixture();
    task.runtimeState = work.status = 'claimed';
    task.integrated = false;
    Object.assign(task.executionHealth, { state: 'waiting', reason: 'reported_ready' });
    model.input.activity = { coverage: 'complete', items: [] };
    model.freshness.authoritative = { status: 'measured', at_unix_ms: NOW };
    const nextAction = 'Arrange the rollout with support';
    task.report = { completed: false, nextAction, reportedAtUnixMs: NOW - 100 };
    for (const decidedAtUnixMs of [null, NOW - 200, NOW - 100, NOW + 1]) {
      Object.assign(round, { decidedAtUnixMs });
      expect(plan().allTasks[0]).toMatchObject({ outcome: 'approved', nextStep: nextAction });
    }
    Object.assign(round, { decidedAtUnixMs: NOW - 50 });
    expect(plan().allTasks[0]).toMatchObject({ outcome: 'approved', nextStep: null });
    Object.assign(task.report, { stale: true, reportedAtUnixMs: NOW });
    expect(plan().allTasks[0].nextStep).toBeNull();
  });

  it('counts a reviewed handoff consistently without promoting it to a completed delivery', () => {
    const { model, overview, task, round, plan } = structuredWaitFixture('ready_for_review');
    Object.assign(task, { integrated: undefined, submittedResultAtUnixMs: undefined });
    model.input.reviewRounds = { coverage: 'complete', items: [{ ...round, current: false, roundIndex: 1 }, round] };
    for (const reviewerRole of ['simulated_member_reviewer', 'independent_reviewer']) {
      Object.assign(round, { reviewerRole });
      const summary = deriveProjectOverview({ projectKey: model.project, overview, model });
      const stream = summary.workstreams[0];
      expect(stream.tasks[0]).toMatchObject({ status: 'unknown', unknownReasons: ['verification-incomplete'] });
      expect(stream.counts).toEqual({ verified: 0, reported: 0, inProgress: 1, notStarted: 0 });
      expect(stream.counts).toEqual(plan().visibleGroups[0].counts);
      expect(summary.deliverability.status).not.toBe('ready');
    }
  });

  it('withholds an approval when grouped delivery facts disagree or the read is cut short', () => {
    const { model, overview, work, plan } = structuredWaitFixture('ready_for_review');
    const summary = () => deriveProjectOverview({ projectKey: model.project, overview, model }).workstreams[0];
    overview.coverage.truncated = true;
    expect(summary().counts).toBeNull();
    expect(plan().visibleGroups[0].counts).toBeNull();
    overview.coverage.truncated = false;
    overview.coverage.scope.truncated = true;
    expect(summary().counts).toBeNull();
    expect(plan().visibleGroups[0].counts).toBeNull();
    overview.coverage.scope.truncated = false;
    work.status = 'completed';
    expect(summary().counts).toBeNull();
    expect(plan().allTasks[0].outcome).toBeNull();
    work.status = 'claimed';
    const integration = { current_binding: true, state: 'rejected' };
    Object.assign(work, { observation_summary: { outcome: { value: { integration } } } });
    expect(summary().counts).toBeNull();
    expect(plan().allTasks[0].outcome).toBeNull();
    // A proven newer read supersedes the grouped outcome.
    model.freshness.authoritative = { ...overview.freshness.authoritative, project_revision: '19' };
    expect(summary().counts).toMatchObject({ inProgress: 1 });
    expect(plan().allTasks[0].outcome).toBe('approved');
  });

  it('does not resolve incomplete work from an old, ambiguous or unrelated approval', () => {
    const { model, overview, task, work, round, plan } = structuredWaitFixture('ready_for_review');
    const counts = () => deriveProjectOverview({ projectKey: model.project, overview, model }).workstreams[0].counts;
    work.contract_hash = 'previous';
    expect(counts()).toBeNull();
    work.contract_hash = task.contractHash;
    task.workstreamId = 'other';
    expect(counts()).toBeNull();
    task.workstreamId = work.workstream_id;
    task.executionHealth.state = 'recovery';
    expect(counts()).toBeNull();
    task.executionHealth.state = 'waiting';
    model.freshness.authoritative.status = 'stale';
    expect(counts()).toBeNull();
    model.freshness.authoritative.status = 'not_measured';
    model.input.reviewRounds = { coverage: 'complete', items: [round, { ...round }] };
    expect(counts()).toBeNull();
    model.input.reviewRounds = { coverage: 'unread', reason: 'permission-restricted' };
    // Without a readable review, only the reported wait is known.
    expect(plan().allTasks[0].outcome).toBeNull();
    expect(counts()).toEqual({ verified: 0, reported: 0, inProgress: 1, notStarted: 0 });
  });

  it.each(['reported_ready', 'structured_wait'])('orders an approved handoff with restricted activity (%s)', (reason) => {
    const { plan, task, summary, report } = structuredWaitFixture('ready_for_review');
    task.executionHealth.reason = reason;
    expect(plan().allTasks[0]).toMatchObject({ outcome: 'approved', nextStep: null });
    report.nextAction = summary.next_action.value = 'Arrange delivery with the service desk';
    for (const receivedAt of [NOW - 50, NOW - 10]) {
      report.reportedAtUnixMs = summary.report.as_of_unix_ms = receivedAt;
      expect(plan().allTasks[0]).toMatchObject({ outcome: 'approved', nextStep: report.nextAction });
    }
  });

  it.each([false, true])('shows a simulated review without claiming completion (stale: %s)', (stale) => {
    const { task, model, summary, report, plan } = structuredWaitFixture('reviewing');
    Object.assign(report, { stale });
    summary.report.value.stale = stale;
    Object.assign(task.executionHealth, { needs_attention: true, wait_review_due: true });
    for (const restricted of [true, false]) {
      if (!restricted) {
        model.input.activity = { coverage: 'complete', items: [] };
        model.freshness.authoritative = { status: 'measured', at_unix_ms: NOW };
      }
      const result = plan();
      expect(result.allTasks[0]).toMatchObject({
        outcome: 'approved', simulatedReview: true, attention: null, nextStep: null,
      });
      expect(result.filters.open.count).toBe(1);
      expect(result.filters.done.count).toBe(0);
      expect(result.visibleGroups[0].counts).toMatchObject({ inProgress: 1, verified: 0, reported: 0 });
      expect(result.coverage.hasUnknownStatus).toBe(false);
      expect(result.filters.claimed.items).toEqual([]);
      expect(result.derived?.tasks[0].verification.independentReviewApproved).not.toBe(true);
    }
  });

  it.each(['approved', 'rejected'])('keeps the %s decision apart from the reviewer’s own progress', (state) => {
    const { plan, task, round, summary, report } = structuredWaitFixture('reviewing');
    Object.assign(round, { state, reviewerActorId: 'reviewer' });
    Object.assign(task, { lastCheckpointAtUnixMs: NOW - 100 });
    Object.assign(summary.report.value, { origin: { actor_id: 'reviewer' } });
    report.reportedAtUnixMs = summary.report.as_of_unix_ms = NOW - 10;
    report.nextAction = 'Check the other submissions';
    const row = () => plan().allTasks[0];
    expect(row()).toMatchObject({ nextStep: null, attention: null, simulatedReview: true });
    if (state === 'approved') expect(row().outcome).toBe('approved');
    else expect(row().status).toBe('returned');
    Object.assign(summary.report.value, { origin: { actor_id: 'author' } });
    Object.assign(task, { lastCheckpointAtUnixMs: report.reportedAtUnixMs });
    report.nextAction = 'Arrange shipping';
    expect(row().nextStep).toBe(report.nextAction);
  });

  it.each(['ready_for_review', 'reviewing'])('retires only the superseded submission after a return (%s)', (phase) => {
    const { task, round, summary, report, plan } = structuredWaitFixture(phase);
    round.state = 'rejected';
    Object.assign(task.executionHealth, { needs_attention: true, wait_review_due: true });
    const row = () => plan().allTasks[0];
    expect(row()).toMatchObject({
      status: 'returned', highlighted: true, outcome: null, nextStep: null, attention: null,
    });
    Object.assign(task.executionHealth, { wait_since_unix_ms: NOW - 25 });
    expect(row().attention).toBe('wait_review_due');
    Object.assign(task.executionHealth, { needs_attention: false, wait_review_due: false });
    report.reportedAtUnixMs = summary.report.as_of_unix_ms = NOW - 50;
    report.nextAction = 'Check the revised export';
    expect(row().nextStep).toBe(report.nextAction);
    task.phase = summary.phase.value = 'reworking';
    expect(row().nextStep).toBe(report.nextAction);
  });

  it('withholds a return when the latest round is restricted or ambiguous', () => {
    const { model, round, report, plan } = structuredWaitFixture('reviewing');
    round.state = 'rejected';
    model.input.reviewRounds = { coverage: 'partial', reason: 'permission-restricted', items: [round] };
    const inspect = () => expect(plan().allTasks[0]).toMatchObject({
      status: 'unknown', highlighted: false, outcome: null, nextStep: report.nextAction,
    });
    inspect();
    for (const later of [{ ...round }, { ...round, current: false, roundIndex: 3 }]) {
      model.input.reviewRounds = { coverage: 'complete', items: [round, later] };
      inspect();
    }
  });

  it('does not resurrect a superseded review or erase a later handoff', () => {
    const { model, task, round, report, summary, plan } = structuredWaitFixture('reviewing');
    const row = () => plan().allTasks[0];
    for (const later of [
      { current: false }, { current: null }, { state: 'invalidated' }, { state: 'open' }, { roundIndex: 2 },
    ]) {
      model.input.reviewRounds = { coverage: 'complete', items: [round, { ...round, roundIndex: 3, ...later }] };
      expect(row()).toMatchObject({ outcome: null, nextStep: report.nextAction });
    }
    model.input.reviewRounds = { coverage: 'complete', items: [round] };
    task.phase = summary.phase.value = 'reworking';
    Object.assign(task.executionHealth, { state: 'progressing', reason: 'recent_progress_report' });
    report.reportedAtUnixMs = summary.report.as_of_unix_ms = NOW - 10;
    expect(row().nextStep).toBe(report.nextAction);
  });

  it.each(['new wait', 'decision', 'dependency', 'external'])('preserves a separate %s after approval', (kind) => {
    const { task, plan, model, summary, report } = structuredWaitFixture('ready_for_review');
    Object.assign(task.executionHealth, { needs_attention: true, wait_review_due: true });
    if (kind === 'new wait') Object.assign(task.executionHealth, { wait_since_unix_ms: NOW - 20 });
    if (kind === 'decision') model.input.decisions = { coverage: 'complete', items: [
      { taskId: task.id, state: 'open', current: true },
    ] };
    if (kind === 'dependency') model.input.dependencies = { coverage: 'complete', items: [
      { consumerTaskId: task.id, providerTaskId: 'pricing', satisfied: false },
    ] };
    if (kind === 'external') task.externalWait = { party: 'Warehouse' };
    expect(plan().allTasks[0]).toMatchObject({
      status: 'waiting', outcome: null, attention: 'wait_review_due', nextStep: null,
    });
    Object.assign(task.executionHealth, { needs_attention: false, wait_review_due: false });
    report.reportedAtUnixMs = summary.report.as_of_unix_ms = NOW - 5;
    report.nextAction = summary.next_action.value = 'Verify the new delivery date';
    expect(plan().allTasks[0]).toMatchObject({
      status: 'waiting', outcome: null, attention: null, nextStep: report.nextAction,
    });
  });

  it('keeps a reminder for an old report but requires separate evidence of an active blocker', () => {
    const { plan, model, task, report } = structuredWaitFixture();
    model.input.reviewRounds = { coverage: 'complete', items: [] };
    Object.assign(task.executionHealth, { needs_attention: true, wait_review_due: true });
    Object.assign(report, { stale: true });
    expect(plan().allTasks[0]).toMatchObject({ status: 'unknown', nextStep: null, attention: 'wait_review_due' });
    task.runtimeState = 'blocked';
    expect(plan().allTasks[0]).toMatchObject({ status: 'waiting', nextStep: null, attention: 'wait_review_due' });
    task.runtimeState = 'claimed';
    Object.assign(report, { stale: false });
    expect(plan().allTasks[0]).toMatchObject({ status: 'waiting', nextStep: report.nextAction });
  });

  it.each([true, false])('retires a pre-review instruction but keeps the wait and counts (repository: %s)', (repository) => {
    const { task, model, plan, overview } = structuredWaitFixture();
    Object.assign(task, {
      integrated: repository ? false : null,
      acceptance: repository ? [{ evidence: [{ current: true, passed: true }] }] : [],
    });
    for (const restricted of [true, false]) {
      if (!restricted) {
        model.input.activity = { coverage: 'complete', items: [] };
        model.freshness.authoritative = { ...overview.freshness.authoritative, at_unix_ms: NOW };
      }
      const result = plan();
      expect(result.allTasks[0]).toMatchObject({ status: 'waiting', structuredWait: true, outcome: null, nextStep: null });
      expect(result.filters.open.count).toBe(1);
      expect(result.filters.review.count).toBe(0);
      expect(result.filters.done.count).toBe(0);
    }
  });

  it.each(['waiting_dependency', 'ready_for_review', 'reviewing'])('keeps the instruction if ordering is uncertain (%s)', (phase) => {
    const { model, round, plan, summary, report } = structuredWaitFixture(phase);
    const next = () => plan().allTasks[0].nextStep;
    for (const decidedAtUnixMs of [null, NOW - 200, NOW - 100, NOW + 1]) {
      Object.assign(round, { decidedAtUnixMs });
      expect(next()).toBe(report.nextAction);
    }
    Object.assign(round, { decidedAtUnixMs: NOW - 50 });
    expect(plan(false).allTasks[0].nextStep).toBe(report.nextAction);
    summary.report.as_of_unix_ms++;
    expect(next()).toBe(report.nextAction);
    summary.report.as_of_unix_ms--;
    summary.runtime.as_of_unix_ms = NOW - 75;
    expect(next()).toBe(report.nextAction);
    summary.runtime.as_of_unix_ms = NOW;
    summary.phase.value = 'integrating';
    expect(next()).toBe(report.nextAction);
    summary.phase.value = phase;
    summary.report.value.stale = true;
    expect(next()).toBe(report.nextAction);
    summary.report.value.stale = false;
    for (const rounds of [
      [round, { ...round }], [{ ...round, current: false }], [round, { ...round, roundIndex: 3, state: 'open' }],
    ]) {
      model.input.reviewRounds = { coverage: 'complete', items: rounds };
      expect(next()).toBe(report.nextAction);
    }
    model.input.reviewRounds = { coverage: 'partial', items: [round], reason: 'truncated' };
    expect(next()).toBe(report.nextAction);
  });

  it('keeps independent blockers and waits that began after the review', () => {
    const { model, task, plan, report } = structuredWaitFixture();
    const next = () => plan().allTasks[0].nextStep;
    model.input.dependencies = { coverage: 'complete', items: [
      { consumerTaskId: task.id, providerTaskId: 'pricing', satisfied: false },
    ] };
    expect(next()).toBe(report.nextAction);
    model.input.dependencies = { coverage: 'complete', items: [] };
    model.input.decisions = { coverage: 'complete', items: [{ taskId: task.id, state: 'open', current: true }] };
    expect(next()).toBe(report.nextAction);
    model.input.decisions = { coverage: 'complete', items: [] };
    task.externalWait = { party: 'Warehouse' };
    expect(next()).toBe(report.nextAction);
    task.externalWait = null;
    Object.assign(task.executionHealth, { wait_since_unix_ms: NOW - 20 });
    expect(next()).toBe(report.nextAction);
  });

  it('shows a pending decision after review without asking for the same review again', () => {
    const { task, work, plan } = reviewPlanFixture();
    task.runtimeState = work.status = 'claimed';
    task.report = { completed: false, nextAction: 'Wait for design review' };
    Object.assign(task.executionHealth, { state: 'waiting', reason: 'open_wait' });
    expect(plan().allTasks[0]).toMatchObject({ status: 'waiting', nextStep: null, outcome: null });
    expect(plan().filters.done.items).toEqual([]);
  });

  it('keeps an unresolved question out of done even after the reviewed change was integrated', () => {
    const { task, work, round, plan } = reviewPlanFixture();
    task.runtimeState = work.status = 'claimed';
    task.report = { completed: true, nextAction: 'Wait for review' };
    task.acceptance = [{ evidence: [{ passed: true, current: true }] }];
    Object.assign(round, {
      independent: true, authorPersonId: 'M-002', reviewerPersonId: 'M-004', reviewerRole: 'independent_reviewer',
    });
    Object.assign(task.executionHealth, { state: 'waiting', reason: 'open_wait' });
    expect(plan().allTasks[0]).toMatchObject({ status: 'waiting', outcome: null, nextStep: null });
    expect(plan().filters.done.items).toEqual([]);
    Object.assign(task.executionHealth, { state: 'progressing', reason: 'recent_progress_report' });
    expect(plan().allTasks[0].status).toBe('verified');
  });

  it('orders measured handoffs by the source revision and never carries the previous next action', () => {
    const { model, task, work, overview, plan } = reviewPlanFixture();
    const measurement = { status: 'measured' as const, coordinator_epoch: 'epoch', source_snapshot_id: 'scope' };
    overview.freshness.authoritative = { ...measurement, project_revision: '9' };
    model.freshness.authoritative = { ...measurement, project_revision: '10' };
    task.runtimeState = work.status = 'claimed';
    model.input.reviewRounds = { coverage: 'complete', items: [] };
    const owner = { value: { person_id: 'M-005', display_name: 'Harper' }, reason: null as string | null };
    Object.assign(work, { owner_person: 'Harper', observation_summary: { owner } });
    expect(plan().allTasks[0]).toMatchObject({ ownerId: 'M-002', ownerName: '林悦', nextStep: null });
    owner.reason = 'permission_restricted';
    expect(plan().allTasks[0]).toMatchObject({ ownerId: null, ownerName: null });
    owner.reason = null;
    overview.freshness.authoritative.project_revision = '11';
    expect(plan().allTasks[0]).toMatchObject({ ownerId: 'M-005', ownerName: 'Harper' });
    task.ownerPersonId = 'M-005';
    Object.assign(task, { ownerLabel: { id: 'M-005', displayName: 'Former label' } });
    expect(plan().allTasks[0]).toMatchObject({ ownerId: 'M-005', ownerName: 'Harper' });
  });

  it('keeps the task owner visible before the grouped read arrives without populating the directory', () => {
    const model = makeModel();
    model.input.members = { coverage: 'unread', reason: 'permission-restricted' };
    const [first, second] = model.input.tasks.items!;
    model.input.tasks = { coverage: 'complete', items: [
      { ...first, ownerLabel: { id: 'M-002', displayName: 'Jamie' } },
      second,
    ] };
    const initial = deriveWorkPlan({ projectKey: 'P-001', model });
    expect(initial.allTasks[0].ownerName).toBe('Jamie');
    expect(initial.allTasks[1].ownerName).toBeNull();
    expect(initial.derived?.people.find((item) => item.person.id === 'M-002')?.person.displayName).toBeNull();
    expect(model.input.members).toEqual({ coverage: 'unread', reason: 'permission-restricted' });

    const overview = makeOverview();
    overview.works[0].owner_person = null;
    expect(deriveWorkPlan({ projectKey: 'P-001', model, overview }).allTasks[0].ownerName).toBe('Jamie');

    Object.assign(overview.works[0], {
      owner_person: 'Harper',
      observation_summary: { owner: { value: { person_id: 'M-005', display_name: 'Harper' } } },
    });
    expect(deriveWorkPlan({ projectKey: 'P-001', model, overview }).allTasks[0])
      .toMatchObject({ ownerId: 'M-005', ownerName: 'Harper' });
    Object.assign(overview.works[0], { observation_summary: { owner: { value: null, reason: 'permission_restricted' } } });
    expect(deriveWorkPlan({ projectKey: 'P-001', model, overview }).allTasks[0])
      .toMatchObject({ ownerId: null, ownerName: null });
  });

  it('rejects a previous owner, unassigned work and identifiers as sources of owner names', () => {
    const model = makeModel();
    model.input.members = { coverage: 'unread', reason: 'permission-restricted' };
    const [first, second, third] = model.input.tasks.items!;
    const ownerLabel = { id: 'M-002', displayName: 'Jamie' };
    model.input.tasks = { coverage: 'complete', items: [
      { ...first, ownerPersonId: 'M-005', ownerLabel },
      { ...second, ownerPersonId: null, ownerLabel },
      { ...third, ownerPersonId: 'M-002', ownerLabel: { id: 'M-002', displayName: 'member_internal_001' } },
    ] };
    const plan = deriveWorkPlan({ projectKey: 'P-001', model });
    expect(plan.allTasks.map((task) => task.ownerName)).toEqual([null, null, null]);
  });

  it.each([true, false])('keeps pickup separate from progress and completion counts (grouped: %s)', (grouped) => {
    const model = makeModel();
    const task = {
      ...model.input.tasks.items![0], runtimeState: 'claimed', report: null,
      executionHealth: {
        state: 'unknown', reason: 'awaiting_progress_report', needs_attention: false,
        wait_review_due: false, wait_since_unix_ms: null,
      },
    };
    model.input.tasks = { coverage: 'complete', items: [task] };
    model.input.dependencies = { coverage: 'complete', items: [] };
    const overview = grouped ? makeOverview({ works: [makeOverview().works[0]] }) : undefined;
    const plan = () => deriveWorkPlan({ projectKey: 'P-001', overview, model });
    const confirmed = plan();
    expect(confirmed.allTasks[0]).toMatchObject({ status: 'unknown', awaitingProgress: true, nextStep: null });
    expect(confirmed.filters.all.count).toBe(1);
    expect(confirmed.filters.claimed.items).toEqual([]);
    expect(confirmed.filters.done.items).toEqual([]);
    expect(confirmed.visibleGroups[0].counts).toBeNull();

    model.ordering = 'incomparable';
    expect(plan().allTasks[0].awaitingProgress).toBe(false);
    delete model.ordering;
    for (const status of ['stale', 'failed'] as const) {
      model.freshness.authoritative.status = status;
      expect(plan().allTasks[0].awaitingProgress).toBe(false);
    }
    model.freshness.authoritative.status = 'measured';
    task.executionHealth.reason = 'no_live_claim';
    expect(plan().allTasks[0].awaitingProgress).toBe(false);
    task.executionHealth.reason = 'awaiting_progress_report';
    task.executionHealth.state = 'recovery';
    expect(plan().allTasks[0].awaitingProgress).toBe(false);
    task.executionHealth.state = 'unknown';
    model.input.dependencies = { coverage: 'unread', reason: 'permission-restricted' };
    expect(plan().allTasks[0].awaitingProgress).toBe(false);
  });

  it('keeps both pickups in the open filter while progress awaits the first reports', () => {
    const { plan } = pickupPlanFixture();
    const result = plan();
    expect(WORK_PLAN_FILTERS.map((key) => result.filters[key].count)).toEqual([3, 3, 0, 0, 0]);
    expect(result.coverage.hasUnknownStatus).toBe(false);
    expect(result.totalVisibleTasks).toBe(3);
    const [group] = result.visibleGroups;
    expect(group.visibleTasks.filter((row) => row.awaitingProgress).map((row) => row.id).sort())
      .toEqual(['T-103', 'T-107']);
    expect(group.counts).toBeNull();
  });

  it('keeps visible pickups but withholds totals when another task has not reached the grouped read', () => {
    const { model, task, plan } = pickupPlanFixture();
    model.input.tasks = { coverage: 'complete', items: [...model.input.tasks.items!, { ...task, id: 'T-200' }] };
    const result = plan();
    expect(result.totalVisibleTasks).toBe(3);
    expect(WORK_PLAN_FILTERS.map((key) => result.filters[key].count)).toEqual([null, null, null, null, null]);
  });

  it.each<[string, (fixture: ReturnType<typeof pickupPlanFixture>) => void]>([
    ['unread reviews', ({ model }) => { model.input.reviewRounds = { coverage: 'unread', reason: 'permission-restricted' }; }],
    ['inactive session', ({ task }) => { task.agentActive = false; }],
    ['draft work', ({ task }) => { task.definitionState = 'draft'; }],
    ['conflicting owner', ({ task }) => { task.ownerPersonId = 'M-003'; }],
    ['conflicting runtime', ({ work }) => { work.status = 'completed'; }],
    ['unread report', ({ report }) => { report.reason = 'permission_restricted'; }],
    ['another contract', ({ work }) => { work.contract_hash = 'previous'; }],
    ['stale tasks', ({ model }) => { model.freshness.authoritative.status = 'stale'; }],
    ['unconfirmed execution', ({ task }) => { task.executionHealth!.reason = 'no_live_claim'; }],
  ])('withholds filter counts when a pickup is mixed with %s', (_reason, change) => {
    const fixture = pickupPlanFixture();
    change(fixture);
    const result = fixture.plan();
    expect(WORK_PLAN_FILTERS.slice(1).map((key) => result.filters[key].count)).toEqual([null, null, null, null]);
    expect(result.coverage.hasUnknownStatus).toBe(true);
  });

  it('derives exact filter counts, grouped workstreams, returned highlight, pending breakdown, and goal', () => {
    const result = deriveWorkPlan({
      projectKey: 'P-001',
      overview: makeOverview(),
      model: makeModel(),
      planningCandidates: makePlanningCandidates(),
      activeFilter: 'all',
      referenceUnixMs: NOW,
    });

    expect(result.filters.all.count).toBe(7);
    expect(result.filters.open.count).toBe(5);
    expect(result.filters.review.count).toBe(1);
    expect(result.filters.claimed.count).toBe(1);
    expect(result.filters.done.count).toBe(2);

    // Every filter's count matches the exact rendered row count when selected.
    for (const filterId of WORK_PLAN_FILTERS) {
      const filtered = deriveWorkPlan({
        projectKey: 'P-001',
        overview: makeOverview(),
        model: makeModel(),
        activeFilter: filterId,
        referenceUnixMs: NOW,
      });
      expect(filtered.filters[filterId].count).toBe(filtered.totalVisibleTasks);
      expect(filtered.filters[filterId].items).toHaveLength(filtered.totalVisibleTasks);
    }

    // Returned row is highlighted; non-returned rows are not.
    const returned = result.allTasks.find((t) => t.id === 'T-105');
    expect(returned?.status).toBe('returned');
    expect(returned?.highlighted).toBe(true);
    expect(result.allTasks.filter((t) => t.highlighted).map((t) => t.id)).toEqual(['T-105']);

    // Workstream order and group counts match overview.
    expect(result.visibleGroups.map((g) => [g.id, g.totalCount, g.counts])).toEqual([
      ['WS-001', 3, { verified: 1, reported: 1, inProgress: 1, notStarted: 0 }],
      ['WS-002', 3, { verified: 1, reported: 0, inProgress: 2, notStarted: 0 }],
      ['WS-003', 1, { verified: 0, reported: 0, inProgress: 0, notStarted: 1 }],
    ]);

    // Pending breakdown extracts goal, count, author, timestamp, and exact inbox detail key.
    expect(result.pendingBreakdown).toEqual({
      goalTitle: '完善异常恢复',
      taskCount: 4,
      authorName: '陈宇的 Agent',
      proposedAtUnixMs: Date.UTC(2026, 10, 19, 9, 10, 0),
      inboxDetailKey: 'plan-approval:plan:PC-001:M-002',
    });

    expect(result.coverage.hasUnknownFacts).toBe(false);
  });

  it('binds a single viewer approval to its own current proposal, regardless of order', () => {
    const planningCandidates = makePlanningCandidates();
    const candidate = planningCandidates.items[0];
    const other = { ...candidate, candidate_id: 'other', author: { display_name: 'Another person' } };
    planningCandidates.items = [other, candidate];
    planningCandidates.total = 2;
    const model = makeModel();
    const result = () => deriveWorkPlan({ projectKey: 'P-001', model, planningCandidates }).pendingBreakdown;
    expect(result()?.authorName).toBe('陈宇的 Agent');
    planningCandidates.items = [other];
    expect(result()).toBeNull();
    planningCandidates.items = [candidate, candidate];
    expect(result()).toBeNull();
    planningCandidates.items = [candidate];
    candidate.baseline.matches_current = false;
    expect(result()).toBeNull();
    candidate.baseline.matches_current = true;
    model.input.approvals = {
      coverage: 'complete',
      items: [{ ...model.input.approvals.items![0], recipientPersonId: 'M-003' }],
    };
    expect(result()).toBeNull();
  });

  it('hides workstreams that have zero tasks under the active filter', () => {
    const reviewOnly = deriveWorkPlan({
      projectKey: 'P-001',
      overview: makeOverview(),
      model: makeModel(),
      activeFilter: 'review',
      referenceUnixMs: NOW,
    });
    expect(reviewOnly.visibleGroups.map((g) => g.id)).toEqual(['WS-002']);
    expect(reviewOnly.totalVisibleTasks).toBe(1);
    expect(reviewOnly.visibleGroups[0].totalCount).toBe(3);
  });

  it('scopes counts and rows to a single workstream when streamFilter is active', () => {
    const scoped = deriveWorkPlan({
      projectKey: 'P-001',
      overview: makeOverview(),
      model: makeModel(),
      streamFilter: 'WS-001',
      activeFilter: 'all',
      referenceUnixMs: NOW,
    });
    expect(scoped.activeStreamId).toBe('WS-001');
    expect(scoped.activeStreamTitle).toBe('前端');
    expect(scoped.filters.all.count).toBe(3);
    expect(scoped.totalVisibleTasks).toBe(3);
    expect(scoped.visibleGroups.map((g) => g.id)).toEqual(['WS-001']);
  });

  it('keeps counts null and completion bars null when ordering is incomparable or overview scope failed', () => {
    const incomparable = deriveWorkPlan({
      projectKey: 'P-001',
      overview: makeOverview(),
      model: makeModel({ ordering: 'incomparable' }),
      activeFilter: 'all',
      referenceUnixMs: NOW,
    });
    expect(incomparable.coverage.orderingIncomparable).toBe(true);
    for (const filterId of WORK_PLAN_FILTERS) {
      expect(incomparable.filters[filterId].count).toBeNull();
    }
    expect(incomparable.visibleGroups.every((g) => g.counts === null && g.totalCount === null)).toBe(true);
    expect(incomparable.allTasks.every((t) => t.status === 'unknown')).toBe(true);

    const partialOverview = makeOverview({
      coverage: {
        ...makeOverview().coverage,
        failed: 1,
      },
    });
    const partial = deriveWorkPlan({
      projectKey: 'P-001',
      overview: partialOverview,
      model: makeModel(),
      activeFilter: 'all',
      referenceUnixMs: NOW,
    });
    expect(partial.coverage.overviewScopeFailed).toBe(true);
    expect(partial.filters.all.count).toBeNull();
    expect(partial.filters.done.count).toBeNull();
    expect(partial.visibleGroups.every((g) => g.counts === null && g.totalCount === null)).toBe(true);
  });

  it('omits pendingBreakdown when candidates are already approved or rejected and no plan-approval exists', () => {
    const modelNoApproval = makeModel();
    modelNoApproval.input.approvals = { coverage: 'complete', items: [] };
    const approved = makePlanningCandidates();
    approved.items[0].state = 'approved';
    approved.items[0].approval = {
      value: { actor_id: 'M-001', display_name: '周宁', at_unix_ms: NOW, self_approved: false },
      reason: null,
    };
    const result = deriveWorkPlan({
      projectKey: 'P-001',
      overview: makeOverview(),
      model: modelNoApproval,
      planningCandidates: approved,
      activeFilter: 'all',
      referenceUnixMs: NOW,
    });
    expect(result.pendingBreakdown).toBeNull();
  });

  it('ignores plan-approval entries belonging to a different project', () => {
    const modelOtherProject = makeModel();
    modelOtherProject.input.approvals = {
      coverage: 'complete',
      items: [
        {
          id: 'A-999',
          kind: 'plan-approval',
          recipientPersonId: 'M-001',
          projectId: 'P-OTHER',
          title: '“其他项目拆解”拆成了 9 件事',
          sinceUnixMs: NOW - 3_600_000,
        },
      ],
    };
    const result = deriveWorkPlan({
      projectKey: 'P-001',
      overview: makeOverview(),
      model: modelOtherProject,
      planningCandidates: { items: [], total: 0, next_cursor: null, as_of: { at_unix_ms: NOW } },
      activeFilter: 'all',
      referenceUnixMs: NOW,
    });
    expect(result.pendingBreakdown).toBeNull();
  });

  it('uses model authoritative freshness when usableModel is present and flags unknown facts when absent', () => {
    const overviewUnmeasured = makeOverview({
      freshness: {
        report_received: { status: 'not_measured' },
        authoritative: { status: 'not_measured' },
        page_read: { status: 'measured', at_unix_ms: NOW },
      },
    });
    const withModel = deriveWorkPlan({
      projectKey: 'P-001',
      overview: overviewUnmeasured,
      model: makeModel(),
      activeFilter: 'all',
      referenceUnixMs: NOW,
    });
    expect(withModel.coverage.hasUnknownFacts).toBe(false);

    const withoutModel = deriveWorkPlan({
      projectKey: 'P-001',
      overview: overviewUnmeasured,
      activeFilter: 'all',
      referenceUnixMs: NOW,
    });
    expect(withoutModel.coverage.hasUnknownFacts).toBe(true);
    expect(withoutModel.coverage.hasUnknownStatus).toBe(true);
  });

  it('rejects non-name identifiers in owner_person and planning author fields', () => {
    const overview = makeOverview({
      works: [
        { key: 'T-900', title: '任务 A', status: 'claimed', owner_person: 'member_internal_001', agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-001', contract_hash: 'c9' },
      ],
    });
    const candidates = makePlanningCandidates();
    candidates.items[0].author.display_name = 'actor_internal_id_12345';
    const result = deriveWorkPlan({
      projectKey: 'P-001',
      overview,
      model: makeModel(),
      planningCandidates: candidates,
      activeFilter: 'all',
      referenceUnixMs: NOW,
    });
    expect(result.allTasks[0].ownerName).toBeNull();
    expect(result.pendingBreakdown?.authorName).toBeNull();
  });

  it('normalizes unknown filter query values to all', () => {
    expect(asWorkPlanFilter(null)).toBe('all');
    expect(asWorkPlanFilter('bogus')).toBe('all');
    expect(asWorkPlanFilter('review')).toBe('review');
    expect(asWorkPlanFilter('claimed')).toBe('claimed');
    expect(asWorkPlanFilter('done')).toBe('done');
    expect(asWorkPlanFilter('open')).toBe('open');
  });
});
