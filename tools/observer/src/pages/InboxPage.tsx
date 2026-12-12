import { useTranslation } from 'react-i18next';
import { Link, Navigate, useLocation, useNavigate, useSearchParams } from 'react-router';
import { FreshnessBadge } from '../components/FreshnessBadge';
import { Notice } from '../components/display/Notice';
import { ArrowLeftIcon, ArrowRightIcon } from '../components/icons/prototype-icons';
import { ObservationForbidden } from '../components/states';
import { documentTitle, readableNarrative, workLabel } from '../core/observation';
import { connectionLinks } from '../lib/connection-links';
import { referenceNowUnixMs, useDisplayTimeZone } from '../lib/display-clock';
import {
  inboxCalendarDays,
  inboxTaskPath,
  resolveInboxSelection,
  type InboxBasisItem,
  type InboxEntry,
} from '../lib/inbox-model';
import { useInboxModel } from '../lib/inbox-queries';
import { useProjectNavigation } from '../lib/project-navigation';
import { projectPath } from '../lib/project-path';
import './InboxPage.css';

/** Keep old bookmarks useful without creating a second list of today's work. */
export function InboxPage() {
  const location = useLocation();
  const [params] = useSearchParams();
  if (!params.has('detail') && !params.has('item')) {
    return <Navigate replace to={{ pathname: '/workbench', search: location.search, hash: location.hash }} />;
  }
  return <PendingDetail params={params} />;
}

function PendingDetail({ params }: { params: URLSearchParams }) {
  const { t } = useTranslation();
  const location = useLocation();
  const navigate = useNavigate();
  const scope = params.get('scope');
  const { fromProject } = useProjectNavigation(scope);
  const inbox = useInboxModel(scope);
  const { model } = inbox;
  const selected = resolveInboxSelection(model, params);
  const from = location.state?.from;
  const fromWork = typeof from === 'string' && /^\/workbench(?:[?#]|$)/.test(from);
  const back = fromWork ? from : fromProject && scope ? projectPath(scope) : '/workbench';

  function content() {
    if (inbox.forbidden) return <ObservationForbidden />;
    if (inbox.loading) return <p role="status" data-testid="inbox-loading">{t('inbox.page.loading')}</p>;
    if (inbox.projectsError || inbox.allFailed) {
      return <p role="status" data-testid="inbox-failed">{t('inbox.page.failed')}</p>;
    }
    if (inbox.projectUnavailable) return <p role="status" data-testid="inbox-unavailable">{t('inbox.page.unavailable')}</p>;
    if (model.viewerUnknown) return <p role="status" data-testid="inbox-unknown">{t('inbox.page.unknownViewer')}</p>;
    if (!selected) {
      return model.partial
        ? <p role="status" data-testid="inbox-partial">{t('inbox.page.partial')}</p>
        : <p role="status" data-testid="inbox-unavailable">{t('inbox.page.unavailable')}</p>;
    }
    return (
      <>
        <EntryDetail entry={selected} />
        {model.partial ? <p role="status" data-testid="inbox-partial">{t('inbox.page.incomplete')}</p> : null}
        <FreshnessBadge freshness={inbox.freshness} />
      </>
    );
  }

  return (
    <div className="inbox-page" data-testid="page-inbox">
      <Link className="inbox-link" to={back} onClick={(event) => {
        if ((!fromWork && !fromProject) || event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
        event.preventDefault();
        navigate(-1);
      }}>
        <ArrowLeftIcon size={16} strokeWidth={1.5} aria-hidden />
        {t(fromProject ? 'projectViews.return' : 'inbox.page.back')}
      </Link>
      {content()}
    </div>
  );
}

function EntryDetail({ entry }: { entry: InboxEntry }) {
  const { t, i18n } = useTranslation();
  const language = i18n.language;
  const timeZone = useDisplayTimeZone();
  const now = referenceNowUnixMs(entry.clockOffsetUnixMs);
  const age = (timestamp: number | null) => {
    const days = inboxCalendarDays(timestamp, now, timeZone);
    return days == null ? t('inbox.page.ageUnknown') : days === 0
      ? t('inbox.page.ageToday') : t('inbox.page.ageDays', { count: days });
  };
  const name = (raw: string | null | undefined) => {
    const label = documentTitle(raw, null, { language, position: 1 });
    return label.kind === 'named' ? label.text : null;
  };
  const title = (raw: string | null) => {
    const label = workLabel(raw, { language, recordedTitle: true });
    return label.kind === 'named' ? label.text : t('inbox.page.titleMissing');
  };
  const narrative = (value: string | null) => value ? readableNarrative(value, language) : null;
  const description = narrative(entry.description);
  const recipient = name(entry.recipient.displayName);
  const sender = name(entry.fromPerson?.displayName);
  const owner = name(entry.taskOwner?.displayName);
  const project = entry.projectKey;
  const { detailState } = useProjectNavigation(project);
  const returnTo = `/inbox?${new URLSearchParams({ scope: project, detail: entry.key })}`;
  const connectionPath = connectionLinks(project, returnTo).connect;
  const taskPath = entry.taskId && inboxTaskPath(entry.taskId, project, entry.kind === 'review' ? entry.sourceId : null);
  const impact = narrative(entry.impactText) ?? (entry.impactBehindCount != null && entry.impactBehindCount > 0
    ? t('inbox.page.impactBehind', { count: entry.impactBehindCount })
    : t('inbox.page.impactEmpty'));

  function basisText({ fact }: InboxBasisItem) {
    switch (fact.fact) {
      case 'task': return title(fact.title);
      case 'reportAge': return t('inbox.page.basisReportAge', { age: age(fact.atUnixMs) });
      case 'noReport': return t('inbox.page.basisNoReport');
      case 'independentStart': return t('inbox.page.basisIndependent');
      case 'blockedByDependencies': return t('inbox.page.basisBlocked', { count: fact.count });
    }
  }

  return (
    <article className="inbox-focus" data-testid="inbox-focus">
      <header>
        <div className="inbox-meta">
          <span className="inbox-kind">{t(`inbox.page.kind.${entry.kind}`)}</span>
          <span>{title(entry.projectName)}</span>
          <span>{age(entry.sinceUnixMs)}</span>
        </div>
        <h1>{entry.question ? narrative(entry.question) ?? t('inbox.questionMissing') : title(entry.title)}</h1>
        {sender ? <p>{t('inbox.page.handoff', { who: sender })}</p> : null}
        {owner && entry.kind !== 'answer' && entry.kind !== 'assignment'
          ? <p>{t('inbox.page.owner', { who: owner })}</p> : null}
        {description ? <p>{description}</p> : null}
      </header>
      {entry.mine ? (
        <div data-testid="inbox-next">
          <h2>{t(`inbox.page.next.${entry.kind}`)}</h2>
          <p>{t('inbox.page.assistant')}</p>
          <Link className="inbox-link" to={connectionPath}>{t('inbox.page.connection')}</Link>
        </div>
      ) : (
        <div data-testid="inbox-not-mine">
          <Notice>{recipient ? t('inbox.page.notMine', { who: recipient }) : t('inbox.page.notMineUnknown')}</Notice>
        </div>
      )}
      <section data-testid="inbox-impact">
        <h2>{t('inbox.page.impactTitle')}</h2>
        <p>{impact}</p>
      </section>
      <section data-testid="inbox-basis">
        <h2>{t('inbox.page.basisTitle')}</h2>
        {entry.basis.length > 0
          ? <ul>{entry.basis.map((item) => <li key={item.fact.fact}>{basisText(item)}</li>)}</ul>
          : <p>{t('inbox.page.basisEmpty')}</p>}
        {taskPath ? (
          <Link className="inbox-link" data-testid="inbox-task-link" to={taskPath} state={detailState}>
            {t(entry.kind === 'review' ? 'inbox.page.relatedReview' : 'inbox.page.relatedTask')}
            <ArrowRightIcon size={16} strokeWidth={1.5} aria-hidden />
          </Link>
        ) : null}
      </section>
    </article>
  );
}
