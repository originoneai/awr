import { act, cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe, toHaveNoViolations } from 'jest-axe';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from './i18n';
import { defaultVisibleText, findForbiddenVisibleText } from './lib/human-language-guard';
import { revokeObservationReads } from './lib/queries';
import type { ProjectListModel } from './components/projects/project-list-model';
import { demoOverviewModelResponse, emptyOverviewModelResponse } from './test-fixtures/overview-model';
import { realShapedActivity, realShapedOverview } from './test-fixtures/real-shaped';
import { myWorkInput } from './test-fixtures/workbench';
import {
  DEMO_ACTIVITY,
  DEMO_PROJECT_OVERVIEW,
  DEMO_PROJECTS,
  renderApp,
} from './test-utils';

expect.extend(toHaveNoViolations);

const NOW = Date.UTC(2026, 10, 19, 10, 0, 0);

function json(payload: unknown) {
  return new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  });
}

function makeRichProjects() {
  return {
    ...DEMO_PROJECTS,
    projects: [{
      key: 'demo',
      title: '订单协作平台',
      role: 'admin',
      leadPersonId: 'M-001',
      groupName: '应用小组',
    }],
  };
}

function makeRichOverview() {
  return {
    ...DEMO_PROJECT_OVERVIEW,
    project: 'demo',
    freshness: {
      report_received: { status: 'measured', at_unix_ms: NOW - 12 * 60_000 },
      authoritative: { status: 'measured', at_unix_ms: NOW },
      page_read: { status: 'measured', at_unix_ms: NOW },
    },
    workstreams: [
      { id: 'WS-FE', title: '前端' },
      { id: 'WS-BE', title: '后端' },
      { id: 'WS-QA', title: '验证' },
    ],
    works: [
      { key: 'T-101', title: '订单查询接口', status: 'completed', owner_person: '陈宇', agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-BE', contract_hash: 'h1' },
      { key: 'T-102', title: '接口第 3 版：提交与错误反馈', status: 'in_progress', owner_person: '陈宇', agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-BE', contract_hash: 'h2' },
      { key: 'T-103', title: '订单页面联调', status: 'in_progress', owner_person: '林悦', agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-FE', contract_hash: 'h3' },
      { key: 'T-104', title: '空状态检查', status: 'in_progress', owner_person: '林悦', agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-FE', contract_hash: 'h4' },
      { key: 'T-106', title: '业务验收', status: 'planned', owner_person: '许宁', agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-QA', contract_hash: 'h6' },
      { key: 'T-110', title: '错误提示文案', status: 'in_progress', owner_person: '林悦', agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-FE', contract_hash: 'h10' },
    ],
    coverage: {
      scope: { status: 'succeeded', enumerated: 6, truncated: false, next_cursor: null },
      streams: [
        { workstream_id: 'WS-FE', status: 'succeeded', works_enumerated: 3, works_total: 3, truncated: false, next_cursor: null, read_at_unix_ms: NOW },
        { workstream_id: 'WS-BE', status: 'succeeded', works_enumerated: 2, works_total: 2, truncated: false, next_cursor: null, read_at_unix_ms: NOW },
        { workstream_id: 'WS-QA', status: 'succeeded', works_enumerated: 1, works_total: 1, truncated: false, next_cursor: null, read_at_unix_ms: NOW },
      ],
      failed: 0,
      truncated: false,
      works_enumerated: 6,
      works_total: 6,
    },
  };
}

function makeRichModel(overrides: Partial<ProjectListModel> = {}): ProjectListModel {
  const input = myWorkInput({
    options: {
      nowUnixMs: NOW,
      stalledAfterDays: 2,
      views: { me: { personId: 'M-002', projectId: 'demo' } },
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
        { id: 'T-101', title: '订单查询接口', projectId: 'demo', ownerPersonId: 'M-003', started: true, agentActive: false, acceptance: [{ evidence: [{ passed: true, current: true }] }], submittedResultAtUnixMs: NOW - 5 * 86_400_000, verifiedAtUnixMs: NOW - 4 * 86_400_000, integrated: true, report: { completed: true, reportedAtUnixMs: NOW - 5 * 86_400_000 }, externalWait: null, commitments: [] },
        { id: 'T-102', title: '接口第 3 版：提交与错误反馈', projectId: 'demo', ownerPersonId: 'M-003', started: true, agentActive: false, acceptance: [{ evidence: [{ passed: true, current: true }] }], submittedResultAtUnixMs: NOW - 2 * 86_400_000, integrated: false, report: { completed: false, reportedAtUnixMs: NOW - 2 * 86_400_000 }, externalWait: null, commitments: [] },
        { id: 'T-103', title: '订单页面联调', projectId: 'demo', ownerPersonId: 'M-002', started: true, agentName: 'Claude 桌面', agentActive: true, acceptance: [{ evidence: [] }], submittedResultAtUnixMs: null, integrated: false, report: { completed: false, reportedAtUnixMs: NOW - 12 * 60_000 }, externalWait: null, commitments: [] },
        { id: 'T-104', title: '空状态检查', projectId: 'demo', ownerPersonId: 'M-002', started: true, agentName: 'Codex', agentActive: false, acceptance: [{ evidence: [] }], submittedResultAtUnixMs: null, integrated: false, report: { completed: false, reportedAtUnixMs: NOW - 2 * 86_400_000 }, externalWait: null, commitments: [] },
        { id: 'T-106', title: '业务验收', projectId: 'demo', ownerPersonId: 'M-004', started: false, agentActive: false, acceptance: [{ evidence: [] }], submittedResultAtUnixMs: null, integrated: false, report: null, externalWait: null, commitments: [] },
        { id: 'T-110', title: '错误提示文案', projectId: 'demo', ownerPersonId: 'M-002', started: true, agentActive: false, acceptance: [{ evidence: [] }], submittedResultAtUnixMs: null, integrated: false, report: { completed: true, reportedAtUnixMs: NOW - 86_400_000 }, externalWait: null, commitments: [] },
      ],
    },
    dependencies: {
      coverage: 'complete',
      items: [
        { id: 'D-1', consumerTaskId: 'T-103', providerTaskId: 'T-102', satisfied: false, sinceUnixMs: NOW - 2 * 86_400_000 },
        { id: 'D-2', consumerTaskId: 'T-106', providerTaskId: 'T-103', satisfied: false, sinceUnixMs: NOW - 2 * 86_400_000 },
      ],
    },
    reviewRounds: {
      coverage: 'complete',
      items: [
        { id: 'R-1', taskId: 'T-101', roundIndex: 1, current: true, state: 'approved', independent: true, authorPersonId: 'M-003', reviewerPersonId: 'M-004' },
        { id: 'R-2', taskId: 'T-102', roundIndex: 1, current: true, state: 'open', independent: true, authorPersonId: 'M-003', reviewerPersonId: 'M-004', openedAtUnixMs: NOW - 2 * 86_400_000 },
      ],
    },
    decisions: {
      coverage: 'complete',
      items: [
        { id: 'Q-001', taskId: 'T-104', state: 'open', current: true, question: '空状态要不要显示引导文案', allowedResponderIds: ['M-002'], createdAtUnixMs: NOW - 2 * 86_400_000 },
        { id: 'Q-002', taskId: 'T-102', state: 'open', current: true, question: '登录异常处理要不要返工', allowedResponderIds: ['M-001'], createdAtUnixMs: NOW - 1 * 86_400_000 },
      ],
    },
    handoffs: { coverage: 'complete', items: [] },
    approvals: { coverage: 'unread', reason: 'not-read', items: [] },
    activity: { coverage: 'complete', items: [] },
  });
  const base = demoOverviewModelResponse(input) as unknown as ProjectListModel;
  return {
    ...base,
    project: 'demo',
    read_at_unix_ms: Date.now(),
    periodUpdates: {
      coverage: 'complete',
      items: [
        { id: 'U-001', periodLabel: '第 47 周', startsOn: '2026-11-16', endsOn: '2026-11-22', status: 'risk', summary: '接口第 3 版的复核拖了两天，页面联调在等。', authorPersonId: 'M-001', recordedAtUnixMs: NOW - 30 * 60_000 },
        { id: 'U-002', periodLabel: '第 46 周', startsOn: '2026-11-09', endsOn: '2026-11-15', status: 'ok', summary: '查询接口加缓存层后压测达标，按计划推进。', authorPersonId: 'M-001', recordedAtUnixMs: NOW - 4 * 86_400_000 },
        { id: 'U-003', periodLabel: '第 45 周', startsOn: '2026-11-02', endsOn: '2026-11-08', status: 'ok', summary: '完成拆解：6 件任务。', authorPersonId: 'M-001', recordedAtUnixMs: NOW - 11 * 86_400_000 },
        { id: 'U-004', periodLabel: '第 44 周', startsOn: '2026-10-26', endsOn: '2026-11-01', status: 'ok', summary: '更早一期不应显示在概览最近三条。', authorPersonId: 'M-001', recordedAtUnixMs: NOW - 18 * 86_400_000 },
      ],
    },
    ...overrides,
  };
}

function makeRichActivity(count = 8) {
  return {
    ...DEMO_ACTIVITY,
    data: {
      ...DEMO_ACTIVITY.data,
      items: Array.from({ length: count }, (_, idx) => ({
        id: `E-${idx + 1}`,
        action: idx % 2 === 0 ? 'session.checkpoint' : 'delivery.submit_and_request_review',
        work_id: idx === 0 ? 'T-103' : idx === 1 ? 'T-102' : null,
        actor: { display_name: idx % 2 === 0 ? '林悦' : '陈宇' },
        client: idx === 0 ? { display_name: 'Claude 桌面' } : null,
        client_id: idx === 0 ? 'c-1' : null,
        result: 'ok',
        created_at_unix_ms: NOW - (idx + 1) * 12 * 60_000,
      })),
    },
  };
}

function setupOverview({
  path = '/projects/demo?tab=overview',
  projects = makeRichProjects(),
  overview = makeRichOverview(),
  model = makeRichModel(),
  activity = makeRichActivity(),
  gate,
  audit = false,
  goals,
}: {
  path?: string;
  projects?: unknown;
  overview?: unknown;
  model?: unknown;
  activity?: unknown;
  gate?: Promise<void>;
  audit?: boolean;
  goals?: unknown;
} = {}) {
  const fetchMock = vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
    const url = String(input);
    if (gate) await gate;
    if (url.includes('/api/team/read') && JSON.parse(String(_init?.body)).query.op === 'capabilities') {
      return json({ ok: true, result: { identity: { can_read_project_audit: audit } } });
    }
    if (goals && url.includes('/api/team/read') && JSON.parse(String(_init?.body)).query.op === 'goals.list') {
      return typeof goals === 'function' ? goals() : json({ ok: true, result: { data: goals } });
    }
    if (url.includes('/api/team/projects')) return json(projects);
    if (url.includes('/api/team/overview-model')) return json(model);
    if (url.includes('/api/team/overview')) return json(overview);
    if (url.includes('/api/team/activity')) return json(activity);
    return json({ ok: false, error: { code: 'NoRoute', message: url } });
  });
  vi.stubGlobal('fetch', fetchMock);
  return { fetchMock, ...renderApp(path) };
}

afterEach(async () => {
  vi.unstubAllGlobals();
  await i18n.changeLanguage('zh-CN');
});

describe('ProjectOverview prototype structure and interactions', () => {
  it.each(['zh-CN', 'en-US'] as const)('keeps tasks visible and explains limited directory access in %s', async (language) => {
    await i18n.changeLanguage(language);
    const model = makeRichModel();
    model.input.members = { coverage: 'unread', reason: 'permission-restricted' };
    model.coverage.members = { status: 'unread', reason: 'permission-restricted', missing: [] };
    model.freshness.authoritative = { status: 'not_measured' };
    const activity = makeRichActivity(0);
    activity.data.scope = 'self';
    setupOverview({ model, activity });
    const notice = await screen.findByTestId('project-coverage-model-restricted');
    expect(notice.textContent).toContain(language === 'zh-CN' ? '成员名单' : 'member directory');
    expect((await screen.findByTestId('activity-restricted')).textContent).toContain(language === 'zh-CN' ? '可见动态' : 'visible to you');
    expect(screen.getByTestId('workstream-row-WS-FE').textContent).toContain('前端');
    expect(screen.queryByTestId('project-coverage-model-unread')).toBeNull();
  });

  it('renders verdict band, 4 KPIs, workstream bars, waiting answers rail, recent 6 activity, recent 3 updates and empty reconciliation', async () => {
    const { fetchMock } = setupOverview({ audit: true });
    await waitFor(() => expect(screen.getByTestId('project-verdict-sentence').textContent).toBe('接口第 3 版的复核拖了两天，页面联调在等。'));

    expect(screen.getByTestId('project-verdict-word').textContent).toContain('有风险');
    expect(screen.getByTestId('project-verdict-sentence').hasAttribute('data-reporter-text')).toBe(true);
    expect(screen.getByTestId('project-verdict-byline').textContent).toContain('第 47 周');
    expect(screen.getByTestId('project-verdict-byline').textContent).toContain('周宁');
    expect(screen.queryByTestId('project-verdict-basis-btn')).toBeNull();

    // 4 KPIs
    await userEvent.click(screen.getByText('查看任务统计'));
    const kpiGroup = screen.getByRole('group', { name: '关键数字' });
    const kpiButtons = within(kpiGroup).getAllByRole('button');
    expect(kpiButtons).toHaveLength(4);
    expect(kpiButtons[0].textContent).toContain('已核验');
    expect(kpiButtons[0].textContent).toContain('1件');
    expect(kpiButtons[0].textContent).toContain('共 6 件');
    expect(kpiButtons[1].textContent).toContain('标了完成，没核验');
    expect(kpiButtons[1].textContent).toContain('1件');
    expect(kpiButtons[1].textContent).toContain('错误提示文案');
    expect(kpiButtons[2].textContent).toContain('等复核');
    expect(kpiButtons[2].textContent).toContain('1件');
    expect(kpiButtons[2].textContent).toContain('都在等许宁，最久 2 天');
    expect(kpiButtons[3].textContent).toContain('等人回答');
    expect(kpiButtons[3].textContent).toContain('2个');
    expect(kpiButtons[3].textContent).toContain('最久 2 天');

    // Workstreams block
    expect(screen.getByTestId('project-workstreams-title').textContent).toBe('3 条工作线走到哪了');
    expect(screen.getByTestId('workstream-row-WS-FE').textContent).toContain('前端');
    expect(screen.getByTestId('workstream-row-WS-FE').textContent).toContain('订单页面联调、空状态检查');
    expect(screen.getByTestId('workstream-row-WS-BE').textContent).toContain('后端');
    expect(screen.getByTestId('workstream-row-WS-BE').textContent).toContain('接口第 3 版');
    expect(screen.getByTestId('project-deps-link').textContent).toContain('查看依赖');

    // Waiting answers rail
    expect(screen.getByTestId('project-waiting-answers-count').textContent).toBe('2');
    const railItems = screen.getAllByTestId('project-waiting-answer-item');
    expect(railItems).toHaveLength(2);
    expect(railItems[0].textContent).toContain('空状态要不要显示引导文案');
    expect(railItems[0].textContent).toContain('等我回答 · 2 天');
    expect(railItems[0].getAttribute('data-personal')).toBe('true');
    expect(railItems[1].textContent).toContain('等周宁回答');
    expect(railItems[1].hasAttribute('data-personal')).toBe(false);

    // Recent activity capped at 6 with "全部" link
    expect(screen.getAllByTestId('project-activity-row')).toHaveLength(6);
    expect(screen.getByTestId('project-activity-all').textContent).toContain('全部');

    // Past updates capped at 3 (4th excluded)
    const updatesBlock = screen.getByTestId('project-updates');
    expect(updatesBlock.querySelectorAll('.obs-row-item')).toHaveLength(3);
    expect(within(updatesBlock).getByRole('button', { name: '全部报告' })).toBeTruthy();
    expect(updatesBlock.textContent).not.toContain('更早一期不应显示在概览最近三条');

    // Dead static reconciliation placeholder card is removed
    expect(screen.queryByTestId('project-reconciliation')).toBeNull();
    expect(document.body.textContent).not.toContain('还没有对账');

    // Read-only: zero write requests issued
    const methods = fetchMock.mock.calls.map(([, init]) => (init?.method ?? 'GET').toUpperCase());
    expect(methods.every((m) => m === 'GET' || m === 'POST')).toBe(true);
    expect(fetchMock.mock.calls.some(([input]) => String(input).includes('/api/team/write'))).toBe(false);
  });

  it('keeps retired goals in history and surfaces a current wait without treating an incomplete preview as a total', async () => {
    const model = makeRichModel();
    Object.assign(model.input.tasks.items![2], { executionHealth: {
      state: 'waiting', needs_attention: true, wait_review_due: true, wait_since_unix_ms: NOW - 86_400_000,
    } });
    setupOverview({ model, goals: { items: [
      { goal_id: 'old', title: 'Early launch', status: 'cancelled', tasks: [] },
      { goal_id: 'new', title: 'Current launch', status: 'active', tasks: [], tasks_next_cursor: 'more',
        progress: { active_tasks: 25, completed: 9, independently_verified: 6, stale_completions: 1 } },
    ] } });
    expect((await screen.findByTestId('project-goal-link')).textContent).toContain('Current launch');
    const goals = await screen.findByTestId('project-delivery-goals');
    expect(goals.textContent).toContain('已记录完成 9 / 25 件');
    expect(goals.textContent).not.toMatch(/独立复核|模拟成员/);
    expect(screen.queryByTestId('project-simulated-completions')).toBeNull();
    expect(screen.getByText('Early launch').closest('details')?.open).toBe(false);
    expect(await screen.findByRole('button', { name: /订单页面联调.*距开始等待已过一天.*是否还需跟进/ })).toBeTruthy();
  });

  it.each(['zh-CN', 'en-US'])('explains simulated completions without using a goal preview to count reviewers in %s', async (language) => {
    await i18n.changeLanguage(language);
    const model = makeRichModel();
    const tasks = model.input.tasks.items!.slice(0, 3).map((item) => ({
      ...item, runtimeState: 'completed', simulatedCompletion: true, integrated: true,
      executionHealth: { state: 'completed', reason: 'recorded_completion', needs_attention: false,
        wait_review_due: false, wait_since_unix_ms: null },
    }));
    model.input.tasks = { coverage: 'complete', items: tasks };
    model.input.reviewRounds = { coverage: 'complete', items: tasks.map((task) => ({
      taskId: task.id, roundIndex: 1, current: true, state: 'approved', reviewerRole: 'simulated_member_reviewer',
    })) };
    model.input.dependencies = { coverage: 'complete', items: [] };
    model.input.decisions = { coverage: 'complete', items: [] };
    const overview = makeRichOverview();
    overview.works = overview.works.slice(0, 3).map((work) => ({ ...work, status: 'completed' }));
    Object.assign(overview.coverage, { works_enumerated: 3, works_total: 3 });
    setupOverview({ model, overview, goals: { items: [{
      goal_id: 'launch', title: 'Release orders', tasks: [{ work_id: tasks[0].id }], tasks_next_cursor: 'more',
      progress: { active_tasks: 3, completed: 3, independently_verified: 3 },
    }] } });
    const note = await screen.findByTestId('project-simulated-completions');
    expect(note.textContent).toBe(language === 'zh-CN'
      ? '3 件任务经模拟成员复核后已记录完成，不计入项目核验。'
      : '3 tasks were recorded as complete after simulated reviews. They do not count toward project verification.');
    expect(screen.getByTestId('project-deliverability-progress').textContent).toContain('0 / 3');
    const goals = await screen.findByTestId('project-delivery-goals');
    expect(goals.textContent).toContain(language === 'zh-CN' ? '已记录完成 3 / 3 件' : 'Completion recorded for 3 of 3');
    expect(goals.textContent).not.toMatch(/独立复核|真人|independent|human approval|模拟|simulated/i);
  });

  function releaseProgress(reopened: boolean, paged = false) {
    const overview = makeRichOverview();
    overview.works = overview.works.slice(0, 3).map((work, index) => ({
      ...work, status: reopened && index === 2 ? 'unclaimed' : 'completed',
    }));
    Object.assign(overview.coverage, { works_enumerated: 3, works_total: 3 });
    const model = makeRichModel();
    model.input.tasks = { coverage: 'complete', items: overview.works.map(work => ({
      id: work.key, projectId: 'demo', title: work.title, runtimeState: work.status,
      started: work.status === 'completed', completionVerified: work.status === 'completed',
      acceptanceCount: 1, externalWait: null,
    })) };
    model.input.reviewRounds = { coverage: 'complete', items: [] };
    model.input.decisions = { coverage: 'complete', items: [] };
    model.input.dependencies = { coverage: 'complete', items: [] };
    model.input.activity = { coverage: 'partial', reason: 'permission-restricted', items: [] };
    model.coverage.activity = { status: 'partial', reason: 'permission-restricted', missing: [] };
    model.freshness.authoritative = { status: 'not_measured' };
    const goals = { items: [{
      goal_id: 'launch', title: '发布订单页', task_total: 3, hidden_task_count: 1,
      tasks: overview.works.slice(0, paged ? 2 : 3).map(work => ({ work_id: work.key, status: work.status })),
      tasks_next_cursor: paged ? 'later' : null,
      progress: { active_tasks: 3, completed: reopened ? 2 : 3, stale_completions: 0 },
    }] };
    const authoritative = { status: 'measured', source_snapshot_id: 'orders', coordinator_epoch: 'active',
      project_revision: reopened ? '10' : '9' };
    const response = { ok: true, result: { data: goals }, freshness: { authoritative } };
    return { overview, model, response };
  }

  it('keeps a reviewed task in progress on the stream bar until delivery is confirmed', async () => {
    const { overview, model, response } = releaseProgress(true);
    const work = overview.works[2];
    work.status = response.result.data.items[0].tasks[2].status = 'claimed';
    Object.assign(model.input.tasks.items![2], {
      contractHash: work.contract_hash, workstreamId: work.workstream_id, definitionState: 'enabled',
      runtimeState: 'claimed', started: true, phase: 'ready_for_review',
      report: { completed: false, reportedAtUnixMs: NOW - 200 },
      executionHealth: { state: 'waiting', reason: 'structured_wait', needs_attention: false,
        wait_review_due: false, wait_since_unix_ms: NOW - 300 },
    });
    model.input.reviewRounds = { coverage: 'complete', items: [1, 2].map(roundIndex => ({
      taskId: work.key, roundIndex, state: 'approved', current: roundIndex === 2,
      reviewerRole: 'simulated_member_reviewer', decidedAtUnixMs: NOW - 100,
    })) };
    setupOverview({ model, overview, goals: response.result.data });
    const stream = await screen.findByTestId('workstream-row-WS-FE');
    await within(stream).findByRole('img', { name: /核验过 0，标了完成 0，已开始（含等待）1，没开始 0/ });
    expect((await screen.findByTestId('project-delivery-goals')).textContent).toContain('已记录完成 2 / 3 件');
  });

  it.each([false, true])('refreshes the goal total when a task reopens with restricted activity (paged: %s)', async (paged) => {
    const initial = releaseProgress(false, paged);
    const changed = releaseProgress(true, paged);
    let finish!: (reply: Response) => void;
    const refresh = new Promise<Response>(resolve => { finish = resolve; });
    const read = vi.fn().mockReturnValueOnce(json(initial.response)).mockReturnValue(refresh);
    const { queryClient } = setupOverview({ ...initial, goals: read });
    const header = await screen.findByTestId('project-delivery-goals');
    expect(header.textContent).toContain('已记录完成 3 / 3 件');
    const key = ['team', 'overview-model', 'demo'];
    await act(async () => { queryClient.setQueryData(key, changed.model); });
    await waitFor(() => expect(screen.getByTestId('workstream-row-WS-FE').textContent).toContain('核验过 0'));
    expect(header.textContent).not.toContain('3 / 3');
    expect(read).toHaveBeenCalledTimes(2);
    finish(json(changed.response));
    await waitFor(() => expect(header.textContent).toContain('已记录完成 2 / 3 件'));
    expect(header.textContent).toContain('仅统计你能查看的任务');
    await act(async () => { queryClient.setQueryData(key, { ...changed.model, read_at_unix_ms: NOW + 5000 }); });
    expect(read).toHaveBeenCalledTimes(2);
  });

  it('keeps the authorized goal available when no task data can be read', async () => {
    const sample = releaseProgress(false);
    sample.model.input.tasks = { coverage: 'unread', reason: 'permission-restricted' };
    const read = vi.fn(() => json(sample.response));
    setupOverview({ ...sample, goals: read });
    expect((await screen.findByTestId('project-delivery-goals')).textContent).toContain('3 / 3');
    expect(read).toHaveBeenCalledTimes(1);
  });

  it.each(['visible conflict', 'older page'])('rejects a stale goal on first read with %s', async scenario => {
    const paged = scenario === 'older page';
    const initial = releaseProgress(false, paged);
    const changed = releaseProgress(true, paged);
    const tasks = changed.model.input.tasks.items ?? [];
    if (paged) {
      // A completed task outside this goal makes the old total plausible.
      changed.model.input.tasks = { coverage: 'complete', items: [...tasks, { ...tasks[0], id: 'unrelated' }] };
      changed.model.freshness.authoritative = { ...changed.response.freshness.authoritative, status: 'measured' };
    } else {
      changed.model.input.tasks = { items: tasks, coverage: 'partial', reason: 'truncated' };
    }
    let finish!: (reply: Response) => void;
    const refresh = new Promise<Response>(resolve => { finish = resolve; });
    const read = vi.fn().mockReturnValueOnce(json(initial.response)).mockReturnValue(refresh);
    setupOverview({ ...changed, goals: read });
    const header = await screen.findByTestId('project-delivery-goals');
    expect(read).toHaveBeenCalledTimes(2);
    expect(header.textContent).not.toContain('3 / 3');
    finish(json(changed.response));
    await waitFor(() => expect(header.textContent).toContain('2 / 3'));
    expect(read).toHaveBeenCalledTimes(2);
  });

  it('keeps a late goal reply hidden without repeatedly requesting an incomplete preview', async () => {
    const initial = releaseProgress(false, true);
    const changed = releaseProgress(true, true);
    const read = vi.fn(() => json(initial.response));
    const { queryClient } = setupOverview({ ...initial, goals: read });
    const header = await screen.findByTestId('project-delivery-goals');
    expect(header.textContent).toContain('3 / 3');
    const goalKey = ['team', 'goals.list', 'demo'];
    const modelKey = ['team', 'overview-model', 'demo'];
    await act(async () => { queryClient.setQueryData(modelKey, changed.model); });
    await waitFor(() => expect(read).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(queryClient.isFetching({ queryKey: goalKey })).toBe(0));
    await act(async () => { queryClient.setQueryData(modelKey, { ...changed.model, read_at_unix_ms: NOW + 5000 }); });
    expect(header.textContent).not.toContain('3 / 3');
    expect(read).toHaveBeenCalledTimes(2);
    await act(async () => { queryClient.setQueryData(goalKey, changed.response); });
    await waitFor(() => expect(header.textContent).toContain('2 / 3'));
    await act(async () => { queryClient.setQueryData(goalKey, initial.response); });
    await waitFor(() => expect(header.textContent).not.toContain('3 / 3'));
    expect(header.textContent).toContain('完成度还没有读全');
  });

  it.each([[false, true], [true, true], [true, false]])('waits for the tasks when the newer goal arrives first (paged: %s, measured: %s)', async (paged, measured) => {
    const initial = releaseProgress(false, paged);
    const changed = releaseProgress(true, paged);
    if (measured) {
      initial.model.freshness.authoritative = { ...initial.response.freshness.authoritative, status: 'measured' };
      changed.model.freshness.authoritative = { ...changed.response.freshness.authoritative, status: 'measured' };
    }
    const read = vi.fn(() => json(initial.response));
    const { queryClient } = setupOverview({ ...initial, goals: read });
    const header = await screen.findByTestId('project-delivery-goals');
    expect(header.textContent).toContain('3 / 3');
    await act(async () => { queryClient.setQueryData(['team', 'goals.list', 'demo'], changed.response); });
    await waitFor(() => expect(header.textContent).toContain('完成度还没有读全'));
    await act(async () => { queryClient.setQueryData(['team', 'overview-model', 'demo'], changed.model); });
    await waitFor(() => expect(header.textContent).toContain('2 / 3'));
    expect(read).toHaveBeenCalledTimes(1);
  });

  it('discards a failed refresh and waits for a successful goal read', async () => {
    const initial = releaseProgress(false, true);
    const changed = releaseProgress(true, true);
    const read = vi.fn().mockReturnValueOnce(json(initial.response))
      .mockReturnValueOnce(json({ ok: false, error: { code: 'Unsupported' } }));
    const { queryClient } = setupOverview({ ...initial, goals: read });
    expect((await screen.findByTestId('project-delivery-goals')).textContent).toContain('3 / 3');
    await act(async () => { queryClient.setQueryData(['team', 'overview-model', 'demo'], changed.model); });
    await waitFor(() => expect(screen.queryByTestId('project-delivery-goals')).toBeNull());
    const key = ['team', 'goals.list', 'demo'];
    await act(async () => { queryClient.setQueryData(key, initial.response); });
    expect((await screen.findByTestId('project-delivery-goals')).textContent).toContain('完成度还没有读全');
    await act(async () => { queryClient.setQueryData(key, changed.response); });
    await waitFor(() => expect(screen.getByTestId('project-delivery-goals').textContent).toContain('2 / 3'));
    expect(read).toHaveBeenCalledTimes(2);
  });

  it('names a single goal once and avoids zero-day or empty fractions when no work is linked', async () => {
    setupOverview({
      goals: { items: [{ goal_id: 'g', title: '发布订单页', tasks: [] }] },
      model: makeRichModel({ periodUpdates: { coverage: 'complete', items: [{
        startsOn: '2026-11-02', endsOn: '2026-11-08', recordedAtUnixMs: NOW - 120000, status: 'ok',
      }] } }),
    });
    expect(await screen.findByTestId('project-goal-link')).toBeTruthy();
    expect((await screen.findByTestId('project-delivery-goals')).textContent).toContain('尚未关联任务');
    expect(screen.getAllByText(/发布订单页/)).toHaveLength(1);
    expect(screen.queryByTestId('project-activity-all')).toBeNull();
    expect(screen.getByTestId('project-verdict-sentence').textContent).toContain('共 6 件任务');
    expect(screen.getByTestId('page-project').textContent).not.toMatch(/0 天前|0 \/ 0/);
  });

  it('shows the responsible people and verified work for each goal, without mixing hidden or orphan records', async () => {
    const { router } = setupOverview({ goals: {
      items: [
        { goal_id: 'first', title: '发布订单页', tasks: [{ work_id: 'T-101' }, { work_id: 'T-103' }] },
        { goal_id: 'second', title: '上线前复核', tasks: [{ work_id: 'T-106' }], hidden_task_count: 1 },
        { kind: 'orphan_work', goal_id: 'hidden', title: 'Hidden orphan' },
      ],
      next_cursor: null,
    } });
    const list = await screen.findByTestId('project-delivery-goals');
    const rows = within(list).getAllByRole('button');
    expect(rows).toHaveLength(2);
    expect(rows[0].textContent).toContain('已核验 1 / 2 件任务');
    expect(rows[0].textContent).toContain('任务负责人 陈宇、林悦');
    expect(rows[1].textContent).toContain('部分关联任务暂不可见');
    expect(rows[1].textContent).not.toContain('0 / 1');
    expect(screen.queryByTestId('project-goal-link')).toBeNull();
    await userEvent.click(rows[1]);
    expect(router.state.location.pathname).toBe('/goals/second');
  });

  function feedbackOverview(stale = false) {
    const overview = makeRichOverview();
    const model = makeRichModel();
    const activity = makeRichActivity(0);
    activity.data.scope = 'self';
    model.input.activity = { coverage: 'partial', reason: 'permission-restricted', items: [] };
    model.coverage.activity = { status: 'partial', reason: 'permission-restricted', missing: [] };
    model.freshness.authoritative.status = 'not_measured';
    model.input.decisions = { coverage: 'complete', items: [] };
    model.input.dependencies = { coverage: 'complete', items: [] };
    for (const task of model.input.tasks.items!.slice(2, 4)) {
      const work = overview.works.find((item) => item.key === task.id)!;
      const reportedAtUnixMs = NOW - 1_000;
      Object.assign(work, { status: 'claimed', observation_summary: {
        version: 1, owner: { value: { person_id: task.ownerPersonId } },
        phase: { value: 'waiting_user' }, runtime: { value: 'claimed', as_of_unix_ms: NOW },
        report: { value: { contract_matches_current: true, stale }, as_of_unix_ms: reportedAtUnixMs },
      } });
      Object.assign(task, {
        workstreamId: work.workstream_id, contractHash: work.contract_hash, definitionState: 'enabled',
        runtimeState: 'claimed', phase: 'waiting_user', report: { completed: false, stale, reportedAtUnixMs },
        executionHealth: { state: 'waiting', reason: 'structured_wait', needs_attention: false,
          wait_review_due: false, wait_since_unix_ms: reportedAtUnixMs },
      });
    }
    return { overview, model, activity };
  }

  it('links each task awaiting user feedback without inventing a question when activity is restricted', async () => {
    const { router } = setupOverview(feedbackOverview());
    await screen.findByTestId('project-verdict-sentence');
    const rows = screen.queryAllByTestId('project-feedback-item');
    expect(rows).toHaveLength(2);
    expect(document.body.textContent).toContain('等待用户反馈');
    expect(rows.some((row) => row.textContent?.includes('订单页面联调'))).toBe(true);
    expect(rows[0].textContent).toContain('林悦');
    expect(screen.queryByTestId('project-waiting-answer-item')).toBeNull();
    expect(screen.queryByTestId('project-waiting-answers-empty')).toBeNull();
    expect(screen.queryByText(/等我回答/)).toBeNull();
    await userEvent.click(rows.find((row) => row.textContent?.includes('空状态检查'))!);
    expect(router.state.location.pathname).toBe('/tasks/T-104');
    expect(router.state.location.search).toContain('scope=demo');
  });

  it('keeps user feedback separate from the count of formal questions', async () => {
    const data = feedbackOverview();
    data.model.input.decisions = { coverage: 'complete', items: [makeRichModel().input.decisions.items![1]] };
    setupOverview(data);
    expect((await screen.findByTestId('project-waiting-answer-item')).textContent).toContain('登录异常处理要不要返工');
    expect(screen.getByTestId('project-waiting-answers-count').textContent).toBe('1');
    expect(screen.queryAllByTestId('project-feedback-item')).toHaveLength(2);
  });

  it('omits the previous owner when a task changes hands during a feedback request', async () => {
    const data = feedbackOverview();
    for (const task of data.model.input.tasks.items!.slice(2, 4)) task.ownerPersonId = 'M-003';
    setupOverview(data);
    const rows = await screen.findAllByTestId('project-feedback-item');
    expect(rows).toHaveLength(2);
    for (const row of rows) expect(row.textContent).not.toMatch(/陈宇|林悦/);
  });

  it.each([
    'stale', 'completed', 'restricted', 'contract mismatch', 'different viewer', 'different revision', 'new report',
  ])('withholds user feedback for %s tasks', async (reason) => {
    const data = feedbackOverview(reason === 'stale');
    const tasks = data.model.input.tasks;
    for (const task of tasks.items!.slice(2, 4)) {
      if (reason === 'new report') task.report!.reportedAtUnixMs = NOW;
      if (reason === 'completed') task.runtimeState = 'completed';
      if (reason === 'contract mismatch') task.contractHash = 'earlier';
    }
    if (reason === 'different viewer') Object.assign(data.overview, { identity: { person_id: 'M-003' } });
    if (reason === 'different revision') {
      Object.assign(data.overview.freshness.authoritative, { project_revision: '3' });
      data.model.freshness.authoritative.project_revision = '2';
    }
    if (reason === 'restricted') {
      data.model.input.tasks = { ...tasks, coverage: 'unread', reason: 'permission-restricted' };
      data.model.coverage.tasks = { status: 'unread', reason: 'permission-restricted', missing: [] };
    }
    setupOverview(data);
    await screen.findByTestId('project-verdict-sentence');
    expect(screen.queryByTestId('project-feedback-item')).toBeNull();
    expect(screen.queryByText(/等待用户反馈/)).toBeNull();
    expect(screen.getByTestId('project-waiting-answers-empty').textContent).toBe('暂无待答复的项目提问');
  });

  it('shows at most four waiting answers in the rail while the count says how many there are', async () => {
    const model = makeRichModel() as unknown as { input: { decisions: { items: Array<Record<string, unknown>> } } };
    const extra = ['T-101', 'T-103', 'T-106', 'T-110'].map((taskId, index) => ({
      id: `Q-10${index}`, taskId, state: 'open', current: true, question: `合成问题 ${index + 1}`,
      allowedResponderIds: ['M-001'], createdAtUnixMs: NOW - (index + 1) * 3_600_000,
    }));
    model.input.decisions.items = [...model.input.decisions.items, ...extra];
    setupOverview({ model });
    await screen.findByTestId('project-instrument');
    await waitFor(() => expect(screen.getByTestId('project-waiting-answers-count').textContent).toBe('6'));
    expect(screen.getAllByTestId('project-waiting-answer-item')).toHaveLength(4);
    await userEvent.click(screen.getByRole('button', { name: '查看全部问题' }));
    expect(screen.getAllByTestId('project-waiting-answer-item')).toHaveLength(6);
    expect(screen.queryByTestId('project-overview-metric-detail')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: '收起问题' }));
    expect(screen.getAllByTestId('project-waiting-answer-item')).toHaveLength(4);
  });

  it('names at most two blocked tasks per workstream row', async () => {
    const model = makeRichModel() as unknown as { input: { dependencies: { items: Array<Record<string, unknown>> } } };
    model.input.dependencies.items = [
      ...model.input.dependencies.items,
      { id: 'D-3', consumerTaskId: 'T-110', providerTaskId: 'T-102', satisfied: false, sinceUnixMs: NOW - 86_400_000 },
    ];
    setupOverview({ model });
    const row = await screen.findByTestId('workstream-row-WS-FE');
    await waitFor(() => expect(row.textContent).toContain('订单页面联调'));
    const named = ['订单页面联调', '空状态检查', '错误提示文案'].filter((title) => row.textContent?.includes(title));
    expect(named).toHaveLength(2);
  });

  it('opens a count-matched detail panel for every KPI and navigates from workstreams, basis, decisions, activity and updates', async () => {
    const user = userEvent.setup();
    const { router } = setupOverview();
    await waitFor(() => expect(screen.getByTestId('project-verdict-sentence').textContent).toContain('接口第 3 版'));

    await userEvent.click(screen.getByText('查看任务统计'));
    const kpiGroup = screen.getByRole('group', { name: '关键数字' });
    const expectedCounts = [1, 1, 1, 2];
    for (let i = 0; i < expectedCounts.length; i += 1) {
      const buttons = within(kpiGroup).getAllByRole('button');
      await user.click(buttons[i]);
      const detail = await screen.findByTestId('project-overview-metric-detail');
      expect(Number(detail.getAttribute('data-count'))).toBe(expectedCounts[i]);
      expect(detail.querySelectorAll('.obs-row-item')).toHaveLength(expectedCounts[i]);
      await user.click(screen.getByTestId('project-overview-detail-back'));
      await waitFor(() => expect(screen.queryByTestId('project-overview-metric-detail')).toBeNull());
    }

    // Workstream click opens plan filtered to that stream
    await user.click(screen.getByTestId('workstream-row-WS-FE'));
    expect(router.state.location.search).toContain('tab=plan');
    expect(router.state.location.search).toContain('stream=WS-FE');
  });

  it('omits the redundant verdict basis button with or without period updates', async () => {
    const first = setupOverview();
    await waitFor(() => expect(screen.getByTestId('project-verdict-sentence').textContent).toContain('接口第 3 版'));
    expect(screen.queryByTestId('project-verdict-basis-btn')).toBeNull();
    expect(screen.queryByTestId('project-verdict-basis')).toBeNull();
    first.unmount();

    // Without period updates: deterministic program-fact verdict without a redundant basis button
    vi.unstubAllGlobals();
    setupOverview({ model: makeRichModel({ periodUpdates: { coverage: 'complete', items: [] } }) });
    await waitFor(() => expect(screen.getByTestId('project-verdict-sentence').textContent).toContain('共 6 件任务'));
    expect(screen.queryByTestId('project-updates')).toBeNull();
    expect(screen.getByTestId('project-verdict-word').textContent).toContain('风险未评估');
    expect(screen.getByTestId('project-verdict-byline').textContent).toContain('暂无本期报告');
    expect(screen.getByTestId('project-verdict-sentence').hasAttribute('data-reporter-text')).toBe(false);
    expect(screen.queryByTestId('project-verdict-basis-btn')).toBeNull();
    expect(screen.queryByTestId('project-verdict-basis')).toBeNull();
  });

  it('prioritizes my own reply even if another responder is listed first', async () => {
    const model = makeRichModel();
    const items = model.input.decisions.items!;
    items[0].allowedResponderIds = ['M-001'];
    items[1].allowedResponderIds = ['M-001', 'M-002'];
    const { router } = setupOverview({ model });
    const first = (await screen.findAllByTestId('project-waiting-answer-item'))[0];
    expect(first.textContent).toContain('登录异常处理要不要返工');
    expect(first.textContent).toContain('等我回答');
    await userEvent.click(first);
    expect(router.state.location.search).toContain('detail=decision%3AQ-002%3AM-002');
  });

  it('does not redirect a stale or different viewer to a personal reply', async () => {
    for (const mismatch of [true, false]) {
      const model = makeRichModel();
      if (mismatch) model.input.options.views!.me!.projectId = 'other';
      else model.freshness.authoritative.status = 'stale';
      setupOverview({ model });
      const rows = await screen.findAllByTestId('project-waiting-answer-item');
      expect(rows.every(row => !row.hasAttribute('data-personal'))).toBe(true);
      expect(screen.queryByText(/等我回答/)).toBeNull();
      cleanup();
    }
  });

  it('opens inbox detail when clicking a waiting answer card and /activity from 全部', async () => {
    const user = userEvent.setup();
    const { router } = setupOverview();
    const firstCard = (await screen.findAllByTestId('project-waiting-answer-item'))[0];
    await user.click(firstCard);
    expect(router.state.location.pathname).toBe('/inbox');
    expect(router.state.location.search).toContain('detail=answer%3AQ-001%3AM-002');
  });

  it('preserves coverage disclosures, freshness badge, activity Unsupported, next_cursor and duplicate-id notes', async () => {
    const ov = makeRichOverview();
    ov.coverage.failed = 1;
    ov.coverage.truncated = true;
    ov.coverage.streams[0] = {
      workstream_id: 'WS-FE',
      status: 'failed',
      works_enumerated: 0,
      works_total: 3,
      truncated: false,
      next_cursor: null,
      read_at_unix_ms: NOW,
    };
    setupOverview({
      overview: ov,
      activity: {
        ok: false,
        error: { code: 'Unsupported', message: 'not supported' },
      },
    });
    expect(await screen.findByTestId('project-coverage')).toBeTruthy();
    expect(screen.getByTestId('freshness-badge')).toBeTruthy();
    expect(screen.getByTestId('coverage-summary').textContent).toContain('6 / 6');
    expect(screen.getByTestId('coverage-failed-summary').textContent).toContain('1');
    expect(screen.getByTestId('coverage-stream-WS-FE')).toBeTruthy();
    expect(screen.getByTestId('project-coverage-unread')).toBeTruthy();
    expect((await screen.findByTestId('activity-unavailable')).textContent).toContain('此模式不可用');
  });

  it.each(['zh-CN', 'en-US'] as const)('renders all 7 states cleanly in %s', async (lang) => {
    await act(async () => { await i18n.changeLanguage(lang); });

    // 1. Loading
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    setupOverview({ gate });
    expect(await screen.findByTestId('project-overview-loading')).toBeTruthy();
    release();
    await screen.findByTestId('project-instrument');

    // 2. Empty
    cleanup();
    vi.unstubAllGlobals();
    setupOverview({
      overview: {
        ...makeRichOverview(),
        works: [],
        workstreams: [],
        coverage: { scope: { status: 'succeeded', enumerated: 0, truncated: false, next_cursor: null }, streams: [], succeeded: 0, failed: 0, truncated: false, works_enumerated: 0, works_total: 0 },
      },
      model: { ...emptyOverviewModelResponse(), project: 'demo', periodUpdates: { coverage: 'complete', items: [] } },
      activity: makeRichActivity(0),
    });
    expect(await screen.findByTestId('project-overview-empty')).toBeTruthy();

    // 3. Failed
    cleanup();
    vi.unstubAllGlobals();
    setupOverview({
      overview: { ok: false, error: { code: 'ReadTimeout', message: 'fail' } },
      model: { ok: false, error: { code: 'ReadTimeout', message: 'fail' } },
      activity: { ok: false, error: { code: 'ReadTimeout', message: 'fail' } },
    });
    expect(await screen.findByRole('button', { name: lang === 'zh-CN' ? '重试' : 'Try again' })).toBeTruthy();

    // 4. Partial failure
    cleanup();
    vi.unstubAllGlobals();
    setupOverview({
      model: { ok: false, error: { code: 'ReadTimeout', message: 'partial' } },
    });
    expect(await screen.findByTestId('project-overview-partial')).toBeTruthy();

    // 5. Unknown result (incomparable ordering)
    cleanup();
    vi.unstubAllGlobals();
    setupOverview({
      model: makeRichModel({ ordering: 'incomparable' }),
    });
    expect(await screen.findByTestId('project-overview-unknown')).toBeTruthy();

    // 6. Revoked clears the overview completely
    cleanup();
    vi.unstubAllGlobals();
    const { queryClient } = setupOverview();
    await screen.findByTestId('project-instrument');
    act(() => revokeObservationReads(queryClient));
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    expect(screen.queryByTestId('project-instrument')).toBeNull();
  }, 15_000);

  it('renders verbatim real-shaped live replies with zero undefined/null/NaN/raw identifiers and passes axe', async () => {
    const { container } = setupOverview({
      overview: realShapedOverview(),
      activity: realShapedActivity(),
      model: makeRichModel(),
    });
    await screen.findByTestId('project-instrument');
    await waitFor(() => expect(screen.getByTestId('project-recent-changes')).toBeTruthy());

    const visible = defaultVisibleText(screen.getByTestId('page-project'));
    expect(visible).not.toMatch(/\bundefined\b|\bnull\b|\bNaN\b/);
    expect(visible).not.toMatch(/actor_id|client_id|workstream_id|contract_hash|0121E42AF137882D640D53F0D3/);
    expect(findForbiddenVisibleText(visible)).toEqual([]);
    expect(document.querySelector('[data-testid="technical-details"]')).toBeNull();

    const results = await axe(container);
    expect(results).toHaveNoViolations();
  });

  it('falls back to workstreams progress table when goals.list returns only orphan_work pages', async () => {
    setupOverview({
      goals: {
        items: [
          { kind: 'orphan_work', goal_id: 'G-UNREGISTERED', title: 'Orphan task' },
        ],
        next_cursor: 'cursor-page-2',
        truncated: true,
      },
    });
    await screen.findByTestId('project-progress-table');
    expect(screen.queryByTestId('project-delivery-goals')).toBeNull();
    expect(screen.getByTestId('project-goal-summary').textContent).toContain('暂无可见目标');
  });
});
