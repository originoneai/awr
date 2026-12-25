import { describe, expect, it } from 'vitest';
import { deriveOverview } from '../core/overview';
import type { OverviewInput, OverviewTask } from '../core/overview';
import { deriveDeliveryFacts } from './delivery';

describe('deriveDeliveryFacts personal history migration baseline', () => {
  it('recognizes intact personal_history_import completions without flagging completionBindingMissing', () => {
    const facts = deriveDeliveryFacts({
      snapshot: {
        work_id: 'W-HIST-1',
        contract_hash: 'hash-1',
        observation: {
          runtime: { state: 'completed', selected_completion_id: 'personal-completion-W-HIST-1' },
          collaboration: { delivery_required: false },
        },
      } as never,
      completion: {
        selected_completion_id: 'personal-completion-W-HIST-1',
        runtime_state: 'completed',
        completion: {
          receipt_id: 'personal-completion-W-HIST-1',
          contract_hash: 'hash-1',
          policy: 'personal_history_import',
          approved_by: {
            approval_basis: 'imported_personal_record',
            human_approval: false,
            team_independent_acceptance: false,
          },
        },
      },
      delivery: {
        delivery: {
          work_id: 'W-HIST-1',
          awr_acceptance: {
            complete: true,
            runtime_state: 'completed',
            selected_completion_id: 'personal-completion-W-HIST-1',
          },
        },
      },
    });
    expect(facts.personalHistoryCompletion).toBe(true);
    expect(facts.completionBindingMissing).toBe(false);
    expect(facts.completionConflict).toBe(false);
    expect(facts.humanIndependentReview).toBe(false);
  });

  it('still flags completionBindingMissing when a non-personal completion receipt lacks review bindings', () => {
    const facts = deriveDeliveryFacts({
      snapshot: {
        work_id: 'W-TEAM-1',
        contract_hash: 'hash-2',
        observation: {
          runtime: { state: 'completed', selected_completion_id: 'team-completion-1' },
          collaboration: { delivery_required: false },
        },
      } as never,
      completion: {
        selected_completion_id: 'team-completion-1',
        runtime_state: 'completed',
        completion: {
          receipt_id: 'team-completion-1',
          contract_hash: 'hash-2',
          policy: 'independent_review',
        },
      },
    });
    expect(facts.personalHistoryCompletion).toBe(false);
    expect(facts.completionBindingMissing).toBe(true);
  });
});

describe('deriveOverview completion and personal baseline verification', () => {
  const baseInput = (tasks: readonly OverviewTask[]): OverviewInput => ({
    tasks: { coverage: 'complete', items: tasks },
    dependencies: { coverage: 'complete', items: [] },
    decisions: { coverage: 'complete', items: [] },
    reviewRounds: { coverage: 'complete', items: [] },
    handoffs: { coverage: 'complete', items: [] },
    approvals: { coverage: 'complete', items: [] },
    members: { coverage: 'complete', items: [] },
    activity: { coverage: 'complete', items: [] },
    options: { nowUnixMs: 1_798_000_000_000, stalledAfterDays: 3 },
  });

  it('counts intact Personal-verified migrated tasks as verified with personalBaseline provenance', () => {
    const derived = deriveOverview(baseInput([
      {
        id: 'W-PERSONAL-VERIFIED',
        title: 'Migrated with locally_verified evidence',
        runtimeState: 'completed',
        personalVerified: true,
        started: true,
        externalWait: null,
        agentActive: false,
        executionHealth: { state: 'completed', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
      },
      {
        id: 'W-PERSONAL-UNVERIFIED',
        title: 'Migrated without locally_verified evidence',
        runtimeState: 'completed',
        personalVerified: false,
        started: true,
        externalWait: null,
        agentActive: false,
        executionHealth: { state: 'completed', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
      },
      {
        id: 'W-TEAM-VERIFIED',
        title: 'Team independently verified receipt',
        runtimeState: 'completed',
        completionVerified: true,
        started: true,
        externalWait: null,
        agentActive: false,
        executionHealth: { state: 'completed', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
      },
    ]));
    expect(derived.taskCounts.byStatus.verified.count).toBe(2);
    expect(derived.taskCounts.byStatus.claimed.count).toBe(1);
    const personal = derived.tasks.find((t) => t.id === 'W-PERSONAL-VERIFIED');
    expect(personal?.status).toBe('verified');
    expect(personal?.verification.personalBaseline).toBe(true);
    expect(personal?.verification.independentReviewApproved).toBe(false);
    const team = derived.tasks.find((t) => t.id === 'W-TEAM-VERIFIED');
    expect(team?.status).toBe('verified');
    expect(team?.verification.independentReviewApproved).toBe(true);
    expect(team?.verification.personalBaseline).toBeUndefined();
  });
});
