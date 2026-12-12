import { useTranslation } from 'react-i18next';
import { Link, useLocation, useSearchParams } from 'react-router';
import { compactTimeText, readableNarrative, workLabel } from '../../core/observation';
import { referenceNowUnixMs, useDisplayTimeZone } from '../../lib/display-clock';
import { useProjectNavigation } from '../../lib/project-navigation';
import { projectPath } from '../../lib/project-path';
import { taskPath } from '../../lib/task-path';
import { EmptyState, Notice, PageHeader, Section } from '../display';
import { ArrowRightIcon, CircleHelpIcon, ClockIcon, FolderIcon, PenIcon } from '../icons/prototype-icons';
import { buildToday, SECTIONS, type Missing, type TodayItem, type TodayProject } from './today';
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
const VISIBLE_ROWS = 4;

function label(text: string | null | undefined, language: string) {
  const title = workLabel(text?.trim(), { language, recordedTitle: true });
  if (title.kind !== 'named') return null;
  return readableNarrative(title.text, language);
}

function MissingItem({ missing }: { missing: Missing }) {
  const { t, i18n } = useTranslation();
  const safe = (value: string | null | undefined) => label(value, i18n.language);
  const names = missing.suppliers.map(safe).filter(Boolean).join(t('common.listSeparator'));
  const provider = safe(missing.providerTitle);
  const what = safe(missing.what);
  if (missing.kind === 'dependency') {
    return <li>
      {provider ?? what ?? t('workbench.today.unknownRequirement')}
      {what && provider && provider !== what ? ' · ' + what : null}
      <span> · {names ? t('workbench.today.supplier', { name: names }) : t('workbench.today.unknownProvider')}</span>
    </li>;
  }
  return <li>
    {what ? what + ' · ' : null}
    {names ? t(missing.kind === 'review' ? 'workbench.today.reviewer' : 'workbench.today.responder', { name: names })
      : t(`workbench.today.waitingFor.${missing.kind}`)}
  </li>;
}

function WorkRow({ item }: { item: TodayItem }) {
  const { t, i18n } = useTranslation();
  const { pathname, search } = useLocation();
  const from = pathname + search;
  const { detailState } = useProjectNavigation(item.project);
  const { language } = i18n;
  const timeZone = useDisplayTimeZone();
  const nowUnixMs = referenceNowUnixMs(item.clockOffset);
  const title = label(item.title, language) ?? t('workbench.home.unnamedTask');
  const owner = label(item.owner, language);
  const nextAction = item.questions.length || item.next === 'available' ? null : label(item.nextAction, language);
  const task = item.taskId ? taskPath(item.project, item.taskId) : null;
  const at = item.reportedAt ?? item.savedAt;
  const time = typeof at === 'number' && at > 0 && at <= nowUnixMs
    ? compactTimeText(at, { language, nowUnixMs, timeZone }) : null;
  const dependencies = item.missing.filter((gap) => gap.kind === 'dependency').length;
  const waiting = item.missing.length > 0;
  return (
    <li className="obs-today-row">
      <div className="obs-today-work">
        <h3>{title}</h3>
        <div className="obs-today-meta">
          <Link to={projectPath(item.project)} state={{ ...detailState, from }}>
            <FolderIcon size={16} strokeWidth={1.5} aria-hidden />
            {item.projectName}
          </Link>
          {owner ? <span>{t('workbench.today.owner', { name: owner })}</span> : null}
          {time && !item.questions.length
            ? <span>{t(item.reportedAt != null ? 'workbench.today.report' : 'workbench.today.saved', { time })}</span>
            : null}
        </div>
      </div>
      <div className="obs-today-detail">
        {item.questions.map((question, index) => {
          const text = label(question.text, language);
          const impact = label(question.impact, language);
          const destination = question.source
            ? '/inbox?' + new URLSearchParams({ scope: item.project, item: question.source, kind: question.kind })
            : task;
          const action = question.kind === 'handoff' && item.next === 'assigned'
            ? t('workbench.today.next.assigned') : text ?? t(`workbench.today.question.${question.kind}`);
          return (
            <div className="obs-today-action" key={question.kind + (question.source ?? index)}>
              <div>
                <div>{action}</div>
                {impact && impact !== text ? <span>{impact}</span> : null}
              </div>
              {destination ? (
                <Link to={destination} state={{ ...detailState, from }} aria-label={[t('workbench.today.open'), title, action].join(' · ')}>
                  {t('workbench.today.open')}<ArrowRightIcon size={16} strokeWidth={1.5} aria-hidden />
                </Link>
              ) : null}
            </div>
          );
        })}
        {!item.questions.length || waiting ? (
          <div className="obs-today-action">
            <div>
              {!item.questions.length && item.next && !waiting ? (
                <div>{t(`workbench.today.next.${item.next}`)}</div>
              ) : null}
              {waiting ? (
                <>
                  {dependencies > 0 ? <span className="obs-today-missing">{dependencies === 1
                    ? t('workbench.today.gap') : t('workbench.today.gaps', { count: dependencies })}</span> : null}
                  <ul className="obs-today-gaps">{item.missing.map((gap) => <MissingItem key={gap.key} missing={gap} />)}</ul>
                </>
              ) : null}
              {nextAction ? <span>{nextAction}</span> : null}
            </div>
            {!item.questions.length && task ? (
              <Link to={task} state={{ ...detailState, from }} aria-label={t('workbench.today.view') + ' · ' + title}>
                {t('workbench.today.view')}<ArrowRightIcon size={16} strokeWidth={1.5} aria-hidden />
              </Link>
            ) : null}
          </div>
        ) : null}
      </div>
    </li>
  );
}

export function WorkbenchFrame({ projects, failed, loading, denied, unknown, scoped, retry }: WorkbenchFrameProps) {
  const { t, i18n } = useTranslation();
  const [params, setParams] = useSearchParams();
  const { sections, partial, stale, missingIdentity } = buildToday(projects);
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
        actions={scoped ? <Link to="/workbench">{t('workbench.today.all')}</Link> : undefined} />
      {state === 'unknown' || state === 'partial' ? (
        <div data-testid={state === 'unknown' ? 'workbench-ordering-unknown' : 'workbench-partial'}>
          <Notice tone={failed || denied || stale || unknown ? 'warning' : 'info'} extra={retry && !loading
            ? <button type="button" className="obs-workbench-action" onClick={retry}>{t('workbench.today.retry')}</button> : null}>
            {[
              denied && t('workbench.today.access'),
              failed && t('workbench.today.someFailed'),
              unknown && t('workbench.today.unknown'),
              stale && t('workbench.today.stale'),
              missingIdentity && t('workbench.today.identity'),
              loading && t('workbench.today.checking'),
              !loading && !stale && !missingIdentity && partial && t('workbench.today.partial'),
            ].filter(Boolean).join(' ')}
          </Notice>
        </div>
      ) : null}
      {state === 'empty' ? <EmptyState title={t('workbench.today.empty')} /> : null}
      {SECTIONS.map((section) => {
        const rows = sections[section];
        if (!rows.length) return null;
        const Icon = GROUP_ICONS[section];
        const expanded = params.getAll('more').includes(section);
        return (
          <Section key={section} className={`obs-today-group obs-today-${section}`} title={
            <><Icon size={18} strokeWidth={1.5} aria-hidden />{t(`workbench.today.group.${section}`)}</>
          }>
            <ul className="obs-today-list">
              {rows.slice(0, expanded ? undefined : VISIBLE_ROWS).map((row) => <WorkRow key={row.key} item={row} />)}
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
          </Section>
        );
      })}
    </div>
  );
}
