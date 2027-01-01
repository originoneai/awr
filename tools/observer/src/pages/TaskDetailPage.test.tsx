import { QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe } from 'jest-axe';
import { MemoryRouter, Route, Routes } from 'react-router';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { findHumanLanguageViolations } from '../lib/human-language-guard';
import {
  createAppQueryClient,
  FALLBACK_POLL_INTERVAL_MS,
  overviewModelQueryOptions,
  POLL_INTERVAL_MS,
  resetLiveEventsState,
  syncLiveEventsPolling,
  workSnapshotQueryOptions,
} from '../lib/queries';
import { extractBlockingReturnReason } from '../components/TaskFocus';
import { RevocationProvider } from '../lib/revocation';
import { ScopeProvider } from '../lib/scope';
import { hasAbnormalLock, resolveTaskStatus, TaskDetailPage } from './TaskDetailPage';

const NOW = 1_795_089_600_000;
const DAY = 86_400_000;

const FRESHNESS = {
  report_received: { status: 'not_measured' },
  authoritative: { status: 'measured', at_unix_ms: NOW },
  page_read: { status: 'measured', at_unix_ms: NOW },
};

function json(payload: unknown, status = 200) {
  return new Response(JSON.stringify(payload), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

function buildOverviewModel({
  workId,
  title,
  status,
  viewerId = 'M-002',
  decisionForViewer = false,
  reviewerId = 'M-004',
}: {
  workId: string;
  title: string;
  status: 'verified' | 'review' | 'stalled' | 'running';
  viewerId?: string;
  decisionForViewer?: boolean;
  reviewerId?: string;
}) {
  return {
    ok: true,
    project: 'P-001',
    freshness: { ...FRESHNESS, authoritative: { ...FRESHNESS.authoritative, project_revision: '14' } },
    input: {
      tasks: {
        coverage: 'complete',
        items: [
          {
            id: workId,
            title,
            ownerPersonId: 'M-002',
            agentName: 'Claude Code',
            projectId: 'P-001',
            runtimeState: status === 'verified' ? 'completed' : 'claimed',
            groupId: 'G-001',
            goalIds: ['GOAL-001'],
            commitments: [{ id: 'GOAL-001', title: '订单闭环上线', kind: 'goal' }],
            verifiedAtUnixMs: status === 'verified' ? NOW - DAY : null,
            acceptance: status === 'verified' ? [{ evidence: [{ passed: true, current: true }] }] : [],
            report: status === 'stalled'
              ? { completed: false, reportedAtUnixMs: NOW - 3 * DAY }
              : { completed: status === 'verified', reportedAtUnixMs: NOW - 3_600_000 },
            submittedResultAtUnixMs: status === 'review' || status === 'verified' ? NOW - 2 * DAY : null,
            integrated: status === 'verified',
            started: true,
            agentActive: status === 'running',
            externalWait: null,
          },
        ],
      },
      dependencies: { coverage: 'complete', items: [] },
      decisions: {
        coverage: 'complete',
        items: decisionForViewer
          ? [{
            id: 'Q-001',
            taskId: workId,
            state: 'open',
            current: true,
            question: '空状态要不要显示引导文案',
            description: '需要确认空状态页面是否展示新建引导。',
            impact: '首次使用时的订单创建流程需要据此调整',
            allowedResponderIds: [viewerId],
            createdAtUnixMs: NOW - 2 * DAY,
          }]
          : [],
      },
      reviewRounds: {
        coverage: 'complete',
        items: status === 'review'
          ? [{
            id: 'round-1',
            taskId: workId,
            roundIndex: 1,
            state: 'open',
            current: true,
            independent: true,
            authorPersonId: 'M-003',
            reviewerPersonId: reviewerId,
            authorActorId: 'M-003-agent',
            reviewerActorId: `${reviewerId}-agent`,
            openedAtUnixMs: NOW - DAY,
          }]
          : [],
      },
      handoffs: { coverage: 'complete', items: [] },
      approvals: { coverage: 'complete', items: [] },
      members: {
        coverage: 'complete',
        items: [
          { personId: 'M-002', displayName: '林悦', groupId: 'G-001' },
          { personId: 'M-003', displayName: '陈默', groupId: 'G-001' },
          { personId: 'M-004', displayName: '许宁', groupId: 'G-001' },
        ],
      },
      activity: {
        coverage: 'complete',
        items: status === 'stalled'
          ? [{ id: 'act-1', taskId: workId, action: 'session.checkpoint', actorId: 'M-002-agent', atUnixMs: NOW - 3 * DAY }]
          : [{ id: 'act-1', taskId: workId, action: 'session.checkpoint', actorId: 'M-002-agent', atUnixMs: NOW - 3_600_000 }],
      },
      options: {
        nowUnixMs: NOW,
        stalledAfterDays: 1,
        views: {
          me: { personId: viewerId, projectId: 'P-001' },
          lead: { personId: 'M-001', projectId: 'P-001' },
          department: { personId: 'M-010', projectIds: ['P-001'] },
          top: { personId: 'M-011', goalIds: ['GOAL-001'] },
          currentWeek: { startUnixMs: NOW - 2 * DAY, endUnixMs: NOW + 5 * DAY },
          previousWeek: { startUnixMs: NOW - 9 * DAY, endUnixMs: NOW - 2 * DAY },
          currentMonth: { startUnixMs: NOW - 15 * DAY, endUnixMs: NOW + 15 * DAY },
          previousMonth: { startUnixMs: NOW - 45 * DAY, endUnixMs: NOW - 15 * DAY },
        },
      },
    },
  };
}

function stubTaskMocks({
  workId,
  title,
  status,
  viewerId = 'M-002',
  decisionForViewer = false,
  reviewerId = 'M-004',
  leaseLive,
  viewerOnOverview = viewerId,
  snapshotRevision,
  versions,
  snapshotFreshness = 'measured',
  received = FRESHNESS.report_received,
  snapshotContract,
  publishedContract,
  runtimeState,
  listRuntime,
  acceptanceEvidence,
  executionHealth,
  observationOverrides,
  reviewDetails,
}: {
  workId: string;
  title: string;
  status: 'verified' | 'review' | 'stalled' | 'running';
  viewerId?: string;
  decisionForViewer?: boolean;
  reviewerId?: string;
  leaseLive?: boolean;
  viewerOnOverview?: string;
  snapshotRevision?: string;
  versions?: { project_revision: string; source_snapshot_id: string; coordinator_epoch: string };
  snapshotFreshness?: string;
  received?: { status: string; at_unix_ms?: number };
  snapshotContract?: string;
  publishedContract?: Record<string, unknown>;
  runtimeState?: string | null;
  listRuntime?: Record<string, unknown>;
  acceptanceEvidence?: Record<string, unknown>;
  executionHealth?: Record<string, unknown>;
  observationOverrides?: Record<string, unknown>;
  reviewDetails?: { review: Record<string, unknown>; revision: string };
}) {
  const model = buildOverviewModel({ workId, title, status, viewerId, decisionForViewer, reviewerId });
  const runtime = runtimeState === null ? null : { state: runtimeState ?? (status === 'verified' ? 'completed' : leaseLive == null ? status : 'claimed') };
  vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes('/api/team/projects')) {
      return json({
        ok: true,
        projects: [{ key: 'P-001', title: '订单协作平台' }],
        freshness: FRESHNESS,
      });
    }
    if (url.includes('/api/team/overview-model')) {
      return json(model);
    }
    if (url.includes('/api/team/overview')) {
      return json({
        ok: true,
        project: 'P-001',
        identity: { person_id: viewerOnOverview },
        workstreams: [{ id: 'WS-1', title: '订单主线' }],
        works: [{
          key: workId,
          title,
          workstream_id: 'WS-1',
          status: versions ? runtime?.state ?? 'unknown' : status,
          observation_summary: listRuntime ? { version: 1, runtime: listRuntime } : undefined,
          owner_person: '林悦',
          agent: 'Claude Code',
          next_step: null,
          detail_loaded: true,
          contract_hash: 'c1',
        }],
        freshness: { ...FRESHNESS, authoritative: { ...FRESHNESS.authoritative, ...versions } },
      });
    }
    if (url.includes('/api/team/activity')) {
      return json({ ok: true, data: { items: [], next_cursor: null }, freshness: FRESHNESS });
    }
    if (url.includes('/api/team/action')) {
      return json({ ok: false, error: { code: 'DemoDisabled', message: 'demo mode' } }, 400);
    }
    if (url.includes('/api/team/read')) {
      const body = JSON.parse(String(init?.body));
      if (body.query.op === 'work.snapshot') {
        return json({
          ok: true,
          result: {
            protocol_version: 1,
            ...versions,
            project_revision: snapshotRevision,
            data: {
              work_id: workId,
              contract_hash: snapshotContract,
              context_complete: true,
              runtime,
              published_contract: publishedContract,
              visible_contract: publishedContract ?? {
                goals: ['订单闭环上线'],
                acceptance: ['接口耗时稳定在 200 毫秒内'],
              },
              acceptance_evidence: runtime === null ? null : acceptanceEvidence ?? {
                status: 'provided',
                basis: 'contract_examples_and_current_candidate',
                candidate_digest: 'a'.repeat(64),
                candidate_current: true,
                review_state: status === 'verified' ? 'approved' : 'pending',
                review_current_candidate: true,
                facts_truncated: false,
                items: [{
                  criterion: '接口耗时稳定在 200 毫秒内',
                  status: status === 'verified' ? 'supported' : 'waiting',
                  reason: status === 'verified' ? 'bound_checks_passed_and_review_approved' : 'awaiting_review_approval',
                  bound_checks: ['latency_bench'],
                  checks: [{ check: 'latency_bench', outcome: 'passed', run_id: 'r1' }],
                  examples_count: 1,
                  positive_examples: 1,
                  negative_examples: 0,
                }],
              },
              observation: {
                execution_health: executionHealth,
                runtime,
                claim: leaseLive == null ? undefined : { lease_live: leaseLive, epoch_matches_current: true },
                collaboration: status === 'review' ? { review: { id: 'round-1', state: 'open', current_candidate: true } } : null,
                ...observationOverrides,
              },
              required_specs: [],
            },
          },
          freshness: { ...FRESHNESS, report_received: received,
            authoritative: { ...FRESHNESS.authoritative, ...versions, status: snapshotFreshness } },
        });
      }
      if (body.query.op === 'review.inspect') {
        const source = { ...versions, project_revision: reviewDetails?.revision ?? snapshotRevision };
        return json({ ok: true, result: { protocol_version: 1, ...source, data: { review: reviewDetails?.review ?? null } },
          freshness: { ...FRESHNESS, authoritative: { ...FRESHNESS.authoritative, ...source } } });
      }
      if (body.query.op === 'delivery.inspect') {
        return json({ ok: true, result: { protocol_version: 1, data: { delivery: null } }, freshness: FRESHNESS });
      }
      if (body.query.op === 'lessons.list') {
        return json({ ok: true, result: { protocol_version: 1, data: { work_id: workId, items: [], next_cursor: null, truncated: false } }, freshness: FRESHNESS });
      }
      if (body.query.op === 'goals.list') {
        return json({
          ok: true,
          result: {
            protocol_version: 1,
            data: {
              items: [{
                goal_id: 'GOAL-001',
                title: '订单闭环上线',
                status: 'active',
                tasks: [{ work_id: workId }],
              }],
              total: 1,
              next_cursor: null,
            },
          },
          freshness: FRESHNESS,
        });
      }
    }
    return json({ ok: false, error: { code: 'Unsupported', message: 'not mocked' } }, 400);
  }));
  return model;
}

function renderTaskDetail(path: string) {
  const queryClient = createAppQueryClient({ retry: false });
  return {
    queryClient,
    ...render(
      <QueryClientProvider client={queryClient}>
        <RevocationProvider>
          <MemoryRouter initialEntries={[path]}>
            <ScopeProvider>
              <Routes>
                <Route path="/tasks/:task" element={<TaskDetailPage />} />
              </Routes>
            </ScopeProvider>
          </MemoryRouter>
        </RevocationProvider>
      </QueryClientProvider>,
    ),
  };
}

afterEach(async () => {
  resetLiveEventsState();
  vi.unstubAllGlobals();
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

describe('reasons for the current return', () => {
  const snapshot = { work_id: 'order', observation: { collaboration: { review: {
    id: 'latest', state: 'rejected', current_candidate: true,
  } } } };
  const finding = {
    finding_key: 'refund', round: 2, recorded_by: 'auditor', severity: 'blocking',
    state: 'open', disposition: 'returns_work', summary: '筛选 ?status=pending 后仍有已取消订单。核实前请暂停退款。',
  };
  const review = {
    work_id: 'order', round_id: 'latest', round_index: 2, state: 'rejected',
    findings: { findings: [
      { ...finding, state: 'resolved', summary: 'Missing date' },
      { ...finding, finding_key: 'label', severity: 'minor', summary: 'Use a shorter label' },
    ], open_blocking: [] },
    decisions: [{ decision: 'reject', reviewer_actor_id: 'auditor', reason: 'Incorrect charge. Do not issue refunds.' }],
  };
  it('keeps every current restriction after a safe filter substitution', () => {
    const findings = { findings: [
      { ...finding, round: 1, finding_key: 'old', summary: 'Earlier issue' },
      finding, { ...finding, finding_key: 'dispatch', summary: '不要发货。' },
    ], open_blocking: ['old', 'refund', 'dispatch'] };
    expect(extractBlockingReturnReason({ review: { ...review, findings } }, snapshot, 'zh-CN'))
      .toBe('筛选 状态 pending 后仍有已取消订单。核实前请暂停退款。 · 不要发货。');
  });
  it.each([
    { findings: [{ ...finding, recorded_by: 'another' }], open_blocking: ['refund'] },
    { findings: [{ ...finding, round: 1 }], open_blocking: ['refund'] },
    { findings: [finding], open_blocking: ['unknown'] },
    { findings: [finding], open_blocking: ['refund', 'unknown'] },
    { findings: [finding, finding], open_blocking: ['refund'] },
    { findings: [finding, { ...finding, finding_key: 'unsafe', summary: 'Fetch GET /api/orders before shipping.' }],
      open_blocking: ['refund', 'unsafe'] },
    [finding],
  ])('falls back to the decision when findings are unsafe or incomplete %o', (findings) => {
    expect(extractBlockingReturnReason({ review: { ...review, findings } }, snapshot, 'zh-CN')).toBe(review.decisions[0].reason);
  });
  it('does not substitute a minor or resolved finding for the return decision', () => {
    expect(extractBlockingReturnReason({ review }, snapshot, 'en-US')).toBe(review.decisions[0].reason);
  });
  it.each([
    { work_id: 'other' }, { round_id: 'first' }, { state: 'approved' },
    { submission: { delivery_required: true, candidate_current: false } },
    { evidence_provenance: { review_contract_matches_current: false } },
  ])('withholds a reason from a superseded or unrelated review %o', (change) => {
    expect(extractBlockingReturnReason({ review: { ...review, ...change } }, snapshot, 'en-US')).toBeNull();
  });
});

describe('TaskDetailPage read-only progress and recovery', () => {
  function stubPickup(overrides: Partial<Parameters<typeof stubTaskMocks>[0]> = {}) {
    const executionHealth = {
      state: 'unknown', reason: 'awaiting_progress_report', needs_attention: false,
      wait_review_due: false, wait_since_unix_ms: null,
    };
    const model = stubTaskMocks({
      workId: 'T-200', title: 'Reconcile orders', status: 'running', leaseLive: true,
      executionHealth, snapshotRevision: '14',
      ...overrides,
      observationOverrides: {
        progress: null, session: { state: 'active' }, client: { capabilities: { progress: 'unknown' } },
        ...overrides.observationOverrides,
      },
    });
    Object.assign(model.input.tasks.items[0], { report: null, executionHealth });
    return model;
  }

  it.each(['Build helper', null])('uses the assigned agent in the task header, including an undisclosed assignment (%s)', async (name) => {
    stubPickup({ observationOverrides: { responsibility: {
      current_executor: { kind: 'agent_run' }, executor_agent_name: name,
    } } });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    await screen.findByTestId('task-focus');
    if (name) expect(screen.getByTestId('task-detail-agent').textContent).toContain(name);
    else expect(screen.queryByTestId('task-detail-agent')).toBeNull();
  });

  it.each(['zh-CN', 'en-US'])('distinguishes pickup from reported progress in %s', async (language) => {
    await i18n.changeLanguage(language);
    stubPickup();
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain(language === 'zh-CN' ? '已接手' : 'Picked up');
    expect(focus.textContent).toContain(language === 'zh-CN' ? '等待首次进度汇报' : 'Awaiting the first progress report');
    expect(focus.textContent).not.toMatch(/awaiting_progress_report|在做|In progress/);
    expect(focus.querySelector('button')).toBeNull();
    expect(screen.queryByTestId('feedback-retry-button')).toBeNull();
    expect(screen.queryByTestId('work-feedback-diagnostic')).toBeNull();
  });

  it.each([
    { snapshotRevision: '15' },
    { viewerOnOverview: 'M-004' },
    { snapshotContract: 'other' },
    { snapshotFreshness: 'failed' },
    { snapshotFreshness: 'stale' },
    { leaseLive: false },
    { observationOverrides: { session: { state: 'ended' } } },
    { executionHealth: { state: 'unknown', reason: 'no_live_claim' } },
    { observationOverrides: { missing: { progress: 'permission_restricted' } } },
    { observationOverrides: { missing: { progress: 'client_collection_unsupported' } } },
    { observationOverrides: { progress: { phase: 'testing', contract_matches_current: true } } },
  ])('withholds pickup when the snapshot does not confirm it %o', async (overrides) => {
    stubPickup(overrides);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).not.toMatch(/已接手|等待首次进度汇报/);
  });

  it('keeps filter choices and distinguishes matching orders from the total in the latest report', async () => {
    stubTaskMocks({
      workId: 'T-200', title: '订单筛选', status: 'running', snapshotRevision: '14',
      observationOverrides: { progress: {
        phase: 'implementing', contract_matches_current: true, stale: false, reported_at_unix_ms: NOW - 3_600_000,
        summary: '订单筛选已就绪。GET /api/orders 返回全部，单选 ?status=open、pending 或 closed，清空省略参数。页面显示 orders.length，total 保留全量。',
      } },
    });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const report = (await screen.findByText(/订单筛选已就绪/)).textContent;
    expect(report).toMatch(/全部.*单选.*\bopen\b.*\bpending\b.*\bclosed\b.*清空/);
    expect(report).toMatch(/匹配条数.*总数/);
    expect(report).not.toMatch(/\bGET\b|\/api\/|\?|status=|orders\.length|\btotal\b|相关操作/i);
  });

  it.each([
    ['按 GET /api/shipments?priority=… 查找急件。暂不发货。', '按优先级筛选查找急件。暂不发货。'],
    ['Hold orders with GET /api/shipments?priority=example', '已记录下一步，暂时无法显示详情'],
    [null, null],
  ])('distinguishes a visible, withheld or absent next step (%s)', async (next_action, expected) => {
    stubTaskMocks({
      workId: 'T-200', title: '发货核对', status: 'running', snapshotRevision: '14',
      observationOverrides: { progress: {
        phase: 'implementing', contract_matches_current: true, stale: false, reported_at_unix_ms: NOW - 100,
        summary: '订单已核对', next_action,
      } },
    });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const update = (await screen.findByText('订单已核对')).closest('.work-detail-update');
    expect(update).not.toBeNull();
    expect(update?.querySelector('.work-detail-next + span')?.textContent ?? null).toBe(expected);
    expect(update?.outerHTML).not.toMatch(/GET |\/api\/|priority=/);
  });

  function restrictedActivity(reported: boolean, overrides: Partial<Parameters<typeof stubTaskMocks>[0]> = {}) {
    const progress = reported ? {
      phase: 'implementing', summary: '订单核对中', contract_matches_current: true,
      reported_at_unix_ms: NOW - 100, stale: false, origin: { session_id: 's1' },
    } : null;
    const executionHealth = {
      state: reported ? 'progressing' : 'unknown',
      reason: reported ? 'recent_progress_report' : 'awaiting_progress_report',
      needs_attention: false, wait_review_due: false, wait_since_unix_ms: null, lease_live: true,
    };
    const model = stubTaskMocks({
      workId: 'T-200', title: '订单核对', status: 'running', leaseLive: true,
      versions: { project_revision: '14', source_snapshot_id: 'source-1', coordinator_epoch: 'epoch-1' },
      snapshotRevision: '14', snapshotContract: 'c1', executionHealth, ...overrides,
      observationOverrides: {
        work_id: 'T-200', workstream_id: 'WS-1', contract_hash: 'c1',
        claim: { state: 'active', lease_live: true, epoch_matches_current: true },
        session: { id: 's1', state: 'active' }, progress,
        ...overrides.observationOverrides,
      },
    });
    Object.assign(model.input.activity, { coverage: 'partial', reason: 'permission-restricted' });
    Object.assign(model.input.tasks.items[0], {
      report: reported ? { completed: false, reportedAtUnixMs: NOW - 100 } : null,
      workstreamId: 'WS-1', contractHash: 'c1', executionHealth,
    });
    model.freshness.authoritative = { ...model.freshness.authoritative, status: 'not_measured' };
    return model;
  }

  function beforePickup(overrides: Partial<Parameters<typeof stubTaskMocks>[0]> = {}) {
    const executionHealth = { state: 'inactive', reason: 'no_active_session', needs_attention: false };
    const model = restrictedActivity(false, {
      runtimeState: null, listRuntime: { value: null, reason: 'no_runtime' }, executionHealth, ...overrides,
      observationOverrides: {
        claim: null, session: null, execution: null, progress: null, missing: { progress: 'no_session' },
        waiting_user: false, dependencies_ready_advisory: true,
        responsibility: { current_executor: null, relation: 'assigned_to_other', pending: { person_id: 'M-002', kind: 'no_acceptor', detail: 'awaiting_task_assignment_acceptance' }, pending_name: '林悦' },
        ...overrides.observationOverrides,
      },
    });
    Object.assign(model.input.tasks.items[0], {
      runtimeState: null, started: false, agentActive: false, executionHealth, acceptanceCount: 1, acceptance: undefined,
    });
    return model;
  }

  it.each(['zh-CN', 'en-US'])('distinguishes a pending assignment from a missing report in %s', async (language) => {
    await i18n.changeLanguage(language);
    beforePickup();
    const { queryClient } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain(language === 'zh-CN' ? '可以开始，等林悦接手' : 'Ready to start, awaiting pickup by 林悦');
    expect(screen.queryByTestId('task-detail-agent')).toBeNull();
    expect(screen.getByTestId('task-detail-owner').textContent).toContain('林悦');
    expect(screen.queryByTestId('feedback-retry-button')).toBeNull();
    expect(screen.queryByTestId('work-feedback-diagnostic')).toBeNull();
    restrictedActivity(false);
    await act(async () => { await queryClient.invalidateQueries(); });
    await waitFor(() => expect(screen.getByTestId('task-focus').textContent)
      .toContain(language === 'zh-CN' ? '已接手' : 'Picked up'));
    expect(screen.getByTestId('task-focus').textContent).not.toContain('林悦');
    expect(screen.getByTestId('task-detail-agent').textContent).toContain('Claude Code');
  });

  function withIntakeNote(changes: Record<string, unknown> = {}, note: Record<string, unknown> = {}) {
    const stamp = { checkpoint_id: 'assignment-note', reported_at_unix_ms: NOW - 100, contract_matches_current: true };
    const model = beforePickup({
      observationOverrides: {
        missing: { progress: null }, session: { id: 'briefing', state: 'ended' },
        responsibility: { relation: 'pool', current_executor: null, pending: null },
        progress: {
          ...stamp, stale: false, phase: 'starting', origin: { session_id: 'briefing' },
          summary: '请仓库同事先试用', reported_contract_hash: 'c1', blockers: [], ...note,
        },
        structured_waits: { ...stamp, status: 'provided', items: [] },
        ...changes,
      },
    });
    Object.assign(model.input.tasks.items[0], {
      phase: 'starting', report: { completed: false, reportedAtUnixMs: stamp.reported_at_unix_ms },
    });
    return model;
  }

  it.each(['zh-CN', 'en-US'])('retains a closed briefing before anyone starts work in %s', async (language) => {
    await i18n.changeLanguage(language);
    withIntakeNote();
    const { queryClient } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain(language === 'zh-CN' ? '可以开始' : 'Ready to start');
    expect(screen.getByText('请仓库同事先试用')).toBeTruthy();
    expect(screen.queryByTestId('task-detail-agent')).toBeNull();
    expect(screen.queryByTestId('feedback-retry-button')).toBeNull();
    restrictedActivity(false);
    await act(async () => { await queryClient.invalidateQueries(); });
    await waitFor(() => expect(screen.getByTestId('task-focus').textContent)
      .toContain(language === 'zh-CN' ? '已接手' : 'Picked up'));
  });

  it.each([
    { session: { id: 'briefing', state: 'active' } },
    { session: { id: 'other', state: 'ended' } },
    { claim: { state: 'active' } }, { execution: { execution_id: 'started' } },
    { waiting_user: true }, { dependencies_ready_advisory: false },
    { structured_waits: undefined },
    { structured_waits: { status: 'provided', contract_matches_current: true, checkpoint_id: 'previous-note',
      reported_at_unix_ms: NOW - 100, items: [] } },
  ])('requires an idle task and a confirmed absence of waits after a briefing %o', async (change) => {
    withIntakeNote(change);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).not.toContain('可以开始');
  });

  it('shows a real wait instead of offering a start after a briefing', async () => {
    withIntakeNote({
      structured_waits: {
        status: 'provided', contract_matches_current: true, checkpoint_id: 'assignment-note',
        reported_at_unix_ms: NOW - 100, items: [{
          what: '核对数量', waiting_on: { kind: 'person', name: '采购' },
          since_unix_ms: NOW - 100, release_condition: '采购确认',
        }],
      },
    });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('work-structured-waits')).textContent).toContain('核对数量');
    expect(screen.queryByTestId('task-focus')).toBeNull();
    expect(screen.queryByText(/可以开始/)).toBeNull();
  });

  it.each([
    { phase: 'testing' }, { reported_contract_hash: 'previous' }, { contract_matches_current: false },
    { stale: true }, { reported_at_unix_ms: NOW - 200 }, { origin: { session_id: 'other' } },
    { checkpoint_id: 'earlier' }, { blockers: ['缺少数量'] },
  ])('does not use an inconsistent or blocked report as an intake note %o', async (note) => {
    withIntakeNote({}, note);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).not.toContain('可以开始');
  });

  it('keeps the owner without attributing a prior report to a pending assignee', async () => {
    restrictedActivity(true, {
      runtimeState: null, listRuntime: { value: null, reason: 'no_runtime' },
      executionHealth: { state: 'waiting', reason: 'structured_wait', needs_attention: false },
      observationOverrides: {
        session: { state: 'ended' }, claim: null,
        responsibility: { current_executor: null, relation: 'assigned_to_other', pending: { kind: 'no_acceptor' } },
        progress: { phase: 'waiting_dependency', summary: '请核对发货范围', contract_matches_current: true },
      },
    });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect(await screen.findByText('请核对发货范围')).toBeTruthy();
    expect(screen.queryByTestId('task-detail-agent')).toBeNull();
    expect(screen.getByTestId('task-detail-owner').textContent).toContain('林悦');
  });

  it.each([null, { person_id: 'M-002', kind: 'no_acceptor', detail: 'awaiting_task_assignment_acceptance' }])('does not present an absent or internal assignee as a name %o', async (pending) => {
    beforePickup({ observationOverrides: { responsibility: { current_executor: null, pending, pending_name: 'M-002' } } });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain('可以开始');
    expect(focus.textContent).not.toMatch(/M-002|林悦|已接手/);
  });

  it.each([
    { listRuntime: { value: null, reason: 'permission_restricted' } },
    { snapshotRevision: '15' }, { snapshotContract: 'other' }, { snapshotFreshness: 'stale' },
    { observationOverrides: { runtime: undefined } }, { observationOverrides: { claim: {} } },
    { observationOverrides: { missing: { progress: 'permission_restricted' } } },
    { observationOverrides: { session: { state: 'active' } } },
    { observationOverrides: { waiting_user: true } },
    { observationOverrides: { dependencies_ready_advisory: false } },
    { observationOverrides: { collaboration: { recovery: { expired_claim: true } } } },
    { observationOverrides: { collaboration: { review: { state: 'open' } } } },
  ])('does not infer readiness from missing or conflicting task facts %o', async (overrides) => {
    beforePickup(overrides);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).not.toMatch(/可以开始|等林悦接手/);
  });

  it('retains a real decision ahead of readiness when only activity is restricted', async () => {
    beforePickup({ decisionForViewer: true });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).not.toContain('可以开始');
  });

  it.each([
    { dependencies_ready_advisory: false },
    { claim: { state: 'active' } },
    { responsibility: { current_executor: null, pending_name: '林悦', relation: 'assigned_to_other',
      pending: { person_id: 'M-002', detail: 'awaiting_task_assignment_acceptance', kind: 'handoff' } } },
  ])('withholds a pending assignee on conflicting measured reads %o', async (observationOverrides) => {
    const model = beforePickup({ observationOverrides });
    Object.assign(model.input.activity, { coverage: 'complete', items: [], reason: undefined });
    model.freshness.authoritative.status = 'measured';
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).not.toContain('等林悦接手');
  });

  const oldRequest = '请同事复核本版的退款计算';
  function reviewedTask({
    simulated = true, measured = false, rejected = false, approval = {}, review = {}, facts = {}, collaboration = {},
    nextAction = oldRequest, ...overrides
  }: Partial<Parameters<typeof stubTaskMocks>[0]> & {
    simulated?: boolean; measured?: boolean; rejected?: boolean; nextAction?: string; approval?: Record<string, unknown>;
    review?: Record<string, unknown>; facts?: Record<string, unknown>; collaboration?: Record<string, unknown>;
  } = {}) {
    const digest = 'a'.repeat(64);
    const phase = 'ready_for_review';
    const state = rejected ? 'rejected' : 'approved';
    const executionHealth = { state: 'waiting', reason: 'structured_wait', needs_attention: false, wait_review_due: false };
    const model = restrictedActivity(true, {
      executionHealth,
      acceptanceEvidence: {
        status: 'not_provided', basis: 'contract_examples_absent', candidate_digest: digest,
        candidate_current: true, review_current_candidate: true, review_state: state, items: null,
      },
      ...overrides,
      observationOverrides: {
        waiting_user: false, dependencies_ready_advisory: true,
        progress: {
          phase, origin: { session_id: 's1' }, checkpoint_id: 'submission', summary: '已核对退款金额',
          next_action: nextAction, contract_matches_current: true, stale: false, reported_at_unix_ms: NOW - 100,
        },
        structured_waits: { status: 'provided', contract_matches_current: true, checkpoint_id: 'decision', items: [] },
        collaboration: {
          review: { id: 'round-2', current_candidate: true, state, candidate_digest: digest, ...review },
          candidate: { current: true, digest }, facts_truncated: false, publication: { phase: 'confirmed' },
          ...collaboration,
        },
        five_facts: {
          work_id: 'T-200', contract_hash: 'c1', verified: { status: 'satisfied' },
          approved: {
            status: rejected ? 'missing' : simulated ? 'simulated_only' : 'satisfied', round_id: 'round-2', round_index: 2,
            independence_kind: simulated ? 'simulated_member_independent' : 'agent_review',
            approval_basis: simulated ? 'simulated_member_independent_review' : 'agent_review', ...approval,
          },
          merged: { status: 'pending' }, released_or_delivered: { status: 'not_applicable' },
          missing_required_stages: simulated ? ['approved', 'merged'] : ['merged'], ...facts,
        },
        ...overrides.observationOverrides,
      },
    });
    Object.assign(model.input.tasks.items[0], { phase, executionHealth });
    Object.assign(model.input.reviewRounds, { items: [{
      taskId: 'T-200', id: 'round-2', roundIndex: 2, state, current: true, decidedAtUnixMs: NOW - 50,
      reviewerRole: simulated ? 'simulated_member_reviewer' : 'agent_reviewer',
    }] });
    if (measured) {
      Object.assign(model.input.activity, { coverage: 'complete', items: [], reason: undefined });
      model.freshness.authoritative.status = 'measured';
    }
    return model;
  }

  const nextWait = {
    status: 'provided', contract_matches_current: true, checkpoint_id: 'handoff', reported_at_unix_ms: NOW - 25,
    items: [{
      waiting_on: { kind: 'person', name: 'Finance lead' }, what: 'Confirm the settlement date',
      since_unix_ms: NOW - 1000, release_condition: 'The bank confirms the transfer',
    }],
  };

  it('keeps the latest review in focus when another checkpoint has an older wait', async () => {
    reviewedTask({ measured: true, simulated: false, observationOverrides: {
      reporting: { stale_after_ms: 500 },
      structured_waits: { ...nextWait, reported_at_unix_ms: NOW - 200 },
    } });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.querySelector('h2')?.textContent).toBe('本轮复核已通过');
    expect(focus.textContent).toContain('等待合并');
    expect(screen.queryByTestId('work-structured-waits')).toBeNull();
  });

  const workspaceContract = {
    work_id: 'T-200', completion_policy: 'caller_managed_execution_and_simulated_member_review',
  };
  const workspaceBundle = 'b'.repeat(64);
  function reviewedWorkspace({
    review = {}, collaboration = {}, round = {}, facts = {}, approval = {}, observationOverrides = {},
    waitSince = NOW - 120, ...options
  }: Parameters<typeof reviewedTask>[0] & {
    round?: Record<string, unknown>; waitSince?: number;
  } = {}) {
    const health = {
      state: 'waiting', reason: 'structured_wait', needs_attention: false, wait_review_due: false, wait_since_unix_ms: waitSince,
    };
    const model = reviewedTask({
      measured: true, publishedContract: workspaceContract,
      acceptanceEvidence: {
        status: 'not_provided', basis: 'contract_examples_absent', candidate_digest: null,
        candidate_current: false, review_current_candidate: false, review_state: 'approved', items: null,
      },
      ...options,
      facts: {
        implemented: { status: 'satisfied' }, merged: { status: 'not_applicable' },
        missing_required_stages: ['approved'], post_delivery_risk: { has_risk: false }, ...facts,
      },
      approval: { reviewer_actor_id: 'auditor', ...approval },
      observationOverrides: {
        execution_health: health,
        collaboration: {
          delivery_required: false, candidate: null, integration: null, facts_truncated: false,
          review: {
            id: 'round-2', state: 'approved', bundle_hash: workspaceBundle, candidate_digest: null,
            author_actor_id: 'writer', ...review,
          },
          ...collaboration,
        },
        ...observationOverrides,
      },
    });
    Object.assign(model.input.tasks.items[0], { executionHealth: health });
    Object.assign(model.input.reviewRounds.items[0], {
      reviewerActorId: 'auditor', approvedBinding: { contractHash: 'c1', bundleHash: workspaceBundle }, ...round,
    });
    return model;
  }

  it.each(['zh-CN', 'en-US'])('retires the old workspace review request only on the overview in %s', async (language) => {
    await i18n.changeLanguage(language);
    reviewedWorkspace({ measured: language === 'zh-CN' });
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.querySelector('h2')?.textContent).toBe(i18n.t('plan.detail.focus.simulatedReviewPassed'));
    expect(focus.textContent).toContain(language === 'zh-CN' ? '尚未记录完成' : 'Completion has not been recorded');
    expect(focus.textContent).not.toMatch(/人工|human|批准|approval|合并|merge|已交付|delivered/i);
    expect(container.textContent).toContain(i18n.t('plan.detail.focus.earlier'));
    expect(container.textContent).not.toContain(oldRequest);
    expect(container.textContent).not.toContain(workspaceBundle);
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
    expect(await screen.findByText(oldRequest)).toBeTruthy();
  });

  it('keeps a workspace decision separate from the reviewer’s latest checkpoint', async () => {
    reviewedWorkspace({ observationOverrides: { progress: {
      phase: 'reviewing', origin: { session_id: 's2', actor_id: 'auditor' }, summary: 'Reviewer notes',
      contract_matches_current: true, stale: false, reported_at_unix_ms: NOW - 25,
    } } });
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).toContain(i18n.t('plan.detail.focus.simulatedReviewPassed'));
    expect(container.textContent).not.toContain('Reviewer notes');
  });

  it.each([{ ...workspaceContract, required_completion_stages: ['approved'] }, {}])(
    'retains an outstanding approval unless the workspace policy confirms the default %o', async (publishedContract) => {
      reviewedWorkspace({ publishedContract });
      renderTaskDetail('/tasks/T-200?scope=P-001');
      const focus = await screen.findByTestId('task-focus');
      expect(focus.textContent).toContain(i18n.t('plan.detail.focus.simulatedReviewPassed'));
      expect(focus.textContent).toContain(i18n.t('plan.detail.focus.afterReview.approval'));
    },
  );

  it.each([
    { round: { approvedBinding: undefined } }, { publishedContract: { ...workspaceContract, work_id: 'other' } },
    { round: { approvedBinding: { contractHash: 'other', bundleHash: workspaceBundle } } },
    { round: { current: false } }, { round: { reviewerActorId: 'other' } },
    { review: { bundle_hash: 'c'.repeat(64) } }, { review: { current_candidate: false } },
    { review: { candidate_digest: 'a'.repeat(64) } }, { collaboration: { delivery_required: true } },
    { collaboration: { candidate: { current: false } } }, { collaboration: { integration: { state: 'pending' } } },
    { collaboration: { facts_truncated: true } }, { facts: { work_id: 'another' } },
    { facts: { verified: { status: 'revoked' } } }, { approval: { round_id: 'round-1' } },
    { approval: { status: 'satisfied' } }, { approval: { approval_basis: 'human_independent_review' } },
    { acceptanceEvidence: { candidate_current: true, review_current_candidate: true } },
    { observationOverrides: { missing: { progress: 'permission_restricted' } } },
    { viewerOnOverview: 'M-004' }, { snapshotRevision: '15' },
  ])('withholds workspace approval on incomplete or conflicting evidence %o', async (change) => {
    reviewedWorkspace(change);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    for (const focus of await screen.findAllByTestId('task-focus')) {
      expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.simulatedReviewPassed'));
    }
  });

  it('does not describe an agent’s workspace decision as a simulation or human approval', async () => {
    reviewedWorkspace({
      simulated: false, publishedContract: { work_id: 'T-200', completion_policy: 'caller_managed_execution_and_agent_review' },
      facts: { missing_required_stages: [] },
    });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.querySelector('h2')?.textContent).toBe(i18n.t('plan.detail.focus.reviewPassed'));
    expect(focus.textContent).not.toMatch(/模拟|人工|批准|已完成/);
  });

  it('preserves a later workspace wait and independent follow-up', async () => {
    reviewedWorkspace({ waitSince: NOW - 30, observationOverrides: {
      structured_waits: nextWait,
      progress: {
        phase: 'reviewing', origin: { session_id: 's1' }, checkpoint_id: 'handoff', summary: 'Checked the figures',
        next_action: 'Reconcile transfers', contract_matches_current: true, stale: false, reported_at_unix_ms: NOW - 25,
      },
    } });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('work-structured-waits')).textContent).toContain(nextWait.items[0].what);
    expect(screen.getByText('Reconcile transfers')).toBeTruthy();
    expect(screen.queryByText(i18n.t('plan.detail.focus.simulatedReviewPassed'))).toBeNull();
  });

  it.each([NOW - 50, NOW - 10])('preserves a workspace wait since %s even without visible details', async (waitSince) => {
    reviewedWorkspace({ waitSince });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).toContain(i18n.t('display.taskStatus.waiting.label'));
  });

  function waitingHandoff(withCandidate: boolean, wait = {}, phase = 'waiting_dependency') {
    const model = reviewedTask({
      measured: withCandidate,
      ...(!withCandidate ? {
        acceptanceEvidence: {
          status: 'not_provided', basis: 'contract_examples_absent', candidate_digest: null,
          candidate_current: false, review_current_candidate: false, review_state: 'approved', items: null,
        },
        facts: { missing_required_stages: ['approved'], merged: { status: 'not_applicable' } },
      } : {}),
      observationOverrides: {
        progress: {
          phase, origin: { session_id: 's1' }, checkpoint_id: 'submission', summary: '已整理退款记录',
          next_action: oldRequest, contract_matches_current: true, stale: false, reported_at_unix_ms: NOW - 100,
        },
        structured_waits: { ...nextWait, ...wait },
        ...(!withCandidate ? { collaboration: {
          delivery_required: false, candidate: null, review: { id: 'round-2', state: 'approved' },
        } } : {}),
      },
    });
    Object.assign(model.input.tasks.items[0], { phase });
  }

  it.each([true, false])('shows a later work-wide wait without repeating the earlier request (candidate=%s)', async (candidate) => {
    await i18n.changeLanguage(candidate ? 'zh-CN' : 'en-US');
    waitingHandoff(candidate);
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const wait = await screen.findByTestId('work-structured-waits');
    expect(wait.textContent).toContain(nextWait.items[0].what);
    expect(wait.textContent).toContain(nextWait.items[0].release_condition);
    expect(container.textContent).not.toContain(oldRequest);
    expect(container.textContent).toContain(i18n.t('plan.detail.focus.earlier'));
    expect(container.textContent).toContain('已整理退款记录');
    expect(screen.queryByTestId('task-focus')).toBeNull();
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
    expect(await screen.findByText(oldRequest)).toBeTruthy();
  });

  it.each([
    { reported_at_unix_ms: NOW - 100 }, { reported_at_unix_ms: NOW - 101 },
    { reported_at_unix_ms: null }, { reported_at_unix_ms: NOW + 1 },
    { checkpoint_id: 'submission' }, { checkpoint_id: null },
    { contract_matches_current: false }, { items: [] },
  ])('keeps the original instruction when a newer dependency wait is not established %o', async (wait) => {
    waitingHandoff(true, wait);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect(await screen.findByText(oldRequest)).toBeTruthy();
    expect(screen.getByText(i18n.t('plan.detail.focus.update'))).toBeTruthy();
  });

  it('keeps independent progress instructions alongside a newer dependency wait', async () => {
    waitingHandoff(false, {}, 'testing');
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect(await screen.findByTestId('work-structured-waits')).toBeTruthy();
    expect(screen.getByText(oldRequest)).toBeTruthy();
  });

  function reviewMember({ decision = {}, review = {}, revision = '14' }: {
    decision?: Record<string, unknown>; review?: Record<string, unknown>; revision?: string;
  } = {}) {
    const model = reviewedTask({
      reviewDetails: { revision, review: {
        work_id: 'T-200', round_id: 'round-2', round_index: 2, contract_hash: 'c1', state: 'approved',
        evidence_provenance: { review_contract_matches_current: true },
        decisions: [{ decision_id: 'decision-two', decision: 'approve', reviewer_actor_id: 'auditor',
          reviewer_person_id: 'M-004', reviewer_role: 'simulated_member_reviewer', reviewer_display_name: '许宁',
          approval_basis: 'simulated_member_independent_review', independence_kind: 'simulated_member_independent',
          ...decision }], ...review,
      } },
    });
    Object.assign(model.input.reviewRounds.items[0], { reviewerActorId: 'auditor', reviewerPersonId: 'M-004' });
    model.input.members.items[2].displayName = '旧姓名';
    return model;
  }

  async function openReviewRecord() {
    renderTaskDetail('/tasks/T-200?scope=P-001');
    await screen.findByTestId('task-focus');
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
    return screen.findByTestId('review-decision');
  }

  it.each(['zh-CN', 'en-US'])('uses the name on this decision even without a local roster in %s', async (language) => {
    await i18n.changeLanguage(language);
    const model = reviewMember();
    Object.assign(model.input.members, { items: [], coverage: 'unread', reason: 'permission-restricted' });
    const record = await openReviewRecord();
    expect(record.textContent).toContain(language === 'zh-CN' ? '复核人 许宁' : 'Reviewed by 许宁');
    expect(record.textContent).toContain(i18n.t('acceptance.simulatedReview'));
    expect(record.innerHTML).not.toMatch(/auditor|M-004|decision-two|旧姓名/);
  });

  it.each([
    { revision: '15' }, { review: { contract_hash: 'another' } }, { review: { state: 'rejected' } },
    { decision: { reviewer_role: 'independent_reviewer' } }, { decision: { reviewer_person_id: null } },
    { decision: { reviewer_display_name: undefined } }, { decision: { reviewer_display_name: 'auditor' } },
    { decision: { reviewer_display_name: 'M-004' } }, { decision: { reviewer_display_name: 'client[secret]=private-name' } },
  ])('withholds names on missing, unsafe or inconsistent review links %o', async (change) => {
    reviewMember(change);
    const record = await openReviewRecord();
    expect(record.textContent).toContain(i18n.t('acceptance.simulatedReview'));
    expect(record.textContent).toContain('复核人姓名暂不可见');
    expect(record.innerHTML).not.toMatch(/许宁|auditor|M-004|private-name|旧姓名/);
  });

  function reviewerCheckpoint(measured: boolean) {
    const health = { state: 'waiting', reason: 'structured_wait', report_stale: true, needs_attention: false, wait_review_due: false };
    const model = reviewedTask({
      measured, review: { author_actor_id: 'writer' }, approval: { reviewer_actor_id: 'auditor' },
      observationOverrides: {
        execution_health: health,
        session: { id: 's1', state: 'active', actor_id: 'writer' },
        claim: { state: 'active', lease_live: false, epoch_matches_current: true },
        progress: {
          phase: 'reviewing', origin: { session_id: 's2', actor_id: 'auditor' }, summary: 'Reviewer scratch notes',
          contract_matches_current: true, stale: true, reported_at_unix_ms: NOW - 25, next_action: 'Check internal traces',
        },
      },
    });
    Object.assign(model.input.tasks.items[0], {
      phase: 'reviewing', executionHealth: health, report: { completed: false, stale: true, reportedAtUnixMs: NOW - 25 },
    });
    Object.assign(model.input.reviewRounds.items[0], { reviewerActorId: 'auditor' });
    return model;
  }

  it.each([false, true])('keeps the review decision separate from an expired claim and a reviewer note (measured=%s)', async (measured) => {
    reviewerCheckpoint(measured);
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.querySelector('h2')?.textContent).toBe(i18n.t('plan.detail.focus.simulatedReviewPassed'));
    expect(focus.textContent).toContain(i18n.t('plan.detail.focus.afterReview.approvalAndMerge'));
    expect(container.textContent).toContain(i18n.t('inbox.page.recovery'));
    expect(container.textContent).not.toMatch(/Reviewer scratch notes|Check internal traces/);
    expect(screen.queryByTestId('feedback-retry-button')).toBeNull();
  });

  it.each(['zh-CN', 'en-US'])('keeps reviewer notes private without denying a progress history on the collaboration tab in %s', async (language) => {
    await i18n.changeLanguage(language);
    reviewerCheckpoint(true);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    await screen.findByTestId('task-focus');
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabCollaboration') }));
    const panel = await screen.findByTestId('work-responsibility');
    expect(panel.textContent).toContain(language === 'zh-CN' ? '暂无可显示的进度汇报' : 'No progress report to display');
    expect(panel.textContent).toContain(i18n.t('collaboration.reservationEnded'));
    expect(panel.textContent).not.toContain(i18n.t('collaboration.noReport'));
    expect(panel.textContent).not.toMatch(/Reviewer scratch notes|Check internal traces|auditor/);
  });

  it.each([false, true])('keeps a later blocker and a return decision ahead of an old submission request (measured=%s)', async (measured) => {
    const model = reviewedTask({ measured, rejected: true, observationOverrides: { structured_waits: nextWait } });
    Object.assign(model.input.tasks.items[0], { phase: 'blocked', report: { completed: false, reportedAtUnixMs: NOW - 25 } });
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('work-structured-waits')).textContent).toContain(nextWait.items[0].what);
    expect(screen.getByTestId('task-focus').textContent).toContain(i18n.t('display.taskStatus.returned.label'));
    expect(screen.getByTestId('task-focus').textContent).toContain(i18n.t('acceptance.simulatedReview'));
    expect(container.textContent).not.toContain(oldRequest);
    expect(container.textContent).toContain(i18n.t('plan.detail.focus.earlier'));
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
    expect(await screen.findByText(oldRequest)).toBeTruthy();
  });

  it.each([2, 3])('does not use a return when round %s makes the latest decision ambiguous or obsolete', async (roundIndex) => {
    const model = reviewedTask({ rejected: true });
    const rounds = model.input.reviewRounds.items;
    rounds.push({ ...rounds[0], id: 'replacement', roundIndex, state: 'open' });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect(await screen.findByText(oldRequest)).toBeTruthy();
    expect(screen.getByTestId('task-focus').textContent).not.toContain(i18n.t('display.taskStatus.returned.label'));
  });

  it('keeps a new business wait ahead of an approval without repeating the old request', async () => {
    const model = reviewedTask({ measured: true, observationOverrides: { structured_waits: nextWait } });
    Object.assign(model.input.tasks.items[0], { phase: 'blocked', report: { completed: false, reportedAtUnixMs: NOW - 25 } });
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('work-structured-waits')).textContent).toContain(nextWait.items[0].what);
    expect(screen.queryByText(i18n.t('plan.detail.focus.simulatedReviewPassed'))).toBeNull();
    expect(container.textContent).not.toContain(oldRequest);
    expect(container.textContent).toContain(i18n.t('plan.detail.focus.earlier'));
  });

  it.each(['ready_for_review', 'reworking'])('keeps a later executor update after return in phase %s', async (phase) => {
    const model = reviewedTask({ rejected: true, observationOverrides: { progress: {
      phase, origin: { session_id: 's1' }, summary: 'Revised the refund total', next_action: 'Reconcile ledger entries',
      contract_matches_current: true, stale: false, reported_at_unix_ms: NOW - 10,
    } } });
    Object.assign(model.input.tasks.items[0], { phase, report: { completed: false, reportedAtUnixMs: NOW - 10 } });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect(await screen.findByText('Reconcile ledger entries')).toBeTruthy();
    expect(screen.getByText(i18n.t('plan.detail.focus.update'))).toBeTruthy();
  });

  it.each(['zh-CN', 'en-US'])('retires a simulated review request only in the current view in %s', async (language) => {
    await i18n.changeLanguage(language);
    reviewedTask();
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.querySelector('h2')?.textContent).toBe(language === 'zh-CN' ? '本轮模拟复核已通过' : 'This version passed simulated review');
    expect(focus.textContent).toContain(i18n.t('plan.detail.focus.afterReview.approvalAndMerge'));
    expect(focus.textContent).not.toMatch(/人工|human|已交付|delivered|已完成|completed/i);
    expect(container.textContent).toContain(i18n.t('plan.detail.focus.earlier'));
    expect(container.textContent).not.toContain(oldRequest);
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
    expect(await screen.findByText(oldRequest)).toBeTruthy();
    expect(container.textContent).toContain(i18n.t('plan.detail.focus.reportedNext'));
  });

  const repositoryRoute = {
    delivery_required: true, integration_required: true, delivery_channel: { registered_for_candidate: true },
    integration: null,
  };
  const simulatedFacts = {
    implemented: { status: 'satisfied' }, goal_closable: false, post_delivery_risk: { has_risk: false },
  };
  const mergedFacts = { ...simulatedFacts, merged: { status: 'satisfied' }, missing_required_stages: ['approved'] };

  it.each([
    { next: 'merge', collaboration: repositoryRoute, facts: simulatedFacts },
    ...(['prepared', 'leased', 'dispatched', 'unknown'] as const).map((state) => ({
      next: state === 'prepared' || state === 'leased' ? 'merge' as const : 'confirmMerge' as const,
      collaboration: { ...repositoryRoute, integration: { state, current_binding: true } }, facts: simulatedFacts,
    })),
    { next: 'completion', collaboration: {
      ...repositoryRoute, integration: { state: 'confirmed', current_binding: true },
    }, facts: mergedFacts },
  ] as const)('shows the next repository step after simulated review ($next)', async ({ next, collaboration, facts }) => {
    reviewedTask({ measured: true, publishedContract: workspaceContract, collaboration, facts });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const [focus] = await screen.findAllByTestId('task-focus');
    expect(focus.querySelector('h2')?.textContent).toBe(i18n.t('plan.detail.focus.simulatedReviewPassed'));
    expect(focus.textContent).toContain(i18n.t(`plan.detail.focus.afterReview.${next}`));
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.afterReview.approval'));
  });

  it.each([
    { simulated: false, state: 'dispatched', current: true },
    { simulated: false, state: 'unknown', current: false },
    { simulated: true, state: 'dispatched', current: false },
  ])('checks an unresolved merge before suggesting another one %o', async ({ simulated, state, current }) => {
    reviewedTask({
      measured: true, simulated, facts: simulatedFacts,
      collaboration: { ...repositoryRoute, integration: { state, current_binding: current } },
    });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const [focus] = await screen.findAllByTestId('task-focus');
    expect(focus.textContent).toContain(i18n.t('plan.detail.focus.afterReview.confirmMerge'));
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.afterReview.merge'));
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.afterReview.approvalAndMerge'));
  });

  it.each([
    { publishedContract: { ...workspaceContract, required_completion_stages: ['approved', 'merged'] } },
    { collaboration: { ...repositoryRoute, integration_required: false } },
    { collaboration: { ...repositoryRoute, delivery_channel: { registered_for_candidate: false } } },
    { collaboration: { ...repositoryRoute, integration: { state: 'confirmed', current_binding: false } }, facts: mergedFacts },
  ])('retains the formal approval gap without a matching default repository path %o', async (change) => {
    reviewedTask({ measured: true, publishedContract: workspaceContract, collaboration: repositoryRoute, facts: simulatedFacts, ...change });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const [focus] = await screen.findAllByTestId('task-focus');
    expect(focus.textContent).toContain(i18n.t('facts' in change
      ? 'plan.detail.focus.afterReview.approval' : 'plan.detail.focus.afterReview.approvalAndMerge'));
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.afterReview.completion'));
  });

  it.each([
    { facts: { ...simulatedFacts, post_delivery_risk: { has_risk: true } } },
    { collaboration: { ...repositoryRoute, recovery: { unknown_resource: true } } },
  ])('withholds the simulated next step when recovery or delivery is at risk %o', async (change) => {
    reviewedTask({ measured: true, publishedContract: workspaceContract, collaboration: repositoryRoute,
      facts: simulatedFacts, ...change });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.simulatedReviewPassed'));
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.afterReview.merge'));
    if ('collaboration' in change) expect(screen.getByText(i18n.t('inbox.page.recovery'))).toBeTruthy();
  });

  it.each([NOW - 101, NOW - 100, null, undefined, NOW + 1, NOW - 0.5])(
    'keeps the executor’s next step unless the decision demonstrably came later (decision=%s)', async (decidedAtUnixMs) => {
      const nextAction = '核对本周到账的退款金额';
      const model = reviewedTask({ nextAction });
      Object.assign(model.input.reviewRounds.items[0], { decidedAtUnixMs });
      const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
      expect((await screen.findByTestId('task-focus')).textContent).toContain('本轮模拟复核已通过');
      expect(container.querySelector('.work-detail-update')?.textContent).toContain(nextAction);
      expect(container.textContent).toContain(i18n.t('plan.detail.focus.update'));
    },
  );

  it('keeps the next step when the report receipt time is unknown on a measured read', async () => {
    const nextAction = '更新对账说明';
    reviewedTask({ measured: true, observationOverrides: { progress: {
      phase: 'ready_for_review', origin: { session_id: 's1' }, contract_matches_current: true, stale: false,
      next_action: nextAction, summary: '已收到退款凭证',
    } } });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect(await screen.findByText(nextAction)).toBeTruthy();
  });

  it.each([false, true])('shows only the outstanding stage for an approved version (delivery=%s)', async (delivery) => {
    reviewedTask({ measured: true, simulated: false, facts: delivery ? {
      merged: { status: 'satisfied' }, released_or_delivered: { status: 'pending' },
      missing_required_stages: ['released_or_delivered'],
    } : {} });
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const [focus] = await screen.findAllByTestId('task-focus');
    expect(focus.querySelector('h2')?.textContent).toBe('本轮复核已通过');
    expect(focus.textContent).toContain(delivery ? '等待交付' : '等待合并');
    expect(container.textContent).not.toContain(oldRequest);
  });

  it.each([
    { approval: { round_id: 'previous' } }, { approval: { status: 'invalidated' } },
    { approval: { approval_basis: 'agent_review' } }, { approval: { round_index: 1 } },
    { approval: { status: 'satisfied' } }, { review: { current_candidate: false } },
    { review: { candidate_digest: 'other' } }, { review: { state: 'rejected' } },
    { acceptanceEvidence: { candidate_current: false, review_current_candidate: false } },
    { facts: { contract_hash: 'other' } }, { facts: { verified: { status: 'revoked' } } },
    { facts: { post_delivery_risk: { invalidated_review_round_ids: ['round-2'] } } },
    { snapshotFreshness: 'stale' }, { snapshotRevision: '15' }, { snapshotContract: 'other' },
    { observationOverrides: { missing: { progress: 'permission_restricted' } } },
    { observationOverrides: { waiting_user: true } },
  ])('withholds the current review result on conflicting evidence %o', async (change) => {
    reviewedTask(change);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findAllByTestId('task-focus'))[0].textContent).not.toContain('复核已通过');
  });

  it('does not equate a simulated review with approval when no merge is required', async () => {
    reviewedTask({ facts: { merged: { status: 'not_applicable' }, missing_required_stages: ['approved'] } });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain('本轮模拟复核已通过');
    expect(focus.textContent).toContain('仍待批准');
    expect(focus.textContent).not.toMatch(/合并|交付|人工/);
  });

  it('does not let a past approval override a newer round or a real wait', async () => {
    const model = reviewedTask();
    model.input.reviewRounds.items.push({ ...model.input.reviewRounds.items[0], id: 'round-3', roundIndex: 3, state: 'open' });
    const { queryClient } = renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).not.toContain('复核已通过');
    reviewedTask({ observationOverrides: { structured_waits: {
      status: 'provided', contract_matches_current: true, items: [{
        waiting_on: { kind: 'group', name: '财务部' }, what: '核对汇率', since_unix_ms: NOW - 100, release_condition: '汇率已确认',
      }],
    } } });
    await act(async () => { await queryClient.invalidateQueries(); });
    expect((await screen.findByTestId('work-structured-waits')).textContent).toContain('核对汇率');
    expect(screen.queryByText('本轮模拟复核已通过')).toBeNull();
  });

  function rejectedMerge({
    blocked = false, targetChanged = false, active = true, ...overrides
  }: Partial<Parameters<typeof stubTaskMocks>[0]> & { blocked?: boolean; targetChanged?: boolean; active?: boolean } = {}) {
    const executionHealth = overrides.executionHealth ?? {
      state: blocked ? 'waiting' : 'progressing', reason: blocked ? 'structured_wait' : 'recent_progress_report',
      wait_since_unix_ms: blocked ? NOW - 1000 : null, needs_attention: false, wait_review_due: false,
    };
    const phase = blocked ? 'blocked' : 'integrating';
    const runtimeState = overrides.runtimeState ?? 'unclaimed';
    const model = restrictedActivity(true, {
      ...overrides, runtimeState, executionHealth,
      observationOverrides: {
        claim: null, current_progress: null,
        progress: {
          phase, summary: '订单金额已核对', next_action: '等待复核人检查',
          contract_matches_current: true, stale: false, reported_at_unix_ms: NOW - 100,
        },
        structured_waits: blocked ? {
          status: 'provided', contract_matches_current: true, reported_at_unix_ms: NOW - 100,
          items: [{
            waiting_on: { kind: 'external_party', name: '财务部' }, what: '确认入账范围',
            release_condition: '财务确认', since_unix_ms: NOW - 1000,
          }],
        } : null,
        collaboration: {
          review: { current_candidate: true, state: 'approved' },
          integration: { current_binding: active, state: 'rejected', target_changed: targetChanged },
        },
        five_facts: { merged: { status: 'pending' } },
        ...overrides.observationOverrides,
      },
    });
    Object.assign(model.input.tasks.items[0], {
      runtimeState, phase, started: false, integrated: false, integrationRejected: true, executionHealth,
    });
    return model;
  }

  it.each([
    ['zh-CN', false, false, '并入主线被退回'],
    ['zh-CN', true, true, '并入主线被退回，主线已变化'],
    ['en-US', true, false, 'The merge into the mainline was rejected'],
  ] as const)('shows a rejected merge alongside any real wait in %s (blocked=%s)', async (language, blocked, targetChanged, label) => {
    await i18n.changeLanguage(language);
    rejectedMerge({ blocked, targetChanged });
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.querySelector('h2')?.textContent).toBe(label);
    expect(container.textContent).not.toMatch(/等待复核人检查|current_binding|target_changed|integration_rejected/);
    if (blocked) expect(container.textContent).toContain('确认入账范围');
  });

  it.each([
    { active: false }, { snapshotFreshness: 'stale' }, { snapshotFreshness: 'failed' },
    { snapshotContract: 'superseded' }, { snapshotRevision: '15' }, { viewerOnOverview: 'M-003' },
    { observationOverrides: { workstream_id: 'WS-2' } },
    { observationOverrides: { missing: { progress: 'permission_restricted' } } },
    { executionHealth: { state: 'recovery', needs_attention: true } },
  ])('withholds rejection when blocked by a mismatched, restricted or recovery read %o', async (change) => {
    rejectedMerge(change);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).not.toContain('并入主线被退回');
  });

  it.each([
    { runtimeState: 'completed' },
    { observationOverrides: { runtime: { state: 'unclaimed', selected_completion_id: 'selected' } } },
  ])('keeps the completion summary when an earlier rejection is present %o', async (options) => {
    rejectedMerge(options);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    await screen.findByTestId('delivery-step-acceptance');
    expect(screen.getByTestId('task-focus').textContent).not.toContain('并入主线被退回');
  });

  it.each([true, false])('shows a current reported block even after release, without a merge decision (stale=%s)', async (stale) => {
    const model = rejectedMerge({
      blocked: true, executionHealth: { state: 'waiting', reason: 'reported_blocker' },
      observationOverrides: {
        collaboration: null, structured_waits: null, session: null,
        progress: { phase: 'blocked', reported_at_unix_ms: NOW - 100, contract_matches_current: true, stale },
      },
    });
    Object.assign(model.input.tasks.items[0], { integrationRejected: undefined });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain(i18n.t(stale ? 'plan.detail.focus.unavailable' : 'display.taskStatus.waiting.label'));
    expect(focus.textContent).not.toContain('并入主线被退回');
  });

  it('clears the rejection when the requested merge is no longer current', async () => {
    rejectedMerge();
    const { queryClient } = renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).toContain('并入主线被退回');
    const model = rejectedMerge({
      observationOverrides: { collaboration: { integration: { current_binding: true, state: 'prepared' } } },
    });
    Object.assign(model.input.tasks.items[0], { integrationRejected: undefined });
    await act(async () => { await queryClient.refetchQueries({ queryKey: ['team'] }); });
    await waitFor(() => expect(screen.getByTestId('task-focus').textContent).not.toContain('并入主线被退回'));
  });

  it.each([true, false])('does not resurrect an old review request (restricted activity=%s)', async (restricted) => {
    const model = rejectedMerge({
      observationOverrides: {
        progress: { phase: 'ready_for_review', contract_matches_current: true, stale: false, reported_at_unix_ms: NOW - 100 },
      },
    });
    if (!restricted) {
      model.freshness.authoritative.status = 'measured';
      model.input.activity.coverage = 'complete';
    }
    Object.assign(model.input.tasks.items[0], { phase: 'ready_for_review' });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).toContain('并入主线被退回');
  });

  it.each([false, true])('shows confirmed task facts without relying on restricted activity (reported=%s)', async (reported) => {
    const model = restrictedActivity(reported, { decisionForViewer: true });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain(reported ? '在做' : '等待首次进度汇报');
    expect(focus.textContent).not.toContain('暂时无法确认最新进展');
    expect(focus.textContent).not.toContain('等你决定');
    expect(focus.textContent).not.toContain(model.input.decisions.items[0].question);
  });

  it('shows an active wait without promoting a personal decision from a partial model', async () => {
    const health = { state: 'waiting', reason: 'open_wait' };
    const model = restrictedActivity(true, { executionHealth: health, decisionForViewer: true });
    Object.assign(model.input.tasks.items[0], { executionHealth: health });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain('在等');
    expect(focus.textContent).not.toContain('等你决定');
  });

  function waitBeforeReport(change: Partial<Parameters<typeof stubTaskMocks>[0]> = {}) {
    const health = {
      state: 'waiting', reason: 'open_wait', needs_attention: false, wait_review_due: false,
      wait_since_unix_ms: NOW - 1000, lease_live: true,
    };
    const model = restrictedActivity(false, {
      executionHealth: health, decisionForViewer: true, ...change,
      observationOverrides: {
        waiting_user: true, missing: { progress: 'not_reported_by_client' }, ...change.observationOverrides,
      },
    });
    Object.assign(model.input.tasks.items[0], { executionHealth: health });
    return model;
  }

  it.each(['zh-CN', 'en-US'])('shows a confirmed wait before the first report without assigning a decision in %s', async (language) => {
    await i18n.changeLanguage(language);
    const model = waitBeforeReport();
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain(i18n.t('display.taskStatus.waiting.label'));
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.mine'));
    expect(focus.textContent).not.toContain(model.input.decisions.items[0].question);
    expect(focus.textContent).not.toContain(i18n.t('display.pickup.meaning'));
    expect(container.textContent).not.toMatch(/open_wait|waiting_user|not_reported_by_client/);
    expect(screen.queryByTestId('feedback-retry-button')).toBeNull();
  });

  it('clears the wait on the same page when the reply arrives before a report', async () => {
    waitBeforeReport();
    const { queryClient } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain(i18n.t('display.taskStatus.waiting.label'));
    const model = restrictedActivity(false, {
      decisionForViewer: true, observationOverrides: { waiting_user: false },
      versions: { project_revision: '15', source_snapshot_id: 'source-1', coordinator_epoch: 'epoch-1' },
      snapshotRevision: '15',
    });
    model.input.decisions.items[0].state = 'replied';
    model.freshness.authoritative.project_revision = '15';
    await act(async () => { await queryClient.refetchQueries({ queryKey: ['team'] }); });
    await waitFor(() => expect(screen.getByTestId('task-focus').textContent).toContain(i18n.t('display.pickup.meaning')));
    expect(screen.getByTestId('task-focus').textContent).not.toContain(i18n.t('display.taskStatus.waiting.label'));
    expect(screen.queryByTestId('task-version-conflict')).toBeNull();
  });

  it.each([
    { observationOverrides: { waiting_user: false } },
    { observationOverrides: { missing: { progress: 'permission_restricted' } } },
    { observationOverrides: { claim: { state: 'active', lease_live: false } } },
    { snapshotFreshness: 'stale' },
    { snapshotContract: 'other' },
    { executionHealth: { state: 'waiting', reason: 'open_wait', wait_since_unix_ms: NOW - 2000 } },
    { executionHealth: { state: 'unknown', reason: 'awaiting_progress_report' } },
  ])('withholds an unconfirmed wait without a report %o', async (change) => {
    waitBeforeReport(change);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).toContain(i18n.t('plan.detail.focus.unavailable'));
    expect(screen.queryByText(i18n.t('plan.detail.focus.mine'))).toBeNull();
  });

  it.each([
    { snapshotRevision: '15' },
    { versions: undefined },
    { executionHealth: { state: 'progressing', reason: 'recent_progress_report', lease_live: false } },
    { executionHealth: { state: 'progressing', reason: 'recent_progress_report', report_stale: true } },
    { snapshotContract: 'other' },
    { snapshotFreshness: 'stale' },
    { viewerOnOverview: 'another' },
    { observationOverrides: { workstream_id: 'another' } },
    { observationOverrides: { claim: { state: 'active', lease_live: false } } },
    { observationOverrides: { session: { id: 'another', state: 'active' } } },
    { observationOverrides: { runtime: { state: 'claimed', recovery_blocked: true } } },
    { observationOverrides: { missing: { progress: 'permission_restricted' } } },
  ])('does not infer current progress from an unconfirmed task read %o', async (change) => {
    restrictedActivity(true, change);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('task-focus')).textContent).toContain('暂时无法确认最新进展');
  });

  it('does not carry forward a previous instruction when the current run awaits a report', async () => {
    const previous = 'Ask the manager to pick this up';
    stubPickup({ observationOverrides: { progress: { next_action: previous, contract_matches_current: true } } });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    await screen.findByTestId('task-focus');
    expect(screen.queryByText(previous)).toBeNull();
  });

  it('labels a pre-delivery report as historical when work has finished', async () => {
    stubTaskMocks({
      workId: 'T-107', title: '订单核对', status: 'verified',
      observationOverrides: { progress: {
        phase: 'waiting_dependency', contract_matches_current: true, reported_at_unix_ms: NOW - 100,
        summary: '尚未收到对账单', next_action: '等待财务确认',
      } },
    });
    const { container } = renderTaskDetail('/tasks/T-107?scope=P-001');
    await screen.findByTestId('delivery-step-acceptance');
    expect(container.querySelector('.work-detail-update h2')?.textContent).toBe(i18n.t('plan.detail.focus.earlier'));
    expect(screen.getByText('尚未收到对账单')).toBeTruthy();
    expect(screen.queryByText('等待财务确认')).toBeNull();
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
    expect(await screen.findByText('等待财务确认')).toBeTruthy();
  });

  it('renders zero human action buttons on a verified task and exposes 3 cohesive tabs with PageHeader meta', async () => {
    stubTaskMocks({ workId: 'T-107', title: '订单列表分页', status: 'verified' });
    const { container } = renderTaskDetail('/tasks/T-107?scope=P-001');

    expect(await screen.findByRole('heading', { level: 1, name: '订单列表分页' })).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId('work-acceptance-evidence')).toBeTruthy());

    // Zero human action controls on completed/healthy task.
    expect(screen.queryByTestId('inbox-tga004-actions')).toBeNull();
    expect(screen.queryByTestId('tga004-approve')).toBeNull();
    expect(screen.queryByTestId('tga004-rescue')).toBeNull();

    // The header identifies the people while the reference column links to the goal and project.
    expect(screen.getByTestId('task-detail-owner').textContent).toContain('林悦');
    expect(screen.getByTestId('task-detail-agent').textContent).toContain('Claude Code');
    expect(screen.getByTestId('task-detail-goals').textContent).toContain('订单闭环上线');
    expect(screen.getByTestId('task-detail-project').textContent).toContain('订单协作平台');

    // 3 cohesive tabs, zero duplicate source-state card, zero human-language violations, 0 axe violations.
    expect(screen.getAllByRole('tab').map((tab) => tab.textContent?.trim())).toEqual([
      '任务概览',
      '协作与依赖',
      '评审与记录',
    ]);
    expect(screen.queryByTestId('source-state-card')).toBeNull();
    expect(findHumanLanguageViolations(container)).toEqual([]);
    const results = await axe(container);
    expect(results.violations).toEqual([]);
  });

  it.each(['zh-CN', 'en-US'])('distinguishes recent activity from reported progress in %s', async (language) => {
    await i18n.changeLanguage(language);
    stubTaskMocks({ workId: 'T-102', title: 'Check orders', status: 'running', executionHealth: {
      state: 'activity_without_progress', needs_attention: true, wait_review_due: false, wait_since_unix_ms: null,
      reason: 'recent_activity_only', connectivity: 'unknown',
    } });
    renderTaskDetail('/tasks/T-102?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain(language === 'zh-CN' ? '近期有活动，但未见新进展' : 'Recent activity, but no new progress recorded');
    expect(focus.textContent).not.toMatch(/recent_activity_only|activity_without_progress|离线|disconnected/);
  });

  it('hides review approval buttons when the open review is assigned to someone else', async () => {
    stubTaskMocks({ workId: 'T-102', title: '接口第 3 版', status: 'review', viewerId: 'M-002', reviewerId: 'M-004' });
    renderTaskDetail('/tasks/T-102?scope=P-001');

    expect(await screen.findByRole('heading', { level: 1, name: '接口第 3 版' })).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId('work-acceptance-evidence')).toBeTruthy());
    expect((await screen.findByTestId('task-focus')).textContent).toContain('等许宁复核');
    expect(screen.queryByTestId('inbox-tga004-actions')).toBeNull();
  });

  it.each([false, true])('shows the viewer’s decision, impact and age with an older wait present: %s', async (multiple) => {
    const { input } = stubTaskMocks({
      workId: 'T-104', title: '空状态检查', status: 'running', viewerId: 'M-003', decisionForViewer: true,
    });
    const decision = input.decisions.items[0];
    if (multiple) {
      input.decisions.items.unshift({
        ...decision, id: 'Q-002', question: '默认展示几条示例订单', impact: '影响示例数据准备',
        allowedResponderIds: ['M-002'], createdAtUnixMs: NOW - 5 * DAY,
      });
    }
    renderTaskDetail('/tasks/T-104?scope=P-001');
    await screen.findByTestId('work-acceptance-evidence');
    const focus = (await screen.findByTestId('task-focus')).textContent;
    expect(focus).toContain('等你决定');
    expect(focus).toContain(decision.question);
    expect(focus).toContain(decision.impact);
    if (multiple) {
      expect(screen.getByTestId('task-focus').querySelector('h2')?.textContent).toBe(decision.question);
      expect(focus).toContain('默认展示几条示例订单');
    }
    expect(focus).toMatch(/已等\s*2\s*天/);
  });

  it.each(['zh-CN', 'en-US'])('keeps decision limits without exposing workspace or revision details in %s', async (language) => {
    await i18n.changeLanguage(language);
    const { input } = stubTaskMocks({
      workId: 'T-104', title: 'Shipping terms', status: 'running', decisionForViewer: true,
    });
    const zh = language === 'zh-CN';
    const ask = zh ? '是否采用新的运费规则？' : 'Should we use the new shipping rates?';
    const limit = zh ? '确认前不得发布。' : 'Do not publish before confirmation.';
    const code = 'rates-82c714db694825fa-web';
    const policy = zh ? `workspace_id 为 ${code}，scope_paths 仅限 cost.ts。` : `workspace_id is ${code}, scope_paths only include cost.ts.`;
    const record = 'origin/main 1af76d2 merge_no_ff billing/rate-check b17a293';
    Object.assign(input.decisions.items[0], {
      question: ask + ' ' + policy,
      impact: (zh ? `即便采用 ${record}，` : `Even with ${record}, `) + limit,
    });
    renderTaskDetail('/tasks/T-104?scope=P-001');
    const focus = (await screen.findByTestId('task-focus')).textContent;
    expect(focus).toContain(ask);
    expect(focus).toContain(limit);
    expect(focus).toContain(zh ? '变更范围 仅限 相关文件' : 'files in scope only include the related file');
    expect(focus).not.toMatch(/82c714db|workspace_id|scope_paths|merge_no_ff|1af76d2|billing\/rate-check|b17a293|相关操作|related operation/);
  });

  it('names the actual responder when the viewer cannot answer', async () => {
    const { input } = stubTaskMocks({
      workId: 'T-104', title: '空状态检查', status: 'running', viewerId: 'M-003', decisionForViewer: true,
    });
    input.decisions.items[0].allowedResponderIds = ['M-002'];
    renderTaskDetail('/tasks/T-104?scope=P-001');
    await screen.findByTestId('work-acceptance-evidence');
    const focus = (await screen.findByTestId('task-focus')).textContent;
    expect(focus).toContain('等林悦回答');
    expect(focus).not.toContain('等你决定');
  });

  it.each<[string, (model: ReturnType<typeof buildOverviewModel>) => void]>([
    ['already answered', ({ input }) => { input.decisions.items[0].state = 'replied'; }],
    ['historical', ({ input }) => { input.decisions.items[0].current = false; }],
    ['absent', ({ input }) => { input.decisions.items = []; }],
    ['duplicate decision', ({ input }) => { input.decisions.items.push({ ...input.decisions.items[0], state: 'replied' }); }],
    ['another task project', ({ input }) => { input.tasks.items[0].projectId = 'P-002'; }],
    ['another overview project', (model) => { model.project = 'P-002'; }],
    ['another task', ({ input }) => { input.decisions.items[0].taskId = 'T-105'; }],
    ['stale', ({ freshness }) => { freshness.authoritative.status = 'stale'; }],
    ['unmeasured', ({ freshness }) => { freshness.authoritative.status = 'not_measured'; }],
    ['cancelled task', ({ input }) => { input.tasks.items[0].runtimeState = 'cancelled'; }],
    ['archived task', ({ input }) => { input.tasks.items[0].runtimeState = 'archived'; }],
    ['completed task', ({ input }) => { input.tasks.items[0].runtimeState = 'completed'; }],
  ])('does not promote a decision when its evidence is inapplicable (%s)', async (_reason, change) => {
    const model = stubTaskMocks({
      workId: 'T-104', title: '空状态检查', status: 'running', viewerId: 'M-003', decisionForViewer: true,
    });
    const { question, impact } = model.input.decisions.items[0];
    change(model);
    renderTaskDetail('/tasks/T-104?scope=P-001');
    await screen.findByTestId('work-acceptance-evidence');
    const focus = (await screen.findByTestId('task-focus')).textContent ?? '';
    expect(focus).not.toContain('等你决定');
    expect(focus).not.toContain(question);
    expect(focus).not.toContain(impact);
  });

  it.each(['no responder', 'unknown viewer', 'viewer in a different project'])('does not guess who should respond with %s', async (condition) => {
    const { input } = stubTaskMocks({
      workId: 'T-104', title: '空状态检查', status: 'running',
      viewerId: condition === 'unknown viewer' ? '' : 'M-003', decisionForViewer: true,
    });
    input.decisions.items[0].allowedResponderIds = condition === 'no responder' ? [] : ['M-003'];
    if (condition === 'viewer in a different project') input.options.views.me.projectId = 'P-002';
    renderTaskDetail('/tasks/T-104?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain(input.decisions.items[0].question);
    expect(focus.textContent).not.toContain('等你决定');
    expect(focus.querySelector('.task-focus-instruction')).toBeNull();
  });

  it.each([
    { viewerOnOverview: 'M-004' },
    { snapshotRevision: '15' },
    { snapshotContract: 'changed' },
  ])('keeps the report visible without personal prompts when sources disagree %o', async (conflict) => {
    stubTaskMocks({
      workId: 'T-104', title: '空状态检查', status: 'running', decisionForViewer: true, ...conflict,
    });
    renderTaskDetail('/tasks/T-104?scope=P-001');
    await screen.findByTestId('work-acceptance-evidence');
    expect((await screen.findByTestId('task-focus')).textContent).toContain('暂时无法确认最新进展');
    expect(screen.queryByText('等你决定')).toBeNull();
  });

  const releasedClaim = { id: 'claim-1', state: 'released', lease_live: false, epoch_matches_current: true };
  const settledExecution = {
    execution_id: 'run-1', claim_id: releasedClaim.id, state: 'succeeded', effects_settled: true, recovery_blocked: false,
  };

  const elapsedExecution = {
    ...settledExecution, fence: '2', work_id: 'T-200', session_id: 's1', contract_hash: 'c1', contract_matches_current: true,
    lease_live: false, epoch_matches_current: true, previous_epoch_review_required: false, terminal_reported: true,
  };
  const elapsedRuntime = { state: 'claimed', last_fence: '2', recovery_blocked: false };
  const elapsedRecovery = {
    expired_claim: true, unsettled_execution: false, claim_binding_changed: false, unknown_resource: false,
  };

  it.each([
    { language: 'zh-CN', measured: true, formal: false },
    { language: 'en-US', measured: false, formal: false },
    { language: 'zh-CN', measured: true, formal: true },
  ])('preserves the repository approval policy after a settled lease expires ($language, formal=$formal)', async ({
    language, measured, formal,
  }) => {
    await i18n.changeLanguage(language);
    reviewedTask({
      measured, runtimeState: 'claimed', facts: simulatedFacts,
      publishedContract: formal ? { ...workspaceContract, required_completion_stages: ['approved', 'merged'] } : workspaceContract,
      collaboration: { ...repositoryRoute, claim_present: true, recovery: elapsedRecovery },
      observationOverrides: { runtime: elapsedRuntime, claim: null, execution: elapsedExecution },
    });
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.querySelector('h2')?.textContent).toBe(i18n.t('plan.detail.focus.simulatedReviewPassed'));
    expect.soft(focus.querySelector('.task-focus-instruction')?.textContent).toBe(i18n.t(formal
      ? 'plan.detail.focus.afterReview.approvalAndMerge' : 'plan.detail.focus.afterReview.merge'));
    expect(container.textContent).not.toContain(i18n.t('inbox.page.recovery'));
  });

  it.each([
    { execution: null },
    { claim: undefined },
    { runtime: { ...elapsedRuntime, last_fence: '3' } },
    { runtime: { ...elapsedRuntime, last_fence: undefined } },
    { execution: { ...elapsedExecution, work_id: 'other' } },
    { execution: { ...elapsedExecution, contract_hash: 'other' } },
    { execution: { ...elapsedExecution, lease_live: true } },
    { execution: { ...elapsedExecution, fence: undefined } },
    { execution: { ...elapsedExecution, state: 'unknown' } },
    { execution: { ...elapsedExecution, effects_settled: false } },
    { execution: { ...elapsedExecution, terminal_reported: false } },
    { execution: { ...elapsedExecution, contract_matches_current: false } },
    { execution: { ...elapsedExecution, epoch_matches_current: false } },
    { execution: { ...elapsedExecution, previous_epoch_review_required: true } },
    { execution: { ...elapsedExecution, claim_id: null } },
    { claim: { ...releasedClaim, state: 'active', id: 'different-claim' } },
    { recovery: { claim_binding_changed: true } },
    { recovery: { unsettled_execution: true } },
    { recovery: { unknown_resource: true } },
    { recovery: { claim_binding_changed: undefined } },
  ])('retains the recovery warning for unconfirmed settlement after expiry %o', async ({ recovery, ...change }) => {
    reviewedTask({
      measured: true, runtimeState: 'claimed', facts: simulatedFacts, publishedContract: workspaceContract,
      collaboration: { ...repositoryRoute, claim_present: true, recovery: { ...elapsedRecovery, ...recovery } },
      observationOverrides: { runtime: elapsedRuntime, claim: null, execution: elapsedExecution, ...change },
    });
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(container.textContent).toContain(i18n.t('inbox.page.recovery'));
    expect(focus.querySelector('.task-focus-instruction')?.textContent).not.toBe(i18n.t('plan.detail.focus.afterReview.merge'));
  });

  it('does not disclose the next repository step when progress is restricted after expiry', async () => {
    reviewedTask({
      measured: true, runtimeState: 'claimed', facts: simulatedFacts, publishedContract: workspaceContract,
      collaboration: { ...repositoryRoute, claim_present: true, recovery: elapsedRecovery },
      observationOverrides: { runtime: elapsedRuntime, claim: null, execution: elapsedExecution, missing: { progress: 'permission_restricted' } },
    });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.simulatedReviewPassed'));
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.afterReview.merge'));
  });

  it.each([
    ['progressing', 'recent_progress_report', NOW - 25, false, true],
    ['unknown', 'no_live_claim', NOW - 25, false, true],
    ['progressing', 'recent_progress_report', NOW - 75, false, true],
    ['unknown', 'no_live_claim', NOW - 75, false, true],
    ['unknown', 'clock_mismatch', NOW - 25, false, false],
    ['progressing', 'recent_progress_report', NOW - 25, true, false],
    ['progressing', 'recent_progress_report', NOW + 1, false, false],
  ] as const)('checks reviewer progress separately from the approved version (%s, %s, %s, blocked=%s)', async (
    state, reason, stamp, blocked, visible,
  ) => {
    const health = { state, reason, needs_attention: false, wait_review_due: false };
    const model = reviewedTask({
      measured: true, facts: simulatedFacts, publishedContract: workspaceContract,
      approval: { reviewer_actor_id: 'reviewer' },
      collaboration: { ...repositoryRoute, claim_present: true, recovery: elapsedRecovery },
      observationOverrides: {
        runtime: elapsedRuntime, claim: null, execution: elapsedExecution, execution_health: health,
        session: { id: 's2', state: 'active' },
        progress: { phase: 'reviewing', origin: { session_id: 's2', actor_id: 'reviewer' },
          checkpoint_id: 'decision', contract_matches_current: true, reported_at_unix_ms: stamp,
          blockers: blocked ? ['Confirm the transfer'] : [] },
        structured_waits: { ...nextWait, reported_at_unix_ms: stamp, checkpoint_id: 'decision', items: [] },
      },
    });
    Object.assign(model.input.tasks.items[0], {
      phase: 'reviewing', executionHealth: health, report: { completed: false, reportedAtUnixMs: stamp },
    });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent?.includes(i18n.t('plan.detail.focus.afterReview.merge'))).toBe(visible);
  });

  const handoffNext = '核对主线上的退款金额并记录结果';
  const handoffFocus = '.task-focus:not(.task-focus-delivery)';
  function deliveryHandoff({
    measured = false, blocked = false, waiting = false, waitingUser = false,
    actor = 'coordinator', client = 'delivery-client', session = 's3', current = true,
    integrated = true, reportFreshness = 'measured', receivedAt = NOW - 30,
  } = {}) {
    const health = { state: 'progressing', reason: 'recent_progress_report', needs_attention: false, wait_review_due: false };
    const stamp = { checkpoint_id: 'delivery', reported_at_unix_ms: NOW - 30, contract_matches_current: true };
    const phase = 'integrating';
    const model = reviewedTask({
      measured, received: { status: reportFreshness, at_unix_ms: receivedAt },
      facts: mergedFacts, publishedContract: workspaceContract,
      approval: { reviewer_actor_id: 'reviewer' }, review: { author_actor_id: 'writer' },
      collaboration: { ...repositoryRoute, claim_present: true, recovery: elapsedRecovery,
        integration: { state: 'confirmed', current_binding: current } },
      observationOverrides: {
        runtime: elapsedRuntime, claim: null, waiting_user: waitingUser, execution_health: health,
        execution: { ...elapsedExecution, origin: { session_id: 's1', actor_id: 'writer' } },
        session: { id: 's3', actor_id: 'coordinator', client_id: 'delivery-client', state: 'active' },
        progress: { ...stamp, phase, origin: { session_id: session, actor_id: actor, client_id: client }, reported_contract_hash: 'c1',
          stale: false, summary: '退款计算已合入主线', next_action: handoffNext, blockers: blocked ? ['缺少退款凭证'] : [] },
        structured_waits: waiting ? nextWait : { ...stamp, status: 'provided', items: [] },
      },
    });
    Object.assign(model.input.tasks.items[0], { phase, integrated, executionHealth: health,
      report: { completed: false, stale: false, reportedAtUnixMs: stamp.reported_at_unix_ms } });
    Object.assign(model.input.reviewRounds.items[0], { reviewerActorId: 'reviewer' });
  }

  it.each(['zh-CN', 'en-US'])('keeps the reviewed outcome and the later delivery handoff together in %s', async language => {
    await i18n.changeLanguage(language);
    deliveryHandoff({ measured: language === 'en-US' });
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    await screen.findByTestId('delivery-step-integration');
    const focus = container.querySelector(handoffFocus)!;
    expect.soft(focus.querySelector('h2')?.textContent).toBe(i18n.t('plan.detail.focus.simulatedReviewPassed'));
    expect.soft(focus.querySelector('.task-focus-instruction')?.textContent).toBe(i18n.t('plan.detail.focus.afterReview.completion'));
    expect(container.querySelector('.work-detail-next + span')?.textContent).toBe(handoffNext);
  });

  it.each([
    { blocked: true }, { waitingUser: true }, { actor: 'another-reporter' }, { client: 'another-client' }, { current: false },
    { session: 'another-session' }, { integrated: false }, { receivedAt: NOW - 80 },
    { reportFreshness: 'stale' }, { reportFreshness: 'failed' }, { reportFreshness: 'not_measured' },
  ])('does not promote a blocked or mismatched delivery handoff %o', async change => {
    deliveryHandoff(change);
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    await screen.findByTestId('delivery-step-integration');
    const focus = container.querySelector(handoffFocus)!;
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.afterReview.completion'));
  });

  it('shows a newer independent wait ahead of a delivery handoff', async () => {
    deliveryHandoff({ waiting: true });
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('work-structured-waits')).textContent).toContain(nextWait.items[0].what);
    expect(container.querySelector(handoffFocus)).toBeNull();
  });

  it.each([true, false])('retains the approval alongside only an earlier submission wait (earlier=%s)', async earlier => {
    reviewedTask({
      measured: true, facts: simulatedFacts, publishedContract: workspaceContract,
      collaboration: { ...repositoryRoute, claim_present: true, recovery: elapsedRecovery },
      observationOverrides: { runtime: elapsedRuntime, claim: null, execution: elapsedExecution,
        reporting: { stale_after_ms: 900_000 },
        structured_waits: earlier ? { ...nextWait, checkpoint_id: 'submission', reported_at_unix_ms: NOW - 100 } : nextWait },
    });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const wait = await screen.findByTestId('work-structured-waits');
    expect(wait.textContent).toContain(nextWait.items[0].what);
    expect(wait.textContent).toContain(i18n.t(earlier ? 'plan.detail.reportedWaits' : 'plan.detail.waitsTitle'));
    const focus = screen.queryByTestId('task-focus');
    if (earlier) expect(focus?.textContent).toContain(i18n.t('plan.detail.focus.afterReview.merge'));
    else expect(focus).toBeNull();
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
    expect((await screen.findByTestId('work-structured-waits')).textContent)
      .toContain(i18n.t(earlier ? 'plan.detail.reportedWaits' : 'plan.detail.waitsTitle'));
  });

  const currentOpenRound = {
    id: 'open-round', taskId: 'T-200', roundIndex: 2, current: true, state: 'open', openedAtUnixMs: NOW - 930_000,
  };
  function pendingReviewAfterReport(change: Record<string, unknown> = {}, reviewDigest?: string) {
    const digest = 'd'.repeat(64);
    const phase = 'ready_for_review';
    const stamp = { checkpoint_id: 'submission', reported_at_unix_ms: NOW - 900_001, contract_matches_current: true };
    const executionHealth = { state: 'waiting', reason: 'review_pending', needs_attention: false, wait_review_due: false,
      wait_since_unix_ms: currentOpenRound.openedAtUnixMs, report_stale: true, lease_live: true };
    const model = restrictedActivity(true, {
      executionHealth,
      acceptanceEvidence: { status: 'not_provided', basis: 'contract_examples_absent', candidate_digest: digest,
        candidate_current: true, review_current_candidate: true, review_state: 'open', items: null },
      observationOverrides: {
        runtime: elapsedRuntime, waiting_user: false, dependencies_ready_advisory: true,
        claim: { ...releasedClaim, state: 'active', lease_live: true },
        execution: { ...elapsedExecution, lease_live: true },
        collaboration: { facts_truncated: false, claim_present: true, recovery: { ...elapsedRecovery, expired_claim: false },
          candidate: { current: true, digest }, publication: { phase: 'confirmed' },
          review: { id: currentOpenRound.id, state: 'open', current_candidate: true, candidate_digest: reviewDigest ?? digest } },
        reporting: { stale_after_ms: 900_000 },
        progress: { ...stamp, phase, origin: { session_id: 's1' }, reported_contract_hash: 'c1', blockers: [],
          stale: true, summary: '退款金额已核对', next_action: oldRequest },
        structured_waits: { ...stamp, status: 'provided', items: [{
          waiting_on: { kind: 'person', name: 'Finance lead' }, what: oldRequest,
          since_unix_ms: currentOpenRound.openedAtUnixMs, release_condition: 'Refund total reviewed',
        }] },
        ...change,
      },
    });
    Object.assign(model.input.tasks.items[0], { phase, executionHealth,
      report: { completed: false, stale: true, reportedAtUnixMs: stamp.reported_at_unix_ms } });
    Object.assign(model.input.reviewRounds, { items: [currentOpenRound] });
    return model;
  }

  it.each(['zh-CN', 'en-US'])('keeps an open review visible after the submission report ages in %s', async language => {
    await i18n.changeLanguage(language);
    pendingReviewAfterReport();
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    const update = container.querySelector('.work-detail-update');
    expect(update?.textContent).toContain(i18n.t('plan.detail.focus.earlier'));
    expect(update?.textContent).toContain('退款金额已核对');
    expect(container.textContent).not.toContain(oldRequest);
    expect(focus.querySelector('h2')?.textContent).toBe(i18n.t('display.taskStatus.review.label'));
    expect(focus.querySelector('.task-focus-instruction')).toBeNull();
    expect(screen.queryByTestId('work-structured-waits')).toBeNull();
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
    expect((await screen.findByTestId('work-structured-waits')).textContent).toContain(oldRequest);
  });

  it.each([
    { rounds: [] },
    { rounds: [{ ...currentOpenRound, id: 'another-round' }] },
    { rounds: [currentOpenRound, { ...currentOpenRound, id: 'duplicate' }] },
    { rounds: [{ ...currentOpenRound, current: false }] },
    { rounds: [{ ...currentOpenRound, openedAtUnixMs: NOW - 10 }] },
    { dependencies_ready_advisory: false },
    { reviewDigest: 'e'.repeat(64) },
    { runtime: { ...elapsedRuntime, recovery_blocked: true } },
    { waiting_user: true },
  ])('does not promote an unconfirmed or blocked review %o', async ({ rounds, reviewDigest, ...change }) => {
    const model = pendingReviewAfterReport(change, reviewDigest);
    if (rounds) Object.assign(model.input.reviewRounds, { items: rounds });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.querySelector('h2')?.textContent).not.toBe(i18n.t('display.taskStatus.review.label'));
  });

  it('keeps a later independent wait ahead of the open review', async () => {
    pendingReviewAfterReport({ structured_waits: nextWait });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    expect((await screen.findByTestId('work-structured-waits')).textContent).toContain(nextWait.items[0].what);
    expect(screen.queryByTestId('task-focus')).toBeNull();
  });

  function previousDependency(change: Record<string, unknown> = {}, live = false) {
    const stamp = { checkpoint_id: 'stock-check', reported_at_unix_ms: NOW - 100, contract_matches_current: true };
    const phase = 'waiting_dependency';
    const executionHealth = { state: 'waiting', reason: 'structured_wait', needs_attention: false,
      wait_review_due: false, wait_since_unix_ms: NOW - 300, report_stale: true, lease_live: live };
    const model = restrictedActivity(true, {
      executionHealth,
      observationOverrides: {
        runtime: elapsedRuntime, execution: { ...elapsedExecution, lease_live: live }, waiting_user: false,
        claim: { ...releasedClaim, state: 'active', lease_live: live },
        collaboration: { claim_present: true, facts_truncated: false, recovery: { ...elapsedRecovery, expired_claim: !live } },
        progress: { ...stamp, phase, origin: { session_id: 's1' }, reported_contract_hash: 'c1',
          stale: true, summary: '已整理订单', next_action: '请等仓库发货' },
        structured_waits: { ...nextWait, ...stamp },
        ...change,
      },
    });
    Object.assign(model.input.tasks.items[0], {
      phase, executionHealth, report: { completed: false, stale: true, reportedAtUnixMs: stamp.reported_at_unix_ms },
    });
    return model;
  }

  it.each([
    ['zh-CN', false], ['en-US', false], ['zh-CN', true], ['en-US', true],
  ] as const)('explains how to resume after an earlier wait without claiming it is current in %s (live=%s)', async (language, live) => {
    await i18n.changeLanguage(language);
    const model = previousDependency({}, live);
    if (language === 'zh-CN') {
      Object.assign(model.input.activity, { coverage: 'complete', items: [], reason: undefined });
      model.freshness.authoritative.status = 'measured';
    }
    const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.querySelector('h2')?.textContent).toBe(i18n.t('plan.detail.focus.attemptEnded'));
    expect(focus.querySelector('.task-focus-instruction')?.textContent).toBe(i18n.t('plan.detail.focus.checkDependency'));
    expect(container.textContent).not.toContain(i18n.t('inbox.page.recovery'));
    expect(container.textContent).not.toContain('请等仓库发货');
    expect(screen.queryByTestId('work-structured-waits')).toBeNull();
  });

  it.each([
    { waiting_user: true },
    { execution: { ...elapsedExecution, session_id: 'another-session' } },
    { runtime: { ...elapsedRuntime, last_fence: '3' } },
    { missing: { progress: 'permission_restricted' } },
  ])('does not suggest resuming an unconfirmed or inaccessible wait %o', async change => {
    previousDependency(change);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.checkDependency'));
  });

  it.each([
    { runtime: { ...elapsedRuntime, last_fence: '3' } },
    { execution: { ...elapsedExecution, lease_live: true, claim_id: 'another-claim' } },
    { execution: { ...elapsedExecution, lease_live: true, session_id: 'another-session' } },
    { execution: { ...elapsedExecution, lease_live: true, effects_settled: false } },
    { session: { state: 'active', id: 'new-session' } },
    { waiting_user: true },
  ])('withholds the previous dependency on a live lease with conflicting facts %o', async change => {
    previousDependency(change, true);
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.checkDependency'));
  });

  it.each(['dependency', 'decision'])('keeps a current %s ahead of the old wait when activity is restricted', async kind => {
    const model = previousDependency({}, true);
    if (kind === 'dependency') {
      Object.assign(model.input.dependencies, {
        items: [{ id: 'stock', consumerTaskId: 'T-200', providerTaskId: 'shipping', satisfied: false }],
      });
    } else {
      Object.assign(model.input.decisions, { items: [{ id: 'date', taskId: 'T-200', state: 'open', current: true }] });
    }
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).not.toContain(i18n.t('plan.detail.focus.checkDependency'));
  });

  it.each([{ structured_waits: nextWait }, { progress: null }, { structured_waits: nextWait, live: true }])(
    'keeps a separately confirmed wait ahead of a previous dependency %o', async ({ live, ...change }) => {
      previousDependency(change, live);
      const { container } = renderTaskDetail('/tasks/T-200?scope=P-001');
      expect((await screen.findByTestId('work-structured-waits')).textContent).toContain('Confirm the settlement date');
      expect(container.textContent).not.toContain(i18n.t('plan.detail.focus.checkDependency'));
    },
  );

  it('follows a current reviewed version after its executor has released the work', async () => {
    const model = reviewedTask({
      measured: true, runtimeState: 'unclaimed', publishedContract: workspaceContract,
      collaboration: repositoryRoute, facts: simulatedFacts,
      observationOverrides: { claim: releasedClaim, execution: settledExecution },
    });
    model.input.tasks.items[0].runtimeState = 'unclaimed';
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const focus = await screen.findByTestId('task-focus');
    expect(focus.textContent).toContain(i18n.t('plan.detail.focus.simulatedReviewPassed'));
    expect(focus.textContent).toContain(i18n.t('plan.detail.focus.afterReview.merge'));
  });

  it('distinguishes cancellation before dispatch from unsettled effects', () => {
    const execution = { ...settledExecution, state: 'cancelled', cancel_requested: true,
      terminal_reported: false, effects_settled: false };
    for (const unsettled of [false, true]) {
      const observation = { claim: releasedClaim, execution,
        collaboration: { facts_truncated: false, recovery: { unsettled_execution: unsettled } } };
      expect(hasAbnormalLock({ observation }, 'waiting')).toBe(unsettled);
    }
  });

  it('keeps the pending review visible after a settled execution releases its claim without a recovery alert', async () => {
    const model = stubTaskMocks({
      workId: 'T-102', title: '接口第 3 版', status: 'review', runtimeState: 'unclaimed',
      executionHealth: { state: 'waiting', reason: 'review_pending', needs_attention: false },
      observationOverrides: { claim: releasedClaim, execution: settledExecution, session_execution: settledExecution },
    });
    model.input.tasks.items[0].runtimeState = 'unclaimed';
    renderTaskDetail('/tasks/T-102?scope=P-001');
    await screen.findByTestId('work-acceptance-evidence');
    expect((await screen.findByTestId('task-focus')).textContent).toContain('等许宁复核');
    expect(screen.queryByText(i18n.t('inbox.page.recovery'))).toBeNull();
  });

  it.each([
    { claim: { ...releasedClaim, state: 'expired' }, execution: undefined },
    { claim: { ...releasedClaim, state: 'active' }, execution: undefined },
    { claim: { ...releasedClaim, epoch_matches_current: false } },
    { runtime: { state: 'unclaimed', recovery_blocked: true } },
    { execution: { ...settledExecution, recovery_blocked: true } },
    { execution: { ...settledExecution, effects_settled: false } },
    { execution: { ...settledExecution, terminal_reported: false } },
    { execution_health: { state: 'recovery', reason: 'unresolved_effects', needs_attention: true,
      wait_review_due: false, wait_since_unix_ms: null } },
    { collaboration: { facts_truncated: false, recovery: { unknown_resource: true } } },
    { collaboration: { facts_truncated: false, recovery: { unsettled_execution: true } } },
    { collaboration: { facts_truncated: false, recovery: { claim_binding_changed: true } } },
    { collaboration: { facts_truncated: false, recovery: { expired_claim: true } } },
  ])('keeps recovery visible for an expired claim or independent recovery signal %o', (change) => {
    const observation = { claim: releasedClaim, execution: settledExecution, ...change };
    expect(hasAbnormalLock({ runtime: { state: 'unclaimed' }, observation }, 'review')).toBe(true);
  });

  it.each([true, false])('uses the lease to judge recovery when the last report is old (live: %s)', async (leaseLive) => {
    stubTaskMocks({
      workId: 'T-104', title: '空状态检查', status: 'stalled', viewerId: 'M-003', decisionForViewer: true, leaseLive,
    });
    renderTaskDetail('/tasks/T-104?scope=P-001');
    await screen.findByTestId('work-acceptance-evidence');
    const recovery = i18n.t('inbox.page.recovery');
    if (leaseLive) {
      expect(screen.queryByText(recovery)).toBeNull();
      expect((await screen.findByTestId('task-focus')).textContent).toContain('等你决定');
    } else {
      expect(await screen.findByText(recovery)).toBeTruthy();
    }
  });

  it.each(['zh-CN', 'en-US'])('keeps outstanding decisions, reviews and recovery read-only in %s', async (language) => {
    await act(async () => { await i18n.changeLanguage(language); });
    for (const status of ['stalled', 'review'] as const) {
      stubTaskMocks({
        workId: 'T-104', title: '空状态检查', status, viewerId: 'M-002',
        decisionForViewer: status === 'stalled', reviewerId: 'M-002',
      });
      const page = renderTaskDetail('/tasks/T-104?scope=P-001' + (status === 'review' ? '&round=round-1' : ''));
      await screen.findByTestId(status === 'review' ? 'review-absent' : 'work-acceptance-evidence');
      if (status === 'stalled') expect(await screen.findByText(i18n.t('inbox.page.recovery'))).toBeTruthy();
      expect(screen.queryByRole('textbox')).toBeNull();
      expect(screen.queryByTestId('inbox-tga004-actions')).toBeNull();
      expect(screen.queryByTestId('tga004-rescue')).toBeNull();
      expect(vi.mocked(fetch).mock.calls.some(([url]) => String(url).includes('/api/team/action'))).toBe(false);
      expect(findHumanLanguageViolations(page.container)).toEqual([]);
      page.unmount();
    }
  });

  it.each(['completed', 'done', 'verified', 'claimed', 'delivered'])('does not infer verification or a report from raw %s', (state) => {
    const input = { workId: 'one', derivedTask: null, derivedOverview: null };
    expect(resolveTaskStatus({ ...input, fallbackStatus: state })).toBe('unknown');
    expect(resolveTaskStatus({ ...input, snapshot: { runtime: { state } } })).toBe('unknown');
  });

  it('keeps a blocked task distinct from returned work and a reported result distinct from closure', () => {
    const input = { workId: 'one', derivedTask: null, derivedOverview: null };
    expect(resolveTaskStatus({ ...input, fallbackStatus: 'blocked' })).toBe('waiting');
    expect(resolveTaskStatus({ ...input, snapshot: {
      runtime: { state: 'blocked' },
      observation: { collaboration: { review: { state: 'rejected', current_candidate: false } } },
    } })).toBe('waiting');
    expect(resolveTaskStatus({ ...input, snapshot: { observation: { progress: { phase: 'delivered' } } } })).toBe('claimed');
  });

  it.each(['zh-CN', 'en-US'])('keeps a stale wait report in history without claiming a current wait in %s', async (language) => {
    await i18n.changeLanguage(language);
    const workId = 'packing';
    const reportedAt = NOW - 30 * 60_000;
    const stamp = { checkpoint_id: 'stock-check', reported_at_unix_ms: reportedAt, contract_matches_current: true };
    const phase = 'waiting_dependency';
    const executionHealth = { state: 'waiting', reason: 'structured_wait', needs_attention: false,
      wait_review_due: false, wait_since_unix_ms: reportedAt };
    const request = 'Confirm the stock count';
    const model = stubTaskMocks({
      workId, title: 'Pack the shipment', status: 'running', runtimeState: 'claimed', leaseLive: true,
      executionHealth: { ...executionHealth, report_stale: true },
      observationOverrides: {
        reporting: { stale_after_ms: 15 * 60_000 },
        progress: { ...stamp, phase, stale: true, summary: 'The packing list is ready' },
        structured_waits: { ...stamp, status: 'provided', items: [{
          waiting_on: { kind: 'group', name: 'Warehouse' }, what: request,
          since_unix_ms: reportedAt, release_condition: 'Stock confirmed',
        }] },
      },
    });
    Object.assign(model.input.tasks.items[0], {
      phase, executionHealth, report: { completed: false, stale: true, reportedAtUnixMs: reportedAt },
    });
    renderTaskDetail(`/tasks/${workId}?scope=${model.project}`);
    const focus = await screen.findByTestId('task-focus');
    expect.soft(focus.querySelector('h2')?.textContent).toBe(i18n.t('plan.detail.focus.unknown'));
    expect(screen.queryByTestId('work-structured-waits')).toBeNull();
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
    const record = await screen.findByTestId('work-structured-waits');
    expect(record.textContent).toContain(request);
    expect(record.textContent).toContain(i18n.t('plan.detail.waitsNeedReview'));
  });

  it('does not promote a stale wait to task status or hide an independent newer wait', () => {
    const waitFreshness = { report_received: { status: 'stale' }, authoritative: { status: 'measured', at_unix_ms: NOW },
      page_read: { status: 'measured', at_unix_ms: NOW } } as const;
    const input = { workId: 'one', derivedTask: null, derivedOverview: null, nowUnixMs: NOW, waitFreshness };
    const report = { checkpoint_id: 'old', reported_at_unix_ms: NOW - DAY, contract_matches_current: true };
    const observation = {
      reporting: { stale_after_ms: 500 },
      progress: { ...report, phase: 'waiting_dependency', stale: true },
      structured_waits: { ...report, status: 'provided' as const, items: [{
        waiting_on: { kind: 'group' as const, name: 'Dispatch' }, what: 'Confirm pickup',
        since_unix_ms: NOW - DAY, release_condition: 'The truck arrives',
      }] },
    };
    expect(resolveTaskStatus({ ...input, snapshot: { observation } })).toBe('unknown');
    const newer = { ...observation.structured_waits, checkpoint_id: 'new', reported_at_unix_ms: NOW - 100 };
    expect(resolveTaskStatus({ ...input, snapshot: { observation: { ...observation, structured_waits: newer } } })).toBe('waiting');
    expect(resolveTaskStatus({ ...input, snapshot: { runtime: { state: 'blocked' }, observation } })).toBe('waiting');
  });

  it.each(['ready_for_review', 'in_review', 'testing', 'waiting_for_answer'])(
    'does not infer a current phase from a stale wait report during %s', (phase) => {
      const input = { workId: 'packing', derivedTask: null, derivedOverview: null, nowUnixMs: NOW };
      const runtime = { state: 'claimed' };
      const progress = { phase, reported_at_unix_ms: NOW - 2 * DAY, stale: true };
      const collaboration = { review: { state: 'open', current_candidate: true } };
      expect(resolveTaskStatus({ ...input, snapshot: { runtime, observation: { progress, collaboration } } })).toBe('review');
      expect(resolveTaskStatus({ ...input, snapshot: { runtime, observation: { progress } } })).toBe('unknown');
      const retired = { ...progress, stale: false, contract_matches_current: false };
      expect(resolveTaskStatus({ ...input, snapshot: { runtime, observation: { progress: retired } } })).toBe('unknown');
    },
  );

  it('only uses the last progress report when checking the age of a wait', () => {
    const unknownDerived = { status: 'unknown' as const } as Parameters<typeof resolveTaskStatus>[0]['derivedTask'];

    expect(resolveTaskStatus({
      workId: 'T-107',
      derivedTask: unknownDerived,
      derivedOverview: null,
      snapshot: {
        runtime: { state: 'claimed' },
        observation: {
          progress: { phase: 'waiting_for_answer' },
          reporting: { client_reported_at_unix_ms: NOW - 2 * DAY },
          last_activity_at_unix_ms: NOW - 2 * DAY,
        },
      },
      nowUnixMs: NOW,
    })).toBe('waiting');

    expect(resolveTaskStatus({
      workId: 'T-104',
      derivedTask: unknownDerived,
      derivedOverview: null,
      snapshot: {
        runtime: { state: 'claimed' },
        observation: {
          progress: { phase: 'waiting_for_answer', reported_at_unix_ms: NOW - 2 * DAY },
          reporting: { client_reported_at_unix_ms: NOW },
        },
      },
      nowUnixMs: NOW,
      stalledAfterDays: 1,
    })).toBe('stalled');
  });

  it('hasAbnormalLock detects expired claim / dead lease while staying silent on healthy or completed work', () => {
    expect(hasAbnormalLock({
      runtime: { state: 'claimed' },
      observation: { claim: { lease_live: false, epoch_matches_current: true } },
    }, 'running')).toBe(true);

    expect(hasAbnormalLock({
      runtime: { state: 'claimed' },
      observation: {
        runtime: { state: 'claimed', recovery: { expired_claim: true } } as unknown as NonNullable<Parameters<typeof hasAbnormalLock>[0]>['observation'] extends { runtime?: infer R } ? R : never,
      },
    }, 'running')).toBe(true);

    expect(hasAbnormalLock({
      runtime: { state: 'completed' },
      observation: { claim: { lease_live: false } },
    }, 'verified')).toBe(false);

    expect(hasAbnormalLock({
      runtime: { state: 'claimed' },
      observation: { claim: { lease_live: true, epoch_matches_current: true } },
    }, 'waiting')).toBe(false);

    expect(hasAbnormalLock({
      runtime: { state: 'claimed' },
      observation: { claim: { lease_live: true, epoch_matches_current: true } },
    }, 'stalled')).toBe(false);
  });

  it.each(['zh-CN', 'en-US'] as const)(
    'fault mode 1 (missing data): distinguishes no_new_report from unsupported capability in %s',
    async (language) => {
      await act(async () => { await i18n.changeLanguage(language); });
      stubTaskMocks({
        workId: 'T-201',
        title: 'Build invoice parser',
        status: 'running',
        observationOverrides: {
          session: { id: 'sess-1', state: 'active' },
          client: { capabilities: { progress: 'supported' } },
          missing: { progress: 'not_reported_by_client' },
          progress: null,
        },
      });
      const supported = renderTaskDetail('/tasks/T-201?scope=P-001');
      const diagSupported = await screen.findByTestId('work-feedback-diagnostic');
      expect(diagSupported.getAttribute('data-diagnostic-state')).toBe('no_new_report');
      expect(diagSupported.textContent).toContain(language === 'zh-CN' ? '还没有新的汇报' : 'No new report yet');
      expect(screen.queryByTestId('feedback-retry-button')).toBeNull();
      expect(findHumanLanguageViolations(supported.container)).toEqual([]);
      supported.unmount();

      stubTaskMocks({
        workId: 'T-202',
        title: 'Legacy runner check',
        status: 'running',
        observationOverrides: {
          session: { id: 'sess-2', state: 'active' },
          client: { capabilities: { progress: 'unsupported' } },
          missing: { progress: 'client_collection_unsupported' },
          progress: null,
        },
      });
      const unsupported = renderTaskDetail('/tasks/T-202?scope=P-001');
      const diagUnsupported = await screen.findByTestId('work-feedback-diagnostic');
      expect(diagUnsupported.getAttribute('data-diagnostic-state')).toBe('cannot_confirm_progress');
      expect(diagUnsupported.textContent).toContain(
        language === 'zh-CN' ? '暂时无法确认进展' : 'Unable to confirm progress right now',
      );
      expect(screen.getByTestId('feedback-retry-button')).toBeTruthy();
      expect(screen.getByTestId('feedback-last-trusted-at')).toBeTruthy();
      expect(findHumanLanguageViolations(unsupported.container)).toEqual([]);
      unsupported.unmount();
    },
  );

  const freshReads = () => vi.mocked(fetch).mock.calls.map(([input]) => String(input))
    .filter((url) => url.includes('fresh=1')).sort();

  it('automatically reconciles a newer snapshot with both cached project reads', async () => {
    restrictedActivity(false);
    const read = vi.mocked(fetch).getMockImplementation()!;
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      const response = await read(input, init);
      if (!String(input).includes('/api/team/overview') || String(input).includes('fresh=1')) return response;
      const cached = await response.json();
      cached.freshness.authoritative.project_revision = '13';
      return json(cached);
    });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    await waitFor(() => expect(screen.getByTestId('task-focus').textContent).toContain(i18n.t('display.pickup.meaning')));
    expect(screen.queryByTestId('task-version-conflict')).toBeNull();
    expect(freshReads()).toEqual([
      '/api/team/overview-model?project=P-001&fresh=1',
      '/api/team/overview?project=P-001&fresh=1',
    ]);
  });

  it('does not automatically retry a different viewer or disclose a restricted report', async () => {
    restrictedActivity(false, {
      viewerOnOverview: 'another', observationOverrides: { missing: { progress: 'permission_restricted' } },
    });
    renderTaskDetail('/tasks/T-200?scope=P-001');
    const diagnostic = await screen.findByTestId('work-feedback-diagnostic');
    expect(diagnostic.getAttribute('data-diagnostic-state')).toBe('permission_restricted');
    expect(screen.queryByTestId('feedback-retry-button')).toBeNull();
    expect(screen.queryByTestId('conflict-retry-button')).toBeNull();
    expect(screen.queryByTestId('task-detail-owner')).toBeNull();
    expect(freshReads()).toEqual([]);
  });

  it('fault mode 2 (delay / cross-read version conflict): shows last trusted timestamp and Retry button that triggers a fresh re-read', async () => {
    stubTaskMocks({
      workId: 'T-203',
      title: 'Sync settlement state',
      status: 'running',
      snapshotRevision: '15',
    });
    const { container, queryClient } = renderTaskDetail('/tasks/T-203?scope=P-001');
    const conflictBanner = await screen.findByTestId('task-version-conflict');
    expect(conflictBanner.textContent).toContain('暂时无法确认进展');
    expect(screen.queryByTestId('task-detail-owner')).toBeNull();
    expect(screen.getByTestId('conflict-last-trusted-at')).toBeTruthy();
    await waitFor(() => expect(freshReads()).toHaveLength(2));
    await waitFor(() => expect(queryClient.isFetching()).toBe(0));
    expect(screen.queryByTestId('feedback-retry-button')).toBeNull();
    expect(screen.getAllByRole('button', { name: /重\s*试/ })).toHaveLength(1);
    expect(findHumanLanguageViolations(container)).toEqual([]);
    const a11y = await axe(container);
    expect(a11y.violations).toEqual([]);

    const user = userEvent.setup();
    await user.click(screen.getByTestId('conflict-retry-button'));
    await waitFor(() => expect(queryClient.isFetching()).toBe(0));
    expect(freshReads()).toEqual([
      '/api/team/overview-model?project=P-001&fresh=1',
      '/api/team/overview-model?project=P-001&fresh=1',
      '/api/team/overview?project=P-001&fresh=1',
      '/api/team/overview?project=P-001&fresh=1',
    ]);
    expect(screen.getByTestId('task-version-conflict')).toBeTruthy();
  });

  it.each(['zh-CN', 'en-US'] as const)(
    'fault mode 3 (permission restriction): classifies missing.progress=permission_restricted without leaking internals in %s',
    async (language) => {
      await act(async () => { await i18n.changeLanguage(language); });
      stubTaskMocks({
        workId: 'T-204',
        title: 'Restricted billing workflow',
        status: 'running',
        observationOverrides: {
          session: { id: 'sess-4', state: 'active' },
          client: { capabilities: { progress: 'supported' } },
          missing: { progress: 'permission_restricted' },
          progress: null,
        },
      });
      const { container } = renderTaskDetail('/tasks/T-204?scope=P-001');
      const diag = await screen.findByTestId('work-feedback-diagnostic');
      expect(diag.getAttribute('data-diagnostic-state')).toBe('permission_restricted');
      expect(diag.textContent).toContain(
        language === 'zh-CN'
          ? '当前权限下仅显示允许披露的信息'
          : 'Limited visibility under current permissions',
      );
      expect(screen.queryByTestId('feedback-retry-button')).toBeNull();
      expect(findHumanLanguageViolations(container)).toEqual([]);
    },
  );

  it('disables blind 5s refetchInterval when SSE is connected and falls back to 15s when disconnected', () => {
    const client = createAppQueryClient({ retry: false });
    // Before live SSE activates, default constants remain intact.
    expect(overviewModelQueryOptions('P-001').refetchInterval).toBe(POLL_INTERVAL_MS);
    expect(workSnapshotQueryOptions('P-001', 'T-1', 'WS-1').refetchInterval).toBe(POLL_INTERVAL_MS);

    // Live SSE connected -> blind polling disabled (false).
    syncLiveEventsPolling(client, 'P-001', 'connected', true);
    expect(overviewModelQueryOptions('P-001').refetchInterval).toBe(false);
    expect(workSnapshotQueryOptions('P-001', 'T-1', 'WS-1').refetchInterval).toBe(false);

    // Live SSE disconnected -> bounded 15s fallback polling.
    syncLiveEventsPolling(client, 'P-001', 'disconnected', true);
    expect(overviewModelQueryOptions('P-001').refetchInterval).toBe(FALLBACK_POLL_INTERVAL_MS);
    expect(workSnapshotQueryOptions('P-001', 'T-1', 'WS-1').refetchInterval).toBe(FALLBACK_POLL_INTERVAL_MS);

    // Cleanup resets back to defaults.
    resetLiveEventsState();
    expect(overviewModelQueryOptions('P-001').refetchInterval).toBe(POLL_INTERVAL_MS);
  });

  it.each([
    ['zh-CN', '取消后仍出现文件', '取消后仍出现文件，已退回修改'],
    ['en-US', 'File still created after cancellation', 'File still created after cancellation — returned for revision'],
    ['zh-CN', '订单取消后，系统仍会给商家发出备货通知，导致库存被重复锁定。请分别核实付款前和付款后取消的订单，再确认商家的库存是否已经恢复。在收到商家确认前，请勿重新开放商品销售。', null],
    ['en-US', 'A cancelled order still sends a notice to the warehouse. Verify both refund routes. Do not reopen sales until the warehouse confirms the count.', null],
  ] as const)(
    'keeps a short return headline and preserves the full business condition in %s: %s',
    async (language, reason, headline) => {
      await act(async () => { await i18n.changeLanguage(language); });
      const workId = 'T-RET-1';
      const model = buildOverviewModel({ workId, title: 'Cancel order export', status: 'running' });
      model.input.reviewRounds.items = [{
        id: 'round-ret-1',
        taskId: workId,
        roundIndex: 2,
        state: 'rejected',
        current: true,
        independent: true,
        authorPersonId: 'M-002',
        reviewerPersonId: 'M-004',
        authorActorId: 'M-002-agent',
        reviewerActorId: 'M-004-agent',
        openedAtUnixMs: NOW - DAY,
      }];
      vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes('/api/team/projects')) {
          return json({ ok: true, projects: [{ key: 'P-001', title: 'Order Workspace' }], freshness: FRESHNESS });
        }
        if (url.includes('/api/team/overview-model')) return json(model);
        if (url.includes('/api/team/overview')) {
          return json({
            ok: true,
            project: 'P-001',
            identity: { person_id: 'M-002' },
            workstreams: [{ id: 'WS-1', title: 'Orders' }],
            works: [{
              key: workId,
              title: 'Cancel order export',
              status: 'returned',
              owner_person: '林悦',
              agent: 'Claude Code',
              next_step: null,
              detail_loaded: false,
              workstream_id: 'WS-1',
              contract_hash: 'c-ret',
            }],
            coverage: { scope: { status: 'succeeded', enumerated: 1, truncated: false, next_cursor: null }, streams: [], works_enumerated: 1, works_total: 1, succeeded: 1, failed: 0, truncated: false },
            freshness: FRESHNESS,
          });
        }
        if (url.includes('/api/team/activity')) return json({ ok: true, data: { items: [], next_cursor: null }, freshness: FRESHNESS });
        if (url.includes('/api/team/read')) {
          const body = JSON.parse(String(init?.body));
          if (body.query.op === 'work.snapshot') {
            return json({
              ok: true,
              result: {
                protocol_version: 1,
                data: {
                  work_id: workId,
                  contract_hash: 'c-ret',
                  observation: {
                    runtime: { state: 'claimed' },
                    collaboration: { review: { id: 'round-ret-1', state: 'rejected', current_candidate: true } },
                  },
                },
              },
              freshness: FRESHNESS,
            });
          }
          if (body.query.op === 'review.inspect') {
            return json({
              ok: true,
              result: {
                protocol_version: 1,
                data: {
                  review: {
                    work_id: workId,
                    round_id: 'round-ret-1',
                    state: 'rejected',
                    round_index: 2,
                    contract_hash: 'c-ret',
                    findings: { findings: [{
                      finding_key: 'f-1', round: 2, recorded_by: 'M-004-agent',
                      severity: 'blocking', disposition: 'returns_work', state: 'open', summary: reason,
                    }], open_blocking: ['f-1'] },
                    decisions: [{
                      decision_id: 'd-1', decision: 'reject', reviewer_actor_id: 'M-004-agent',
                      reason: 'Fallback rejected explanation',
                    }],
                  },
                },
              },
              freshness: FRESHNESS,
            });
          }
          if (body.query.op === 'goals.list' || body.query.op === 'lessons.list') {
            return json({ ok: true, result: { protocol_version: 1, data: { items: [], total: 0, next_cursor: null } }, freshness: FRESHNESS });
          }
        }
        return json({ ok: false, error: { code: 'Unsupported', message: url } });
      }));

      const { container } = renderTaskDetail(`/tasks/${workId}?scope=P-001`);
      const hoisted = await screen.findByTestId('task-focus-return-reason');
      const title = screen.getByTestId('task-focus').querySelector('h2');
      expect(title?.textContent).toBe(headline ?? i18n.t('display.taskStatus.returned.label'));
      expect(hoisted.textContent).toBe(headline ?? reason);
      expect(hoisted.tagName).toBe(headline ? 'H2' : 'P');
      expect(container.textContent).not.toContain('round-ret-1');
      expect(container.textContent).not.toContain('T-RET-1');
      expect(findHumanLanguageViolations(container)).toEqual([]);
      const a11y = await axe(container);
      expect(a11y.violations).toEqual([]);
    },
  );

  it.each(['zh-CN', 'en-US'] as const)(
    'shows all 5 delivery facts and explicitly warns when merged without release confirmation in %s',
    async (language) => {
      await act(async () => { await i18n.changeLanguage(language); });
      const workId = 'T-MERGED-1';
      const model = buildOverviewModel({ workId, title: 'Payment webhook handler', status: 'verified' });
      vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes('/api/team/projects')) {
          return json({ ok: true, projects: [{ key: 'P-001', title: 'Order Workspace' }], freshness: FRESHNESS });
        }
        if (url.includes('/api/team/overview-model')) return json(model);
        if (url.includes('/api/team/overview')) {
          return json({
            ok: true,
            project: 'P-001',
            identity: { person_id: 'M-002' },
            workstreams: [{ id: 'WS-1', title: 'Payments' }],
            works: [{
              key: workId,
              title: 'Payment webhook handler',
              status: 'completed',
              owner_person: '林悦',
              agent: 'Claude Code',
              next_step: null,
              detail_loaded: false,
              workstream_id: 'WS-1',
              contract_hash: 'c-merge',
            }],
            coverage: { scope: { status: 'succeeded', enumerated: 1, truncated: false, next_cursor: null }, streams: [], works_enumerated: 1, works_total: 1, succeeded: 1, failed: 0, truncated: false },
            freshness: FRESHNESS,
          });
        }
        if (url.includes('/api/team/activity')) return json({ ok: true, data: { items: [], next_cursor: null }, freshness: FRESHNESS });
        if (url.includes('/api/team/read')) {
          const body = JSON.parse(String(init?.body));
          if (body.query.op === 'work.snapshot') {
            return json({
              ok: true,
              result: {
                protocol_version: 1,
                data: {
                  work_id: workId,
                  contract_hash: 'c-merge',
                  observation: {
                    runtime: { state: 'completed', selected_completion_id: 'comp-1' },
                    collaboration: {
                      delivery_required: true,
                      candidate: { current: true, digest: 'cand-1' },
                      review: { id: 'r-1', state: 'approved', current_candidate: true },
                      integration: { id: 'int-1', state: 'confirmed', current_binding: true, target_changed: false },
                    },
                  },
                },
              },
              freshness: FRESHNESS,
            });
          }
          if (body.query.op === 'review.inspect') {
            return json({
              ok: true,
              result: {
                protocol_version: 1,
                data: {
                  review: {
                    work_id: workId,
                    round_id: 'r-1',
                    contract_hash: 'c-merge',
                    evidence_id: 'ev-1',
                    execution_id: 'ex-1',
                    state: 'approved',
                    candidate_current: true,
                    candidate_digest: 'cand-1',
                    evidence_provenance: { review_contract_matches_current: true },
                    submission: { delivery_required: true, candidate_current: true, candidate_digest: 'cand-1' },
                    decisions: [{
                      decision_id: 'dec-1',
                      decision: 'approve',
                      human_approval: true,
                      team_independent_acceptance: true,
                      independence_kind: 'team_independent',
                      approval_basis: 'human_independent_review',
                    }],
                  },
                },
              },
              freshness: FRESHNESS,
            });
          }
          if (body.query.op === 'delivery.integration.inspect') {
            return json({
              ok: true,
              result: {
                protocol_version: 1,
                data: {
                  integration_id: 'int-1',
                  current_binding: true,
                  target_changed: false,
                  confirmation_current: true,
                  state: 'confirmed',
                  confirmation: { envelope: { record: { data: { outcome: 'applied' } } } },
                },
              },
              freshness: FRESHNESS,
            });
          }
          if (body.query.op === 'completion.inspect') {
            return json({
              ok: true,
              result: {
                protocol_version: 1,
                data: {
                  runtime_state: 'completed',
                  selected_completion_id: 'comp-1',
                  completion: {
                    receipt_id: 'comp-1',
                    contract_hash: 'c-merge',
                    evidence_id: 'ev-1',
                    execution_id: 'ex-1',
                    review_round_id: 'r-1',
                    approved_by: {
                      review_round_id: 'r-1',
                      review_decision_id: 'dec-1',
                      human_approval: true,
                      team_independent_acceptance: true,
                      independence_kind: 'team_independent',
                    },
                  },
                },
              },
              freshness: FRESHNESS,
            });
          }
          if (body.query.op === 'delivery.inspect') {
            return json({
              ok: true,
              result: {
                protocol_version: 1,
                data: {
                  delivery: {
                    work_id: workId,
                    awr_acceptance: { complete: true, runtime_state: 'completed', selected_completion_id: 'comp-1' },
                    five_facts: {
                      implemented: { status: 'satisfied' },
                      verified: { status: 'satisfied' },
                      approved: { status: 'satisfied', independence_kind: 'team_independent' },
                      merged: { status: 'satisfied' },
                      released_or_delivered: { status: 'pending' },
                    },
                  },
                },
              },
              freshness: FRESHNESS,
            });
          }
          if (body.query.op === 'goals.list' || body.query.op === 'lessons.list') {
            return json({ ok: true, result: { protocol_version: 1, data: { items: [], total: 0, next_cursor: null } }, freshness: FRESHNESS });
          }
        }
        return json({ ok: false, error: { code: 'Unsupported', message: url } });
      }));

      const { container } = renderTaskDetail(`/tasks/${workId}?scope=P-001`);
      await screen.findByTestId('delivery-step-implemented');
      await waitFor(() => {
        expect(screen.getByTestId('delivery-step-verified').textContent).toBe(language === 'zh-CN' ? '已通过验证' : 'Verified');
      });
      expect(screen.getByTestId('delivery-step-implemented').textContent).toBe(language === 'zh-CN' ? '已实现' : 'Implemented');
      expect(screen.getByTestId('delivery-step-review').textContent).toContain(language === 'zh-CN' ? '真人独立复核' : 'Independent human review');
      expect(screen.getByTestId('delivery-step-integration').textContent).toBe(language === 'zh-CN' ? '已合并到主线' : 'Merged into target branch');
      expect(screen.getByTestId('delivery-step-external').textContent).toBe(
        language === 'zh-CN' ? '已合并，尚未确认发布' : 'Merged — release not yet confirmed',
      );
      expect(container.textContent).not.toMatch(/comp-1|int-1|T-MERGED-1|team_independent/);
      expect(findHumanLanguageViolations(container)).toEqual([]);
      const a11y = await axe(container);
      expect(a11y.violations).toEqual([]);
    },
  );

  it.each(['zh-CN', 'en-US'] as const)(
    'updates the same TaskDetailPage across live Merged -> Released -> Rolled Back transitions and revoked verification (%s)',
    async (language) => {
      await act(async () => { await i18n.changeLanguage(language); });
      const workId = 'T-LIVE-FIVE';
      const contractHash = 'a'.repeat(64);
      const commit = '1'.repeat(40);
      const model = buildOverviewModel({ workId, title: '订单导出上线', status: 'verified' });

      type Stage = 'merged' | 'released' | 'rolled_back' | 'revoked';
      let currentStage: Stage = 'merged';

      const buildLiveFiveFacts = (stage: Stage) => {
        const releaseEntry = {
          release_id: 'rel-prod-1',
          tenant_id: 'reader-tenant',
          project_id: 'reader-project',
          work_id: workId,
          completion_receipt_id: 'comp-live-1',
          target_environment: 'production',
          recipient: 'prod-cluster',
          release_version: 'v2.1.0',
          artifact_digest: 'a'.repeat(64),
          delivery_receipt_ref: 'deploy://prod/v2.1.0',
          post_release_check_status: 'passed',
          trust_level: 'adapter_observation',
          automatically_verified: true,
          rollback_of_release_id: null,
          is_current_effective: stage === 'released',
          recorded_by_actor_id: 'agent',
          reason: 'production rollout verified',
          created_at_unix_ms: NOW,
        };
        const rollbackEntry = {
          release_id: 'rel-prod-rb-2',
          tenant_id: 'reader-tenant',
          project_id: 'reader-project',
          work_id: workId,
          completion_receipt_id: 'comp-live-1',
          target_environment: 'production',
          recipient: 'prod-cluster',
          release_version: 'v2.0.9',
          artifact_digest: '9'.repeat(64),
          delivery_receipt_ref: 'deploy://prod/rollback-v2.0.9',
          post_release_check_status: 'passed',
          trust_level: 'adapter_observation',
          automatically_verified: true,
          rollback_of_release_id: 'rel-prod-1',
          is_current_effective: true,
          recorded_by_actor_id: 'agent',
          reason: 'latency regression on production canary',
          created_at_unix_ms: NOW + 60_000,
        };
        return {
          work_id: workId,
          contract_hash: contractHash,
          required_completion_stages: [
            'implemented',
            'verified',
            'approved',
            'merged',
            'released_or_delivered',
          ],
          implemented: {
            status: 'satisfied',
            artifact_digest: 'a'.repeat(64),
            execution_id: 'exec-live-1',
            implementer_actor_id: 'agent',
          },
          verified: stage === 'revoked'
            ? {
              status: 'revoked',
              required_checks: ['ci.test', 'ci.export'],
              runs: [],
              missing_required_checks: ['ci.test', 'ci.export'],
              revoked_evidence_ids: ['ev-revoked-1'],
            }
            : {
              status: 'satisfied',
              required_checks: ['ci.test', 'ci.export'],
              runs: [{
                check: 'evidence.report',
                run_id: 'ev-active-1',
                outcome: 'passed',
                input_digest: 'b'.repeat(64),
                source: 'trusted_executor',
              }],
            },
          approved: {
            status: 'satisfied',
            reviewer_actor_id: 'reviewer',
            independence_kind: 'team_independent',
            approval_basis: 'human_independent_review',
            round_id: 'rr-live-1',
            round_index: 1,
          },
          merged: {
            status: 'satisfied',
            target_commit: commit,
            content_proof_kind: 'exact_revision',
            target_checks_verified: true,
            trust_level: 'adapter_observation',
            automatically_verified: true,
          },
          released_or_delivered: stage === 'released'
            ? {
              status: 'satisfied',
              current_effective_release_id: 'rel-prod-1',
              current_effective_version: 'v2.1.0',
              target_environment: 'production',
              trust_level: 'adapter_observation',
              automatically_verified: true,
              history: [releaseEntry],
            }
            : stage === 'rolled_back'
              ? {
                status: 'rolled_back',
                current_effective_release_id: 'rel-prod-rb-2',
                current_effective_version: 'v2.0.9',
                target_environment: 'production',
                trust_level: 'adapter_observation',
                automatically_verified: true,
                history: [releaseEntry, rollbackEntry],
              }
              : {
                status: 'pending',
                current_effective_release_id: null,
                current_effective_version: null,
                target_environment: null,
                trust_level: null,
                automatically_verified: false,
                history: [],
              },
          goal_closable: stage === 'released',
          missing_required_stages: stage === 'released'
            ? []
            : stage === 'revoked'
              ? ['verified', 'released_or_delivered']
              : ['released_or_delivered'],
          post_delivery_risk: {
            has_risk: false,
            revoked_export_ids: [],
            invalidated_review_round_ids: [],
            reasons: [],
          },
        };
      };

      vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const fiveFacts = buildLiveFiveFacts(currentStage);
        if (url.includes('/api/team/projects')) {
          return json({ ok: true, projects: [{ key: 'P-001', title: '订单协作平台' }], freshness: FRESHNESS });
        }
        if (url.includes('/api/team/overview-model')) return json(model);
        if (url.includes('/api/team/overview')) {
          return json({
            ok: true,
            project: 'P-001',
            workstreams: [{ id: 'WS-1', title: '订单主线' }],
            works: [{
              key: workId,
              title: '订单导出上线',
              status: 'completed',
              owner_person: '林悦',
              agent: 'Claude Code',
              next_step: null,
              detail_loaded: false,
              workstream_id: 'WS-1',
              contract_hash: contractHash,
            }],
            coverage: { scope: { status: 'succeeded', enumerated: 1, truncated: false, next_cursor: null }, streams: [], works_enumerated: 1, works_total: 1, succeeded: 1, failed: 0, truncated: false },
            freshness: FRESHNESS,
          });
        }
        if (url.includes('/api/team/activity')) return json({ ok: true, data: { items: [], next_cursor: null }, freshness: FRESHNESS });
        if (url.includes('/api/team/read')) {
          const body = JSON.parse(String(init?.body));
          if (body.query.op === 'work.snapshot') {
            return json({
              ok: true,
              result: {
                protocol_version: 1,
                data: {
                  work_id: workId,
                  contract_hash: contractHash,
                  observation: {
                    runtime: { state: 'completed', selected_completion_id: 'comp-live-1' },
                    collaboration: {
                      delivery_required: true,
                      candidate: { current: true, digest: 'cand-1' },
                      review: { id: 'rr-live-1', state: 'approved', current_candidate: true },
                      integration: { id: 'int-live-1', state: 'confirmed', current_binding: true, target_changed: false },
                    },
                    five_facts: fiveFacts,
                  },
                },
              },
              freshness: FRESHNESS,
            });
          }
          if (body.query.op === 'review.inspect') {
            return json({
              ok: true,
              result: {
                protocol_version: 1,
                data: {
                  review: {
                    work_id: workId,
                    round_id: 'rr-live-1',
                    contract_hash: contractHash,
                    evidence_id: 'ev-active-1',
                    execution_id: 'exec-live-1',
                    state: 'approved',
                    candidate_current: true,
                    candidate_digest: 'cand-1',
                    evidence_provenance: { review_contract_matches_current: true },
                    submission: { delivery_required: true, candidate_current: true, candidate_digest: 'cand-1' },
                    decisions: [{
                      decision_id: 'dec-live-1',
                      decision: 'approve',
                      human_approval: true,
                      team_independent_acceptance: true,
                      independence_kind: 'team_independent',
                      approval_basis: 'human_independent_review',
                    }],
                  },
                },
              },
              freshness: FRESHNESS,
            });
          }
          if (body.query.op === 'delivery.integration.inspect') {
            return json({
              ok: true,
              result: {
                protocol_version: 1,
                data: {
                  integration_id: 'int-live-1',
                  current_binding: true,
                  target_changed: false,
                  confirmation_current: true,
                  state: 'confirmed',
                  confirmation: { envelope: { record: { data: { outcome: 'applied' } } } },
                },
              },
              freshness: FRESHNESS,
            });
          }
          if (body.query.op === 'completion.inspect') {
            return json({
              ok: true,
              result: {
                protocol_version: 1,
                data: {
                  runtime_state: 'completed',
                  selected_completion_id: 'comp-live-1',
                  completion: {
                    receipt_id: 'comp-live-1',
                    contract_hash: contractHash,
                    evidence_id: 'ev-active-1',
                    execution_id: 'exec-live-1',
                    review_round_id: 'rr-live-1',
                    approved_by: {
                      review_round_id: 'rr-live-1',
                      review_decision_id: 'dec-live-1',
                      human_approval: true,
                      team_independent_acceptance: true,
                      independence_kind: 'team_independent',
                    },
                  },
                  five_facts: fiveFacts,
                },
              },
              freshness: FRESHNESS,
            });
          }
          if (body.query.op === 'delivery.inspect') {
            return json({
              ok: true,
              result: {
                protocol_version: 1,
                data: {
                  delivery: {
                    work_id: workId,
                    awr_acceptance: { complete: true, runtime_state: 'completed', selected_completion_id: 'comp-live-1' },
                    five_facts: fiveFacts,
                  },
                },
              },
              freshness: FRESHNESS,
            });
          }
          if (body.query.op === 'goals.list' || body.query.op === 'lessons.list') {
            return json({ ok: true, result: { protocol_version: 1, data: { items: [], total: 0, next_cursor: null } }, freshness: FRESHNESS });
          }
        }
        return json({ ok: false, error: { code: 'Unsupported', message: url } });
      }));

      // 1. Merged (not yet released)
      const { container, queryClient } = renderTaskDetail(`/tasks/${workId}?scope=P-001`);
      await screen.findByTestId('delivery-step-implemented');
      await waitFor(() => {
        expect(screen.getByTestId('delivery-step-external').textContent).toBe(
          language === 'zh-CN' ? '已合并，尚未确认发布' : 'Merged — release not yet confirmed',
        );
      });
      expect(screen.getByTestId('delivery-step-integration').textContent).toBe(
        language === 'zh-CN' ? '已合并到主线' : 'Merged into target branch',
      );
      expect(screen.getByTestId('delivery-step-acceptance').textContent).toBe(
        language === 'zh-CN' ? '已合并，尚未确认发布' : 'Merged — release not yet confirmed',
      );
      expect(screen.queryByTestId('delivery-release-history')).toBeNull();
      expect(findHumanLanguageViolations(container)).toEqual([]);

      // 2. Released on the same mounted page
      currentStage = 'released';
      await act(async () => { await queryClient.invalidateQueries(); });
      await waitFor(() => {
        expect(screen.getByTestId('delivery-step-external').textContent).toBe(
          language === 'zh-CN' ? '已确认发布 · production · v2.1.0' : 'Confirmed released · production · v2.1.0',
        );
      });
      expect(screen.getByTestId('delivery-step-acceptance').textContent).toBe(
        language === 'zh-CN' ? '已按约定结项' : 'Closed under the agreed criteria',
      );
      expect(screen.getByTestId('delivery-release-history').textContent).toBe(
        language === 'zh-CN' ? '共 1 条发布记录' : '1 release record',
      );
      expect(findHumanLanguageViolations(container)).toEqual([]);

      // 3. Rolled back on the same mounted page
      currentStage = 'rolled_back';
      await act(async () => { await queryClient.invalidateQueries(); });
      await waitFor(() => {
        expect(screen.getByTestId('delivery-step-external').textContent).toBe(
          language === 'zh-CN' ? '已回滚至 v2.0.9，需重新确认' : 'Rolled back to v2.0.9 — attention needed',
        );
      });
      expect(screen.getByTestId('delivery-step-integration').textContent).toBe(
        language === 'zh-CN' ? '已合并到主线' : 'Merged into target branch',
      );
      expect(screen.getByTestId('delivery-step-acceptance').textContent).toBe(
        language === 'zh-CN' ? '已回滚，需重新确认' : 'Rolled back — attention needed',
      );
      expect(screen.getByTestId('delivery-release-history').textContent).toBe(
        language === 'zh-CN' ? '共 2 条发布记录（含 1 次回滚）' : '2 release records (1 rollback)',
      );
      expect(findHumanLanguageViolations(container)).toEqual([]);

      // 4. Revoked verification surfaces distinctly instead of falling back to "Verified"
      currentStage = 'revoked';
      await act(async () => { await queryClient.invalidateQueries(); });
      await waitFor(() => {
        expect(screen.getByTestId('delivery-step-verified').textContent).toBe(
          language === 'zh-CN' ? '验证记录已撤销' : 'Verification revoked',
        );
      });
      expect(container.textContent).not.toMatch(/comp-live-1|int-live-1|rel-prod-1|team_independent/);
      expect(findHumanLanguageViolations(container)).toEqual([]);
      const a11y = await axe(container);
      expect(a11y.violations).toEqual([]);
    },
  );
});
