import { useInfiniteQuery, useQuery } from '@tanstack/react-query';
import { Button, Drawer, Input } from 'antd';
import { useMemo, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useNavigate, useSearchParams } from 'react-router';

import { AdminProject } from './AdminProject';
import { DataTable, type DataTableRow } from '../components/display/DataTable';
import { Notice } from '../components/display/Notice';
import { PageHeader } from '../components/display/PageHeader';
import { SegmentedControl } from '../components/display/SegmentedControl';
import { Section } from '../components/display/Section';
import { ObservationForbidden } from '../components/states';
import {
  absoluteTimeText,
  compactTimeText,
  describeUnknown,
  foldOperations,
  operationWord,
  statusWord,
  workLabel,
  type OperationEvent,
} from '../core/observation';
import { readsAsName } from '../core/observation/owner';
import {
  ACTIVITY_CATEGORIES,
  activityCategoryOf,
  type ActivityCategory,
} from '../i18n/activity-categories';
import { activityListQueryOptions, type ActivityKind } from '../lib/activity';
import { isAuthError } from '../lib/api';
import { readClockOffsetUnixMs, referenceNowUnixMs, useDisplayTimeZone } from '../lib/display-clock';
import { overviewModelQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { taskPath } from '../lib/task-path';
import { craftTokens } from '../theme';
import './ActivityPage.css';

type ActivityFilter = ActivityCategory | 'all';

interface ResolvedTask {
  title: string;
  href: string;
}

function kindOf(value: string | null): ActivityKind {
  return value === 'requests' ? 'requests' : 'development';
}

function categoryOf(value: string | null): ActivityFilter {
  return (ACTIVITY_CATEGORIES as readonly string[]).includes(value ?? '') ? value as ActivityCategory : 'all';
}

function limitOf(value: string | null) {
  if (!value || !/^[1-9]\d*$/.test(value)) return 50;
  const parsed = Number(value);
  return Number.isSafeInteger(parsed) ? Math.min(parsed, 100) : 50;
}

function StateMessage({ children, testId }: { children: ReactNode; testId: string }) {
  return <div className="activity-state" data-testid={testId}>{children}</div>;
}

export function ActivityPage() {
  return <AdminProject permission="can_read_project_audit">
    {(project, name) => <ProjectAudit key={project} project={project} name={name} />}
  </AdminProject>;
}

function ProjectAudit({ project, name }: { project: string; name: string }) {
  const { t, i18n } = useTranslation();
  const language = i18n.language;
  const navigate = useNavigate();
  const { revoked } = useRevocation();
  const [searchParams, setSearchParams] = useSearchParams();
  const [person, setPerson] = useState('');
  const [date, setDate] = useState('');
  const timeZone = useDisplayTimeZone();
  const day = useMemo(() => new Intl.DateTimeFormat('sv-SE', {
    year: 'numeric', month: '2-digit', day: '2-digit', timeZone,
  }), [timeZone]);
  const kind = kindOf(searchParams.get('kind'));
  const category = categoryOf(searchParams.get('category'));
  const limit = limitOf(searchParams.get('limit'));
  const activity = useInfiniteQuery({
    ...activityListQueryOptions(project, kind, {
      workId: searchParams.get('work') ?? undefined,
      actorId: searchParams.get('actor') ?? undefined,
      limit,
    }, revoked),
    gcTime: 0,
  });
  // This existing composed read supplies task titles and registered member names. No new bridge route.
  const context = useQuery({
    ...overviewModelQueryOptions(project || null, revoked),
    enabled: Boolean(project) && !revoked,
  });

  const folded = useMemo(() => foldOperations(
    (activity.data?.pages ?? []).flatMap((page) => page.data.items),
    { language, gapThresholdMs: 30 * 60 * 1000 },
  ), [activity.data, language]);
  const searchName = person.trim().toLocaleLowerCase();
  const events = folded.uniqueEvents.filter((item) =>
    (category === 'all' || activityCategoryOf(item.action) === category)
    && (!searchName || actorText(item).toLocaleLowerCase().includes(searchName))
    && (!date || (Number.isFinite(item.created_at_unix_ms) && day.format(item.created_at_unix_ms) === date)));
  const firstPage = activity.data?.pages[0]?.data;
  const contextData = context.data?.project === project ? context.data : undefined;
  const taskById = useMemo(() => new Map(
    (contextData?.input.tasks.items ?? []).flatMap((task) => typeof task.id === 'string' && task.id ? [[task.id, task] as const] : []),
  ), [contextData]);
  const selectedEvent = folded.uniqueEvents.find((item) => item.id === searchParams.get('event'));
  // Display clock (AWR-PPO-079): the reference is this page's own overview read's
  // derivation clock walked forward with real time, and the zone is the deployment's
  // pinned display zone (canonical demo: UTC; otherwise the viewer's). The browser clock
  // itself is only the fallback while no read has answered.
  const nowUnixMs = referenceNowUnixMs(readClockOffsetUnixMs(contextData));
  function toggleEvent(id: string) {
    const next = new URLSearchParams(searchParams);
    if (next.get('event') === id) next.delete('event');
    else next.set('event', id);
    setSearchParams(next);
  }

  function changeCategory(nextCategory: string) {
    const next = new URLSearchParams(searchParams);
    if (nextCategory === 'all') next.delete('category');
    else next.set('category', nextCategory);
    next.delete('event');
    setSearchParams(next);
  }

  function actorText(event: OperationEvent): string {
    // AWR-PPD-055: the audit record carries its own identity disclosure. The person's
    // display name is the fact; a machine identifier in that field is never shown as a
    // name. The client is named only when the record discloses it (AWR-PPD-062: the name
    // the client registered for itself). The sentence form follows the recorded actor
    // kind: an Agent's run reads "client (name)", a person acting through a client reads
    // "name (via client)". Every real request carries a client id, so that id cannot
    // tell the two apart. Without a recorded kind the record cannot say who acted, so
    // only the person's name shows.
    const recordedName = typeof event.actor?.display_name === 'string' ? event.actor.display_name.trim() : '';
    const placeholder = /\b(?:undefined|null|NaN)\b/i;
    const name = recordedName && readsAsName(recordedName) && !placeholder.test(recordedName)
      ? recordedName : t('activity.unregisteredName');
    const recordedClient = typeof event.client?.display_name === 'string' ? event.client.display_name.trim() : '';
    if (!recordedClient || !readsAsName(recordedClient) || placeholder.test(recordedClient)) return name;
    if (event.actor?.kind === 'agent') return t('activity.actorByClient', { client: recordedClient, name });
    if (event.actor?.kind === 'human') return t('activity.actorViaClient', { client: recordedClient, name });
    return name;
  }

  function taskFor(workId: string | null): ResolvedTask | null {
    if (!workId) return null;
    const task = taskById.get(workId);
    if (!task) return null;
    const recorded = typeof task.title === 'string' && task.title.trim() && task.title.trim() !== workId ? task.title.trim() : null;
    const title = recorded
      ? workLabel(recorded, { language, recordedTitle: true, fallback: t('activity.unregisteredTask') }).text
      : t('activity.unregisteredTask');
    return { title, href: taskPath(project, workId) };
  }

  if (revoked || isAuthError(activity.error) || isAuthError(context.error)) return <ObservationForbidden />;

  const categoryOptions = [
    { value: 'all', label: t('activity.categories.all') },
    ...ACTIVITY_CATEGORIES.map((item) => ({ value: item as string, label: t(`activity.categories.${item}`) })),
  ];
  const scopeNote = firstPage?.scope === 'self' ? t('activity.scopeSelf')
    : firstPage?.scope === 'project' || !activity.data ? null : t('activity.scopeUnknown');
  const retentionCount = kind === 'requests' && firstPage?.request_retention === 'oldest_pruned_soft_capacity'
    && typeof firstPage.request_retention_capacity === 'number' ? firstPage.request_retention_capacity : null;
  const taskCoverage = contextData?.coverage.tasks.status ?? contextData?.input.tasks.coverage;
  const memberCoverage = contextData?.coverage.members.status ?? contextData?.input.members.coverage;
  const coverageNote = context.isError ? t('activity.contextFailed')
    : !contextData ? null
      : taskCoverage === 'partial' || memberCoverage === 'partial' ? t('activity.coveragePartial')
        : taskCoverage !== 'complete' || memberCoverage !== 'complete' ? t('activity.coverageUnread')
          : null;
  const FRESHNESS_PLANES = ['report_received', 'authoritative', 'page_read'] as const;
  const freshnessNeedsNote = contextData != null && FRESHNESS_PLANES
    .some((plane) => ['stale', 'failed'].includes(contextData.freshness?.[plane]?.status ?? ''));
  const initialLoading = activity.isPending;
  const initialFailure = activity.isError && !activity.data;
  const showSearch = folded.uniqueEvents.length > 5 || activity.hasNextPage || Boolean(person || date);
  const noMatch = activity.hasNextPage || activity.isError ? 'activity.morePossible'
    : searchName || date ? 'activity.noMatch' : 'activity.empty';

  function eventResult(event: OperationEvent) {
    const result = statusWord(event.result, { language, field: 'result' });
    return {
      text: event.result === 'unknown' ? t('activity.unknownResult') : result.text,
      attention: !result.known || event.result === 'unknown' || result.tone === 'negative' || result.tone === 'warning',
    };
  }

  const tableRows: DataTableRow[] = events.map((event, index) => {
    const task = taskFor(event.work_id);
    const validTime = Number.isFinite(event.created_at_unix_ms);
    const when = validTime
      ? compactTimeText(event.created_at_unix_ms, { language, nowUnixMs, timeZone })
      : t('activity.timeNotRecorded');
    const exact = validTime ? absoluteTimeText(event.created_at_unix_ms, { language, timeZone }).text : undefined;
    const actor = actorText(event);
    const action = operationWord(event.action, { language }).text;
    const result = eventResult(event);
    const workText = event.work_id ? task?.title ?? t('activity.unregisteredTask') : t('activity.wholeProject');
    return {
      key: event.id || `activity-row-${index}`,
      onOpen: task ? () => navigate(task.href) : undefined,
      cells: [
        event.id ? <button className="activity-action activity-time" type="button" aria-haspopup="dialog"
          aria-label={`${when} · ${t('activity.detail')}`} title={exact} onClick={() => toggleEvent(event.id!)}>{when}</button> : <span className="activity-time">{when}</span>,
        <span className="activity-actor">{actor}</span>,
        <span className="activity-operation">
          {action}
          {result.attention || kind === 'requests' ? (
            <span className="activity-result" data-attention={result.attention}>{result.text}</span>
          ) : null}
        </span>,
        task ? (
          <Link className="activity-task-link" to={task.href} title={task.title}>{task.title}</Link>
        ) : <span className="activity-task-empty">{workText}</span>,
      ],
    };
  });

  function detail(event: OperationEvent) {
    const task = taskFor(event.work_id);
    const action = operationWord(event.action, { language }).text;
    const validTime = Number.isFinite(event.created_at_unix_ms);
    const when = validTime
      ? compactTimeText(event.created_at_unix_ms, { language, nowUnixMs, timeZone })
      : t('activity.timeNotRecorded');
    const exact = validTime ? absoluteTimeText(event.created_at_unix_ms, { language, timeZone }).text : undefined;
    const result = eventResult(event);
    const unknown = describeUnknown({ result: event.result, unknown_means: firstPage?.unknown_means, language });
    return (
      <div data-testid="activity-event-detail">
        <section className="obs-focus" data-tone={result.attention ? 'attention' : 'normal'}>
          <div className="obs-focus-label" data-testid="activity-event-result">{result.text}</div>
          <h2 className="obs-focus-title" data-testid="activity-event-action">{action}</h2>
          <p className="obs-focus-copy" data-testid="activity-event-work">
            {event.work_id ? task?.title ?? t('activity.unregisteredTask') : t('activity.wholeProject')}
          </p>
          {unknown.isUnknown ? <p className="obs-focus-note" data-testid="activity-unknown-result">{unknown.disclosure}</p> : null}
        </section>
        <div className="activity-attribution">
          <span data-testid="activity-event-actor">{actorText(event)}</span>
          <span data-testid="activity-event-time" title={exact}>{exact ?? when}</span>
        </div>
        {task ? <div className="activity-detail-outcome"><Link data-testid="activity-event-outcome-link" to={task.href}>{t('activity.openOutcome')} →</Link></div> : null}
      </div>
    );
  }

  const footer = scopeNote || coverageNote || retentionCount != null || activity.hasNextPage || freshnessNeedsNote ? (
    <div className="activity-pnote">
      {scopeNote || coverageNote ? (
        <div className="activity-scope-line">
          {scopeNote ? <span data-testid="activity-scope">{scopeNote}</span> : null}
          {scopeNote && coverageNote ? <span aria-hidden>·</span> : null}
          {coverageNote ? <span data-testid="activity-coverage">{coverageNote}</span> : null}
        </div>
      ) : null}
      {retentionCount != null ? <div className="activity-retention" data-testid="activity-retention">{t('activity.retention', { count: retentionCount })}</div> : null}
      {activity.hasNextPage || freshnessNeedsNote ? (
        <div className="activity-footer-controls">
          {activity.hasNextPage ? (
            <Button
              className="activity-load-earlier"
              data-testid="activity-load-earlier"
              loading={activity.isFetchingNextPage}
              onClick={() => void activity.fetchNextPage()}
            >
              {t('activity.loadEarlier')}
            </Button>
          ) : null}
          {freshnessNeedsNote ? <span data-testid="activity-stale">{t('activity.stale')}</span> : null}
        </div>
      ) : null}
    </div>
  ) : null;

  return (
    <div className="activity-page" data-testid="page-activity">
      <PageHeader title={t('activity.title')} subtitle={name} />
      <Section
        title={kind === 'requests' ? t('recordFocus.accessHistory') : t('activity.sectionTitle')}
        count={activity.data ? events.length : undefined}
        className="activity-section"
        extra={showSearch || category !== 'all' ? <div className="activity-filters">
          <SegmentedControl
            className="activity-segment"
            optionClassName="activity-segment-option"
            label={t('activity.category')}
            value={category}
            options={categoryOptions}
            onChange={changeCategory}
            testId="activity-category-filter"
          />
          {showSearch && <div className="activity-search">
            <Input aria-label={t('activity.findPerson')} placeholder={t('activity.findPerson')} allowClear
              value={person} onChange={(e) => setPerson(e.target.value)} />
            <Input type="date" aria-label={t('activity.findDate')} value={date} onChange={(e) => setDate(e.target.value)} />
          </div>}
        </div> : null}
      >
        {initialLoading ? <StateMessage testId="activity-loading">{t('activity.readLoading')}</StateMessage>
          : initialFailure ? (
            <StateMessage testId="activity-read-error">
              <Notice
                tone="warning"
                title={t('activity.readFailed')}
                extra={<Button data-testid="activity-retry" onClick={() => void activity.refetch()}>{t('activity.retry')}</Button>}
              >{null}</Notice>
            </StateMessage>
          ) : (
            <>
              {activity.isError && activity.data ? <div className="activity-partial" data-testid="activity-partial"><Notice tone="warning">{t('activity.partialRead')}</Notice></div> : null}
              {events.length === 0 ? <StateMessage testId="activity-empty">{t(noMatch)}</StateMessage>
                : <div className="activity-table"><DataTable columns={[
                  { key: 'time', title: t('activity.time'), width: craftTokens.activity.columnTime, numeric: true },
                  { key: 'actor', title: t('activity.actor'), width: craftTokens.activity.columnActor },
                  { key: 'action', title: t('activity.action') },
                  { key: 'work', title: t('activity.work'), width: craftTokens.activity.columnTask },
                ]} rows={tableRows} /></div>}
            </>
          )}
        {footer}
      </Section>
      {selectedEvent ? <Drawer open title={t('activity.detail')} rootClassName="activity-drawer"
        onClose={() => toggleEvent(selectedEvent.id!)} closable={{ 'aria-label': t('members.closeDetail') }}>
        {detail(selectedEvent)}
      </Drawer>
        : searchParams.has('event') && activity.data ? <Notice>{t('activity.eventMissing')}</Notice> : null}
    </div>
  );
}
