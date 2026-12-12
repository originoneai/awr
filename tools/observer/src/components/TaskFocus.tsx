import { useTranslation } from 'react-i18next';
import { readableNarrative, readsAsName } from '../core/observation';
import { followUp } from '../core/overview/execution';
import type { DerivedTaskStatus, DerivedWait, OverviewInput } from '../core/overview';
import type { WorkSnapshotData } from '../lib/types';
import { CircleHelpIcon, ClockIcon, InfoIcon } from './icons/prototype-icons';

export interface TaskFocusFacts {
  status: DerivedTaskStatus;
  waits: DerivedWait[];
  unavailable: boolean;
  loading: boolean;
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
  const { status, unavailable } = facts;
  const me = input?.options.views?.me;
  const viewer = me?.projectId === project ? me.personId : null;
  const clean = (text?: string | null) => typeof text === 'string' && text.trim()
    ? readableNarrative(text.trim(), i18n.language) : null;

  const source = input?.tasks.coverage !== 'unread' ? input?.tasks.items.find((task) => task.id === snapshot.work_id) : null;
  const closed = [source?.runtimeState, source?.definitionState, snapshot.definition_state,
    snapshot.runtime?.state, snapshot.observation?.runtime?.state].some((value) =>
    ['cancelled', 'canceled', 'archived', 'retired', 'completed', 'done', 'verified'].includes(value ?? ''));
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
    const party = wait.externalParty && readsAsName(wait.externalParty) ? wait.externalParty : null;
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
  const returned = status === 'returned';
  const attention = closed || unavailable ? null : followUp(snapshot.observation?.execution_health);
  const label = unavailable || closed ? t('plan.detail.focus.unavailable')
    : attention && !primary && !returned ? t(`followUp.${attention}`)
    : status === 'unknown' ? t('plan.detail.focus.unknown')
    : status === 'claimed' ? t('plan.detail.focus.unverified')
    : status === 'stalled' ? t('plan.detail.focus.stalled')
      : t(`display.taskStatus.${status}.label`);
  const Icon = primary?.wait.kind === 'decision' ? CircleHelpIcon : primary ? ClockIcon : InfoIcon;

  return (
    <section className="obs-focus task-focus" data-testid="task-focus"
      data-tone={primary?.mine ? 'personal' : returned || unavailable || attention ? 'attention' : 'normal'}>
      <div className="obs-focus-label task-focus-context">
        <Icon size={18} strokeWidth={1.5} aria-hidden="true" />
        <span>{primary?.title ? primary.label : returned && primary ? label : t('plan.detail.focus.now')}</span>
        {returned && primary?.title ? <span>{label}</span> : null}
        {primary?.wait.durationDays != null && primary.wait.durationDays > 0
          ? <span className="task-focus-age">{t('plan.detail.focus.days', { count: primary.wait.durationDays })}</span> : null}
      </div>
      <h2 className="obs-focus-title">{primary?.title ?? primary?.label ?? label}</h2>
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
