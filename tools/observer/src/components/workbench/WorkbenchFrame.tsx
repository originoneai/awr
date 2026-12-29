import { useTranslation } from 'react-i18next';
import { Link, useLocation, useSearchParams } from 'react-router';
import { compactTimeText, readableNarrative, workLabel } from '../../core/observation';
import { referenceNowUnixMs, useDisplayTimeZone } from '../../lib/display-clock';
import { useProjectNavigation } from '../../lib/project-navigation';
import { projectPath } from '../../lib/project-path';
import { taskPath } from '../../lib/task-path';
import { EmptyState, Notice, PageHeader } from '../display';
import { ArrowRightIcon, CircleHelpIcon, ClockIcon, FolderIcon, PenIcon } from '../icons/prototype-icons';
import {
  buildToday,
  SECTIONS,
  type Missing,
  type TodayItem,
  type TodayProject,
  type TopPriorityReason,
} from './today';
import './workbench.css';

export type WorkbenchFrameState = 'data' | 'empty' | 'partial' | 'unknown';

interface WorkbenchFrameProps {
  projects: TodayProject[];
  loading?: boolean;
  failed?: boolean;
  denied?: boolean;
  unknown?: boolean;
  scoped?: boolean;
  retry?: () => void;
}

const GROUP_ICONS = { decide: CircleHelpIcon, continue: PenIcon, waiting: ClockIcon };
const PRIORITY_ICONS: Record<TopPriorityReason, typeof CircleHelpIcon> = {
  urgent_decision: CircleHelpIcon,
  recovery: ClockIcon,
  resume: PenIcon,
  returned: PenIcon,
};
const VISIBLE_ROWS = 4;

function label(text: string | null | undefined, language: string) {
  const title = workLabel(text?.trim(), { language, recordedTitle: true });
  if (title.kind !== 'named') return null;
  return readableNarrative(title.text, language);
}

function WaitAge({ since, now }: { since?: number | null; now: number }) {
  const { t } = useTranslation();
  if (!since || since < 0 || !Number.isFinite(now)) return null;
  const days = Math.floor((now - since) / 86_400_000);
  return days > 0 ? <span className="obs-today-age">{t('plan.detail.focus.days', { count: days })}</span> : null;
}

function MissingItem({ missing, now }: { missing: Missing; now: number }) {
  const { t, i18n } = useTranslation();
  const safe = (value: string | null | undefined) => label(value, i18n.language);
  const names = missing.suppliers.map(safe).filter(Boolean).join(t('common.listSeparator'));
  const provider = safe(missing.providerTitle);
  const what = safe(missing.what);
  const age = <WaitAge since={missing.since} now={now} />;
  if (missing.kind === 'dependency') {
    return <li>
      {provider ?? what ?? t('workbench.today.unknownRequirement')}
      {what && provider && provider !== what ? ' · ' + what : null}
      <span> · {names ? t('workbench.today.supplier', { name: names }) : t('workbench.today.unknownProvider')}</span>{age}
      <span className="obs-today-notify" data-testid="obs-today-wait-notify">{' · '}{t('workbench.today.notify.dependency')}</span>
    </li>;
  }
  return <li>
    {what ? what + ' · ' : null}
    <span>{names ? t(missing.kind === 'review' ? 'workbench.today.reviewer' : 'workbench.today.responder', { name: names })
      : t(`workbench.today.waitingFor.${missing.kind}`)}</span>{age}
    <span className="obs-today-notify" data-testid="obs-today-wait-notify">{' · '}{t(`workbench.today.notify.${missing.kind}`)}</span>
  </li>;
}

function ProjectLink({ project, name }: { project: string; name: string }) {
  const { pathname, search } = useLocation();
  const { detailState } = useProjectNavigation(project);
  return (
    <Link className="obs-today-project" to={projectPath(project)} state={{ ...detailState, from: pathname + search }}>
      <FolderIcon size={16} strokeWidth={1.5} aria-hidden />{name}
    </Link>
  );
}

function WorkRow({ item, showProject }: { item: TodayItem; showProject: boolean }) {
  const { t, i18n } = useTranslation();
  const { pathname, search } = useLocation();
  const from = pathname + search;
  const { detailState } = useProjectNavigation(item.project);
  const { language } = i18n;
  const timeZone = useDisplayTimeZone();
  const nowUnixMs = referenceNowUnixMs(item.clockOffset);
  const title = label(item.title, language) ?? t('workbench.home.unnamedTask');
  const owner = label(item.owner, language);
  const nextAction = item.questions.length || item.attention || item.next === 'available' ? null : label(item.nextAction, language);
  const task = item.taskId ? taskPath(item.project, item.taskId) : null;
  const at = item.reportedAt ?? item.savedAt;
  const time = typeof at === 'number' && at > 0 && at <= nowUnixMs
    ? compactTimeText(at, { language, nowUnixMs, timeZone }) : null;
  const dependencies = item.missing.filter((gap) => gap.kind === 'dependency').length;
  const waiting = item.missing.length > 0;
  const questions = item.questions.map((question) => ({
    ...question, text: label(question.text, language), impact: label(question.impact, language),
  }));
  const hasQuestion = questions.some((question) => question.text && question.text !== title);
  const single = questions.length === 1 && !hasQuestion ? questions[0] : null;
  const action = single?.kind === 'handoff' && item.next === 'assigned'
    ? t('workbench.today.next.assigned') : single ? t(`workbench.today.question.${single.kind}`) : null;
  const destination = (question: typeof single) => question?.source
    ? '/inbox?' + new URLSearchParams({ scope: item.project, item: question.source, kind: question.kind }) : task;
  function headline(text: string, to: string | null, context: string) {
    return (
      <h3 className="obs-today-action">
        {to ? <Link to={to} state={{ ...detailState, from }} aria-label={context}>
          {text}<ArrowRightIcon size={16} strokeWidth={1.5} aria-hidden />
        </Link> : text}
      </h3>
    );
  }
  return (
    <li className="obs-today-row">
      <div className="obs-today-work">
        {questions.length && !single ? questions.map((question, index) => {
          const text = question.text ?? t(`workbench.today.question.${question.kind}`);
          return (
            <div className="obs-today-question" key={question.kind + (question.source ?? index)}>
              <div className="obs-today-prompt">
                {headline(text, destination(question), [title, text].join(' · '))}
                <WaitAge since={question.since} now={nowUnixMs} />
              </div>
              {question.impact && question.impact !== text ? <div className="obs-today-note">{question.impact}</div> : null}
            </div>
          );
        }) : headline(title, destination(single), action ? title + ' · ' + action : t('workbench.today.view') + ' · ' + title)}
        <div className="obs-today-meta">
          {showProject ? <ProjectLink project={item.project} name={item.projectName} /> : null}
          {owner ? <span>{t('workbench.today.owner', { name: owner })}</span> : null}
          {time && !questions.length
            ? <span>{t(item.reportedAt != null ? 'workbench.today.report' : 'workbench.today.saved', { time })}</span>
            : null}
        </div>
      </div>
      <div className="obs-today-detail">
        {questions.length && !single ? <div>{title}</div> : null}
        {action ? <div>{action}<WaitAge since={single?.since} now={nowUnixMs} /></div> : null}
        {single?.impact && single.impact !== title ? <div className="obs-today-note">{single.impact}</div> : null}
        {item.attention ? <div>{t(`followUp.${item.attention}`)}</div> : null}
        {!questions.length && (!item.attention || item.attention === 'dependency_ready') && item.next && !waiting ? <div>{t(`workbench.today.next.${item.next}`)}</div> : null}
        {dependencies > 1 ? <span>{t('workbench.today.gaps', { count: dependencies })}</span> : null}
        {waiting ? <ul className="obs-today-gaps">
          {item.missing.map((gap) => <MissingItem key={gap.key} missing={gap} now={nowUnixMs} />)}
        </ul> : null}
        {nextAction && nextAction !== title ? <span className="obs-today-note">{nextAction}</span> : null}
      </div>
    </li>
  );
}

export function WorkbenchFrame({ projects, failed, loading, denied, unknown, scoped, retry }: WorkbenchFrameProps) {
  const { t, i18n } = useTranslation();
  const [params, setParams] = useSearchParams();
  const { sections, topPriority, partial, stale, hasStaleRows, missingIdentity } = buildToday(projects);
  const empty = SECTIONS.every((section) => !sections[section].length);
  const state: WorkbenchFrameState = unknown || stale ? 'unknown'
    : failed || denied || loading || partial || missingIdentity ? 'partial' : empty ? 'empty' : 'data';
  const first = projects[0]?.read;
  const person = first?.input.options.views?.me?.personId;
  const members = first?.input.members;
  const name = projects.length === 1 && person && members?.coverage !== 'unread'
    ? label(members?.items.find((member) => member.personId === person)?.displayName, i18n.language) : null;
  const timeZone = useDisplayTimeZone();
  const now = first ? referenceNowUnixMs(first.input.options.nowUnixMs - first.read_at_unix_ms) : null;
  const day = now && Number.isFinite(now) ? new Intl.DateTimeFormat('en-US', {
    timeZone, day: 'numeric', month: i18n.language.startsWith('zh') ? 'numeric' : 'long',
  }).formatToParts(now) : [];
  const subtitle = day.length ? t(name ? 'workbench.home.periodMe' : 'workbench.home.periodMeUnnamed', {
    name, month: day.find((part) => part.type === 'month')?.value, day: day.find((part) => part.type === 'day')?.value,
  }) : undefined;
  return (
    <div className="obs-workbench obs-today" data-testid="workbench-frame" data-state={state}>
      <PageHeader title={t('workbench.home.headingMe')} subtitle={subtitle}
        actions={projects.length === 1 && !empty ? (
          <div className="obs-today-scope">
            <ProjectLink project={projects[0].read.project} name={projects[0].name} />
            {scoped ? <Link to="/workbench">{t('workbench.today.all')}</Link> : null}
          </div>
        ) : scoped ? <Link to="/workbench">{t('workbench.today.all')}</Link> : undefined} />
      {state === 'unknown' || state === 'partial' ? (
        <div data-testid={state === 'unknown' ? 'workbench-ordering-unknown' : 'workbench-partial'}>
          <Notice tone={failed || denied || stale || unknown ? 'warning' : 'info'} extra={retry && !loading
            ? <button type="button" className="obs-workbench-action" onClick={retry}>{t('workbench.today.retry')}</button> : null}>
            {[
              denied && t('workbench.today.access'),
              failed && t('workbench.today.someFailed'),
              (unknown || (stale && !hasStaleRows)) && t('workbench.today.unknown'),
              hasStaleRows && t('workbench.today.stale'),
              missingIdentity && t('workbench.today.identity'),
              loading && t('workbench.today.checking'),
              !loading && !stale && !missingIdentity && partial && t('workbench.today.partial'),
            ].filter(Boolean).join(' ')}
          </Notice>
        </div>
      ) : null}
      {state === 'empty' ? <EmptyState title={t('workbench.today.empty')} /> : null}
      {!empty ? <div className="obs-today-panel">
        {topPriority ? (() => {
          const HeroIcon = PRIORITY_ICONS[topPriority.reason];
          return (
            <section
              className="obs-today-group obs-today-hero"
              data-testid="workbench-top-priority"
              data-priority-reason={topPriority.reason}
            >
              <div className="obs-today-hero-head">
                <h2 className="obs-section-title">
                  <HeroIcon size={18} strokeWidth={1.5} aria-hidden />
                  {t('workbench.today.topPriority.heading')}
                </h2>
                <span className="obs-today-hero-badge" data-testid="workbench-top-priority-reason">
                  {t(`workbench.today.topPriority.reasons.${topPriority.reason}`)}
                </span>
              </div>
              <ul className="obs-today-list">
                <WorkRow item={topPriority.item} showProject={projects.length !== 1} />
              </ul>
            </section>
          );
        })() : null}
        {SECTIONS.map((section) => {
          const rows = topPriority && topPriority.section === section
            ? sections[section].filter((row) => row.key !== topPriority.item.key)
            : sections[section];
          if (!rows.length) return null;
          const Icon = GROUP_ICONS[section];
          const expanded = params.getAll('more').includes(section);
          return (
            <section key={section} className={`obs-today-group obs-today-${section}`}>
              <h2 className="obs-section-title"><Icon size={18} strokeWidth={1.5} aria-hidden />{t(`workbench.today.group.${section}`)}</h2>
              <ul className="obs-today-list">
                {rows.slice(0, expanded ? undefined : VISIBLE_ROWS).map((row) => <WorkRow key={row.key} item={row} showProject={projects.length !== 1} />)}
              </ul>
              {rows.length > VISIBLE_ROWS ? (
                <button className="obs-today-more" type="button" aria-expanded={expanded}
                  onClick={() => {
                    const next = new URLSearchParams(params);
                    if (expanded) next.delete('more', section);
                    else next.append('more', section);
                    setParams(next, { replace: true, preventScrollReset: true });
                  }}>
                  {expanded ? t('workbench.today.less') : t('workbench.today.more', { count: rows.length - VISIBLE_ROWS })}
                </button>
              ) : null}
            </section>
          );
        })}
      </div> : null}
    </div>
  );
}
