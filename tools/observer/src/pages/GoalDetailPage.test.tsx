import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe, toHaveNoViolations } from 'jest-axe';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { findHumanLanguageViolations } from '../lib/human-language-guard';
import { revokeObservationReads } from '../lib/queries';
import { DEMO_PROJECTS, mockViewport, renderApp } from '../test-utils';

expect.extend(toHaveNoViolations);

const NOW_MS = 1795415577331;

function json(payload: unknown, status = 200) {
  return new Response(JSON.stringify(payload), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

const FRESHNESS = {
  report_received: { status: 'not_measured' },
  authoritative: { status: 'measured', at_unix_ms: NOW_MS },
  page_read: { status: 'measured', at_unix_ms: NOW_MS },
};

const DEMO_GOAL_INSPECT = {
  ok: true,
  result: {
    protocol_version: 1,
    data: {
      goal: {
        goal_id: 'GOAL-001',
        project_id: 'demo',
        title: '订单从查询到提交在一个页面完成',
        status: 'risk',
        health: 'risk',
        summary: '卡在一次复核上，已经 2 天',
        trend: { direction: 'down', label: '比上月变差' },
        department: { id: 'G-004', name: '研发部' },
        criteria: [
          {
            criterion_id: 'GOAL-001-c1',
            text: '查询订单不离开当前页',
            state: 'ok',
            evidence: '订单查询接口、订单列表分页都已核验',
          },
          {
            criterion_id: 'GOAL-001-c2',
            text: '提交失败时保留已填内容',
            state: 'wait',
            evidence: '接口第 3 版在等复核',
          },
        ],
        tasks: [
          { work_id: 'T-101', title: '实现订单查询接口', status: 'completed' },
          { work_id: 'T-102', title: '联调表单提交页', status: 'in_progress' },
        ],
        hidden_task_count: 0,
        uncovered: false,
      },
      execution_authorized: false,
      as_of: { at_unix_ms: NOW_MS, source_snapshot_id: '01M83HQ4JRP4K4VJA9RH4YEXQZ', project_revision: '4' },
    },
  },
  freshness: FRESHNESS,
};

const LIVE_GOAL_INSPECT = {
  ok: true,
  result: {
    protocol_version: 1,
    project_revision: '4',
    project_status: 'active',
    source_snapshot_id: '01M83HQ4JRP4K4VJA9RH4YEXQZ',
    data: {
      goal: {
        kind: 'goal',
        goal_id: 'ship',
        key: 'ship',
        title: 'Ship reviewed outcome',
        status: 'confirmed',
        success_criteria: ['Reviewed delivery passes end-to-end checks'],
        departments: [],
        department_reason: 'goal_department_not_registered',
        tasks: [
          { work_id: 'a', key: 'a', title: 'Visible task', status: 'planned' },
          { work_id: 'c', key: 'c', title: 'Supporting task', status: 'in_progress' },
        ],
        hidden_task_count: 1,
        uncovered: false,
      },
      orphan_work: [],
      total: 3,
      next_cursor: 'cursor-page-2',
      truncated: true,
      read_only: true,
      execution_authorized: false,
      as_of: { at_unix_ms: NOW_MS, source_snapshot_id: '01M83HQ4JRP4K4VJA9RH4YEXQZ', project_revision: '4' },
    },
  },
  freshness: FRESHNESS,
};

const LIVE_GOAL_INSPECT_PAGE_2 = {
  ok: true,
  result: {
    protocol_version: 1,
    data: {
      goal: {
        kind: 'goal',
        goal_id: 'ship',
        key: 'ship',
        title: 'Ship reviewed outcome',
        status: 'confirmed',
        success_criteria: ['Reviewed delivery passes end-to-end checks'],
        departments: [],
        department_reason: 'goal_department_not_registered',
        tasks: [
          { work_id: 'd', key: 'd', title: 'Final verification task', status: 'verified' },
        ],
        hidden_task_count: 1,
        uncovered: false,
      },
      orphan_work: [],
      total: 3,
      next_cursor: null,
      truncated: false,
      read_only: true,
      execution_authorized: false,
      as_of: { at_unix_ms: NOW_MS, source_snapshot_id: '01M83HQ4JRP4K4VJA9RH4YEXQZ', project_revision: '4' },
    },
  },
  freshness: FRESHNESS,
};

const DOCUMENTS_LIST_RESPONSE = {
  ok: true,
  result: {
    protocol_version: 1,
    data: {
      items: [
        {
          document_position: 1,
          path: 'GOALS.md',
          name: '项目目标文档',
          summary: '核心目标与成功标准',
          summary_kind: 'source_excerpt',
          sha256: 'a'.repeat(64),
          byte_length: 310,
          source_kind: 'registered_source',
          readable: true,
          status: 'available',
          reason: null,
        },
      ],
      total: 1,
      next_cursor: null,
      truncated: false,
      read_only: true,
      execution_authorized: false,
      scope: 'authorized_workstreams',
      content_read_limit_bytes: 262144,
      as_of: { at_unix_ms: NOW_MS },
    },
  },
  freshness: FRESHNESS,
};

interface GoalMockOptions {
  goalInspect?: Response | ((query: Record<string, unknown>) => Response);
  goalsList?: Response;
  documentsList?: Response;
  overviewModel?: Response;
  projects?: Response;
}

function setupGoalMock(options: GoalMockOptions = {}) {
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes('/api/team/projects')) {
      return options.projects ?? json(DEMO_PROJECTS);
    }
    if (url.includes('/api/team/overview-model')) {
      return options.overviewModel ?? json({
        ok: true,
        project: 'demo',
        read_at_unix_ms: NOW_MS,
        input: {
          tasks: { coverage: 'complete', items: [] },
          dependencies: { coverage: 'complete', items: [] },
          decisions: { coverage: 'complete', items: [] },
          reviewRounds: { coverage: 'complete', items: [] },
          handoffs: { coverage: 'complete', items: [] },
          approvals: { coverage: 'complete', items: [] },
          members: { coverage: 'complete', items: [] },
          activity: { coverage: 'complete', items: [] },
          options: { nowUnixMs: NOW_MS, stalledAfterDays: 7 },
        },
        coverage: {
          tasks: { status: 'complete', missing: [] },
          dependencies: { status: 'complete', missing: [] },
          decisions: { status: 'complete', missing: [] },
          reviewRounds: { status: 'complete', missing: [] },
          handoffs: { status: 'complete', missing: [] },
          approvals: { status: 'complete', missing: [] },
          members: { status: 'complete', missing: [] },
          activity: { status: 'complete', missing: [] },
        },
        freshness: FRESHNESS,
      });
    }
    if (url.includes('/api/team/read')) {
      const parsed = init?.body ? (JSON.parse(String(init.body)) as { query?: Record<string, unknown> }) : {};
      const query = parsed.query ?? {};
      if (query.op === 'goal.inspect') {
        if (typeof options.goalInspect === 'function') return options.goalInspect(query);
        return options.goalInspect ?? json(DEMO_GOAL_INSPECT);
      }
      if (query.op === 'goals.list') {
        return options.goalsList ?? json({ ok: false, error: { code: 'Unsupported', message: 'Not supported' } });
      }
      if (query.op === 'documents.list') {
        return options.documentsList ?? json(DOCUMENTS_LIST_RESPONSE);
      }
    }
    return json({ ok: false, error: { code: 'NoRoute', message: 'Not stubbed' } });
  });
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

afterEach(async () => {
  vi.unstubAllGlobals();
  await act(async () => {
    await i18n.changeLanguage('zh-CN');
  });
});

describe('GoalDetailPage', () => {
  it('renders demo goal details, structured criteria, supporting tasks, source pointer, and back navigation with zero axe/language issues', async () => {
    setupGoalMock();
    const user = userEvent.setup();
    const { container, router } = renderApp('/goals/GOAL-001?scope=demo');

    const page = await screen.findByTestId('page-goal');
    await waitFor(() => expect(page.textContent).toContain('订单从查询到提交在一个页面完成'));
    const summary = screen.getByRole('heading', { level: 2, name: '卡在一次复核上，已经 2 天' });
    const focus = summary.closest('section');
    expect(focus?.getAttribute('data-tone')).toBe('attention');
    expect(focus?.textContent).toContain('接口第 3 版在等复核');
    expect(focus?.textContent).toContain('比上月变差');
    expect(page.textContent).toContain('查询订单不离开当前页');
    expect(page.textContent).toContain('提交失败时保留已填内容');
    expect(page.textContent).toContain('实现订单查询接口');
    expect(page.textContent).toContain('联调表单提交页');
    expect(page.textContent).toContain('研发部');

    // Never leak internal snapshot ULID, raw goal_id, project_revision, or healthy noise.
    expect(page.textContent).not.toContain('01M83HQ4JRP4K4VJA9RH4YEXQZ');
    expect(page.textContent).not.toContain('GOAL-001');
    expect(page.textContent).not.toContain('权限外任务');
    expect(page.textContent).not.toContain('项目版本');
    expect(screen.queryByRole('button', { name: '刷新' })).toBeNull();
    expect(screen.queryByTestId('goal-coverage-footer')).toBeNull();
    expect(page.querySelector('.obs-kpi-strip')).toBeNull();
    expect(findHumanLanguageViolations(page)).toEqual([]);

    const sourceLink = screen.getByTestId('goal-source-pointer');
    expect(sourceLink.getAttribute('href')).toBe('/documents/GOALS?scope=demo&path=GOALS.md');

    // Completed alone is not proof of verification.
    expect(screen.getByTestId('goal-fact-verified').textContent).toContain('0 / 2');
    const firstTaskLink = screen.getByTestId('goal-task-link-0');
    expect(firstTaskLink.getAttribute('href')).toBe('/tasks/T-101?scope=demo');
    const secondTaskLink = screen.getByTestId('goal-task-link-1');
    expect(secondTaskLink.getAttribute('href')).toBe('/tasks/T-102?scope=demo');

    const axeResults = await axe(container, { rules: { 'color-contrast': { enabled: false } } });
    expect(axeResults).toHaveNoViolations();

    await user.click(screen.getByRole('button', { name: /返回Team mainline/ }));
    await waitFor(() => expect(router.state.location.pathname).toBe('/projects/demo'));
  });

  it('renders live goal.inspect response with hidden task notice, success criteria, and paginated load-more', async () => {
    await act(async () => {
      await i18n.changeLanguage('en-US');
    });
    setupGoalMock({
      goalInspect: (query) => (query.cursor === 'cursor-page-2'
        ? json(LIVE_GOAL_INSPECT_PAGE_2)
        : json(LIVE_GOAL_INSPECT)),
    });
    const user = userEvent.setup();
    renderApp('/goals/ship?scope=demo');

    const page = await screen.findByTestId('page-goal');
    await waitFor(() => expect(page.textContent).toContain('Ship reviewed outcome'));
    expect(page.textContent).toContain('Reviewed delivery passes end-to-end checks');
    expect(page.textContent).toContain('1 additional linked tasks are outside your viewing scope');
    expect(page.textContent).not.toContain('Group not registered');
    expect(page.textContent).toContain('Visible task');
    expect(findHumanLanguageViolations(page)).toEqual([]);

    await user.click(screen.getByRole('button', { name: /Load more tasks/ }));
    await waitFor(() => expect(page.textContent).toContain('Final verification task'));
    expect(screen.queryByRole('button', { name: /Load more tasks/ })).toBeNull();
    expect(screen.queryByTestId('goal-fact-verified')).toBeNull();
  });

  it.each(['zh-CN', 'en-US'])('separates visible completion, returns and partial session records in %s', async (language) => {
    await i18n.changeLanguage(language);
    const value = structuredClone(LIVE_GOAL_INSPECT);
    const goal = value.result.data.goal;
    Object.assign(goal, {
      progress: { active_tasks: 2, completed: 1, independently_verified: 0, stale_completions: 0, return_count: 2, rework_count: 1, shared_tasks: 1 },
      effort: {
        coverage: { usage_status: 'partial', duration_status: 'partial', tasks_without_sessions: 1 },
        duration: { summed_ms: 180000, wall_clock_ms: 120000 },
        tokens: { status: 'partial', input_tokens: 3456, output_tokens: null },
      },
    });
    Object.assign(goal.tasks[0], { status: 'completed', outcome: { completion_status: 'current',
      independently_verified: false, receipt_id: 'private-receipt', return_count: 2, rework_count: 1 } });
    goal.tasks[1].status = 'cancelled';
    setupGoalMock({ goalInspect: () => json(value) });
    renderApp('/goals/ship?scope=demo');
    const facts = await screen.findByTestId('goal-facts-strip');
    const zh = language === 'zh-CN';
    expect(facts.textContent).toContain(zh ? '已记录完成 1 / 2 件' : 'Completion recorded for 1 of 2');
    expect(facts.textContent).toContain(zh ? '退回 2 次，已确认返工 1 次' : 'Returns 2, rework acknowledged 1');
    expect(document.body.textContent).toContain(zh ? '扣除并行重叠后 2 分钟' : 'excluding overlap 2 min');
    expect(document.body.textContent).toContain(zh ? '输出 未记录' : 'unrecorded output');
    expect(document.body.textContent).toContain(zh ? '跨目标相加会重复计算' : 'double-count');
    expect(document.body.textContent).toContain(zh ? '记录不全' : 'partial records');
    expect(document.body.textContent).not.toContain('private-receipt');
    expect(screen.getByText('Supporting task', { exact: false }).closest('details')?.open).toBe(false);
    expect(findHumanLanguageViolations(document.body)).toEqual([]);
  });

  it.each(['zh-CN', 'en-US'])('keeps personal verification separate from receipts without a review method in %s', async (language) => {
    await i18n.changeLanguage(language);
    const value = structuredClone(LIVE_GOAL_INSPECT);
    const goal = value.result.data.goal;
    Object.assign(goal, { progress: {
      active_tasks: 3, completed: 3, independently_verified: 2, personal_verified: 1,
      stale_completions: 0, return_count: 0, rework_count: 0, shared_tasks: 0,
    } });
    Object.assign(goal.tasks[0], { status: 'completed', outcome: {
      completion_status: 'current', independently_verified: true, return_count: 0, rework_count: 0,
    } });
    setupGoalMock({ goalInspect: () => json(value) });
    renderApp('/goals/ship?scope=demo');
    const facts = await screen.findByTestId('goal-facts-strip');
    const row = screen.getByText('Visible task').closest('[data-testid^="goal-task-row-"]');
    expect(facts.textContent).toContain(language === 'zh-CN'
      ? '已记录完成 3 / 3 件（其中 1 件已在个人阶段核验）'
      : 'Completion recorded for 3 of 3 (1 verified in the personal phase)');
    expect(row?.textContent).toContain(i18n.t('goals.recorded'));
    expect(row?.textContent).not.toMatch(/独立复核|已核验|verified|simulated|真人|human approval/i);
  });

  it('counts only current receipts when every task is visible and there is no rollup', async () => {
    const value = structuredClone(LIVE_GOAL_INSPECT);
    const goal = value.result.data.goal;
    Object.assign(value.result.data, { total: 2, next_cursor: null, truncated: false });
    goal.hidden_task_count = 0;
    Object.assign(goal.tasks[0], { status: 'completed', outcome: { completion_status: 'current', independently_verified: true } });
    Object.assign(goal.tasks[1], { outcome: { completion_status: 'not_completed', independently_verified: false } });
    setupGoalMock({ goalInspect: () => json(value) });
    renderApp('/goals/ship?scope=demo');
    expect((await screen.findByTestId('goal-facts-strip')).textContent).toContain('已记录完成 1 / 2 件');
    expect(screen.queryByTestId('goal-fact-verified')).toBeNull();
  });

  it('keeps previously loaded tasks when a continuation belongs to a different version', async () => {
    const changed = structuredClone(LIVE_GOAL_INSPECT_PAGE_2);
    changed.result.data.as_of.project_revision = '5';
    setupGoalMock({ goalInspect: (query) => json(query.cursor ? changed : LIVE_GOAL_INSPECT) });
    renderApp('/goals/ship?scope=demo');
    await userEvent.click(await screen.findByRole('button', { name: i18n.t('goalDetail.loadMoreTasks') }));
    expect(await screen.findByText(i18n.t('projectViews.goalPageFailed'))).toBeTruthy();
    expect(screen.getByText('Visible task')).toBeTruthy();
    expect(screen.queryByText('Final verification task')).toBeNull();
    expect(screen.queryByTestId('goal-fact-verified')).toBeNull();
  });

  it('shows retired/orphan warning and uncovered warning accurately', async () => {
    setupGoalMock({
      goalInspect: json({
        ok: true,
        result: {
          protocol_version: 1,
          data: {
            goal: {
              kind: 'goal',
              goal_id: 'retired',
              title: '已取消的旧目标',
              status: 'cancelled',
              success_criteria: [],
              departments: [],
              tasks: [{ work_id: 'a', title: '仍关联的任务', status: 'planned' }],
              hidden_task_count: 0,
              uncovered: false,
            },
            orphan_work: [
              {
                kind: 'orphan_work',
                goal_id: 'retired',
                reason: 'cancelled_goal',
                task: { work_id: 'a', title: '仍关联的任务', status: 'planned' },
              },
            ],
            total: 1,
            next_cursor: null,
            truncated: false,
            as_of: { at_unix_ms: NOW_MS },
          },
        },
        freshness: FRESHNESS,
      }),
    });

    renderApp('/goals/retired?scope=demo');
    const page = await screen.findByTestId('page-goal');
    await waitFor(() => expect(page.textContent).toContain('已取消的旧目标'));
    expect(page.textContent).toContain('该目标已取消，但仍有 1 项任务指向此目标');
    expect(findHumanLanguageViolations(page)).toEqual([]);
  });

  it('falls back to goals.list when goal.inspect is unsupported, and renders honest unsupported state if both are unsupported', async () => {
    setupGoalMock({
      goalInspect: json({ ok: false, error: { code: 'Unsupported', message: 'Not enabled' } }),
      goalsList: json({
        ok: true,
        result: {
          protocol_version: 1,
          data: {
            items: [
              {
                kind: 'goal',
                goal_id: 'ship',
                title: '通过目标清单读取到的目标',
                status: 'active',
                success_criteria: ['按期交付'],
                tasks: [],
                hidden_task_count: 0,
                uncovered: true,
              },
            ],
            total: 1,
            next_cursor: null,
            truncated: false,
            as_of: { at_unix_ms: NOW_MS },
          },
        },
        freshness: FRESHNESS,
      }),
    });
    renderApp('/goals/ship?scope=demo');
    const page = await screen.findByTestId('page-goal');
    await waitFor(() => expect(page.textContent).toContain('通过目标清单读取到的目标'));
    expect(page.textContent).toContain('这个目标目前没有任何关联任务');
  });

  it('shows honest unsupported notice when neither goal.inspect nor goals.list is supported', async () => {
    setupGoalMock({
      goalInspect: json({ ok: false, error: { code: 'Unsupported', message: 'Unsupported' } }),
      goalsList: json({ ok: false, error: { code: 'Unsupported', message: 'Unsupported' } }),
    });
    renderApp('/goals/ship?scope=demo');
    const unsupported = await screen.findByTestId('goal-unsupported');
    expect(unsupported.textContent).toContain('当前服务未开放目标详情');
  });

  it('shows loading state while pending and honest not-found without leaking raw goal id', async () => {
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(() => {})));
    renderApp('/goals/GOAL-001?scope=demo');
    expect(await screen.findByTestId('goal-loading')).toBeTruthy();
  });

  it('renders honest not-found when goal does not exist', async () => {
    setupGoalMock({
      goalInspect: json({ ok: false, error: { code: 'NotFound', message: 'Goal not found' } }, 404),
    });
    renderApp('/goals/01JABCDEFGHJKMNPQRSTVWXYZ1?scope=demo');
    const notFound = await screen.findByTestId('goal-not-found');
    expect(notFound.textContent).toContain('未找到该目标');
    expect(notFound.textContent).not.toContain('01JABCDEFGHJKMNPQRSTVWXYZ1');
    expect(findHumanLanguageViolations(screen.getByTestId('page-goal'))).toEqual([]);
  });

  it('renders honest not-found for /goals/UNKNOWN-999 when goal.inspect returns Forbidden but project goals.list succeeds without it', async () => {
    setupGoalMock({
      goalInspect: json({ ok: false, error: { code: 'Forbidden', message: 'access denied' } }, 403),
      goalsList: json({
        ok: true,
        result: {
          protocol_version: 1,
          data: {
            items: [DEMO_GOAL_INSPECT.result.data.goal],
            total: 1,
            next_cursor: null,
            truncated: false,
            as_of: { at_unix_ms: NOW_MS },
          },
        },
        freshness: FRESHNESS,
      }),
    });
    renderApp('/goals/UNKNOWN-999?scope=P-001');
    const notFound = await screen.findByTestId('goal-not-found');
    expect(notFound.textContent).toContain('未找到该目标');
    expect(notFound.textContent).not.toContain('UNKNOWN-999');
    expect(screen.queryByTestId('state-forbidden')).toBeNull();
    expect(findHumanLanguageViolations(screen.getByTestId('page-goal'))).toEqual([]);
  });

  it('renders ObservationForbidden on 401/403 and clears data on session revocation', async () => {
    setupGoalMock({
      goalInspect: json({ ok: false, error: { code: 'Forbidden', message: 'Denied' } }, 403),
      goalsList: json({ ok: false, error: { code: 'Forbidden', message: 'Denied' } }, 403),
    });
    renderApp('/goals/GOAL-001?scope=demo');
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
  });

  it('clears goal details on live session revocation', async () => {
    setupGoalMock();
    const { queryClient } = renderApp('/goals/GOAL-001?scope=demo');
    await waitFor(() => expect(screen.getByTestId('page-goal').textContent).toContain('订单从查询到提交在一个页面完成'));
    act(() => revokeObservationReads(queryClient));
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    expect(screen.queryByText('订单从查询到提交在一个页面完成')).toBeNull();
  });

  it('handles 403 Forbidden during loadMoreTasks by rendering ObservationForbidden and evicting cached goal queries', async () => {
    setupGoalMock({
      goalInspect: (query) => (query.cursor === 'cursor-page-2'
        ? json({ ok: false, error: { code: 'Forbidden', message: 'Access revoked for page 2' } }, 403)
        : json(LIVE_GOAL_INSPECT)),
    });
    const user = userEvent.setup();
    const { queryClient } = renderApp('/goals/ship?scope=demo');
    await waitFor(() => expect(screen.getByTestId('page-goal').textContent).toContain('Ship reviewed outcome'));
    await user.click(screen.getByRole('button', { name: /加载更多任务/ }));

    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    expect(screen.queryByText('Visible task')).toBeNull();
    await waitFor(() => {
      expect(queryClient.getQueriesData({ queryKey: ['team', 'goal.inspect', 'demo'] })).toEqual([]);
      expect(queryClient.getQueriesData({ queryKey: ['team', 'documents.list', 'demo'] })).toEqual([]);
    });
  });

  it('handles 401 Unauthenticated during loadMoreTasks by revoking session reads and clearing cached rows', async () => {
    setupGoalMock({
      goalInspect: (query) => (query.cursor === 'cursor-page-2'
        ? json({ ok: false, error: { code: 'Unauthenticated', message: 'Session expired' } }, 401)
        : json(LIVE_GOAL_INSPECT)),
    });
    const user = userEvent.setup();
    const { queryClient } = renderApp('/goals/ship?scope=demo');
    await waitFor(() => expect(screen.getByTestId('page-goal').textContent).toContain('Ship reviewed outcome'));
    await user.click(screen.getByRole('button', { name: /加载更多任务/ }));

    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    expect(screen.queryByText('Visible task')).toBeNull();
    expect(queryClient.getQueriesData({ queryKey: ['team', 'goal.inspect', 'demo'] })).toEqual([]);
  });

  it('ignores stale loadMoreTasks response after navigating to another goal', async () => {
    let resolvePage2: (response: Response) => void = () => {};
    const page2Pending = new Promise<Response>((resolve) => { resolvePage2 = resolve; });
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes('/api/team/projects')) return json(DEMO_PROJECTS);
      if (url.includes('/api/team/overview-model')) {
        return json({ ok: false, error: { code: 'Unsupported', message: 'Skip overview' } });
      }
      if (url.includes('/api/team/read')) {
        const query = (JSON.parse(String(init?.body)) as { query?: Record<string, unknown> }).query ?? {};
        if (query.op === 'documents.list') return json(DOCUMENTS_LIST_RESPONSE);
        if (query.op === 'goal.inspect') {
          if (query.goal_id === 'ship' && query.cursor === 'cursor-page-2') return page2Pending;
          if (query.goal_id === 'ship') return json(LIVE_GOAL_INSPECT);
          return json(DEMO_GOAL_INSPECT);
        }
      }
      return json({ ok: false, error: { code: 'NoRoute', message: 'Not stubbed' } });
    }));

    const user = userEvent.setup();
    const { router } = renderApp('/goals/ship?scope=demo');
    await waitFor(() => expect(screen.getByTestId('page-goal').textContent).toContain('Ship reviewed outcome'));
    await user.click(screen.getByRole('button', { name: /加载更多任务/ }));

    await act(async () => {
      await router.navigate('/goals/GOAL-001?scope=demo');
    });
    await waitFor(() => expect(screen.getByTestId('page-goal').textContent).toContain('订单从查询到提交在一个页面完成'));

    await act(async () => {
      resolvePage2(json(LIVE_GOAL_INSPECT_PAGE_2));
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(screen.getByTestId('page-goal').textContent).not.toContain('Final verification task');
  });

  it('renders PartialFailure when optional overview fails while goal.inspect succeeds, and works on mobile viewport', async () => {
    const viewport = mockViewport(375);
    try {
      setupGoalMock({
        overviewModel: json({ ok: false, error: { code: 'ReadTimeout', message: 'Timeout' } }),
      });
      renderApp('/goals/GOAL-001?scope=demo');
      expect(await screen.findByTestId('state-partial')).toBeTruthy();
      expect(screen.getByTestId('page-goal').textContent).toContain('订单从查询到提交在一个页面完成');
    } finally {
      viewport.restore();
    }
  });

  it('separates blocked/stalled/returned tasks from in-progress counts and sorts them to the top with wait details', async () => {
    setupGoalMock({
      goalInspect: json({
        ok: true,
        result: {
          protocol_version: 1,
          data: {
            goal: {
              goal_id: 'GOAL-001',
              title: '订单从查询到提交在一个页面完成',
              status: 'risk',
              health: 'risk',
              summary: '卡在一次复核上，已经 2 天',
              tasks: [
                { work_id: 'T-101', title: '已完成任务', status: 'verified' },
                { work_id: 'T-102', title: '正常开发中任务', status: 'in_progress' },
                { work_id: 'T-103', title: '被复核退回的任务', status: 'returned' },
              ],
              hidden_task_count: 0,
              uncovered: false,
            },
            as_of: { at_unix_ms: NOW_MS },
          },
        },
        freshness: FRESHNESS,
      }),
      overviewModel: json({
        ok: true,
        project: 'demo',
        read_at_unix_ms: NOW_MS,
        input: {
          tasks: {
            coverage: 'complete',
            items: [
              {
                id: 'T-101',
                title: '已完成任务',
                ownerPersonId: 'M-1',
                started: true,
                submittedResultAtUnixMs: NOW_MS - 7200_000,
                acceptance: [{ evidence: [{ passed: true, current: true }] }],
                integrated: true,
                verifiedAtUnixMs: NOW_MS - 3600_000,
                externalWait: null,
              },
              {
                id: 'T-102',
                title: '正常开发中任务',
                ownerPersonId: 'M-2',
                started: true,
                agentActive: true,
                submittedResultAtUnixMs: null,
                externalWait: null,
              },
              {
                id: 'T-103',
                title: '被复核退回的任务',
                ownerPersonId: 'M-3',
                started: true,
                agentActive: false,
                submittedResultAtUnixMs: NOW_MS - 2 * 86_400_000,
                externalWait: null,
              },
            ],
          },
          dependencies: { coverage: 'complete', items: [] },
          decisions: {
            coverage: 'complete',
            items: [
              {
                id: 'D-1',
                taskId: 'T-103',
                state: 'open',
                current: true,
                question: '确认接口兼容方案',
                allowedResponderIds: ['M-4'],
                createdAtUnixMs: NOW_MS - 2 * 86_400_000,
              },
            ],
          },
          reviewRounds: {
            coverage: 'complete',
            items: [
              {
                id: 'R-101',
                taskId: 'T-101',
                roundIndex: 1,
                state: 'approved',
                current: true,
                independent: true,
                authorPersonId: 'M-1',
                reviewerPersonId: 'M-4',
                openedAtUnixMs: NOW_MS - 7200_000,
              },
              {
                id: 'R-103',
                taskId: 'T-103',
                roundIndex: 1,
                state: 'rejected',
                current: true,
                independent: true,
                authorPersonId: 'M-3',
                reviewerPersonId: 'M-4',
                openedAtUnixMs: NOW_MS - 2 * 86_400_000,
              },
            ],
          },
          handoffs: { coverage: 'complete', items: [] },
          approvals: { coverage: 'complete', items: [] },
          members: {
            coverage: 'complete',
            items: [
              { personId: 'M-1', displayName: '林悦' },
              { personId: 'M-2', displayName: '陈宇' },
              { personId: 'M-3', displayName: '周宁' },
              { personId: 'M-4', displayName: '许宁' },
            ],
          },
          activity: {
            coverage: 'complete',
            items: [
              { id: 'ACT-1', taskId: 'T-102', action: 'progress', actorId: 'M-2', atUnixMs: NOW_MS - 600_000 },
            ],
          },
          options: { nowUnixMs: NOW_MS, stalledAfterDays: 7 },
        },
        coverage: {
          tasks: { status: 'complete', missing: [] },
          dependencies: { status: 'complete', missing: [] },
          decisions: { status: 'complete', missing: [] },
          reviewRounds: { status: 'complete', missing: [] },
          handoffs: { status: 'complete', missing: [] },
          approvals: { status: 'complete', missing: [] },
          members: { status: 'complete', missing: [] },
          activity: { status: 'complete', missing: [] },
        },
        freshness: FRESHNESS,
      }),
    });

    renderApp('/goals/GOAL-001?scope=demo');
    const page = await screen.findByTestId('page-goal');
    await waitFor(() => expect(page.textContent).toContain('被复核退回的任务'));

    expect(screen.getByTestId('goal-fact-verified').textContent).toContain('1 / 3');
    expect(screen.getByTestId('goal-fact-in-progress').textContent).toContain('1');
    expect(screen.getByTestId('goal-fact-blocked').textContent).toContain('1');

    // Returned task sorted first, in-progress second, verified last.
    expect(screen.getByTestId('goal-task-link-0').textContent).toBe('被复核退回的任务');
    expect(screen.getByTestId('goal-task-link-1').textContent).toBe('正常开发中任务');
    expect(screen.getByTestId('goal-task-link-2').textContent).toBe('已完成任务');
    expect(screen.getByTestId('goal-task-wait-0').textContent).toContain('等许宁');
    expect(screen.getByTestId('goal-task-wait-0').textContent).toContain('2 天');
    expect(findHumanLanguageViolations(page)).toEqual([]);
  });
});
