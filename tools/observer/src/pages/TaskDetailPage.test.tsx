import { QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe } from 'jest-axe';
import { MemoryRouter, Route, Routes } from 'react-router';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { InboxHumanActions } from '../components/InboxHumanActions';
import i18n from '../i18n';
import { findHumanLanguageViolations } from '../lib/human-language-guard';
import { createAppQueryClient } from '../lib/queries';
import { RevocationProvider } from '../lib/revocation';
import { ScopeProvider } from '../lib/scope';
import { hasAbnormalLock, resolveTaskHumanAction, resolveTaskStatus, TaskDetailPage } from './TaskDetailPage';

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
    freshness: FRESHNESS,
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
            impact: null,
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
}: {
  workId: string;
  title: string;
  status: 'verified' | 'review' | 'stalled' | 'running';
  viewerId?: string;
  decisionForViewer?: boolean;
  reviewerId?: string;
}) {
  const model = buildOverviewModel({ workId, title, status, viewerId, decisionForViewer, reviewerId });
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
            data: {
              work_id: workId,
              context_complete: true,
              runtime: { state: status === 'verified' ? 'completed' : status },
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
                runtime: { state: status === 'verified' ? 'completed' : status },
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

describe('TaskDetailPage restraint and conditional human actions', () => {
  it('renders zero human action buttons on a verified task and exposes 3 cohesive tabs with PageHeader meta', async () => {
    stubTaskMocks({ workId: 'T-107', title: '订单列表分页', status: 'verified' });
    const { container } = renderTaskDetail('/tasks/T-107?scope=P-001');

    expect(await screen.findByRole('heading', { level: 1, name: '订单列表分页' })).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId('work-acceptance-evidence')).toBeTruthy());

    // Zero human action controls on completed/healthy task.
    expect(screen.queryByTestId('inbox-tga004-actions')).toBeNull();
    expect(screen.queryByTestId('tga004-approve')).toBeNull();
    expect(screen.queryByTestId('tga004-rescue')).toBeNull();

    // Header meta includes owner, agent, linked goal, and project.
    expect(screen.getByTestId('task-detail-owner').textContent).toContain('林悦');
    expect(screen.getByTestId('task-detail-agent').textContent).toContain('Claude Code');
    expect(screen.getByTestId('task-detail-goals').textContent).toContain('订单闭环上线');
    expect(screen.getByTestId('task-detail-project').textContent).toContain('订单协作平台');

    // 3 cohesive tabs, zero duplicate source-state card, zero human-language violations, 0 axe violations.
    expect(screen.getAllByRole('tab').map((tab) => tab.textContent?.trim())).toEqual([
      '进展与验收',
      '协作与依赖',
      '评审与记录',
    ]);
    expect(screen.queryByTestId('source-state-card')).toBeNull();
    expect(findHumanLanguageViolations(container)).toEqual([]);
    const results = await axe(container);
    expect(results.violations).toEqual([]);
  });

  it('hides review approval buttons when the open review is assigned to someone else', async () => {
    stubTaskMocks({ workId: 'T-102', title: '接口第 3 版', status: 'review', viewerId: 'M-002', reviewerId: 'M-004' });
    renderTaskDetail('/tasks/T-102?scope=P-001');

    expect(await screen.findByRole('heading', { level: 1, name: '接口第 3 版' })).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId('work-acceptance-evidence')).toBeTruthy());
    expect(screen.queryByTestId('inbox-tga004-actions')).toBeNull();
  });

  it('shows decision actions and folded secondary lock recovery on a stalled task awaiting viewer input without protocol leaks', async () => {
    const user = userEvent.setup();
    stubTaskMocks({ workId: 'T-104', title: '空状态检查', status: 'stalled', viewerId: 'M-002', decisionForViewer: true });
    const { container } = renderTaskDetail('/tasks/T-104?scope=P-001');

    expect(await screen.findByRole('heading', { level: 1, name: '空状态检查' })).toBeTruthy();
    const actions = await screen.findByTestId('inbox-tga004-actions');
    expect(actions.textContent).toContain('空状态要不要显示引导文案');
    expect(screen.getByTestId('tga004-approve')).toBeTruthy();
    expect(screen.getByTestId('tga004-return')).toBeTruthy();

    // Danger recovery is collapsed by default inside <details>.
    const disclosure = screen.getByTestId('human-actions-danger-disclosure') as HTMLDetailsElement;
    expect(disclosure.open).toBe(false);

    // Expanding and triggering demo reconcile never leaks "Claim" or "--team-url".
    await user.click(disclosure.querySelector('summary')!);
    await user.click(screen.getByTestId('tga004-rescue'));
    const status = await screen.findByTestId('inbox-tga004-result');
    expect(status.textContent).toContain('已解除异常锁定');
    expect(status.textContent).not.toMatch(/Claim|--team-url/i);
    expect(findHumanLanguageViolations(container)).toEqual([]);
  });

  it.each(['zh-CN', 'en-US'])('InboxHumanActions passes human-language guard in %s', async (lang) => {
    await act(async () => { await i18n.changeLanguage(lang); });
    const queryClient = createAppQueryClient({ retry: false });
    const { container } = render(
      <QueryClientProvider client={queryClient}>
        <InboxHumanActions
          allowDecision
          allowReconcile
          entry={{
            key: 'dec-1',
            kind: 'decision',
            actionKind: 'review',
            projectKey: 'P-001',
            taskId: 'T-102',
            sourceId: 'round-1',
          }}
        />
      </QueryClientProvider>,
    );
    expect(findHumanLanguageViolations(container)).toEqual([]);
  });

  it('resolveTaskHumanAction returns null for healthy running tasks', () => {
    expect(resolveTaskHumanAction({
      project: 'P-001',
      workId: 'T-200',
      reviewRoundId: null,
      derivedStatus: 'running',
      derivedOverview: null,
      inboxEntries: [],
      viewerPersonId: 'M-002',
      snapshot: { runtime: { state: 'running' } },
    })).toBeNull();
  });

  it('never guesses waitingOnUnknown review belongs to the viewer without an explicit ?round= link', () => {
    const mockOverview = {
      waits: [{
        kind: 'review' as const,
        sourceId: 'round-t-102-1',
        task: { id: 'T-102', owner: { id: 'M-003', displayName: '陈宇' } },
        waitingOn: [],
        waitingOnUnknown: true,
        what: '复核第 3 版',
      }],
    } as unknown as Parameters<typeof resolveTaskHumanAction>[0]['derivedOverview'];

    expect(resolveTaskHumanAction({
      project: 'P-001',
      workId: 'T-102',
      reviewRoundId: null,
      derivedStatus: 'review',
      derivedOverview: mockOverview,
      inboxEntries: [],
      viewerPersonId: 'M-002',
      snapshot: { runtime: { state: 'claimed' } },
    })).toBeNull();
  });

  it('resolveTaskStatus falls back cleanly from unknown overview status to verified and stalled snapshot facts', () => {
    const unknownDerived = { status: 'unknown' as const } as Parameters<typeof resolveTaskStatus>[0]['derivedTask'];

    expect(resolveTaskStatus({
      workId: 'T-107',
      derivedTask: unknownDerived,
      derivedOverview: null,
      snapshot: { runtime: { state: 'completed' } },
      nowUnixMs: NOW,
    })).toBe('verified');

    expect(resolveTaskStatus({
      workId: 'T-104',
      derivedTask: unknownDerived,
      derivedOverview: null,
      snapshot: {
        runtime: { state: 'claimed' },
        observation: {
          progress: { phase: 'waiting_for_answer' },
          reporting: { client_reported_at_unix_ms: NOW - 2 * DAY },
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
  });
});
