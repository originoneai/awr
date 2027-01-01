import { useQuery } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { readsAsName } from '../core/observation';
import { readableReviewReason, readableWaitText } from '../core/observation/readable';
import { blockingReturnSummary, currentReview } from '../core/observation/review';
import { waitPartyLabel } from '../core/observation/wait-party';
import { followUp } from '../core/overview/execution';
import { latestCurrentReview } from '../core/overview/review';
import type { DerivedTaskStatus, DerivedWait, OverviewInput } from '../core/overview';
import { asArray, asObject } from '../lib/json';
import { outcomeQueryOptions } from '../lib/outcome';
import { useRevocation } from '../lib/revocation';
import type { WorkSnapshotData } from '../lib/types';
import { TaskStatusTag } from './display/StatusTag';
import { CircleHelpIcon, ClockIcon, InfoIcon } from './icons/prototype-icons';

export interface TaskFocusFacts {
  status: DerivedTaskStatus;
  awaitingProgress: boolean;
  unstarted?: boolean;
  previousDependency?: boolean;
  reviewDecisionAtUnixMs?: number | null;
  reviewed?: {
    state: 'approved' | 'rejected';
    simulated: boolean;
    next?: 'approvalAndMerge' | 'approval' | 'merge' | 'confirmMerge' | 'delivery' | 'completion';
  } | null;
  integrationRejection?: string | null;
  waits: DerivedWait[];
  unavailable: boolean;
  loading: boolean;
}

/** Use only the decision and open restrictions from the current return. */
export function extractBlockingReturnReason(
  reviewPayload: unknown,
  snapshot: WorkSnapshotData,
  language: string,
  roundId = snapshot.observation?.collaboration?.review?.id ?? null,
): string | null {
  const review = asObject(asObject(reviewPayload)?.review);
  if (!review || review.state !== 'rejected' || !currentReview(review, snapshot, roundId)) return null;
  const decisions = asArray(review.decisions);
  const decision = decisions.length === 1 ? asObject(decisions[0]) : null;
  if (decision?.decision !== 'reject') return null;
  return blockingReturnSummary(review, language) ?? readableReviewReason(decision.reason, language);
}

function currentWait(wait: DerivedWait, input: OverviewInput, snapshot: WorkSnapshotData) {
  if (wait.kind === 'review') {
    const review = snapshot.observation?.collaboration?.review;
    return !review || (review.current_candidate !== false && review.state === 'open' && review.id === wait.sourceId);
  }
  if (wait.kind !== 'decision') return true;
  const records = input.decisions.coverage !== 'unread' && wait.sourceId
    ? input.decisions.items.filter((item) => item.id === wait.sourceId && item.taskId === wait.task.id) : [];
  const decision = records.length === 1 ? records[0] : null;
  return decision?.current === true && decision.state === 'open' ? decision : false;
}

export function TaskFocus({ facts, input, snapshot, project }: {
  facts: TaskFocusFacts;
  input?: OverviewInput;
  snapshot: WorkSnapshotData;
  project: string;
}) {
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const { status, unavailable } = facts;
  const me = input?.options.views?.me;
  const viewer = me?.projectId === project ? me.personId : null;
  const clean = (text?: string | null) => typeof text === 'string' && text.trim()
    ? readableWaitText(text.trim(), i18n.language) : null;

  const source = input?.tasks.coverage !== 'unread' ? input?.tasks.items.find((task) => task.id === snapshot.work_id) : null;
  const closed = [source?.runtimeState, source?.definitionState, snapshot.definition_state,
    snapshot.runtime?.state, snapshot.observation?.runtime?.state].some((value) =>
    ['cancelled', 'canceled', 'archived', 'retired', 'completed', 'done', 'verified'].includes(value ?? ''));
  const returned = status === 'returned';
  const latest = input?.reviewRounds && snapshot.work_id ? latestCurrentReview(input.reviewRounds, snapshot.work_id) : null;
  const returnedRoundId = snapshot.observation?.collaboration?.review?.id
    ?? (latest?.state === 'rejected' ? latest.id : null);
  const returnReviewQuery = useQuery({
    ...outcomeQueryOptions(
      project,
      'review.inspect',
      { work_id: snapshot.work_id ?? '', review_round_id: returnedRoundId ?? '' },
      revoked,
      Boolean(returned && !closed && !unavailable && snapshot.work_id && returnedRoundId),
    ),
    retry: false,
  });
  const returnReason = returned && !closed && !unavailable && !revoked && returnReviewQuery.isSuccess
    ? extractBlockingReturnReason(returnReviewQuery.data.result.data, snapshot, i18n.language, returnedRoundId)
    : null;
  const items = facts.waits.flatMap((wait) => {
    if (closed || !input || unavailable || wait.task.id !== snapshot.work_id || wait.task.projectId !== project) return [];
    const record = currentWait(wait, input, snapshot);
    if (!record) return [];
    const mine = (wait.kind === 'decision' || wait.kind === 'review') && Boolean(viewer)
      && !wait.waitingOnUnknown && wait.waitingOn.some((person) => person.id === viewer);
    const names = wait.waitingOn.map(({ id, displayName }) =>
      displayName && displayName !== id && readsAsName(displayName) ? displayName : null);
    const who = !wait.waitingOnUnknown && names.every(Boolean) ? names.join(t('common.listSeparator')) : '';
    const what = clean(wait.what);
    const party = waitPartyLabel(wait.externalParty);
    const label = wait.kind === 'decision'
      ? mine ? t('plan.detail.focus.mine') : who ? t('plan.detail.focus.answerBy', { who }) : t('plan.detail.focus.decision')
      : wait.kind === 'review'
        ? mine ? t('plan.detail.waitingForYourReview') : who ? t('plan.detail.focus.reviewBy', { who }) : t('plan.detail.focus.review')
        : wait.kind === 'external'
          ? party ? t('plan.detail.focus.externalBy', { who: party }) : t('plan.detail.focus.external')
          : who ? t('plan.detail.focus.dependencyBy', { who }) : t('plan.detail.focus.dependency');
    const provider = wait.providerTask;
    const title = what ?? (wait.kind === 'dependency' && provider?.projectId === project && provider.title !== provider.id
      ? clean(provider.title) : null);
    const impact = typeof record === 'object' ? clean(record.impact) : null;
    return [{ wait, mine, label, title, impact }];
  }).sort((a, b) => Number(b.mine) - Number(a.mine));
  const primary = items[0];
  const attention = closed || unavailable ? null : followUp(snapshot.observation?.execution_health);
  const pickedUp = facts.awaitingProgress && !unavailable && !closed && !primary && status === 'unknown';
  const responsibility = snapshot.observation?.responsibility;
  const pending = asObject(responsibility?.pending);
  const name = typeof responsibility?.pending_name === 'string' ? responsibility.pending_name.trim() : '';
  const awaiting = status === 'ready' && facts.unstarted && responsibility?.current_executor === null
    && (responsibility.relation === 'assigned_to_me' || responsibility.relation === 'assigned_to_other')
    && pending?.kind === 'no_acceptor' && pending.detail === 'awaiting_task_assignment_acceptance'
    && typeof pending.person_id === 'string'
    && pending.person_id.trim() !== '' && name !== pending.person_id && readsAsName(name);
  const rejection = closed || unavailable ? null : facts.integrationRejection;
  const reviewed = closed || unavailable || rejection || returned || primary || attention
    || facts.reviewed?.state !== 'approved' ? null : facts.reviewed;
  const previousDependency = facts.previousDependency && !unavailable && !closed && !primary && !attention
    && !reviewed && !rejection && status === 'unknown';
  const label = unavailable || closed ? t('plan.detail.focus.unavailable')
    : rejection ? rejection
    : attention && !primary && !returned ? t(`followUp.${attention}`)
    : reviewed ? t(reviewed.simulated ? 'plan.detail.focus.simulatedReviewPassed' : 'plan.detail.focus.reviewPassed')
    : awaiting ? t('plan.detail.focus.awaitingPickup', { who: name })
    : pickedUp ? t('display.pickup.meaning')
    : previousDependency ? t('plan.detail.focus.attemptEnded')
    : status === 'unknown' ? t('plan.detail.focus.unknown')
    : status === 'claimed' ? t('plan.detail.focus.unverified')
    : status === 'stalled' ? t('plan.detail.focus.stalled')
      : t(`display.taskStatus.${status}.label`);
  // Keep longer explanations intact below the status, including any conditions at the end.
  const hoistedReturnHeadline = returnReason && !primary?.title
    && !/[\r\n]/.test(returnReason) && Array.from(returnReason).length <= 80
    ? t('plan.detail.focus.returnedWithReason', { reason: returnReason })
    : null;
  const Icon = primary?.wait.kind === 'decision' ? CircleHelpIcon : primary ? ClockIcon : InfoIcon;

  return (
    <section className="obs-focus task-focus" data-testid="task-focus"
      data-tone={primary?.mine ? 'personal' : returned || rejection || unavailable || attention ? 'attention' : 'normal'}>
      <div className="obs-focus-label task-focus-context">
        <Icon size={18} strokeWidth={1.5} aria-hidden="true" />
        <span>
          {primary?.title
            ? primary.label
            : hoistedReturnHeadline
              ? t('plan.detail.focus.returnReasonContext')
              : returned && primary
                ? label
                : t('plan.detail.focus.now')}
        </span>
        {pickedUp ? <TaskStatusTag status={status} label={t('display.pickup.label')} meaning={label} /> : null}
        {returned && facts.reviewed?.simulated ? <span>{t('acceptance.simulatedReview')}</span> : null}
        {returned && primary?.title ? <span>{label}</span> : null}
        {primary?.wait.durationDays != null && primary.wait.durationDays > 0
          ? <span className="task-focus-age">{t('plan.detail.focus.days', { count: primary.wait.durationDays })}</span> : null}
      </div>
      <h2
        className="obs-focus-title"
        data-testid={hoistedReturnHeadline ? 'task-focus-return-reason' : undefined}
      >
        {primary?.title ?? hoistedReturnHeadline ?? primary?.label ?? label}
      </h2>
      {previousDependency ? <p className="task-focus-instruction">{t('plan.detail.focus.checkDependency')}</p> : null}
      {reviewed?.next ? <p className="task-focus-instruction">{t(`plan.detail.focus.afterReview.${reviewed.next}`)}</p> : null}
      {returnReason && !hoistedReturnHeadline ? (
        <p className="task-focus-instruction" data-testid="task-focus-return-reason">{returnReason}</p>
      ) : null}
      {primary && rejection ? <p className="task-focus-instruction">{rejection}</p> : null}
      {attention && (primary || returned) ? <p className="task-focus-instruction">{t(`followUp.${attention}`)}</p> : null}
      {primary?.impact ? <p>{primary.impact}</p> : null}
      {items.length > 1 ? (
        <ul>{items.slice(1).map(({ label, title, impact, wait }, index) => (
          <li key={wait.kind + index}><strong>{label}</strong> {title} {impact}</li>
        ))}</ul>
      ) : null}
      {primary?.mine ? (
        <p className="task-focus-instruction">{t(primary.wait.kind === 'review'
          ? 'plan.detail.focus.reviewInChat' : 'plan.detail.focus.answerInChat')}</p>
      ) : null}
    </section>
  );
}
