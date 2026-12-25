import { asArray, asObject, asText, at, type JsonObject } from './json';
import type { WorkSnapshotData } from './types';

interface DeliveryInputs {
  snapshot?: WorkSnapshotData;
  currentReview?: JsonObject;
  completion?: JsonObject;
  delivery?: JsonObject;
  integration?: JsonObject;
}

const present = (value: unknown): value is string => typeof value === 'string' && value.trim() !== '';

export function humanApprovalForDecision(input: unknown): boolean | null {
  const decision = asObject(input);
  if (decision?.human_approval === false) return false;
  if (decision?.decision !== 'approve' || decision.human_approval !== true) return null;
  if (decision.independence_kind === 'team_independent' && decision.approval_basis === 'human_independent_review'
    && decision.team_independent_acceptance === true) return true;
  if (decision.independence_kind === 'personal_self_review' && decision.approval_basis === 'human_author_self_review'
    && decision.team_independent_acceptance === false) return true;
  return null;
}

/** Only the current version can establish closure. Review, integration and external delivery are separate facts. */
export function deriveDeliveryFacts({ snapshot, currentReview, completion, delivery, integration }: DeliveryInputs) {
  const collaboration = snapshot?.observation?.collaboration;
  const currentRound = collaboration?.review?.id;
  const review = asObject(currentReview?.review);
  const submission = asObject(review?.submission);
  const reportOnly = collaboration?.delivery_required === false && submission?.delivery_required === false
    && !collaboration.candidate && !collaboration.integration;
  const candidate = collaboration?.candidate;
  const candidateCurrent = (review?.candidate_current ?? submission?.candidate_current) === true
    && candidate?.current === true && collaboration?.review?.current_candidate !== false
    && submission?.candidate_current !== false
    && [review?.candidate_digest, submission?.candidate_digest].every((digest) => digest == null || digest === candidate.digest);
  const reviewState = asText(review?.state ?? collaboration?.review?.state);
  const reviewApproved = reviewState === 'approved' && collaboration?.review?.state === 'approved'
    && present(currentRound) && review?.round_id === currentRound && review.work_id === snapshot?.work_id
    && present(snapshot?.contract_hash) && review.contract_hash === snapshot.contract_hash
    && (!collaboration.review.bundle_hash || collaboration.review.bundle_hash === review.bundle_hash)
    && (candidateCurrent || reportOnly)
    && at(review, ['evidence_provenance', 'review_contract_matches_current']) === true;

  const integrationId = collaboration?.integration?.id;
  const integrationMatches = present(integrationId) && integration?.integration_id === integrationId;
  const current = integrationMatches && collaboration?.integration?.current_binding === true && integration.current_binding === true
    && collaboration.integration.target_changed !== true && integration.target_changed !== true;
  const integrationIsHistorical = integrationMatches && collaboration?.integration?.current_binding === false && integration.current_binding === false;
  const state = integration?.state;
  const outcome = at(integration, ['confirmation', 'envelope', 'record', 'data', 'outcome']);
  const integrationConfirmed = current && integration.confirmation_current === true
    && state === 'confirmed' && collaboration?.integration?.state === 'confirmed' && outcome === 'applied';
  const integrationRejected = current && (state === 'rejected' || outcome === 'rejected');
  const integrationPrepared = Boolean(integrationId) && !integrationIsHistorical;
  const integrationUnknown = Boolean(integrationId) && (
    (!current && !integrationIsHistorical) || !present(state) || state === 'unknown'
    || (integrationIsHistorical && state === 'dispatched')
    || (current && state === 'confirmed' && !integrationConfirmed)
  );

  const runtime = snapshot?.observation?.runtime;
  const selected = runtime?.selected_completion_id;
  const receipt = selected ? asObject(completion?.completion) : null;
  const approval = asObject(receipt?.approved_by);
  const receiptRound = approval?.review_round_id ?? receipt?.review_round_id;
  const record = asObject(delivery?.delivery);
  const closure = asObject(record?.awr_acceptance);
  const deliveryComplete = closure?.complete === true && closure.runtime_state === 'completed';
  const bindingsPresent = [
    receipt?.receipt_id, completion?.selected_completion_id, selected, closure?.selected_completion_id,
    receipt?.contract_hash, snapshot?.contract_hash, review?.contract_hash, snapshot?.work_id,
    review?.work_id, record?.work_id, receipt?.evidence_id, review?.evidence_id,
    receiptRound, currentRound, review?.round_id,
  ].every(present)
    // Human-reviewed reports can explicitly record a null execution.
    && (receipt?.execution_id === null || present(receipt?.execution_id))
    && (review?.execution_id === null || present(review?.execution_id));
  const bindingsMatch = receipt?.receipt_id === selected && completion?.selected_completion_id === selected
    && closure?.selected_completion_id === selected && record?.work_id === snapshot?.work_id
    && review?.work_id === snapshot?.work_id && receipt?.contract_hash === snapshot?.contract_hash
    && review?.contract_hash === snapshot?.contract_hash && receipt?.evidence_id === review?.evidence_id
    && receipt?.execution_id === review?.execution_id && receiptRound === currentRound && review?.round_id === currentRound
    && (receipt?.review_round_id == null || receipt.review_round_id === receiptRound);
  const personalHistoryCompletion = Boolean(
    selected
    && receipt
    && (receipt.policy === 'personal_history_import'
      || approval?.approval_basis === 'imported_personal_record')
    && receipt.receipt_id === selected
    && completion?.selected_completion_id === selected
    && (!closure?.selected_completion_id || closure.selected_completion_id === selected)
    && present(snapshot?.contract_hash)
    && receipt.contract_hash === snapshot?.contract_hash
    && (!record?.work_id || record.work_id === snapshot?.work_id)
    && !present(currentRound),
  );
  const completionConflict = Boolean(selected && completion && bindingsPresent && !bindingsMatch);
  const completionBindingMissing = Boolean(selected && completion && !bindingsPresent && !personalHistoryCompletion);
  const completionKnown = bindingsPresent && bindingsMatch;
  const completionConfirmed = completionKnown && deliveryComplete && runtime?.state === 'completed'
    && completion?.runtime_state === 'completed' && reviewApproved && (integrationConfirmed || reportOnly);

  const completionReviewKind = completionKnown
    ? asText(approval?.independence_kind ?? receipt?.independence_kind) : null;
  const decisionId = completionKnown ? approval?.review_decision_id ?? receipt?.review_decision_id : undefined;
  const approvals = asArray(review?.decisions).map(asObject).filter((decision) => decision?.decision === 'approve');
  const decision = decisionId ? approvals.find((item) => item?.decision_id === decisionId)
    : approvals.length === 1 ? approvals[0] : null;
  const simulatedReview = reviewApproved && (completionReviewKind === 'simulated_member_independent'
    || receipt?.independence_kind === 'simulated_member_independent'
    || decision?.independence_kind === 'simulated_member_independent'
    || decision?.approval_basis === 'simulated_member_independent_review');
  const recordedHuman = humanApprovalForDecision(decision);
  const matchesReceipt = !selected || (completionKnown && completionReviewKind === decision?.independence_kind
    && approval?.human_approval === recordedHuman && approval?.team_independent_acceptance === decision?.team_independent_acceptance);
  const humanApproval = reviewApproved && matchesReceipt && !(simulatedReview && recordedHuman === true) ? recordedHuman : null;
  const humanIndependentReview = humanApproval === true && decision?.independence_kind === 'team_independent';

  return {
    reportOnly, reviewState, reviewApproved, simulatedReview, humanApproval, humanIndependentReview,
    integrationConfirmed, integrationRejected, integrationUnknown, integrationIsHistorical, integrationPrepared,
    deliveryComplete, completionConfirmed, completionKnown, completionConflict, completionBindingMissing, completionReviewKind,
    personalHistoryCompletion,
  };
}
