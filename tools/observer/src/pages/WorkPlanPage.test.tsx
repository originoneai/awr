import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe } from 'jest-axe';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { defaultVisibleText, findForbiddenVisibleText } from '../lib/human-language-guard';
import { renderApp } from '../test-utils';

const NOW = 1_795_089_600_000;

const FRESHNESS = {
  report_received: { status: 'not_measured' },
  authoritative: { status: 'measured', at_unix_ms: NOW, project_revision: '8' },
  page_read: { status: 'measured', at_unix_ms: NOW },
};

function json(payload: unknown) {
  return new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  });
}

function stubWorkPlanWithHistorical({
  runtimeState = 'in_progress', review, integrationRejected = false, nextAction, stale, questions,
}: {
  runtimeState?: string;
  review?: 'approved' | 'open' | 'rejected';
  integrationRejected?: boolean;
  nextAction?: string;
  stale?: boolean;
  questions?: readonly string[];
} = {}) {
  const approved = review === 'approved';
  vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes('/api/team/projects')) {
      return json({ ok: true, projects: [{ key: 'P-001', title: 'Order Workspace' }], freshness: FRESHNESS });
    }
    if (url.includes('/api/team/overview-model')) {
      return json({
        ok: true,
        project: 'P-001',
        read_at_unix_ms: NOW,
        historical_baseline_count: 2,
        historicalWorks: [
          { id: 'T-RET-1', title: 'Retired payment batch', workstreamId: 'WS-BE', definitionState: 'retired', status: 'retired', ownerName: '陈宇' },
          { id: 'T-CAN-1', title: 'Cancelled fax export', workstreamId: 'WS-FE', definitionState: 'cancelled', status: 'cancelled', ownerName: '林悦' },
        ],
        freshness: FRESHNESS,
        coverage: {},
        input: {
          tasks: {
            coverage: 'complete',
            items: [
              {
                id: 'T-101', title: 'Active checkout service', ownerPersonId: 'M-003', projectId: 'P-001',
                started: true, report: { completed: false, reportedAtUnixMs: NOW - 1000, nextAction, stale }, runtimeState,
                ...(approved ? {
                  phase: 'ready_for_review',
                  executionHealth: { state: 'waiting', reason: 'structured_wait', needs_attention: true, wait_review_due: true, wait_since_unix_ms: null },
                } : {}),
                ...(integrationRejected ? { started: false, integrated: false, integrationRejected, phase: 'blocked' } : {}),
                ...(questions ? { executionHealth: { state: 'waiting', reason: 'open_wait' } } : {}),
                ...(runtimeState === 'completed' ? {
                  integrated: true, phase: 'ready_for_review',
                  executionHealth: { state: 'completed', reason: 'recorded_completion', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
                } : {}),
              },
            ],
          },
          dependencies: { coverage: 'complete', items: [] },
          decisions: { coverage: 'complete', items: (questions ?? []).map((question, index) => ({
            taskId: 'T-101', id: `question-${index}`, state: 'open', current: true, question,
          })) },
          reviewRounds: { coverage: 'complete', items: review ? [
            { taskId: 'T-101', roundIndex: 1, state: review, current: true, reviewerRole: 'simulated_member_reviewer' },
          ] : [] },
          handoffs: { coverage: 'complete', items: [] },
          approvals: { coverage: 'complete', items: [] },
          members: { coverage: 'complete', items: [{ personId: 'M-003', displayName: '陈宇' }] },
          activity: { coverage: 'complete', items: [] },
          options: { nowUnixMs: NOW, stalledAfterDays: 2, views: { me: { personId: 'M-002', projectId: 'P-001' } } },
        },
      });
    }
    if (url.includes('/api/team/overview')) {
      return json({
        ok: true,
        project: 'P-001',
        workstreams: [{ id: 'WS-BE', title: 'Backend' }],
        works: [
          {
            key: 'T-101', title: 'Active checkout service', status: runtimeState, owner_person: '陈宇', agent: null,
            next_step: runtimeState === 'completed' || approved ? 'Wait for review' : null, detail_loaded: false, workstream_id: 'WS-BE',
          },
        ],
        historicalWorks: [
          { key: 'T-RET-1', title: 'Retired payment batch', definition_state: 'retired', status: 'retired', owner_person: '陈宇', workstream_id: 'WS-BE' },
          { key: 'T-CAN-1', title: 'Cancelled fax export', definition_state: 'cancelled', status: 'cancelled', owner_person: '林悦', workstream_id: 'WS-FE' },
        ],
        coverage: { scope: { status: 'succeeded', enumerated: 1, truncated: false, next_cursor: null }, streams: [], works_enumerated: 1, works_total: 1, succeeded: 1, failed: 0, truncated: false },
        freshness: FRESHNESS,
      });
    }
    if (url.includes('/api/team/read')) {
      const body = JSON.parse(String(init?.body));
      if (body.query.op === 'planning.candidates.list' || body.query.op === 'goals.list') {
        return json({ ok: true, result: { data: { items: [], total: 0, next_cursor: null } } });
      }
    }
    return json({ ok: false, error: { code: 'Unsupported', message: url } });
  }));
}

afterEach(async () => {
  vi.unstubAllGlobals();
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

describe('WorkPlanPage recorded outcomes', () => {
  const diagnostic = 'Check the result on http://localhost:5100/settlement';
  const detailed = 'Confirm the remaining order quantities and account details with every supplier before dispatch.';
  const brief = 'Confirm the pickup date';

  it.each([
    ['open', 'review', diagnostic], ['rejected', 'returned', detailed], ['approved', 'approved', diagnostic],
    ['open', 'review', 'Start with PORT=5100'], ['open', 'review', '等复核'], ['open', 'review', 'GET /inventory'],
  ] as const)('shows only the %s review status (%s) for an unsuitable next step (%s)', async (review, status, nextAction) => {
    stubWorkPlanWithHistorical({ runtimeState: 'claimed', review, nextAction });
    renderApp('/projects/P-001?tab=plan');
    const label = status === 'approved' ? i18n.t('acceptance.currentApproval') : i18n.t(`display.taskStatus.${status}.label`);
    await waitFor(() => expect(screen.getByTestId('plan-status-T-101').textContent).toBe(label));
    expect(screen.queryByTestId('plan-next-T-101')).toBeNull();
  });

  it.each(['zh-CN', 'en-US'])('shows the current question after approval in %s', async (language) => {
    await act(async () => { await i18n.changeLanguage(language); });
    const question = 'Should we send a receipt by mail?';
    stubWorkPlanWithHistorical({ questions: [question], nextAction: diagnostic, review: 'approved' });
    renderApp('/projects/P-001?tab=plan');
    expect((await screen.findByTestId('plan-next-T-101')).textContent).toBe(question);
  });

  it.each([
    { questions: [] }, { questions: [diagnostic] }, { questions: ['Send a receipt?', 'Who should receive the invoice?'] },
  ])('shows the wait without guessing or exposing a question %o', async ({ questions }) => {
    stubWorkPlanWithHistorical({ questions, nextAction: detailed });
    renderApp('/projects/P-001?tab=plan');
    expect((await screen.findByTestId('plan-next-T-101')).textContent).toBe(i18n.t('plan.detail.focus.decision'));
  });

  it('shows the reported next step without exposing an inline query template', async () => {
    stubWorkPlanWithHistorical({ nextAction: '按 GET /api/returns?owner=… 核对各自的退货。不要修改原单。' });
    renderApp('/projects/P-001?tab=plan');
    const step = await screen.findByTestId('plan-next-T-101');
    expect(step.textContent).toBe('按负责人筛选核对各自的退货。不要修改原单。');
    expect(step.outerHTML).not.toMatch(/GET |\/api\/|owner=/);
  });

  it.each([
    { review: 'open', nextAction: brief, questions: ['Send the invoice today?'] },
    { review: 'rejected', nextAction: brief }, { nextAction: detailed },
  ] as const)('keeps usable handoffs and normal progress %o', async (options) => {
    stubWorkPlanWithHistorical(options);
    renderApp('/projects/P-001?tab=plan');
    expect((await screen.findByTestId('plan-next-T-101')).textContent).toBe(options.nextAction);
  });

  it('never revives a stale handoff when a review is still open', async () => {
    stubWorkPlanWithHistorical({ review: 'open', nextAction: brief, stale: true });
    renderApp('/projects/P-001?tab=plan');
    await waitFor(() => expect(screen.getByTestId('plan-status-T-101').textContent).toBe(i18n.t('display.taskStatus.review.label')));
    expect(screen.queryByTestId('plan-next-T-101')).toBeNull();
  });

  it.each([['zh-CN', '并入被拒'], ['en-US', 'Integration rejected']])('identifies a rejected merge in %s', async (language, label) => {
    await act(async () => { await i18n.changeLanguage(language); });
    stubWorkPlanWithHistorical({ runtimeState: 'unclaimed', review: 'approved', integrationRejected: true });
    renderApp('/projects/P-001?tab=plan');
    await waitFor(() => expect(screen.getByTestId('plan-status-T-101').textContent).toBe(label));
    expect(screen.getByTestId('plan-status-T-101').querySelector('[title]')?.getAttribute('title')).toBe(label);
    expect(screen.queryByTestId('plan-next-T-101')).toBeNull();
  });

  it.each([
    ['zh-CN', 'completed', '已记录完成'], ['en-US', 'completed', 'Completion recorded'],
    ['zh-CN', 'claimed', '这次检查已通过'], ['en-US', 'claimed', 'This review passed'],
  ])('shows only the recorded outcome in %s for %s work', async (language, state, label) => {
    await act(async () => { await i18n.changeLanguage(language); });
    stubWorkPlanWithHistorical({ runtimeState: state, review: state === 'claimed' ? 'approved' : undefined });
    renderApp('/projects/P-001?tab=plan');
    await waitFor(() => expect(screen.getByTestId('plan-status-T-101').textContent).toBe(label));
    expect(screen.getByTestId('plan-status-T-101').querySelector('[title]')?.getAttribute('title')).toBe(label);
    expect(screen.queryByTestId('plan-next-T-101')).toBeNull();
    if (state === 'claimed') {
      expect(screen.getByTestId('work-plan-row-T-101').textContent)
        .toContain(language === 'zh-CN' ? '模拟成员复核' : 'Simulated member review');
      expect(screen.queryByTestId('work-plan-unknown')).toBeNull();
    }
  });
});

describe('WorkPlanPage opt-in archived and retired search', () => {
  it.each(['zh-CN', 'en-US'] as const)(
    'hides retired items from active filter counts by default and makes them searchable on toggle in %s',
    async (language) => {
      await act(async () => { await i18n.changeLanguage(language); });
      stubWorkPlanWithHistorical();
      const user = userEvent.setup();
      const { container } = renderApp('/projects/P-001?tab=plan');

      const filterAll = await screen.findByTestId('work-plan-filter-all');
      // Active "All" filter only counts the 1 active task; retired items stay hidden by default.
      await waitFor(() => expect(filterAll.getAttribute('data-count')).toBe('1'));
      expect(screen.queryByTestId('work-plan-historical-section')).toBeNull();
      expect(container.textContent).not.toContain('Retired payment batch');

      const toggle = screen.getByTestId('work-plan-toggle-historical');
      await user.click(toggle);
      const section = await screen.findByTestId('work-plan-historical-section');
      expect(section.textContent).toContain('Retired payment batch');
      expect(section.textContent).toContain('Cancelled fax export');

      const searchBar = screen.getByTestId('work-plan-search-bar');
      await user.type(searchBar, 'Retired');
      await waitFor(() => expect(section.textContent).not.toContain('Cancelled fax export'));
      expect(section.textContent).toContain('Retired payment batch');
      expect(findForbiddenVisibleText(defaultVisibleText(container))).toEqual([]);
      const a11y = await axe(container);
      expect(a11y.violations).toEqual([]);
    },
  );
});
