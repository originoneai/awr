import { act, screen } from '@testing-library/react';
import { axe } from 'jest-axe';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { defaultVisibleText, findForbiddenVisibleText } from '../lib/human-language-guard';
import { renderApp } from '../test-utils';

const NOW = 1_795_089_600_000;
const FRESHNESS = {
  report_received: { status: 'not_measured' },
  authoritative: { status: 'measured', at_unix_ms: NOW, project_revision: '22' },
  page_read: { status: 'measured', at_unix_ms: NOW },
};

function json(payload: unknown) {
  return new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  });
}

function stubAcceptanceWithLessons(unbound = false, satisfied = false) {
  vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes('/api/team/projects')) {
      return json({ ok: true, projects: [{ key: 'demo', title: 'Order Workspace' }], freshness: FRESHNESS });
    }
    if (url.includes('/api/team/overview')) {
      return json({
        ok: true,
        project: 'demo',
        workstreams: [{ id: 'WS-1', title: 'Orders' }],
        works: [
          { key: 'W-OK', title: 'Order query cache', status: 'completed', owner_person: '陈宇', agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-1', contract_hash: 'c1' },
          { key: 'W-MISS', title: 'Refund retry flow', status: 'in_progress', owner_person: '林悦', agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-1', contract_hash: 'c2' },
        ],
        coverage: { scope: { status: 'succeeded', enumerated: 1, truncated: false, next_cursor: null }, streams: [], works_enumerated: 2, works_total: 2, succeeded: 1, failed: 0, truncated: false },
        freshness: FRESHNESS,
      });
    }
    if (url.includes('/api/team/overview-model')) {
      return json({
        ok: true,
        project: 'demo',
        read_at_unix_ms: NOW,
        freshness: FRESHNESS,
        coverage: {},
        input: {
          tasks: { coverage: 'complete', items: [] },
          dependencies: { coverage: 'complete', items: [] },
          decisions: { coverage: 'complete', items: [] },
          reviewRounds: { coverage: 'complete', items: [] },
          handoffs: { coverage: 'complete', items: [] },
          approvals: { coverage: 'complete', items: [] },
          members: { coverage: 'complete', items: [] },
          activity: { coverage: 'complete', items: [] },
          options: { nowUnixMs: NOW, stalledAfterDays: 2 },
        },
      });
    }
    if (url.includes('/api/team/read')) {
      const { query } = JSON.parse(String(init?.body));
      if (query.op === 'work.snapshot') {
        if (query.work_id === 'W-OK') {
          return json({
            ok: true,
            result: {
              data: {
                work_id: 'W-OK',
                contract_hash: 'c1',
                visible_contract: { acceptance: ['Query latency stays under 200 ms'] },
                acceptance_evidence: {
                  status: 'provided',
                  candidate_current: true,
                  review_current_candidate: true,
                  review_state: 'approved',
                  facts_truncated: false,
                  items: [{ criterion: 'Query latency stays under 200 ms', status: 'supported', reason: 'bound_checks_passed_and_review_approved', bound_checks: ['bench'], checks: [{ check: 'bench', outcome: 'passed' }], examples_count: 1, positive_examples: 1, negative_examples: 0 }],
                },
                ...(unbound ? { acceptance_evidence: { status: 'not_provided', basis: 'contract_examples_absent', items: null } } : {}),
                observation: {
                  runtime: { state: 'completed', selected_completion_id: 'comp-ok' },
                  ...(unbound ? { five_facts: {
                    verified: satisfied ? { status: 'satisfied', runs: [{ check: 'bench', outcome: 'passed', run_id: 'named' }] }
                      : { status: 'missing', missing_required_checks: ['bench'],
                      runs: [{ check: 'bench', outcome: 'passed', run_id: 'receipt', summary_only: true }] },
                    approved: { status: 'simulated_only' },
                  } } : {}),
                  collaboration: {
                    delivery_required: false,
                    candidate: { current: true, selection_version: '2' },
                    review: { id: 'r-ok', state: 'approved', current_candidate: true },
                    verification: unbound ? [] : [{ check: 'Latency check', outcome: 'passed' }],
                  },
                },
              },
            },
            freshness: FRESHNESS,
          });
        }
        return json({
          ok: true,
          result: {
            data: {
              work_id: 'W-MISS',
              contract_hash: 'c2',
              visible_contract: { acceptance: ['Duplicate refund request stays idempotent'] },
              observation: { runtime: { state: 'claimed' }, collaboration: { delivery_required: false, review: null, verification: [] } },
            },
          },
          freshness: FRESHNESS,
        });
      }
      if (query.op === 'review.rounds') {
        return json({
          ok: true,
          result: {
            data: {
              work_id: query.work_id,
              items: [{ round_id: 'r-ok', round_index: 1, state: 'approved', readable: true, contract_matches_current: true,
                reviewer_role: 'simulated_member_reviewer' }],
            },
          },
          freshness: FRESHNESS,
        });
      }
      if (query.op === 'lessons.list') {
        return json({
          ok: true,
          result: {
            data: {
              work_id: query.work_id,
              items: [{
                lesson_id: 'L-APPLIED-1',
                work_id: query.work_id,
                stage: 'project',
                status: 'active',
                title: 'Add read-through cache before query fan-out',
                applicable_when: 'Read-heavy listing endpoints',
                not_applicable_when: 'Write-through financial ledgers',
                adopted_count: 3,
                not_applicable_count: 1,
                outcomes: { verified: 3 },
                source_title: 'Order query cache',
              }],
              next_cursor: null,
              truncated: false,
            },
          },
          freshness: FRESHNESS,
        });
      }
    }
    return json({ ok: false, error: { code: 'Unsupported', message: url } });
  }));
}

afterEach(async () => {
  vi.unstubAllGlobals();
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

describe('ProjectAcceptance verification summary and applied lessons', () => {
  it.each(['zh-CN', 'en-US'])('keeps an approved task and its unbound requirement out of verified results in %s', async (language) => {
    await act(async () => { await i18n.changeLanguage(language); });
    stubAcceptanceWithLessons(true);
    const { container } = renderApp('/projects/demo?tab=acceptance');
    const verified = await screen.findByTestId('acceptance-verified-requirements');
    expect(verified.querySelector('.acceptance-req-count')?.textContent).toBe('0');
    expect(verified.textContent).not.toMatch(/Query latency|Order query cache/);
    const missing = screen.getByTestId('acceptance-missing-requirements');
    expect(missing.textContent).toContain('Query latency stays under 200 ms');
    expect(missing.textContent).toContain(i18n.t('projectAcceptance.requirementsSummary.reasons.unverified'));
    expect(screen.getByTestId('acceptance-work-W-OK').textContent).toContain(i18n.t('outcomeReviews.roles.simulated_member_reviewer'));
    expect(screen.getByTestId('acceptance-summary-approved').textContent).toBe(language === 'zh-CN'
      ? '1 件通过复核，其中 1 件由模拟成员复核'
      : '1 passed review, including 1 reviewed by simulated members');
    expect(screen.getByTestId('acceptance-work-W-OK').textContent).toContain(i18n.t('acceptance.fiveFacts.statusVerificationMissing'));
    expect(container.textContent).not.toMatch(/summary_only|simulated_only|contract_examples_absent/);
  });

  it.each(['zh-CN', 'en-US'])('shows a task-wide check result without attributing runs to unbound requirements in %s', async (language) => {
    await act(async () => { await i18n.changeLanguage(language); });
    stubAcceptanceWithLessons(true, true);
    renderApp('/projects/demo?tab=acceptance');
    const row = await screen.findByTestId('acceptance-work-W-OK');
    expect(row.textContent).toContain(i18n.t('projectAcceptance.taskChecksPassed'));
    expect(row.textContent).not.toContain(i18n.t('projectAcceptance.noChecks'));
    expect(screen.getByTestId('acceptance-verified-requirements').querySelector('.acceptance-req-count')?.textContent).toBe('0');
    expect(screen.getByTestId('acceptance-missing-requirements').textContent).toContain('Query latency stays under 200 ms');
  });

  it.each(['zh-CN', 'en-US'] as const)(
    'shows verified requirements, missing requirements, and applied lessons without personal rankings in %s',
    async (language) => {
      await act(async () => { await i18n.changeLanguage(language); });
      stubAcceptanceWithLessons();
      const { container } = renderApp('/projects/demo?tab=acceptance');

      const summary = await screen.findByTestId('acceptance-requirements-summary');
      const verifiedCol = screen.getByTestId('acceptance-verified-requirements');
      const missingCol = screen.getByTestId('acceptance-missing-requirements');
      expect(verifiedCol.textContent).toContain('Query latency stays under 200 ms');
      expect(missingCol.textContent).toContain('Duplicate refund request stays idempotent');

      const lessonsSection = await screen.findByTestId('acceptance-applied-lessons');
      expect(lessonsSection.textContent).toContain('Add read-through cache before query fan-out');
      expect(lessonsSection.textContent).toContain('Write-through financial ledgers');
      expect(lessonsSection.textContent).toContain('Order query cache');
      expect(screen.getByTestId('acceptance-all-lessons-link').getAttribute('href')).toBe('/projects/demo?tab=knowledge&knowledge=lessons');

      expect(summary.textContent).not.toMatch(/排行榜|ranking|leaderboard/i);
      expect(findForbiddenVisibleText(defaultVisibleText(container))).toEqual([]);
      const a11y = await axe(container);
      expect(a11y.violations).toEqual([]);
    },
  );
});
