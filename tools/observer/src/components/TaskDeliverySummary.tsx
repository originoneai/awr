import { useQuery } from '@tanstack/react-query';
import type { TFunction } from 'i18next';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router';
import { readableNarrative } from '../core/observation';
import { deriveDeliveryFacts, requirementSupport } from '../lib/delivery';
import { asArray, asObject, asText, type JsonObject } from '../lib/json';
import { outcomeQueryOptions } from '../lib/outcome';
import { useProjectNavigation } from '../lib/project-navigation';
import { projectPath } from '../lib/project-path';
import { useRevocation } from '../lib/revocation';
import type { WorkSnapshotData } from '../lib/types';
import { Notice } from './display/Notice';
import { CircleCheckIcon, InfoIcon } from './icons/prototype-icons';
import { DeliverySteps, type DeliveryStep } from './DeliverySteps';
import { hasDeliveredOutcome } from './projects/project-acceptance-model';

export interface LiveReleaseFact {
  status: 'satisfied' | 'pending' | 'rolled_back' | 'not_applicable' | 'missing';
  automaticallyVerified: boolean;
  operatorRecorded: boolean;
  targetEnvironment: string | null;
  currentEffectiveVersion: string | null;
  historyCount: number;
  rollbackCount: number;
}

export interface FiveFactsSummaryData {
  implementedStatus: string | null;
  verifiedStatus: string | null;
  approvedStatus: string | null;
  approvedIndependenceKind: string | null;
  mergedStatus: string | null;
  goalClosable: boolean | null;
  missingRequiredStages: string[];
  release: LiveReleaseFact;
  postDeliveryRisk: boolean;
}

function readFiveFactsObject(
  delivery?: JsonObject,
  completion?: JsonObject,
  snapshot?: WorkSnapshotData,
): JsonObject | null {
  const deliveryRecord = asObject(delivery?.delivery);
  const completionRecord = asObject(completion?.completion);
  const snapshotObj = asObject(snapshot);
  const observationObj = asObject(snapshot?.observation);
  return asObject(deliveryRecord?.five_facts)
    ?? asObject(delivery?.five_facts)
    ?? asObject(completionRecord?.five_facts)
    ?? asObject(completion?.five_facts)
    ?? asObject(observationObj?.five_facts)
    ?? asObject(snapshotObj?.five_facts);
}

function safeDisplayVersion(raw: string | null, language: string): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 48) return null;
  // Plain numeric semver-like tags (e.g. "v2.1.0", "2.0.9") stay readable without leaking internal identifiers.
  if (/^v?\d+(?:\.\d+){1,3}$/.test(trimmed)) return trimmed;
  return readableNarrative(trimmed, language);
}

/**
 * Extract live 5-fact delivery and release confirmation fields without treating
 * source publication metadata as an external release receipt.
 */
export function extractFiveFactsSummary({
  delivery,
  completion,
  snapshot,
  language,
}: {
  delivery?: JsonObject;
  completion?: JsonObject;
  snapshot?: WorkSnapshotData;
  language: string;
}): FiveFactsSummaryData {
  const fiveFacts = readFiveFactsObject(delivery, completion, snapshot);
  const implemented = asObject(fiveFacts?.implemented);
  const verified = asObject(fiveFacts?.verified);
  const approved = asObject(fiveFacts?.approved);
  const merged = asObject(fiveFacts?.merged);
  const releasedFromFiveFacts = asObject(fiveFacts?.released_or_delivered);
  const postRisk = asObject(fiveFacts?.post_delivery_risk);

  const deliveryRecord = asObject(delivery?.delivery);
  const completionRecord = asObject(completion?.completion);
  const releaseHistory = asArray(
    releasedFromFiveFacts?.history ?? deliveryRecord?.releases ?? delivery?.releases,
  )
    .map(asObject)
    .filter((item): item is JsonObject => item !== null);
  const latestReleaseRecord = asObject(
    deliveryRecord?.released_or_delivered
      ?? deliveryRecord?.release
      ?? delivery?.released_or_delivered
      ?? delivery?.release
      ?? completionRecord?.released_or_delivered
      ?? completionRecord?.release
      ?? releaseHistory[releaseHistory.length - 1],
  );

  const releaseSource = releasedFromFiveFacts ?? latestReleaseRecord;
  const rawReleaseStatus = asText(releaseSource?.status ?? releaseSource?.state ?? releaseSource?.outcome)?.toLowerCase() ?? null;
  let releaseStatus: LiveReleaseFact['status'] = 'missing';
  if (rawReleaseStatus === 'satisfied' || rawReleaseStatus === 'released' || rawReleaseStatus === 'delivered' || rawReleaseStatus === 'confirmed') {
    releaseStatus = 'satisfied';
  } else if (rawReleaseStatus === 'rolled_back' || rawReleaseStatus === 'reverted') {
    releaseStatus = 'rolled_back';
  } else if (rawReleaseStatus === 'not_applicable' || rawReleaseStatus === 'not_required') {
    releaseStatus = 'not_applicable';
  } else if (rawReleaseStatus === 'pending' || rawReleaseStatus === 'in_progress' || rawReleaseStatus === 'queued') {
    releaseStatus = 'pending';
  }

  const trustLevel = asText(releaseSource?.trust_level)?.toLowerCase() ?? null;
  const automaticallyVerified = releaseSource?.automatically_verified === true
    && trustLevel !== 'operator_recorded';
  const operatorRecorded = trustLevel === 'operator_recorded' || (!automaticallyVerified && releaseStatus === 'satisfied');
  const rawEnv = asText(releaseSource?.target_environment ?? releaseSource?.environment);
  const targetEnvironment = rawEnv ? readableNarrative(rawEnv, language) : null;
  const rawVersion = asText(releaseSource?.current_effective_version ?? releaseSource?.release_version);
  const currentEffectiveVersion = safeDisplayVersion(rawVersion, language);
  const rollbackCount = releaseHistory.filter((item) => asText(item.rollback_of_release_id) !== null).length;

  return {
    implementedStatus: asText(implemented?.status)?.toLowerCase() ?? null,
    verifiedStatus: asText(verified?.status)?.toLowerCase() ?? null,
    approvedStatus: asText(approved?.status)?.toLowerCase() ?? null,
    approvedIndependenceKind: asText(approved?.independence_kind)?.toLowerCase() ?? null,
    mergedStatus: asText(merged?.status)?.toLowerCase() ?? null,
    missingRequiredStages: asArray(fiveFacts?.missing_required_stages).filter((stage): stage is string => typeof stage === 'string'),
    goalClosable: typeof fiveFacts?.goal_closable === 'boolean' ? fiveFacts.goal_closable : null,
    release: {
      status: releaseStatus,
      automaticallyVerified,
      operatorRecorded,
      targetEnvironment,
      currentEffectiveVersion,
      historyCount: releaseHistory.length,
      rollbackCount,
    },
    postDeliveryRisk: postRisk?.has_risk === true,
  };
}

/** Format the 5th fact (Released / Delivered) consistently across Task Detail and Results views. */
export function formatReleaseStep({
  release,
  mergedConfirmed,
  t,
}: {
  release: LiveReleaseFact;
  mergedConfirmed: boolean;
  t: TFunction;
}): Pick<DeliveryStep, 'text' | 'tone'> {
  if (release.status === 'satisfied') {
    if (release.targetEnvironment && release.currentEffectiveVersion) {
      return {
        text: t('acceptance.fiveFacts.statusReleasedEnvVersion', {
          env: release.targetEnvironment,
          version: release.currentEffectiveVersion,
        }),
        tone: 'positive',
      };
    }
    if (release.targetEnvironment) {
      return {
        text: t('acceptance.fiveFacts.statusReleasedEnv', { env: release.targetEnvironment }),
        tone: 'positive',
      };
    }
    return {
      text: release.automaticallyVerified
        ? t('acceptance.fiveFacts.statusReleasedVerified')
        : t('acceptance.fiveFacts.statusReleasedRecorded'),
      tone: 'positive',
    };
  }
  if (release.status === 'rolled_back') {
    if (release.currentEffectiveVersion) {
      return {
        text: t('acceptance.fiveFacts.statusRolledBackVersion', { version: release.currentEffectiveVersion }),
        tone: 'negative',
      };
    }
    return { text: t('acceptance.fiveFacts.statusRolledBack'), tone: 'negative' };
  }
  if (release.status === 'not_applicable') {
    return { text: t('acceptance.fiveFacts.statusReleaseNotRequired'), tone: 'neutral' };
  }
  if (release.status === 'pending' || mergedConfirmed) {
    return { text: t('acceptance.fiveFacts.statusMergedReleaseUnconfirmed'), tone: 'warning' };
  }
  return { text: t('acceptance.unconfirmed'), tone: 'neutral' };
}

export function formatVerificationStatus(
  status: string | null | undefined, t: TFunction, personalHistory = false,
): Pick<DeliveryStep, 'text' | 'tone'> | undefined {
  switch (status) {
    case 'satisfied':
      return { text: t(personalHistory ? 'acceptance.fiveFacts.statusPersonalVerified' : 'acceptance.fiveFacts.statusVerified'), tone: 'positive' };
    case 'failed':
      return { text: t('acceptance.fiveFacts.statusVerificationFailed'), tone: 'negative' };
    case 'revoked':
      return { text: t('acceptance.fiveFacts.statusVerificationRevoked'), tone: 'negative' };
    case 'stale':
      return { text: t('acceptance.fiveFacts.statusVerificationStale'), tone: 'warning' };
    case 'missing':
    case 'not_executed':
      if (personalHistory) return { text: t('acceptance.fiveFacts.statusPersonalRecordOnly'), tone: 'neutral' };
      return {
        text: t(status === 'missing'
          ? 'acceptance.fiveFacts.statusVerificationMissing' : 'acceptance.fiveFacts.statusVerificationNotRun'),
        tone: 'warning',
      };
  }
}

/** A completion receipt cannot substitute for verification evidence. */
export function formatVerificationStep({ snapshot, fiveFacts, personalHistory, t }: {
  snapshot: WorkSnapshotData;
  fiveFacts: FiveFactsSummaryData;
  personalHistory: boolean;
  t: TFunction;
}): Pick<DeliveryStep, 'text' | 'tone'> {
  const reported = formatVerificationStatus(fiveFacts.verifiedStatus, t, personalHistory);
  if (reported) return reported;
  const evidence = snapshot.acceptance_evidence;
  const criteria = snapshot.visible_contract?.acceptance ?? snapshot.published_contract?.acceptance;
  if (evidence?.status === 'provided' && evidence.items?.length) {
    if (evidence.items.some((item) => item.reason === 'bound_check_failed')) {
      return { text: t('acceptance.fiveFacts.statusVerificationFailed'), tone: 'negative' };
    }
    const supported = new Set(evidence.items.filter((item) => requirementSupport(snapshot, item) === 'verified')
      .map((item) => item.criterion.trim()));
    if (fiveFacts.approvedStatus !== 'invalidated' && criteria?.length
      && criteria.every((value) => typeof value === 'string' && supported.has(value.trim()))) {
      return { text: t('acceptance.fiveFacts.statusVerified'), tone: 'positive' };
    }
  }
  return { text: t('acceptance.fiveFacts.statusVerificationPending'), tone: 'neutral' };
}

// A completion record and eligibility to close the goal are separate facts.
// Both views must check the current receipt before attributing a missing stage.
export function formatClosureStep({ facts, fiveFacts, loading, failed, t }: {
  facts: ReturnType<typeof deriveDeliveryFacts>;
  fiveFacts: FiveFactsSummaryData;
  loading: boolean;
  failed: boolean;
  t: TFunction;
}): Pick<DeliveryStep, 'text' | 'tone'> {
  if (facts.completionConflict) return { text: t('acceptance.statusConflict'), tone: 'negative' };
  if (loading) return { text: t('common.loading'), tone: 'neutral' };
  if (failed) return { text: t('acceptance.statusUnknown'), tone: 'warning' };
  if (facts.personalHistoryCompletion) {
    return fiveFacts.verifiedStatus === 'satisfied'
      ? { text: t('acceptance.statusPersonalVerifiedBaseline'), tone: 'positive' }
      : { text: t('acceptance.statusPersonalCompletedBaseline'), tone: 'warning' };
  }
  if (fiveFacts.release.status === 'rolled_back') {
    return { text: t('acceptance.fiveFacts.statusRolledBack'), tone: 'negative' };
  }
  if (!facts.completionConfirmed) {
    return facts.deliveryComplete || facts.completionKnown
      ? { text: t('acceptance.statusCompletionUnconfirmed'), tone: 'warning' }
      : { text: t('acceptance.noCompletionReceipt'), tone: 'neutral' };
  }
  const missing = fiveFacts.missingRequiredStages;
  if (fiveFacts.goalClosable !== false && missing.length === 0) {
    return { text: t('acceptance.statusCompleted'), tone: 'positive' };
  }
  if (fiveFacts.goalClosable === false && facts.simulatedReview && fiveFacts.approvedStatus === 'simulated_only'
    && missing.length === 1 && missing[0] === 'approved') {
    return { text: t('acceptance.statusApprovalOutstanding'), tone: 'warning' };
  }
  if ((facts.integrationConfirmed || fiveFacts.mergedStatus === 'satisfied')
    && (fiveFacts.release.status === 'pending' || missing.includes('released_or_delivered'))) {
    return { text: t('acceptance.fiveFacts.statusMergedReleaseUnconfirmed'), tone: 'warning' };
  }
  return { text: t('acceptance.statusClosureOutstanding'), tone: 'warning' };
}

/** Read only the current result here, even when the records tab points at an earlier round. */
export function TaskDeliverySummary({ project, workId, snapshot }: {
  project: string;
  workId: string;
  snapshot: WorkSnapshotData;
}) {
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const { detailState } = useProjectNavigation(project);
  const collaboration = snapshot.observation?.collaboration;
  const round = collaboration?.review?.id;
  const request = collaboration?.integration?.id;
  const receipt = snapshot.observation?.runtime?.selected_completion_id;
  const review = useQuery(outcomeQueryOptions(project, 'review.inspect', {
    work_id: workId, review_round_id: round ?? '',
  }, revoked, Boolean(round)));
  const integration = useQuery(outcomeQueryOptions(project, 'delivery.integration.inspect', {
    work_id: workId, request_id: request ?? '',
  }, revoked, Boolean(request)));
  const completion = useQuery(outcomeQueryOptions(project, 'completion.inspect', { work_id: workId }, revoked, Boolean(receipt)));
  const delivery = useQuery(outcomeQueryOptions(project, 'delivery.inspect', { work_id: workId }, revoked));
  const deliveryData = delivery.isSuccess ? delivery.data.result.data : undefined;
  const completionData = completion.isSuccess ? completion.data.result.data : undefined;
  const facts = deriveDeliveryFacts({
    snapshot,
    currentReview: review.isSuccess ? review.data.result.data : undefined,
    integration: integration.isSuccess ? integration.data.result.data : undefined,
    completion: completionData,
    delivery: deliveryData,
  });
  const fiveFacts = extractFiveFactsSummary({
    delivery: deliveryData,
    completion: completionData,
    snapshot,
    language: i18n.language,
  });
  const loading = delivery.isPending || (round && review.isPending)
    || (request && integration.isPending) || (receipt && completion.isPending);
  const failed = delivery.isError || review.isError || integration.isError || completion.isError || facts.completionBindingMissing;
  const method = facts.simulatedReview ? t('acceptance.simulatedReview')
    : facts.humanIndependentReview ? t('acceptance.humanIndependentReview') : null;

  const steps: DeliveryStep[] = [];

  // Fact 1: Implemented
  const implementedStep: Pick<DeliveryStep, 'text' | 'tone'> = (() => {
    if (facts.personalHistoryCompletion && (fiveFacts.implementedStatus === 'satisfied' || fiveFacts.implementedStatus === 'reported_only' || !fiveFacts.implementedStatus)) {
      return { text: t('acceptance.fiveFacts.statusPersonalCompleted'), tone: 'positive' };
    }
    if (fiveFacts.implementedStatus === 'satisfied') {
      return { text: t('acceptance.fiveFacts.statusImplemented'), tone: 'positive' };
    }
    if (fiveFacts.implementedStatus === 'reported_only') {
      return { text: t('acceptance.fiveFacts.statusReportedOnly'), tone: 'warning' };
    }
    if (fiveFacts.implementedStatus === 'missing') {
      return { text: t('acceptance.fiveFacts.statusNotImplemented'), tone: 'neutral' };
    }
    if (
      facts.completionConfirmed
      || facts.deliveryComplete
      || facts.integrationConfirmed
      || collaboration?.candidate?.current === true
      || snapshot.observation?.progress?.phase === 'delivered'
    ) {
      return { text: t('acceptance.fiveFacts.statusImplemented'), tone: 'positive' };
    }
    if (snapshot.observation?.progress != null) {
      return { text: t('acceptance.fiveFacts.statusInProgress'), tone: 'neutral' };
    }
    return { text: t('acceptance.unconfirmed'), tone: 'neutral' };
  })();
  steps.push({
    key: 'implemented',
    title: t('acceptance.fiveFacts.implemented'),
    ...implementedStep,
  });

  // Fact 2: Verified
  steps.push({
    key: 'verified',
    title: t('acceptance.fiveFacts.verified'),
    ...formatVerificationStep({ snapshot, fiveFacts, personalHistory: facts.personalHistoryCompletion, t }),
  });

  // Fact 3: Approved (simulated reviews remain visually and textually distinct from independent human approval)
  if (round) {
    const simulatedOnly = facts.simulatedReview
      || fiveFacts.approvedStatus === 'simulated_only'
      || fiveFacts.approvedIndependenceKind === 'simulated_member_independent';
    const approvedByFacts = facts.reviewApproved || fiveFacts.approvedStatus === 'satisfied';
    const effectiveMethod = method
      ?? (fiveFacts.approvedStatus === 'satisfied'
        ? (fiveFacts.approvedIndependenceKind === 'simulated_member_independent'
          ? t('acceptance.simulatedReview')
          : t('acceptance.humanIndependentReview'))
        : null);
    steps.push({
      key: 'review',
      title: t('acceptance.fiveFacts.approved'),
      text: review.isPending ? t('common.loading') : review.isError ? t('acceptance.statusUnknown')
        : fiveFacts.approvedStatus === 'invalidated' ? t('acceptance.fiveFacts.statusApprovalInvalidated')
          : approvedByFacts ? (effectiveMethod ? t('projectAcceptance.reviewBy', { method: effectiveMethod }) : t('acceptance.statusApproved'))
            : facts.reviewState === 'open' ? t('acceptance.statusReviewPending')
              : facts.reviewState === 'rejected' ? t('outcomeReviews.states.rejected') : t('acceptance.unconfirmed'),
      tone: review.isPending ? 'neutral'
        : fiveFacts.approvedStatus === 'invalidated' ? 'warning'
          : approvedByFacts ? (simulatedOnly ? 'warning' : 'positive') : 'warning',
    });
    if (facts.reviewApproved) {
      steps.push({
        key: 'human',
        title: t('plan.detail.humanApproval'),
        text: facts.humanApproval === null ? t('acceptance.unconfirmed')
          : facts.humanApproval ? t('acceptance.statusRecorded') : t('acceptance.statusNoRecord'),
        tone: facts.humanApproval ? 'positive' : 'neutral',
      });
    }
  } else {
    const approvedText = fiveFacts.approvedStatus === 'satisfied'
      ? (fiveFacts.approvedIndependenceKind === 'simulated_member_independent'
        ? t('projectAcceptance.reviewBy', { method: t('acceptance.simulatedReview') })
        : t('projectAcceptance.reviewBy', { method: t('acceptance.humanIndependentReview') }))
      : fiveFacts.approvedStatus === 'simulated_only'
        ? t('projectAcceptance.reviewBy', { method: t('acceptance.simulatedReview') })
        : fiveFacts.approvedStatus === 'invalidated'
          ? t('acceptance.fiveFacts.statusApprovalInvalidated')
          : facts.personalHistoryCompletion
            ? t('acceptance.fiveFacts.statusPersonalBaselinePendingReview')
            : t('acceptance.fiveFacts.statusNotReviewed');
    const approvedTone: DeliveryStep['tone'] = fiveFacts.approvedStatus === 'satisfied'
      && fiveFacts.approvedIndependenceKind !== 'simulated_member_independent'
      ? 'positive'
      : fiveFacts.approvedStatus === 'simulated_only' || fiveFacts.approvedStatus === 'invalidated'
        ? 'warning'
        : 'neutral';
    steps.push({
      key: 'review',
      title: t('acceptance.fiveFacts.approved'),
      text: approvedText,
      tone: approvedTone,
    });
  }

  // Fact 4: Merged
  const mergedConfirmed = facts.integrationConfirmed || fiveFacts.mergedStatus === 'satisfied';
  if (request || collaboration?.delivery_required === true || fiveFacts.mergedStatus !== null) {
    const unknown = integration.isError || facts.integrationUnknown;
    const mergedText = request && integration.isPending ? t('common.loading')
      : unknown ? t('acceptance.statusUnknown')
        : mergedConfirmed ? t('acceptance.fiveFacts.statusMerged')
          : fiveFacts.mergedStatus === 'not_applicable' ? t('acceptance.fiveFacts.statusMergeNotRequired')
            : facts.integrationRejected ? t('acceptance.statusIntegrationRejected')
              : fiveFacts.mergedStatus === 'pending' || facts.integrationPrepared
                ? t('acceptance.statusIntegrationPending')
                : t('acceptance.fiveFacts.statusNotMerged');
    const mergedTone: DeliveryStep['tone'] = request && integration.isPending ? 'neutral'
      : unknown ? 'warning'
        : mergedConfirmed ? 'positive'
          : facts.integrationRejected ? 'negative'
            : fiveFacts.mergedStatus === 'pending' || facts.integrationPrepared ? 'warning' : 'neutral';
    steps.push({
      key: 'integration',
      title: t('acceptance.fiveFacts.merged'),
      text: mergedText,
      tone: mergedTone,
    });
  } else {
    steps.push({
      key: 'merged',
      title: t('acceptance.fiveFacts.merged'),
      text: collaboration?.delivery_required === false
        ? t('acceptance.fiveFacts.statusMergeNotRequired')
        : t('acceptance.fiveFacts.statusNotMerged'),
      tone: 'neutral',
    });
  }

  // Fact 5: Released / Delivered (reads live release fields; explicitly warns when merged without release confirmation)
  const releaseStep = formatReleaseStep({
    release: fiveFacts.release,
    mergedConfirmed,
    t,
  });
  steps.push({
    key: 'external',
    title: t('acceptance.fiveFacts.released'),
    ...releaseStep,
  });

  // Business sign-off stays explicitly separate from technical delivery facts.
  steps.push({
    key: 'business',
    title: t('acceptance.businessConfirmation'),
    text: t('acceptance.unconfirmed'),
    tone: 'neutral',
  });

  const closure = formatClosureStep({ facts, fiveFacts, loading: Boolean(loading), failed, t });
  const confirmed = closure.tone === 'positive';
  const Icon = confirmed ? CircleCheckIcon : InfoIcon;
  const releaseHistoryNote = fiveFacts.release.historyCount > 0
    ? (fiveFacts.release.rollbackCount > 0
      ? t('acceptance.fiveFacts.releaseHistoryWithRollbacks', {
        count: fiveFacts.release.historyCount,
        rollbacks: fiveFacts.release.rollbackCount,
      })
      : fiveFacts.release.historyCount === 1
        ? t('acceptance.fiveFacts.releaseHistorySingle')
        : t('acceptance.fiveFacts.releaseHistorySummary', { count: fiveFacts.release.historyCount }))
    : null;

  return (
    <section className="obs-focus task-focus task-focus-delivery" data-testid="task-focus"
      data-tone={confirmed || loading ? 'normal' : 'attention'}>
      <div className="work-detail-section-head">
        <div className="obs-focus-label task-focus-context">
          <Icon size={18} strokeWidth={1.5} aria-hidden="true" />
          {t('acceptance.stepAcceptance')}
        </div>
        {hasDeliveredOutcome(snapshot) ? (
          <Link state={detailState} to={`${projectPath(project)}?tab=acceptance&work=${encodeURIComponent(workId)}`}>
            {t('activity.openOutcome')}
          </Link>
        ) : null}
      </div>
      <h2 className="obs-focus-title" data-testid="delivery-step-acceptance">{closure.text}</h2>
      <DeliverySteps steps={steps} testId="task-delivery" />
      {releaseHistoryNote ? (
        <Notice tone={fiveFacts.release.status === 'rolled_back' ? 'warning' : 'info'} className="task-delivery-release-history">
          <span data-testid="delivery-release-history">{releaseHistoryNote}</span>
        </Notice>
      ) : null}
      {fiveFacts.postDeliveryRisk ? (
        <Notice tone="warning" className="task-delivery-risk-notice">
          <span data-testid="delivery-post-risk">{t('acceptance.fiveFacts.postDeliveryRisk')}</span>
        </Notice>
      ) : null}
    </section>
  );
}
