import { useQueries, useQuery, type UseQueryResult } from '@tanstack/react-query';
import { Button, Input } from 'antd';
import type { TFunction } from 'i18next';
import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useLocation, useNavigate, useSearchParams } from 'react-router';
import { FreshnessBadge } from '../components/FreshnessBadge';
import { CompletionBar, CompletionLegend } from '../components/display/CompletionBar';
import { DataTable, type DataTableRow } from '../components/display/DataTable';
import { EmptyState } from '../components/display/EmptyState';
import { Notice } from '../components/display/Notice';
import { PageHeader } from '../components/display/PageHeader';
import { Section } from '../components/display/Section';
import { HealthTag } from '../components/display/StatusTag';
import { ObservationForbidden } from '../components/states';
import {
  deriveProjectListItem,
  mergePeriodUpdatesModel,
  projectListFreshness,
  summarizeProjects,
  type ProjectListEntry,
  type ProjectListItem,
  type ProjectListModel,
} from '../components/projects/project-list-model';
import { absoluteTimeText } from '../core/observation';
import { isAuthError } from '../lib/api';
import { readClockOffsetUnixMs, referenceNowUnixMs, useDisplayTimeZone } from '../lib/display-clock';
import { projectLabel } from '../lib/project-label';
import {
  normalizeProjectDetail,
  projectPath,
  projectsDetailPath,
  takeoverResultPath,
  type ProjectDetailFilter,
} from '../lib/project-path';
import {
  overviewModelQueryOptions,
  periodUpdatesQueryOptions,
  projectsQueryOptions,
  shellQueryOptions,
} from '../lib/queries';
import { CreateProjectModal } from '../components/projects/CreateProjectModal';
import { useCompactViewport } from '../lib/viewport';
import { useRevocation } from '../lib/revocation';
import type { TeamFreshness, TeamOverviewModelResponse } from '../lib/types';
import './ProjectsPage.css';

const COLUMN_WIDTH = {
  project: 'var(--projects-column-project)',
  status: 'var(--projects-column-status)',
  completion: 'var(--projects-column-completion)',
  updated: 'var(--projects-column-updated)',
} as const;

const FAILED_FRESHNESS: TeamFreshness = {
  report_received: { status: 'failed' },
  authoritative: { status: 'failed' },
  page_read: { status: 'failed' },
};

type ModelQuery = UseQueryResult<TeamOverviewModelResponse>;

function matchingModel(entry: ProjectListEntry, query: ModelQuery | undefined): ProjectListModel | undefined {
  const data = query?.data;
  return data?.project === entry.key && data.input && data.input.options ? data : undefined;
}

function SummaryCount({ detail, label }: {
  detail: ProjectDetailFilter;
  label: string;
}) {
  const location = useLocation();
  const current = normalizeProjectDetail(new URLSearchParams(location.search).get('detail'));
  return (
    <span data-testid={`projects-summary-${detail}`}>
      <Link className="obs-filter-option projects-lead-link" aria-current={detail === current ? 'true' : undefined} data-testid={`projects-summary-${detail}-link`} to={projectsDetailPath(detail)} state={location.state}>
        {label}
      </Link>
    </span>
  );
}

function destinationOf(item: ProjectListItem): string {
  return item.entry.takeover ? takeoverResultPath(item.entry.takeover.resultId) : projectPath(item.entry.key);
}

function summaryOf(item: ProjectListItem, t: TFunction): string | null {
  const summary = item.summary;
  if (summary.kind === 'update') return summary.text.replace(/。$/, '');
  if (summary.kind === 'takeover') {
    if (summary.workstreams === null || summary.verified === null || summary.questions === null) return null;
    return t('projects.takeoverSummary', { ...summary });
  }
  const total = item.completion.all.count;
  return total === null ? null : t('projects.factSummary', { total });
}

function updatedText(item: ProjectListItem, nowUnixMs: number | undefined, language: string, t: TFunction): string {
  const value = item.updatedAtUnixMs;
  if (value === null) return '';
  if (nowUnixMs === undefined || !Number.isFinite(nowUnixMs) || value > nowUnixMs) {
    return absoluteTimeText(value, { language }).text;
  }
  const elapsed = nowUnixMs - value;
  if (item.entry.takeover && elapsed < 60 * 60 * 1000) return t('projects.justNow');
  const days = Math.floor(elapsed / 86_400_000);
  return days === 0 ? t('projects.today') : t('projects.daysAgo', { days });
}

function StateNotice({ testId, children, action }: { testId: string; children: ReactNode; action?: ReactNode }) {
  return (
    <div className="projects-notice" data-testid={testId}>
      <Notice tone="warning" extra={action}>{children}</Notice>
    </div>
  );
}

/** Only publish a risk total when every project has a current assessment. */
export function ProjectsPage() {
  const { t, i18n } = useTranslation();
  const navigate = useNavigate();
  const { revoked } = useRevocation();
  const location = useLocation();
  const compact = useCompactViewport();
  const [searchParams] = useSearchParams();
  const search: string = location.state?.projectSearch ?? '';
  const query = search.trim().toLocaleLowerCase();
  const projectList = { first: true, search: location.search, projectSearch: search };
  const detail = normalizeProjectDetail(searchParams.get('detail'));
  const shell = useQuery(shellQueryOptions(revoked));
  const projects = useQuery(projectsQueryOptions(revoked));
  const entries: ProjectListEntry[] = revoked ? [] : (projects.data?.projects ?? []);
  const modelQueries = useQueries({
    queries: entries.map((entry) => {
      const options = overviewModelQueryOptions(entry.key, revoked);
      return { ...options, enabled: options.enabled && !entry.takeover };
    }),
  }) as ModelQuery[];
  const periodUpdateQueries = useQueries({
    queries: entries.map((entry, index) => {
      const options = periodUpdatesQueryOptions(entry.key, null, revoked);
      const model = matchingModel(entry, modelQueries[index]);
      return {
        ...options,
        enabled: options.enabled && !entry.takeover && model !== undefined && model.periodUpdates === undefined,
      };
    }),
  });
  const effectiveModels = entries.map((entry, index) => mergePeriodUpdatesModel(
    matchingModel(entry, modelQueries[index]),
    periodUpdateQueries[index]?.data,
  ));
  const relevant = entries.flatMap((entry, index) => entry.takeover ? [] : [{ entry, query: modelQueries[index] }]);
  // Display clock and zone (AWR-PPO-079): each project's own model read carries its
  // derivation clock, walked forward with real time; the zone is the deployment's pinned
  // display zone. The takeover entry has no model read, so it keeps the shared display
  // zone and the list clock below.
  const displayTimeZone = useDisplayTimeZone();
  const items = entries.map((entry, index) => deriveProjectListItem(
    entry,
    effectiveModels[index],
    displayTimeZone,
    referenceNowUnixMs(readClockOffsetUnixMs(effectiveModels[index])),
  ));
  const summary = summarizeProjects(items);
  const categoryItems = detail === 'all' ? items
    : items.filter((item) => detail === 'risk' ? item.health === 'risk'
      : detail === 'no-update' ? item.health === 'none' : item.health === 'info');
  const visibleItems = !query ? categoryItems : categoryItems.filter((item) =>
    [projectLabel(item.entry, entries.indexOf(item.entry) + 1), item.leadName, item.groupName]
      .some((field) => field?.toLocaleLowerCase().includes(query)));
  const models = relevant.flatMap(({ entry, query }) => {
    const model = matchingModel(entry, query);
    return model ? [model] : [];
  });
  // One clock for the updated column (the first ready model's display clock, matching the
  // list's shared comparison basis); the browser clock is only the fallback with no model.
  const commonNow = models.length > 0
    ? referenceNowUnixMs(readClockOffsetUnixMs(models[0]))
    : referenceNowUnixMs(null);
  const projectFailure = projects.isError && !projects.data;
  const factsFailure = relevant.length > 0 && relevant.every(({ query }) => query?.isError && !query.data);
  const initialLoading = projects.isPending;
  const factsLoading = relevant.some(({ query }) => query?.isPending)
    || periodUpdateQueries.some((query) => query.isLoading);
  const partialRead = Boolean(projects.isError && projects.data)
    || relevant.some(({ query }) => query?.isError && !factsFailure)
    || periodUpdateQueries.some((query) => query.isError);
  const hasUnknown = items.some((item) => item.health === 'unknown' || (!item.showTakeoverCompletion && item.completion.counts === null))
    || models.some((model) => model.freshness.authoritative.status === 'not_measured');
  const showUnknown = hasUnknown && !factsLoading && !partialRead && !factsFailure && !projectFailure && !initialLoading;
  const hasFailure = projectFailure || factsFailure || partialRead;
  const freshness = models.length > 0 ? projectListFreshness(models) : hasFailure ? FAILED_FRESHNESS : undefined;

  if (
    revoked
    || isAuthError(projects.error)
    || relevant.some(({ query }) => isAuthError(query?.error))
    || periodUpdateQueries.some((query) => isAuthError(query?.error))
  ) {
    return <ObservationForbidden />;
  }

  function retry() {
    if (projects.isError) void projects.refetch();
    for (const query of periodUpdateQueries) if (query.isError) void query.refetch();
    for (const { query } of relevant) if (query?.isError) void query.refetch();
  }

  const selectedCount = query || (detail === 'risk' && visibleItems.length)
    ? visibleItems.length : detail === 'no-update' ? summary.noUpdate.count : summary[detail].count;
  const sectionCount = selectedCount === null ? undefined : (
    <span data-testid="projects-section-count">{selectedCount}</span>
  );
  const sectionTitle = detail === 'risk' ? t('projectViews.atRisk')
    : detail === 'no-update' ? t('projectViews.noCurrentReport')
      : detail === 'takeover' ? t('projectViews.newlyAdded')
        : query ? t('projectViews.matches') : t('projects.allProjects');
  const partialRisk = summary.risk.count === null && summary.risk.items.length > 0;
  const showStatus = visibleItems.some((item) => item.health !== 'none' && item.health !== 'unknown');
  const showCompletion = visibleItems.some((item) => item.showTakeoverCompletion || item.completion.counts);
  const showUpdated = visibleItems.some((item) => item.updatedAtUnixMs !== null);
  const showSummary = visibleItems.some((item) => summaryOf(item, t));
  const hasProgressBar = visibleItems.some((item) => item.completion.counts);
  const rows: DataTableRow[] = visibleItems.map((item) => {
    const projectIndex = entries.indexOf(item.entry);
    const title = projectLabel(item.entry, projectIndex + 1);
    const href = destinationOf(item);
    const people = [item.leadName, item.groupName].filter(Boolean).join(' · ');
    const sentence = summaryOf(item, t);
    const report = item.updatedAtUnixMs === null ? null : (
      <div className="projects-updated" data-late={item.late || undefined}>
        {compact && !item.entry.takeover ? <span>{t('projectViews.lastProjectReport')}</span> : null}
        <span className="projects-update-time">{updatedText(item, commonNow, i18n.language, t)}</span>
        {item.health === 'none' ? (
          <span className="projects-update-note">{t(item.late ? 'projects.needsUpdate' : 'projects.previousReport')}</span>
        ) : null}
      </div>
    );
    const status = item.health === 'none' || item.health === 'unknown' ? null : <HealthTag status={item.health} />;
    return {
      key: item.entry.key,
      highlighted: item.health === 'risk',
      onOpen: () => navigate(href, { state: { projectList } }),
      cells: [
        <div className="projects-project-cell">
          <Link className="projects-project-name" to={href} state={{ projectList }} title={title}>{title}</Link>
          {people ? <div className="projects-project-meta">{people}</div> : null}
          {compact && sentence ? <div className="projects-summary-text">{sentence}</div> : null}
          {compact ? report : null}
        </div>,
        ...(showStatus ? [status] : []),
        ...(showSummary ? [<span className="projects-summary-text" data-reporter-text={item.summary.kind === 'update' || undefined}>
          {sentence}
        </span>] : []),
        ...(showCompletion ? [item.showTakeoverCompletion ? (
          <Link className="projects-no-verified" to={href} state={{ projectList }}>{t('projects.noVerifiedAfterTakeover')}</Link>
        ) : item.completion.counts ? <CompletionBar counts={item.completion.counts} /> : null] : []),
        ...(showUpdated ? [report] : []),
      ],
    };
  });

  const table = visibleItems.length > 0 ? (
    <div className="projects-table" data-testid="projects-table">
      <DataTable
        columns={[
          { key: 'project', title: t('projects.columns.project'), width: compact || !showSummary ? undefined : COLUMN_WIDTH.project },
          ...(showStatus ? [{ key: 'status', title: t('projects.columns.status'), width: COLUMN_WIDTH.status }] : []),
          ...(showSummary ? [{ key: 'sentence', title: t('projects.columns.sentence'), hideOnSmall: true }] : []),
          ...(showCompletion ? [{ key: 'completion', title: t('projects.columns.completion'), width: COLUMN_WIDTH.completion, hideOnSmall: true }] : []),
          ...(showUpdated ? [{ key: 'updated', title: t('projects.columns.updated'), width: COLUMN_WIDTH.updated, hideOnSmall: true, align: 'right' as const }] : []),
        ]}
        rows={rows}
      />
    </div>
  ) : (
    <div className="projects-table" data-testid="projects-table">
      {factsLoading ? t('projects.loading')
        : hasFailure || hasUnknown || selectedCount === null ? t('projectViews.unknownMatches')
          : <EmptyState title={query ? t('projectViews.noMatches') : t('projects.emptyDetail')} />}
    </div>
  );

  let content: ReactNode;
  if (initialLoading) {
    content = <div className="projects-state" data-testid="projects-loading">{t('projects.loading')}</div>;
  } else if (projectFailure) {
    content = (
      <StateNotice testId="projects-read-error" action={<Button onClick={retry}>{t('projects.retry')}</Button>}>
        {t('projects.readFailed')}
      </StateNotice>
    );
  } else if (entries.length === 0) {
    content = <div className="projects-state" data-testid="projects-empty"><EmptyState title={t('projects.empty')} /></div>;
  } else {
    content = (
      <>
        {factsFailure ? <StateNotice testId="projects-read-error" action={<Button onClick={retry}>{t('projects.retry')}</Button>}>{t('projects.factsReadFailed')}</StateNotice> : null}
        {partialRead ? <StateNotice testId="projects-partial" action={<Button onClick={retry}>{t('projects.retry')}</Button>}>{t('projects.partial')}</StateNotice> : null}
        {table}
        {showUnknown ? <p className="projects-note" data-testid="projects-unknown">{t('projects.unknown')}</p> : null}
      </>
    );
  }

  const riskCount = partialRisk ? summary.risk.items.length : summary.risk.count;
  const canCreateProject = shell.data?.source === 'live' && projects.data?.can_create_project === true && !revoked;

  return (
    <div className="projects-page" data-testid="page-projects">
      <PageHeader
        title={t('projects.title')}
        actions={canCreateProject ? <CreateProjectModal /> : undefined}
      />
      <div className="projects-tools">
        {projects.data && entries.length > 0 ? <div className="projects-lead" data-testid="projects-lead">
          <SummaryCount detail="all" label={t('projects.summary.total', { count: entries.length })} />
          <span className="projects-lead-rest">
            {riskCount !== null ? (
              <SummaryCount detail="risk" label={t(partialRisk ? 'projectViews.riskLowerBound' : 'projects.summary.risk', { count: riskCount })} />
            ) : null}
            {summary.noUpdate.count ? (
              <SummaryCount detail="no-update" label={t('projects.summary.noUpdate', { count: summary.noUpdate.count })} />
            ) : null}
            {summary.takeover.count ? (
              <SummaryCount detail="takeover" label={t('projects.summary.takeover', { count: summary.takeover.count })} />
            ) : null}
          </span>
        </div> : null}
        {entries.length > 1 ? (
          <Input
            className="projects-search"
            allowClear
            aria-label={t('projectViews.search')}
            placeholder={t('projectViews.search')}
            value={search}
            onChange={(event) => navigate({ search: location.search }, {
              replace: true, preventScrollReset: true, state: { projectSearch: event.target.value },
            })}
          />
        ) : null}
      </div>
      <Section
        className="projects-section"
        title={sectionTitle}
        count={projects.data ? sectionCount : undefined}
        extra={!compact && hasProgressBar ? <CompletionLegend /> : undefined}
      >
        {content}
        {freshness ? <div className="projects-footer"><FreshnessBadge freshness={freshness} /></div> : null}
      </Section>
    </div>
  );
}
