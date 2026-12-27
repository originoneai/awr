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

function stubWorkPlanWithHistorical(runtimeState = 'in_progress', approved = false, integrationRejected = false) {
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
                started: true, report: { completed: false, reportedAtUnixMs: NOW - 1000 }, runtimeState,
                ...(approved ? {
                  phase: 'ready_for_review',
                  executionHealth: { state: 'waiting', reason: 'structured_wait', needs_attention: true, wait_review_due: true, wait_since_unix_ms: null },
                } : {}),
                ...(integrationRejected ? { started: false, integrated: false, integrationRejected, phase: 'blocked' } : {}),
                ...(runtimeState === 'completed' ? {
                  integrated: true, phase: 'ready_for_review',
                  executionHealth: { state: 'completed', reason: 'recorded_completion', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
                } : {}),
              },
            ],
          },
          dependencies: { coverage: 'complete', items: [] },
          decisions: { coverage: 'complete', items: [] },
          reviewRounds: { coverage: 'complete', items: approved ? [
            { taskId: 'T-101', roundIndex: 1, state: 'approved', current: true, reviewerRole: 'simulated_member_reviewer' },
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
  it.each([['zh-CN', '并入被拒'], ['en-US', 'Integration rejected']])('identifies a rejected merge in %s', async (language, label) => {
    await act(async () => { await i18n.changeLanguage(language); });
    stubWorkPlanWithHistorical('unclaimed', true, true);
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
    stubWorkPlanWithHistorical(state, state === 'claimed');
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
