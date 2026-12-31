import fs from 'node:fs';
import path from 'node:path';
import { QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { deriveOverview } from '../core/overview';
import { complete, makeInput, startedTask } from '../core/overview/__tests__/factories';
import i18n from '../i18n';
import { humanText } from '../i18n/human-language';
import { defaultVisibleText, findForbiddenVisibleText } from '../lib/human-language-guard';
import { createAppQueryClient } from '../lib/queries';
import { RevocationProvider } from '../lib/revocation';
import type { TeamWork } from '../lib/types';
import { WorkDetailPanel } from './WorkDetailPanel';

const WORK: TeamWork = {
  key: 'T-101',
  title: 'Order query cache',
  status: 'in_progress',
  owner_person: 'Lin',
  agent: 'Codex',
  next_step: null,
  detail_loaded: true,
  workstream_id: 'WS-1',
  contract_hash: 'c1',
};

const FRESHNESS = {
  report_received: { status: 'not_measured' },
  authoritative: { status: 'measured', at_unix_ms: 1793534400000 },
  page_read: { status: 'measured', at_unix_ms: 1793534400000 },
};

function json(payload: unknown) {
  return new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  });
}

afterEach(async () => {
  vi.unstubAllGlobals();
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

function renderReport({ reason = 'Check the order number before refunding', receiptRound = 'current', requestedRound = null, human = false, oldContract = false, truncated = false, fiveFacts, reviewRecord }: {
  reason?: string;
  receiptRound?: string;
  requestedRound?: string | null;
  human?: boolean;
  oldContract?: boolean;
  truncated?: boolean;
  fiveFacts?: Record<string, unknown>;
  reviewRecord?: Record<string, unknown>;
} = {}) {
  const calls: Array<{ op: string; work_id: string; review_round_id?: string }> = [];
  const decision = {
    decision: 'approve', decision_id: 'private-decision', human_approval: human, team_independent_acceptance: human,
    approval_basis: human ? 'human_independent_review' : 'simulated_member_independent_review',
    independence_kind: human ? 'team_independent' : 'simulated_member_independent',
    reason,
  };
  const binding = { contract_hash: 'private-contract', evidence_id: 'private-evidence', execution_id: null };
  const runtime = { state: 'completed', selected_completion_id: 'private-receipt' };
  let lostReview = false;
  vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).includes('/api/team/activity')) return json({ ok: true, data: { items: [], next_cursor: null } });
    const { query } = JSON.parse(String(init?.body));
    calls.push(query);
    const data = (payload: unknown) => json({ ok: true, result: { data: payload }, freshness: FRESHNESS });
    switch (query.op) {
      case 'work.snapshot':
        return data({ work_id: WORK.key, contract_hash: binding.contract_hash, observation: {
          runtime, collaboration: { delivery_required: false, facts_truncated: truncated,
            review: truncated ? null : { id: 'current', state: 'approved' } },
        } });
      case 'review.inspect':
        if (lostReview) return json({ ok: false, error: { code: 'Forbidden', message: 'private-access' } });
        return data({ review: {
          ...binding, work_id: WORK.key, round_id: query.review_round_id, state: 'approved',
          evidence_provenance: { review_contract_matches_current: !oldContract },
          submission: { delivery_required: false }, decisions: [decision], ...reviewRecord,
        } });
      case 'completion.inspect':
        return data({ five_facts: fiveFacts, runtime_state: runtime.state, selected_completion_id: runtime.selected_completion_id,
          completion: { ...binding, receipt_id: runtime.selected_completion_id,
            approved_by: { ...decision, review_round_id: receiptRound, review_decision_id: decision.decision_id } } });
      case 'delivery.inspect':
        return data({ delivery: { work_id: WORK.key, awr_acceptance: {
          complete: true, runtime_state: runtime.state, selected_completion_id: runtime.selected_completion_id,
        } } });
      case 'lessons.list': return data({ items: [] });
      default: throw new Error('Unexpected task request');
    }
  }));
  const client = createAppQueryClient({ retry: false });
  const view = render(
    <QueryClientProvider client={client}><RevocationProvider><MemoryRouter>
      <WorkDetailPanel project="P-001" work={WORK} reviewRoundId={requestedRound} />
    </MemoryRouter></RevocationProvider></QueryClientProvider>,
  );
  return { ...view, calls, denyReview: async () => {
    lostReview = true;
    await act(async () => { await client.refetchQueries({ queryKey: ['team', 'outcome', 'P-001', 'review.inspect'] }); });
  } };
}

describe('task delivery evidence', () => {
  it.each(['zh-CN', 'en-US'])('separates task closure, simulated review and external receipt in %s', async (language) => {
    await i18n.changeLanguage(language);
    const { calls, container, denyReview } = renderReport();
    await screen.findByText(i18n.t('acceptance.statusCompleted'));
    expect(screen.getByTestId('delivery-step-verified').textContent).toBe(i18n.t('acceptance.fiveFacts.statusVerificationPending'));
    expect(screen.getByTestId('delivery-step-review').textContent).toContain(i18n.t('acceptance.simulatedReview'));
    expect(screen.getByTestId('delivery-step-human').textContent).toBe(i18n.t('acceptance.statusNoRecord'));
    expect(screen.getByTestId('delivery-step-business').textContent).toBe(i18n.t('acceptance.unconfirmed'));
    expect(screen.getByTestId('delivery-step-external').textContent).toBe(i18n.t('acceptance.unconfirmed'));
    expect(screen.queryByTestId('delivery-step-integration')).toBeNull();
    expect(screen.getByRole('link', { name: i18n.t('activity.openOutcome') }).getAttribute('href'))
      .toBe('/projects/P-001?tab=acceptance&work=T-101');
    expect(calls.every(query => query.work_id === WORK.key)).toBe(true);
    expect(container.textContent).not.toMatch(/private-|T-101|simulated_member_independent/);
    expect(findForbiddenVisibleText(defaultVisibleText(container))).toEqual([]);
    await denyReview();
    await waitFor(() => expect(screen.queryByText(i18n.t('acceptance.statusCompleted'))).toBeNull());
    expect(screen.getByTestId('delivery-step-acceptance').textContent).toBe(i18n.t('acceptance.statusUnknown'));
    expect(container.textContent).not.toMatch(/private-/);
  });

  it.each(['zh-CN', 'en-US'])('explains missing checks even when a summary reports success in %s', async (language) => {
    await i18n.changeLanguage(language);
    renderReport({ fiveFacts: { verified: {
      status: 'missing', missing_required_checks: ['balance'],
      runs: [{ check: 'balance', run_id: 'summary', outcome: 'passed', summary_only: true }],
    } } });
    await waitFor(() => expect(screen.getByTestId('delivery-step-verified').textContent)
      .toBe(i18n.t('acceptance.fiveFacts.statusVerificationMissing')));
  });

  const simulatedApproval = {
    approved: { status: 'simulated_only', independence_kind: 'simulated_member_independent' },
    required_completion_stages: ['implemented', 'verified', 'approved'],
    missing_required_stages: ['approved'], goal_closable: false,
    released_or_delivered: { status: 'not_applicable' },
  };

  it.each([
    ['zh-CN', '已记录完成，尚未满足批准要求'],
    ['en-US', 'Completion recorded, approval requirements not yet met'],
  ])('explains the unmet approval requirement without assigning a human action in %s', async (language, expected) => {
    await i18n.changeLanguage(language);
    const { denyReview, container } = renderReport({ fiveFacts: simulatedApproval });
    await waitFor(() => expect(screen.getByTestId('delivery-step-acceptance').textContent).toBe(expected));
    expect(screen.getByTestId('task-focus').getAttribute('data-tone')).toBe('attention');
    expect(screen.getByTestId('delivery-step-review').textContent).toContain(i18n.t('acceptance.simulatedReview'));
    expect(screen.getByTestId('delivery-step-human').textContent).toBe(i18n.t('acceptance.statusNoRecord'));
    expect(container.textContent).not.toMatch(/simulated_only|goal_closable|missing_required_stages/);
    await denyReview();
    await waitFor(() => expect(screen.getByTestId('delivery-step-acceptance').textContent).toBe(i18n.t('acceptance.statusUnknown')));
  });

  const simulatedCompletion = {
    ...simulatedApproval, work_id: WORK.key, contract_hash: 'private-contract',
    approved: { ...simulatedApproval.approved, round_id: 'current', approval_basis: 'simulated_member_independent_review' },
    merged: { status: 'not_applicable' }, post_delivery_risk: { has_risk: false },
    implemented: { status: 'satisfied' }, verified: { status: 'satisfied' },
    simulated_review_completion: true,
  };

  it.each([
    ['zh-CN', '已按模拟复核要求完成，未获正式批准'],
    ['en-US', 'Completed under simulated review criteria, without formal approval'],
  ])('distinguishes completion under simulated review from formal approval in %s', async (language, expected) => {
    await i18n.changeLanguage(language);
    const { container, denyReview } = renderReport({ fiveFacts: simulatedCompletion });
    await waitFor(() => expect(screen.getByTestId('delivery-step-acceptance').textContent).toBe(expected));
    expect(screen.getByTestId('task-focus').getAttribute('data-tone')).toBe('normal');
    const review = screen.getByTestId('delivery-step-review');
    expect(review.previousElementSibling?.textContent).toBe(i18n.t('acceptance.stepReview'));
    expect(review.textContent).toContain(i18n.t('acceptance.simulatedReview'));
    expect(screen.getByTestId('delivery-step-human').textContent).toBe(i18n.t('acceptance.statusNoRecord'));
    expect(screen.getByTestId('delivery-step-business').textContent).toBe(i18n.t('acceptance.unconfirmed'));
    expect(findForbiddenVisibleText(defaultVisibleText(container))).toEqual([]);
    await denyReview();
    await waitFor(() => expect(screen.getByTestId('delivery-step-acceptance').textContent).toBe(i18n.t('acceptance.statusUnknown')));
  });

  it.each([
    { work_id: 'other' }, { contract_hash: 'old' },
    { approved: { ...simulatedCompletion.approved, round_id: 'earlier' } },
    { simulated_review_completion: 'true' }, { simulated_review_completion: false },
  ])('requires a current, explicit simulated completion before clearing the approval warning %o', async (overrides) => {
    renderReport({ fiveFacts: { ...simulatedCompletion, ...overrides } });
    await screen.findByText(i18n.t('acceptance.statusApprovalOutstanding'));
  });

  it.each(['agent_review', 'personal_self_review'])('does not infer independent human review from %s', async (kind) => {
    renderReport({ truncated: true, fiveFacts: { approved: { status: 'satisfied', independence_kind: kind } } });
    await waitFor(() => expect(screen.getByTestId('delivery-step-review').textContent).toBe(i18n.t('acceptance.statusApproved')));
    expect(screen.queryByTestId('delivery-step-human')).toBeNull();
  });

  it.each([
    [{ oldContract: true }, '完成记录待核对'],
    [{ receiptRound: 'earlier' }, '记录不一致'],
    [{ fiveFacts: { ...simulatedCompletion, missing_required_stages: ['verified', 'approved'] } }, '已记录完成，尚未满足结项条件'],
    [{ fiveFacts: { goal_closable: false, missing_required_stages: [] } }, '已记录完成，尚未满足结项条件'],
    [{ fiveFacts: { ...simulatedCompletion, released_or_delivered: { status: 'rolled_back' } } }, '已回滚，需重新确认'],
  ] as const)('separates an unmet approval requirement from other closure states %o', async (options, expected) => {
    renderReport({ fiveFacts: simulatedCompletion, ...options });
    await waitFor(() => expect(screen.getByTestId('delivery-step-acceptance').textContent).toBe(expected));
    expect(screen.queryByText('已按约定结项')).toBeNull();
  });

  it('does not treat a closable goal as a current completion when the review is historical', async () => {
    renderReport({ oldContract: true, fiveFacts: { goal_closable: true, missing_required_stages: [] } });
    await screen.findByText('完成记录待核对');
    expect(screen.queryByText('已按约定结项')).toBeNull();
  });

  it('shows explicit independent human approval without claiming business sign-off', async () => {
    renderReport({ human: true });
    await screen.findByText('已按约定结项');
    expect(screen.getByTestId('delivery-step-human').textContent).toBe('已记录');
    expect(screen.getByTestId('delivery-step-review').textContent).toContain('真人独立复核');
    expect(screen.getByTestId('delivery-step-business').textContent).toBe('尚不能确认');
  });

  it('does not report a missing review when the snapshot omits some facts', async () => {
    const { calls } = renderReport({ truncated: true });
    await userEvent.setup().click(screen.getByRole('tab', { name: '评审与记录' }));
    await screen.findByText(i18n.t('plan.detail.reviewRoundUnavailable'));
    expect(screen.queryByText(i18n.t('plan.detail.reviewNotSubmitted'))).toBeNull();
    expect(calls.some(query => query.op === 'review.inspect')).toBe(false);
  });

  it.each([
    [{ receiptRound: 'earlier' }, '记录不一致'],
    [{ oldContract: true }, '完成记录待核对'],
  ] as const)('withholds a closure for conflicting or superseded approvals %o', async (options, message) => {
    renderReport(options);
    await screen.findByText(message);
    expect(screen.queryByText('已按约定结项')).toBeNull();
    expect(screen.queryByText('已记录人工批准')).toBeNull();
  });

  it('keeps the review decision visible without exposing a diagnostic report as its reason', async () => {
    renderReport({ requestedRound: 'older', reason: 'Order check failed. POST /api/exports returned EACCES.' });
    const decision = await screen.findByTestId('review-decision');
    expect(decision.textContent).toContain('模拟成员复核');
    expect(decision.textContent).not.toMatch(/POST|exports|EACCES|Order check failed/);
  });

  it('keeps the restriction when safely translating a filter in a review reason', async () => {
    renderReport({ requestedRound: 'current', reason: '筛选 ?status=pending 后仍有已取消订单。核实前请暂停退款。' });
    expect((await screen.findByTestId('review-decision')).textContent)
      .toContain('筛选 状态 pending 后仍有已取消订单。核实前请暂停退款。');
  });

  const returnSummary = 'Do not ship until the address has been confirmed';
  function renderReturn(change = {}) {
    const finding = { finding_key: 'check-address', round: 2, severity: 'blocking', disposition: 'returns_work',
      state: 'open', recorded_by: 'auditor', summary: returnSummary, ...change };
    return renderReport({ requestedRound: 'current', reviewRecord: {
      round_index: 2, state: 'rejected',
      decisions: [{ decision_id: 'private-decision', decision: 'reject', reviewer_actor_id: 'auditor',
        approval_basis: 'simulated_member_independent_review', independence_kind: 'simulated_member_independent',
        reason: 'Do not ship. POST /api/shipping failed with EACCES.' }],
      findings: { findings: [
        { ...finding, finding_key: 'old', round: 1, recorded_by: 'other', summary: 'Earlier issue' },
        finding,
      ], open_blocking: ['old', 'check-address'] },
    } });
  }

  it.each(['zh-CN', 'en-US'])('keeps the full blocking summary from the selected return in %s', async (language) => {
    await i18n.changeLanguage(language);
    renderReturn();
    const decision = await screen.findByTestId('review-decision');
    expect(decision.textContent).toContain(returnSummary);
    expect(decision.textContent).not.toMatch(/Earlier issue|Other reviewer|POST|EACCES|auditor|check-address/);
  });

  it.each([
    { round: 1 }, { recorded_by: 'other' }, { severity: 'non_blocking' }, { disposition: 'deferred' },
    { state: 'resolved' }, { finding_key: 'absent' }, { summary: 'Do not ship. POST /api/shipping failed.' },
    { summary: 'Do not ship. payload={"token":"synthetic-value"}' },
  ])('withholds mismatched or unsafe findings %o', async (change) => {
    renderReturn(change);
    const decision = await screen.findByTestId('review-decision');
    expect(decision.textContent).toContain(i18n.t('outcomeReviews.states.rejected'));
    expect(decision.innerHTML).not.toMatch(/Do not ship|Other reviewer|Earlier issue|POST|EACCES|payload|synthetic-value/);
  });

  it('opens only the selected historical round, then reads the current round for progress', async () => {
    const { calls } = renderReport({ requestedRound: 'older' });
    await screen.findByTestId('plan-historical-review');
    expect(screen.getByTestId('review-decision').textContent).toContain('模拟成员复核');
    expect(screen.getByTestId('review-decision').textContent).toContain('未记录人工批准');
    expect(screen.getByTestId('review-decision').textContent).toContain('Check the order number');
    expect(calls.filter(query => query.op === 'review.inspect').map(query => query.review_round_id)).toEqual(['older']);
    await userEvent.setup().click(screen.getByRole('tab', { name: '任务概览' }));
    await screen.findByText('已按约定结项');
    expect(calls.some(query => query.review_round_id === 'current')).toBe(true);
  });
});

describe('WorkDetailPanel structured waits, acceptance evidence, and lessons', () => {
  const now = FRESHNESS.authoritative.at_unix_ms;
  describe.each(['zh-CN', 'en-US'])('wait report freshness in %s', (language) => {
    it.each([
      { name: 'fresh report', current: true },
      { name: 'stale report on the current contract', stale: true, current: false },
      { name: 'report that expired in transit', receiptStale: true, current: false },
      { name: 'stale work snapshot', snapshotStale: true, current: false },
      { name: 'finished work', finished: true, current: false },
      { name: 'another report with an older wait', id: 'other', at: now - 200, current: false },
      { name: 'newer but expired wait', id: 'other', at: now - 501, progressAt: now - 600, stale: true, current: false },
      { name: 'recent work-wide wait after a stale report', id: 'other', at: now - 50, stale: true, receiptStale: true, current: true },
      { name: 'unconfirmed checkpoint', id: '', current: false },
      { name: 'conflicting timestamps', at: now - 50, current: false },
      { name: 'future wait', id: 'other', at: now + 1, current: false },
    ])('keeps the wait and its release condition for $name', async ({
      id = 'progress', at = now - 100, progressAt = now - 100, stale = false, finished = false,
      current, receiptStale = false, snapshotStale = false,
    }) => {
      await i18n.changeLanguage(language);
      const request = 'Confirm the shipment date';
      const release = 'The carrier confirms pickup';
      const observation = {
        runtime: { state: finished ? 'completed' : 'claimed' },
        reporting: { stale_after_ms: 500 },
        progress: {
          checkpoint_id: 'progress', reported_at_unix_ms: progressAt, phase: 'waiting_dependency',
          summary: 'The warehouse packed the shipment', contract_matches_current: true, stale,
        },
        structured_waits: {
          checkpoint_id: id, reported_at_unix_ms: at, contract_matches_current: true, status: 'provided',
          items: [{ waiting_on: { kind: 'group', name: 'Shipping team' }, what: request,
            since_unix_ms: now - 10000, release_condition: release }],
        },
      };
      const freshness = {
        ...FRESHNESS, report_received: { status: receiptStale ? 'stale' : 'measured', at_unix_ms: progressAt },
        authoritative: { status: snapshotStale ? 'stale' : 'measured', at_unix_ms: now },
      };
      vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        if (String(input).includes('/api/team/activity')) return json({ ok: true, data: { items: [] } });
        const { query } = JSON.parse(String(init?.body));
        const data = query.op === 'work.snapshot' ? { work_id: WORK.key, observation } : { items: [] };
        return json({ ok: true, result: { data }, freshness });
      }));
      render(
        <QueryClientProvider client={createAppQueryClient({ retry: false })}><RevocationProvider><MemoryRouter>
          <WorkDetailPanel project="P-001" work={WORK} reviewRoundId={null} />
        </MemoryRouter></RevocationProvider></QueryClientProvider>,
      );
      await screen.findByTestId('last-report');
      const heading = i18n.t('plan.detail.waitsTitle');
      expect(Boolean(screen.queryByRole('heading', { name: heading }))).toBe(current);
      if (current) expect(screen.getByTestId('work-structured-waits').textContent).toContain(request);
      await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
      const record = await screen.findByTestId('work-structured-waits');
      expect(record.textContent).toContain(request);
      expect(record.textContent).toContain(release);
      expect(record.textContent?.includes(heading)).toBe(current);
      expect(record.textContent).toContain(i18n.t(current ? 'plan.detail.waitsDeclaredNote' : 'plan.detail.waitsNeedReview'));
      expect(record.textContent).not.toMatch(/由执行人自报|Declared by the assignee/);
    });
  });

  it.each(['zh-CN', 'en-US'])('shows declared wait labels in the summary and history without exposing identifiers in %s', async (language) => {
    await i18n.changeLanguage(language);
    const person = '值班调度（Dispatch lead）';
    const carrier = 'Freight desk (承运组)';
    const group = language === 'zh-CN' ? '仓管、调度和承运组' : 'Stock, Dispatch and Freight';
    const unsafe = 'Warehouse, Staff (actor-221)';
    const externalWait = { party: carrier, what: 'Confirm the pickup date' };
    const overview = makeInput({ tasks: complete([startedTask(WORK.key, { projectId: 'P-001', externalWait })]) });
    const focus = {
      status: 'waiting' as const, waits: deriveOverview(overview).waits,
      loading: false, unavailable: false, awaitingProgress: false,
    };
    const observation = {
      structured_waits: {
        status: 'provided', contract_matches_current: true, provenance: 'caller_declared', grants_authority: false,
        items: [
          { waiting_on: { kind: 'person', name: person }, what: 'Assign the route' },
          { waiting_on: { kind: 'group', name: group }, what: 'Arrange the shipment' },
          { waiting_on: { kind: 'person', name: '林青、张华' }, what: 'Check the manifest' },
          { waiting_on: { kind: 'group', name: unsafe }, what: 'Confirm the loading time' },
          { waiting_on: { kind: 'external_party', name: carrier }, what: externalWait.what },
        ].map(item => ({ ...item, since_unix_ms: 1793530000000, release_condition: 'Dispatch confirmed' })),
      },
    };
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes('/api/team/activity')) return json({ ok: true, data: { items: [] } });
      const { query } = JSON.parse(String(init?.body));
      const data = query.op === 'work.snapshot' ? { work_id: WORK.key, observation } : { items: [] };
      return json({ ok: true, result: { data }, freshness: FRESHNESS });
    }));
    const { container } = render(
      <QueryClientProvider client={createAppQueryClient({ retry: false })}><RevocationProvider><MemoryRouter>
        <WorkDetailPanel project="P-001" work={WORK} reviewRoundId={null} overview={overview} focus={focus} />
      </MemoryRouter></RevocationProvider></QueryClientProvider>,
    );
    expect((await screen.findByTestId('task-focus')).textContent).toContain(carrier);
    const current = screen.getByTestId('work-structured-waits');
    expect(current.textContent).toContain(person);
    expect(current.textContent).toContain(group);
    expect(container.innerHTML).not.toContain('林青');
    expect(current.textContent).toContain(humanText('nameUnavailable', language));
    expect(current.textContent).not.toContain(carrier);
    expect(container.innerHTML).not.toMatch(/Warehouse|actor-221/);
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
    const history = await screen.findByTestId('work-structured-waits');
    expect(history.textContent).toContain(person);
    expect(history.textContent).toContain(group);
    expect(container.innerHTML).not.toContain('林青');
    expect(history.textContent).toContain(carrier);
    expect(container.innerHTML).not.toMatch(/Warehouse|actor-221/);
  });

  it.each([
    { language: 'zh-CN', action: 'Check http://localhost:4601/stock for the delivery dates', show: false },
    { language: 'en-US', action: 'Check http://localhost:4601/stock for the delivery dates', show: false },
    { language: 'zh-CN', action: '先整理尚未发货的清单', show: true },
    { language: 'en-US', action: 'Prepare the list of outstanding shipments', show: true },
    { language: 'en-US', action: 'Confirm the revised delivery dates', show: false },
    { language: 'zh-CN', action: 'The carrier updates its estimate', show: false },
  ])('shows independent results and actions beside the current wait in $language ($action)', async ({ language, action, show }) => {
    await i18n.changeLanguage(language);
    const completed = 'The warehouse totals now match the shipment ledger';
    const request = 'Confirm the revised delivery dates';
    const report = { checkpoint_id: 'private-checkpoint', contract_matches_current: true, reported_at_unix_ms: 1793534400000 };
    const observation = {
      progress: {
        ...report, phase: 'waiting_dependency', stale: false,
        summary: 'Do not extract this sentence. payload={"code":"private-code"}',
        completed: ['payload={"value":"private-code"}', completed],
        next_action: action,
      },
      structured_waits: {
        ...report, status: 'provided', grants_authority: false, provenance: 'caller_declared',
        items: [{
          waiting_on: { kind: 'group', name: 'Shipping team' }, what: request,
          since_unix_ms: 1793530000000, release_condition: 'The carrier updates its estimate',
        }],
      },
    };
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes('/api/team/activity')) return json({ ok: true, data: { items: [] } });
      const { query } = JSON.parse(String(init?.body));
      const data = query.op === 'work.snapshot' ? { work_id: WORK.key, observation } : { items: [] };
      return json({ ok: true, result: { data }, freshness: FRESHNESS });
    }));
    const { container } = render(
      <QueryClientProvider client={createAppQueryClient({ retry: false })}><RevocationProvider><MemoryRouter>
        <WorkDetailPanel project="P-001" work={WORK} reviewRoundId={null} />
      </MemoryRouter></RevocationProvider></QueryClientProvider>,
    );
    expect((await screen.findByTestId('work-structured-waits')).textContent).toContain(request);
    expect(container.querySelector('.work-detail-update [data-reporter-text]')?.textContent).toBe(completed);
    expect(container.innerHTML).not.toMatch(/private-|payload|Do not extract|localhost|related record|相关记录/);
    expect(container.querySelector('.work-detail-update')?.textContent?.includes(action)).toBe(show);
    await userEvent.setup().click(screen.getByRole('tab', { name: i18n.t('plan.detail.tabRecords') }));
    expect((await screen.findByTestId('progress-report-summary')).textContent).toBe(humanText('reportedContentUnavailable', language));
    expect(container.textContent).toContain(completed);
    expect(container.innerHTML).not.toMatch(/private-|payload|Do not extract|localhost/);
  });

  it('renders structured waits, acceptance evidence, and loads lessons on tab click in natural language', async () => {
    const user = userEvent.setup();
    const calls: string[] = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes('/api/team/activity')) {
        return json({ ok: true, data: { items: [], next_cursor: null }, freshness: FRESHNESS });
      }
      if (url.includes('/api/team/read')) {
        const body = JSON.parse(String(init?.body));
        calls.push(body.query.op);
        if (body.query.op === 'work.snapshot') {
          return json({
            ok: true,
            result: {
              protocol_version: 1,
              data: {
                work_id: 'T-101',
                context_complete: true,
                visible_contract: {
                  goals: ['Keep order search responsive'],
                  acceptance: ['Search stays under 200 ms'],
                },
                acceptance_evidence: {
                  status: 'provided',
                  basis: 'contract_examples_and_current_candidate',
                  candidate_digest: 'a'.repeat(64),
                  candidate_current: true,
                  review_state: 'approved',
                  review_current_candidate: true,
                  facts_truncated: false,
                  items: [
                    {
                      criterion: 'Search stays under 200 ms',
                      status: 'supported',
                      reason: 'bound_checks_passed_and_review_approved',
                      bound_checks: ['latency_bench'],
                      checks: [{ check: 'latency_bench', outcome: 'passed', run_id: 'run-1' }],
                      examples_count: 3,
                      positive_examples: 2,
                      negative_examples: 1,
                    },
                  ],
                },
                observation: {
                  runtime: { state: 'claimed' },
                  structured_waits: {
                    status: 'provided',
                    provenance: 'caller_declared',
                    grants_authority: false,
                    checkpoint_id: 'cp-1',
                    reported_at_unix_ms: 1793534400000,
                    contract_matches_current: true,
                    items: [
                      {
                        waiting_on: { kind: 'external_party', name: '支付通道合作方' },
                        what: '等待沙箱密钥签发',
                        since_unix_ms: 1793530000000,
                        release_condition: '拿到新密钥并完成联调',
                      },
                    ],
                  },
                },
                required_specs: [
                  { path: 'docs/Search guide.md', sha256: 'a'.repeat(64) },
                  { path: '/private/DOC-001.md', sha256: 'b'.repeat(64) },
                ],
              },
            },
            freshness: FRESHNESS,
          });
        }
        if (body.query.op === 'lessons.list') {
          return json({
            ok: true,
            result: {
              protocol_version: 1,
              data: {
                work_id: 'T-101',
                items: [
                  {
                    lesson_id: 'L-1',
                    work_id: 'T-101',
                    stage: 'project',
                    status: 'active',
                    lesson_version: '2',
                    content: {
                      title: '高频查询先加缓存层',
                      original_words: '查询多写入少的接口先加缓存。',
                      when_to_use: '读多写少的列表查询',
                      not_applicable: '强一致交易写入',
                      observed_result: '响应时间降到 168 毫秒',
                    },
                    not_applicable_count: 0,
                    use_for_personnel_evaluation: false,
                  },
                  {
                    lesson_id: 'L-2',
                    work_id: 'T-101',
                    stage: 'candidate',
                    status: 'revoked',
                    lesson_version: '2',
                    content: null,
                    not_applicable_count: 0,
                    use_for_personnel_evaluation: false,
                  },
                ],
                next_cursor: null,
                truncated: false,
                use_for_personnel_evaluation: false,
                execution_authorized: false,
              },
            },
            freshness: FRESHNESS,
          });
        }
      }
      return json({ ok: false, error: { code: 'Unsupported', message: 'not mocked' } });
    }));

    const queryClient = createAppQueryClient({ retry: false });
    render(
      <QueryClientProvider client={queryClient}>
        <RevocationProvider>
          <MemoryRouter>
            <WorkDetailPanel project="P-001" work={WORK} reviewRoundId={null} />
          </MemoryRouter>
        </RevocationProvider>
      </QueryClientProvider>,
    );

    const waitsSection = await screen.findByTestId('work-structured-waits');
    expect(waitsSection.textContent).toContain('支付通道合作方');
    expect(waitsSection.textContent).toContain('等待沙箱密钥签发');
    expect(waitsSection.textContent).toContain('拿到新密钥并完成联调');

    const evidenceSection = screen.getByTestId('work-acceptance-evidence');
    expect(evidenceSection.textContent).toContain('已核验');
    expect(evidenceSection.textContent).toContain('这项标准的检查和复核均已通过');
    expect(evidenceSection.textContent).not.toContain('latency_bench');
    expect(evidenceSection.textContent).not.toContain('bound_checks_passed_and_review_approved');
    // Merged criterion should appear once (not duplicated between contract list and evidence list).
    expect(evidenceSection.textContent?.match(/Search stays under 200 ms/g)?.length).toBe(1);
    // Consolidated 3 tabs and removed duplicate source-state card.
    expect(screen.getAllByRole('tab').map((tab) => tab.textContent?.trim())).toEqual([
      '任务概览',
      '协作与依赖',
      '评审与记录',
    ]);
    expect(screen.queryByTestId('source-state-card')).toBeNull();
    expect(screen.getByRole('link', { name: '查看项目资料' }).getAttribute('href')).toBe('/projects/P-001?tab=knowledge');
    expect(screen.getAllByTestId('required-spec-name').map(item => item.textContent)).toEqual(['Search guide']);
    expect(screen.getByTestId('work-required-specs').innerHTML).not.toMatch(/private|DOC-001/);
    expect(calls).not.toContain('lessons.list');
    expect(findForbiddenVisibleText(defaultVisibleText(document.body))).toEqual([]);

    await user.click(screen.getByRole('tab', { name: '评审与记录' }));
    const lessonsPanel = await screen.findByTestId('work-lessons');
    expect(lessonsPanel.textContent).toContain('高频查询先加缓存层');
    expect(lessonsPanel.textContent).toContain('响应时间降到 168 毫秒');
    expect(lessonsPanel.textContent).toContain('已撤回的经验记录');
    expect(document.body.textContent).not.toContain('交付详情尚未开放');
    expect(calls).toContain('lessons.list');
    expect(findForbiddenVisibleText(defaultVisibleText(document.body))).toEqual([]);
  });

  it('defines safe inner padding on tabbed panel content for desktop and compact viewports', () => {
    const css = fs.readFileSync(path.resolve(__dirname, 'WorkDetailPanel.css'), 'utf8');
    expect(css).toMatch(/\.work-detail\s+\.obs-detail-tab-content\s*\{[^}]*padding:\s*var\(--ant-padding-md\)\s+var\(--ant-padding-md\)\s+var\(--ant-padding-lg\);/s);
    expect(css).toMatch(/\.work-detail\s+\.obs-detail-panel\[data-compact="true"\]\s+\.obs-detail-tab-content\s*\{[^}]*padding:\s*var\(--ant-padding-sm\)\s+var\(--ant-padding-sm\)\s+var\(--ant-padding-md\);/s);
  });
});
