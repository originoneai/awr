import { useQuery } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router';
import { deriveDeliveryFacts } from '../lib/delivery';
import { outcomeQueryOptions } from '../lib/outcome';
import { useProjectNavigation } from '../lib/project-navigation';
import { projectPath } from '../lib/project-path';
import { useRevocation } from '../lib/revocation';
import type { WorkSnapshotData } from '../lib/types';
import { CircleCheckIcon, InfoIcon } from './icons/prototype-icons';
import { DeliverySteps, type DeliveryStep } from './DeliverySteps';
import { hasDeliveredOutcome } from './projects/project-acceptance-model';

/** Read only the current result here, even when the records tab points at an earlier round. */
export function TaskDeliverySummary({ project, workId, snapshot }: {
  project: string;
  workId: string;
  snapshot: WorkSnapshotData;
}) {
  const { t } = useTranslation();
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
  const facts = deriveDeliveryFacts({
    snapshot,
    currentReview: review.isSuccess ? review.data.result.data : undefined,
    integration: integration.isSuccess ? integration.data.result.data : undefined,
    completion: completion.isSuccess ? completion.data.result.data : undefined,
    delivery: delivery.isSuccess ? delivery.data.result.data : undefined,
  });
  const loading = delivery.isPending || (round && review.isPending)
    || (request && integration.isPending) || (receipt && completion.isPending);
  const failed = delivery.isError || review.isError || integration.isError || completion.isError || facts.completionBindingMissing;
  const method = facts.simulatedReview ? t('acceptance.simulatedReview')
    : facts.humanIndependentReview ? t('acceptance.humanIndependentReview') : null;
  const steps: DeliveryStep[] = [];
  if (round) {
    steps.push({
      key: 'review', title: t('acceptance.stepReview'),
      text: review.isPending ? t('common.loading') : review.isError ? t('acceptance.statusUnknown')
        : facts.reviewApproved ? (method ? t('projectAcceptance.reviewBy', { method }) : t('acceptance.statusApproved'))
          : facts.reviewState === 'open' ? t('acceptance.statusReviewPending')
            : facts.reviewState === 'rejected' ? t('outcomeReviews.states.rejected') : t('acceptance.unconfirmed'),
      tone: facts.reviewApproved ? 'positive' : review.isPending ? 'neutral' : 'warning',
    });
    if (facts.reviewApproved) {
      steps.push({
        key: 'human', title: t('plan.detail.humanApproval'),
        text: facts.humanApproval === null ? t('acceptance.unconfirmed')
          : facts.humanApproval ? t('acceptance.statusRecorded') : t('acceptance.statusNoRecord'),
        tone: facts.humanApproval ? 'positive' : 'neutral',
      });
    }
  }
  if (request || collaboration?.delivery_required === true) {
    const unknown = integration.isError || facts.integrationUnknown;
    steps.push({
      key: 'integration', title: t('acceptance.stepIntegration'),
      text: request && integration.isPending ? t('common.loading')
        : unknown ? t('acceptance.statusUnknown')
          : facts.integrationConfirmed ? t('acceptance.statusIntegrated')
            : facts.integrationRejected ? t('acceptance.statusIntegrationRejected')
              : t(facts.integrationPrepared ? 'acceptance.statusIntegrationPending' : 'acceptance.statusIntegrationNotPrepared'),
      tone: request && integration.isPending ? 'neutral' : unknown ? 'warning'
        : facts.integrationConfirmed ? 'positive' : facts.integrationRejected ? 'negative'
          : facts.integrationPrepared ? 'warning' : 'neutral',
    });
  }
  const conclusion = facts.completionConflict ? t('acceptance.statusConflict')
    : loading ? t('common.loading') : failed ? t('acceptance.statusUnknown')
      : facts.completionConfirmed ? t('acceptance.statusCompleted')
        : facts.deliveryComplete || facts.completionKnown ? t('acceptance.statusCompletionUnconfirmed') : t('acceptance.noCompletionReceipt');
  const confirmed = !loading && !failed && !facts.completionConflict && facts.completionConfirmed;
  const Icon = confirmed ? CircleCheckIcon : InfoIcon;
  steps.push({
    key: 'business', title: t('acceptance.businessConfirmation'), text: t('acceptance.unconfirmed'), tone: 'neutral',
  }, {
    key: 'external', title: t('acceptance.externalDelivery'), text: t('acceptance.unconfirmed'), tone: 'neutral',
  });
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
      <h2 className="obs-focus-title" data-testid="delivery-step-acceptance">{conclusion}</h2>
      <DeliverySteps steps={steps} testId="task-delivery" />
    </section>
  );
}
