import { asArray, asObject, at, type JsonObject } from '../../lib/json';
import type { WorkSnapshotData } from '../../lib/types';
import { readsAsName } from './owner';
import { readableReviewReason } from './readable';

function present(value: unknown): value is string {
  return typeof value === 'string' && value.trim().length > 0;
}

export function currentReview(review: JsonObject, snapshot: WorkSnapshotData, roundId: string | null) {
  const current = snapshot.observation?.collaboration?.review;
  const submission = asObject(review.submission);
  return present(roundId) && roundId === review.round_id && (!current?.id || current.id === roundId)
    && present(snapshot.work_id) && snapshot.work_id === review.work_id
    && (!current?.state || current.state === review.state)
    && (!snapshot.contract_hash || snapshot.contract_hash === review.contract_hash)
    && (!current?.bundle_hash || current.bundle_hash === review.bundle_hash)
    && current?.current_candidate !== false
    && at(review, ['evidence_provenance', 'review_contract_matches_current']) !== false
    && (submission?.delivery_required === false || submission?.candidate_current !== false);
}

// The inspection supplies a permission-scoped name for the actual decision.
// A requested reviewer, a directory entry or the last reporter cannot supply it.
export function decisionReviewer(review: JsonObject): string | null {
  const decisions = asArray(review.decisions);
  const decision = decisions.length === 1 ? asObject(decisions[0]) : null;
  if (!decision || !Number.isSafeInteger(review.round_index) || Number(review.round_index) < 1
    || !((review.state === 'approved' && decision.decision === 'approve')
      || (review.state === 'rejected' && decision.decision === 'reject'))) return null;
  const { reviewer_display_name: name, reviewer_actor_id: actor, reviewer_person_id: person,
    reviewer_role: role, approval_basis: basis, independence_kind: kind } = decision;
  if (!present(actor) || !present(person) || !present(name)
    || !((kind === 'team_independent' && basis === 'human_independent_review' && role === 'independent_reviewer')
      || (kind === 'personal_self_review' && basis === 'human_author_self_review' && role === 'author_reviewer')
      || (kind === 'agent_review' && basis === 'agent_review' && role === 'agent_reviewer')
      || (kind === 'simulated_member_independent' && basis === 'simulated_member_independent_review'
        && role === 'simulated_member_reviewer'))) return null;
  const label = name.trim();
  return ![actor, person, decision.reviewer_client_id, decision.decision_id].includes(label)
    && readsAsName(label) ? label : null;
}

// An inspection lists findings for the whole task. Check the full open set
// before selecting this round, so an incomplete list cannot drop a restriction.
export function blockingReturnSummary(review: JsonObject, language: string): string | null {
  const block = asObject(review.findings);
  const decisions = asArray(review.decisions);
  const decision = decisions.length === 1 ? asObject(decisions[0]) : null;
  if (!block || review.state !== 'rejected' || decision?.decision !== 'reject'
    || !present(decision.reviewer_actor_id) || !Number.isSafeInteger(review.round_index)
    || Number(review.round_index) < 1) return null;
  const open = asArray(block.open_blocking);
  const remaining = new Set(open);
  if (!remaining.size || remaining.size !== open.length) return null;
  const summaries = new Set<string>();
  for (const entry of asArray(block.findings)) {
    const finding = asObject(entry);
    if (finding?.severity !== 'blocking' || finding.state !== 'open') continue;
    if (!present(finding.finding_key) || !remaining.delete(finding.finding_key)
      || finding.disposition !== 'returns_work') return null;
    if (finding.round !== review.round_index) continue;
    if (finding.recorded_by !== decision.reviewer_actor_id) return null;
    const text = readableReviewReason(finding.summary, language);
    if (!text) return null;
    summaries.add(text);
  }
  return remaining.size ? null : [...summaries].join(' · ') || null;
}
