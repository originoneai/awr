import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe } from 'jest-axe';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { defaultVisibleText, findForbiddenVisibleText } from '../lib/human-language-guard';
import { myWorkInput } from '../test-fixtures/workbench';
import { renderApp } from '../test-utils';

const NOW = 1_795_089_600_000;
const DAY = 86_400_000;

const FRESHNESS = {
  report_received: { status: 'not_measured' },
  authoritative: { status: 'measured', at_unix_ms: NOW, project_revision: '12' },
  page_read: { status: 'measured', at_unix_ms: NOW },
};

function json(payload: unknown) {
  return new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  });
}

function stubOverviewWithHistorical() {
  vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes('/api/team/projects')) {
      return json({
        ok: true,
        projects: [{ key: 'P-001', title: 'Order Workspace', leadPersonId: 'M-001' }],
        freshness: FRESHNESS,
      });
    }
    if (url.includes('/api/team/overview-model')) {
      return json({
        ok: true,
        project: 'P-001',
        read_at_unix_ms: NOW,
        historical_baseline_count: 2,
        historicalWorks: [
          { id: 'T-RET-1', title: 'Legacy invoice sync', workstreamId: 'WS-BE', definitionState: 'retired', status: 'retired', ownerName: '陈宇' },
          { id: 'T-ARC-1', title: 'Old export pipeline', workstreamId: 'WS-FE', definitionState: 'archived', status: 'archived', ownerName: '林悦' },
        ],
        periodUpdates: { coverage: 'complete', items: [] },
        freshness: FRESHNESS,
        coverage: {},
        input: myWorkInput({
          tasks: {
            coverage: 'complete',
            items: [
              { id: 'T-101', title: 'Order query cache', ownerPersonId: 'M-003', projectId: 'P-001', started: true, agentActive: false, verifiedAtUnixMs: NOW - DAY, submittedResultAtUnixMs: NOW - 2 * DAY, acceptance: [{ evidence: [{ passed: true, current: true }] }], report: { completed: true, reportedAtUnixMs: NOW - DAY }, integrated: true, externalWait: null, commitments: [] },
              { id: 'T-102', title: 'Checkout API v3', ownerPersonId: 'M-003', projectId: 'P-001', started: true, agentActive: false, verifiedAtUnixMs: null, submittedResultAtUnixMs: NOW - 2 * DAY, acceptance: [{ evidence: [{ passed: true, current: true }] }], report: { completed: false, reportedAtUnixMs: NOW - 2 * DAY }, integrated: false, externalWait: null, commitments: [] },
              { id: 'T-103', title: 'Order page wiring', ownerPersonId: 'M-002', projectId: 'P-001', started: true, agentActive: true, verifiedAtUnixMs: null, submittedResultAtUnixMs: null, acceptance: [{ evidence: [] }], report: { completed: false, reportedAtUnixMs: NOW - DAY }, integrated: false, externalWait: null, commitments: [] },
            ],
          },
          dependencies: {
            coverage: 'complete',
            items: [{ id: 'D-1', consumerTaskId: 'T-103', providerTaskId: 'T-102', satisfied: false, sinceUnixMs: NOW - 2 * DAY }],
          },
          decisions: { coverage: 'complete', items: [] },
          reviewRounds: {
            coverage: 'complete',
            items: [
              { id: 'R-101', taskId: 'T-101', roundIndex: 1, state: 'approved', current: true, independent: true, authorPersonId: 'M-003', reviewerPersonId: 'M-004' },
              { id: 'R-102', taskId: 'T-102', roundIndex: 1, state: 'open', current: true, independent: true, authorPersonId: 'M-003', reviewerPersonId: 'M-004', openedAtUnixMs: NOW - 2 * DAY },
            ],
          },
          handoffs: { coverage: 'complete', items: [] },
          approvals: { coverage: 'unread', reason: 'not-read' },
          members: {
            coverage: 'complete',
            items: [
              { personId: 'M-001', displayName: '周宁' },
              { personId: 'M-002', displayName: '林悦' },
              { personId: 'M-003', displayName: '陈宇' },
              { personId: 'M-004', displayName: '许宁' },
            ],
          },
          activity: { coverage: 'complete', items: [] },
          options: { nowUnixMs: NOW, stalledAfterDays: 2, views: { me: { personId: 'M-002', projectId: 'P-001' } } },
        }),
      });
    }
    if (url.includes('/api/team/overview')) {
      return json({
        ok: true,
        project: 'P-001',
        workstreams: [
          { id: 'WS-BE', title: 'Backend' },
          { id: 'WS-FE', title: 'Frontend' },
        ],
        works: [
          { key: 'T-101', title: 'Order query cache', status: 'completed', owner_person: '陈宇', agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-BE' },
          { key: 'T-102', title: 'Checkout API v3', status: 'claimed', owner_person: '陈宇', agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-BE' },
          { key: 'T-103', title: 'Order page wiring', status: 'waiting', owner_person: '林悦', agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-FE' },
        ],
        historicalWorks: [
          { key: 'T-RET-1', title: 'Legacy invoice sync', definition_state: 'retired', status: 'retired', owner_person: '陈宇', workstream_id: 'WS-BE' },
          { key: 'T-ARC-1', title: 'Old export pipeline', definition_state: 'archived', status: 'archived', owner_person: '林悦', workstream_id: 'WS-FE' },
        ],
        coverage: { scope: { status: 'succeeded', enumerated: 2, truncated: false, next_cursor: null }, streams: [], works_enumerated: 3, works_total: 3, succeeded: 2, failed: 0, truncated: false },
        freshness: FRESHNESS,
      });
    }
    if (url.includes('/api/team/activity')) {
      return json({ ok: true, data: { items: [], next_cursor: null }, freshness: FRESHNESS });
    }
    if (url.includes('/api/team/read')) {
      const body = JSON.parse(String(init?.body));
      if (body.query.op === 'capabilities') {
        return json({ ok: true, result: { identity: { person_id: 'M-002', can_read_project_audit: false } } });
      }
      if (body.query.op === 'goals.list') {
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

describe('ProjectOverview deliverability banner, top risk, and opt-in historical search', () => {
  it.each(['zh-CN', 'en-US'] as const)(
    'shows deliverability and clickable top risk without period updates and searches retired items opt-in in %s',
    async (language) => {
      await act(async () => { await i18n.changeLanguage(language); });
      stubOverviewWithHistorical();
      const user = userEvent.setup();
      const { container, router } = renderApp('/projects/P-001?tab=overview');

      const banner = await screen.findByTestId('project-deliverability-banner');
      await waitFor(() => expect(banner.getAttribute('data-deliverability')).toBe('blocked'));
      expect(screen.getByTestId('project-deliverability-status').textContent).toBe(
        language === 'zh-CN' ? '暂不可交付' : 'Not ready to deliver',
      );
      expect(screen.getByTestId('project-deliverability-progress').textContent).toBe(
        language === 'zh-CN' ? '已核验 1 / 3 件' : '1 / 3 verified',
      );

      // Historical items are hidden from default view.
      expect(screen.queryByTestId('historical-works-panel')).toBeNull();
      expect(container.textContent).not.toContain('Legacy invoice sync');

      // Opt-in toggle reveals searchable archived/retired panel.
      const toggle = screen.getByTestId('toggle-historical-works');
      expect(toggle.getAttribute('aria-pressed')).toBe('false');
      await user.click(toggle);
      const panel = await screen.findByTestId('historical-works-panel');
      expect(panel.textContent).toContain('Legacy invoice sync');
      expect(panel.textContent).toContain('Old export pipeline');

      const search = screen.getByTestId('historical-works-search');
      await user.type(search, 'Legacy');
      await waitFor(() => expect(panel.textContent).not.toContain('Old export pipeline'));
      expect(panel.textContent).toContain('Legacy invoice sync');

      expect(findForbiddenVisibleText(defaultVisibleText(container))).toEqual([]);
      const a11y = await axe(container);
      expect(a11y.violations).toEqual([]);

      // Clicking the top risk navigates straight to the blocking task even without periodic updates.
      const riskBtn = screen.getByTestId('project-top-risk');
      expect(riskBtn.textContent).toContain('Checkout API v3');
      await user.click(riskBtn);
      expect(router.state.location.pathname).toBe('/tasks/T-102');
    },
  );
});
