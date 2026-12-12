import { QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor } from '@testing-library/react';
import { axe } from 'jest-axe';
import { MemoryRouter, Route, Routes } from 'react-router';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { findHumanLanguageViolations } from '../lib/human-language-guard';
import { createAppQueryClient } from '../lib/queries';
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
  snapshotContract,
  executionHealth,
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
  snapshotContract?: string;
  executionHealth?: Record<string, unknown>;
}) {
  const model = buildOverviewModel({ workId, title, status, viewerId, decisionForViewer, reviewerId });
  const runtime = { state: status === 'verified' ? 'completed' : leaseLive == null ? status : 'claimed' };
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
          status,
          owner_person: '林悦',
          agent: 'Claude Code',
          next_step: null,
          detail_loaded: true,
          contract_hash: 'c1',
        }],
        freshness: FRESHNESS,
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
            project_revision: snapshotRevision,
            data: {
              work_id: workId,
              contract_hash: snapshotContract,
              context_complete: true,
              runtime,
              visible_contract: {
                goals: ['订单闭环上线'],
                acceptance: ['接口耗时稳定在 200 毫秒内'],
              },
              acceptance_evidence: {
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
              },
              required_specs: [],
            },
          },
          freshness: FRESHNESS,
        });
      }
      if (body.query.op === 'review.inspect') {
        return json({ ok: true, result: { protocol_version: 1, data: { review: null } }, freshness: FRESHNESS });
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
  return render(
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
  );
}

afterEach(async () => {
  vi.unstubAllGlobals();
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

describe('TaskDetailPage read-only progress and recovery', () => {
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
});
