import { useQuery } from '@tanstack/react-query';
import { Button, Input, Pagination, Tag } from 'antd';
import type { TFunction } from 'i18next';
import { useMemo, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { useLocation, useSearchParams } from 'react-router';
import { FreshnessBadge } from '../components/FreshnessBadge';
import { PlanningChanges, SourceReadiness } from '../components/PlanObservations';
import { CompletionBar, CompletionLegend } from '../components/display/CompletionBar';
import { DataTable, type DataTableRow } from '../components/display/DataTable';
import { Notice } from '../components/display/Notice';
import { Section } from '../components/display/Section';
import { TaskStatusTag } from '../components/display/StatusTag';
import { ChevronDownIcon, ChevronRightIcon } from '../components/icons/prototype-icons';
import type { ProjectListModel } from '../components/projects/project-list-model';
import { mergeProjectFreshness } from '../components/projects/project-overview-model';
import {
  asWorkPlanFilter,
  deriveWorkPlan,
  WORK_PLAN_FILTERS,
  type WorkPlanFilterId,
  type WorkPlanPendingBreakdown,
  type WorkPlanTaskRow,
} from '../components/projects/work-plan-model';
import { ObservationForbidden } from '../components/states';
import {
  compactTimeText,
  groupWorks,
  rawObservationText,
  readableNarrative,
  workLabel,
} from '../core/observation';
import { readableReportLabel, readableReviewReason } from '../core/observation/readable';
import type { OverviewPart } from '../core/overview';
import { humanText } from '../i18n/human-language';
import { isAuthError } from '../lib/api';
import { readClockOffsetUnixMs, referenceNowUnixMs, useDisplayTimeZone } from '../lib/display-clock';
import { formatUnixMs } from '../lib/format';
import { freshnessWord } from '../lib/freshness';
import {
  overviewModelQueryOptions,
  overviewQueryOptions,
  planningCandidatesQueryOptions,
} from '../lib/queries';
import { useProjectNavigation } from '../lib/project-navigation';
import { useRevocation } from '../lib/revocation';
import { taskPath } from '../lib/task-path';
import type { TeamFreshness } from '../lib/types';
import './WorkPlanPage.css';

const FAILED_FRESHNESS: TeamFreshness = {
  report_received: { status: 'failed' },
  authoritative: { status: 'failed' },
  page_read: { status: 'failed' },
};

function partNames(parts: readonly OverviewPart[], t: TFunction): string {
  return parts.map((part) => t(`workbench.home.coverageParts.${part}`)).join(t('common.listSeparator'));
}

// A truncated instruction could drop a condition or change the meaning.
function shortLabel(text: string | null) {
  return text && Array.from(text).length <= 80 ? text : null;
}

function planNextStep(task: WorkPlanTaskRow, t: TFunction, language: string, question: string | null | undefined) {
  if (task.attention) return t(`followUp.${task.attention}`);
  if (task.status === 'waiting' && !task.outcome && question !== undefined) {
    return shortLabel(readableReviewReason(question, language)) ?? t('plan.detail.focus.decision');
  }
  if (!task.nextStep) {
    return task.structuredWait && !task.outcome ? t('workPlan.waitDetails') : null;
  }
  if (task.status === 'review' || task.status === 'returned' || task.outcome === 'approved') {
    const brief = shortLabel(readableReviewReason(task.nextStep, language));
    const status = task.outcome === 'approved' ? t('acceptance.currentApproval') : t(`display.taskStatus.${task.status}.label`);
    return brief === status || brief === t('plan.detail.focus.review') ? null : brief;
  }
  if (!task.structuredWait) return readableNarrative(task.nextStep, language) ?? t('workPlan.nextStepUnavailable');
  // Keep a short, self-contained instruction intact. The detail page has the actual wait.
  return shortLabel(readableReportLabel(task.nextStep, language)) ?? t('projectMaps.moreDetails');
}

function formatPendingBreakdownDetail(
  breakdown: WorkPlanPendingBreakdown,
  t: TFunction,
  language: string,
  nowUnixMs: number,
  timeZone: string,
): string {
  const goal = breakdown.goalTitle
    ? readableNarrative(breakdown.goalTitle, language) ?? t('workPlan.pendingBreakdown.unnamedGoal')
    : null;
  const count = breakdown.taskCount;
  const author = breakdown.authorName;
  const when = breakdown.proposedAtUnixMs !== null
    ? compactTimeText(breakdown.proposedAtUnixMs, { language, nowUnixMs, timeZone })
    : null;

  if (goal && count !== null && author && when) {
    return t('workPlan.pendingBreakdown.full', { goal, count, author, when });
  }
  if (goal && count !== null && author) {
    return t('workPlan.pendingBreakdown.goalCountAuthor', { goal, count, author });
  }
  if (goal && count !== null && when) {
    return t('workPlan.pendingBreakdown.goalCountWhen', { goal, count, when });
  }
  if (goal && count !== null) {
    return t('workPlan.pendingBreakdown.goalCount', { goal, count });
  }
  if (count !== null && author && when) {
    return t('workPlan.pendingBreakdown.countAuthorWhen', { count, author, when });
  }
  if (count !== null) {
    return t('workPlan.pendingBreakdown.countOnly', { count });
  }
  if (goal) {
    return t('workPlan.pendingBreakdown.goalOnly', { goal });
  }
  return t('workPlan.pendingBreakdown.fallback');
}

/** Task details grouped by workstream, with filters preserved when returning from a task. */
export function WorkPlanPage({ project }: { project: string }) {
  const { t, i18n } = useTranslation();
  const language = i18n.language;
  const { open } = useProjectNavigation(project);
  const location = useLocation();
  const { revoked } = useRevocation();
  const [searchParams, setSearchParams] = useSearchParams();
  const groupPages: Record<string, number> = location.state?.planPages ?? {};
  const searchText: string = location.state?.planSearch ?? '';
  function rememberPlan(planSearch: string, planPages: Record<string, number>) {
    setSearchParams(searchParams, {
      replace: true, preventScrollReset: true, state: { ...location.state, planSearch, planPages },
    });
  }
  const [diagnosticsExpanded, setDiagnosticsExpanded] = useState<boolean | null>(null);
  const [showHistorical, setShowHistorical] = useState(false);
  const displayTimeZone = useDisplayTimeZone();

  const streamParam = searchParams.get('stream');
  const activeFilter = asWorkPlanFilter(searchParams.get('f'));

  const overview = useQuery(overviewQueryOptions(project, revoked));
  const modelQuery = useQuery(overviewModelQueryOptions(project || null, revoked));
  const planningQuery = useQuery(planningCandidatesQueryOptions(project, null, null, revoked));

  const modelData = modelQuery.data?.project === project && modelQuery.data.input && modelQuery.data.input.options
    ? (modelQuery.data as ProjectListModel)
    : undefined;
  const nowUnixMs = referenceNowUnixMs(readClockOffsetUnixMs(modelData));

  const derived = useMemo(() => deriveWorkPlan({
    projectKey: project,
    overview: overview.data,
    model: modelData,
    planningCandidates: planningQuery.isSuccess && modelQuery.isSuccess ? planningQuery.data?.result.data : undefined,
    streamFilter: streamParam,
    activeFilter,
    referenceUnixMs: nowUnixMs,
  }), [project, overview.data, modelData, planningQuery.data, planningQuery.isSuccess, modelQuery.isSuccess, streamParam, activeFilter, nowUnixMs]);

  if (
    revoked
    || isAuthError(overview.error)
    || isAuthError(modelQuery.error)
    || isAuthError(planningQuery.error)
  ) {
    return <ObservationForbidden />;
  }

  const primaryLoading = overview.isPending && modelQuery.isPending;
  const primaryFailed = !primaryLoading
    && overview.isError && !overview.data
    && modelQuery.isError && !modelData;
  const partialFailure = !primaryLoading && !primaryFailed && (
    overview.isError
    || modelQuery.isError
    || derived.coverage.overviewScopeFailed
    || derived.coverage.modelPartialParts.length > 0
  );
  const isEmpty = !primaryLoading && !primaryFailed && !partialFailure
    && !derived.coverage.orderingIncomparable
    && derived.allTasks.length === 0
    && derived.groups.length === 0
    && derived.activeStreamId === null;
  const showUnknownNotice = !primaryLoading && !primaryFailed && !partialFailure && !isEmpty
    && (
      derived.coverage.orderingIncomparable
      || derived.coverage.hasUnknownStatus
      || derived.coverage.modelUnreadParts.length > 0
      || derived.coverage.hasUnknownFacts
    );

  const scopeQuery = `scope=${encodeURIComponent(project)}`;

  function setFilter(nextFilter: WorkPlanFilterId) {
    const next = new URLSearchParams(searchParams);
    if (nextFilter === 'all') next.delete('f');
    else next.set('f', nextFilter);
    setSearchParams(next, { state: { ...location.state, projectList: { ...location.state?.projectList, first: false } } });
  }

  function focusWorkstream(streamId: string | null) {
    const next = new URLSearchParams(searchParams);
    if (streamId) next.set('stream', streamId);
    else next.delete('stream');
    next.delete('f');
    setSearchParams(next, { state: { ...location.state, projectList: { ...location.state?.projectList, first: false } } });
  }

  function retryFailed() {
    if (overview.isError) void overview.refetch();
    if (modelQuery.isError) void modelQuery.refetch();
    if (planningQuery.isError) void planningQuery.refetch();
  }

  if (primaryLoading) {
    return (
      <div className="work-plan-page" data-testid="work-plan-page">
        <div className="work-plan-state" data-testid="work-plan-loading">
          {t('workPlan.loading')}
        </div>
      </div>
    );
  }

  if (primaryFailed) {
    return (
      <div className="work-plan-page" data-testid="work-plan-page">
        <Notice
          tone="warning"
          title={t('workPlan.failedTitle')}
          extra={<Button size="small" onClick={retryFailed}>{t('workPlan.retry')}</Button>}
          className="work-plan-notice"
        >
          <span data-testid="work-plan-failed">{t('workPlan.failedDescription')}</span>
        </Notice>
        <footer className="work-plan-coverage-footer" data-testid="work-plan-coverage">
          <FreshnessBadge freshness={FAILED_FRESHNESS} />
        </footer>
      </div>
    );
  }

  // Coverage & freshness footer facts (matching ProjectOverview's disclosure contract)
  const overviewCoverage = overview.data?.coverage;
  const failedStreams = overviewCoverage?.streams.filter((stream) => stream.status === 'failed') ?? [];
  const overviewNames = overview.data ? groupWorks(overview.data.works, overview.data.workstreams).titles : {};
  const cursors = overviewCoverage
    ? [overviewCoverage.scope, ...overviewCoverage.streams]
      .map((part) => rawObservationText(part.next_cursor).text)
      .filter((cursor): cursor is string => cursor !== null)
    : [];
  const truncated = Boolean(
    overviewCoverage && (
      overviewCoverage.truncated
      || overviewCoverage.scope.truncated
      || overviewCoverage.streams.some((stream) => stream.truncated)
      || cursors.length > 0
    ),
  );
  const freshness = mergeProjectFreshness(overview.data?.freshness, modelData?.freshness);

  // Only name a single current question. A separate review, dependency or
  // integration issue keeps its own guidance even when a question is open.
  const questions = new Map<string, string | null>();
  const decisions = modelQuery.isSuccess ? derived.derived?.waitCounts.byKind.decision : null;
  if (decisions) {
    for (const { task, sourceId, what } of decisions.items) {
      if (!task.id || task.projectId !== project || task.status !== 'waiting'
        || (task.executionHealth && task.executionHealth.reason !== 'open_wait')) continue;
      questions.set(task.id, decisions.count !== null && sourceId && !questions.has(task.id) ? what : null);
    }
    // Execution health can establish a wait while the question itself is private.
    for (const task of derived.derived?.tasks ?? []) {
      if (task.id && task.projectId === project && task.executionHealth?.reason === 'open_wait' && !questions.has(task.id)) {
        questions.set(task.id, null);
      }
    }
  }

  // Pending breakdown callout
  const pendingBreakdown = derived.pendingBreakdown;

  const queryLower = searchText.trim().toLocaleLowerCase();
  const showSearch = Boolean(searchText) || derived.allTasks.length > 30 || (showHistorical && derived.historicalWorks.length > 0);
  const matchesSearch = (task: WorkPlanTaskRow) =>
    task.title?.toLocaleLowerCase().includes(queryLower) || task.id.toLocaleLowerCase().includes(queryLower);
  const filteredHistoricalWorks = derived.historicalWorks.filter((item) => {
    if (!queryLower) return true;
    const title = (item.title ?? '').toLocaleLowerCase();
    const owner = (item.ownerName ?? '').toLocaleLowerCase();
    return title.includes(queryLower)
      || owner.includes(queryLower)
      || item.id.toLocaleLowerCase().includes(queryLower);
  });
  const groups = queryLower ? derived.visibleGroups.flatMap((group) => {
    const visibleTasks = group.visibleTasks.filter(matchesSearch);
    const totalCount = group.totalCount === null ? null : group.allTasks.filter(matchesSearch).length;
    return visibleTasks.length ? [{ ...group, visibleTasks, totalCount }] : [];
  }) : derived.visibleGroups;
  const showProgress = groups.some((group) => group.counts !== null);

  // Grouped-by-workstream body
  let groupedBody: ReactNode;
  if (isEmpty) {
    groupedBody = (
      <div className="work-plan-empty" data-testid="work-plan-empty">
        {t('workPlan.emptyDescription')}
      </div>
    );
  } else if (groups.length === 0) {
    groupedBody = (
      <div className="work-plan-empty" data-testid="work-plan-filter-empty">
        {queryLower ? t('dependencyFocus.planNoMatches') : t('workPlan.filterEmpty')}
      </div>
    );
  } else {
    groupedBody = groups.map((group) => {
      const groupTitle = group.id === '__ungrouped__'
        ? t('workPlan.unnamedWorkstream')
        : workLabel(group.title ?? group.id, {
          language,
          recordedTitle: Boolean(group.title),
          fallback: humanText('workstreamUnnamed', language),
        }).text;

      const PLAN_PAGE_SIZE = 15;
      const isLargeGroup = group.visibleTasks.length > 30;
      const STATUS_PRIORITY: Record<string, number> = {
        returned: 0, review: 1, waiting: 2, stalled: 3, running: 4, ready: 5, planned: 6, claimed: 7, verified: 8, unknown: 9,
      };
      const orderedTasks = [...group.visibleTasks].sort((a, b) =>
        Number(Boolean(b.attention)) - Number(Boolean(a.attention))
        || (STATUS_PRIORITY[a.status] ?? 9) - (STATUS_PRIORITY[b.status] ?? 9));
      const currentPage = Math.min(
        groupPages[group.id] ?? 1,
        Math.max(1, Math.ceil(orderedTasks.length / PLAN_PAGE_SIZE)),
      );
      const pageTasks = isLargeGroup && orderedTasks.length > PLAN_PAGE_SIZE
        ? orderedTasks.slice((currentPage - 1) * PLAN_PAGE_SIZE, currentPage * PLAN_PAGE_SIZE)
        : orderedTasks;
      const [first] = group.allTasks;
      const sharedOwner = first?.ownerId && first.ownerName && group.allTasks.every(
        (task) => task.ownerId === first.ownerId && task.ownerName === first.ownerName,
      ) ? first.ownerName : null;
      const rows: DataTableRow[] = pageTasks.map((task) => {
        const titleText = task.title
          ? workLabel(task.title, { language, recordedTitle: true }).text
          : t('workPlan.taskUnnamed');
        const pending = task.awaitingProgress && modelQuery.isSuccess ? t('display.pickup.meaning') : undefined;
        const outcome = task.outcome && modelQuery.isSuccess
          ? t(task.outcome === 'recorded' ? 'goals.recorded'
            : task.outcome === 'integration-rejected' ? 'acceptance.statusIntegrationRejected' : 'acceptance.currentApproval')
          : undefined;
        const nextText = pending ?? planNextStep(task, t, language, questions.get(task.id));

        const cells = [
          <div className="work-plan-task">
            <span className="work-plan-task-title">{titleText}</span>
            {!sharedOwner ? (
              <span className="work-plan-owner" data-testid={`plan-owner-${task.id}`}>
                {task.ownerName ? t('dependencyFocus.planOwner', { name: task.ownerName })
                  : task.ownerUnassigned && overview.isSuccess && modelQuery.isSuccess
                    ? t('collaboration.noOwner') : t('common.notProvided')}
              </span>
            ) : null}
            {task.simulatedReview && modelQuery.isSuccess ? (
              <span className="work-plan-owner">{t('acceptance.simulatedReview')}</span>
            ) : null}
            {nextText && nextText !== titleText ? (
              <span className="work-plan-next" data-testid={`plan-next-${task.id}`}>{nextText}</span>
            ) : null}
          </div>,
          <span data-testid={`plan-status-${task.id}`}>
            <TaskStatusTag status={task.status} live={task.agentActive === true}
              label={pending ? t('display.pickup.label') : outcome} meaning={pending ?? outcome} />
          </span>,
        ];
        return {
          key: task.id,
          testId: `work-plan-row-${task.id}`,
          highlighted: task.highlighted,
          onOpen: () => open(taskPath(project, task.id)),
          cells,
        };
      });
      const tableColumns = [
        { key: 'task' },
        { key: 'status', width: language.startsWith('zh') ? 112 : 148, align: 'right' as const },
      ];

      return (
        <div
          key={group.id}
          className="work-plan-group"
          data-testid={`workstream-group-${group.id}`}
          data-total-count={group.totalCount ?? undefined}
          data-visible-count={group.visibleTasks.length}
        >
          <div className="work-plan-group-head">
            <b className="work-plan-group-name">{groupTitle}</b>
            {group.id !== '__ungrouped__' ? (
              <button
                type="button"
                className="work-plan-group-count"
                data-testid={`workstream-count-${group.id}`}
                aria-label={t('workPlan.focusWorkstreamLabel', { name: groupTitle })}
                onClick={() => focusWorkstream(derived.activeStreamId === group.id ? null : group.id)}
              >
                {group.totalCount !== null
                  ? t('workPlan.itemCount', { count: group.totalCount })
                  : t('workPlan.itemCountUnknown')}
              </button>
            ) : (
              <span className="work-plan-group-count">
                {group.totalCount !== null
                  ? t('workPlan.itemCount', { count: group.totalCount })
                  : t('workPlan.itemCountUnknown')}
              </span>
            )}
            {sharedOwner ? (
              <span className="work-plan-owner" data-testid={`workstream-owner-${group.id}`}>
                {t('dependencyFocus.planOwner', { name: sharedOwner })}
              </span>
            ) : null}
            {group.counts !== null ? (
              <CompletionBar counts={group.counts} showSummary={false} />
            ) : null}
          </div>
          <div className="work-plan-table">
            <DataTable
              columns={tableColumns}
              rows={rows}
              navigationWidth={36}
              stickyNavigation={false}
            />
            {isLargeGroup && orderedTasks.length > PLAN_PAGE_SIZE ? (
              <div className="work-plan-pagination">
                <Pagination
                  size="small"
                  current={currentPage}
                  total={orderedTasks.length}
                  pageSize={PLAN_PAGE_SIZE}
                  showSizeChanger={false}
                  showTotal={(total, range) => `${range[0]}-${range[1]} / ${total}`}
                  onChange={(nextPage) => rememberPlan(searchText, { ...groupPages, [group.id]: nextPage })}
                />
              </div>
            ) : null}
          </div>
        </div>
      );
    });
  }

  return (
    <div className="work-plan-page" data-testid="work-plan-page">
      {partialFailure ? (
        <Notice
          tone="warning"
          title={t('workPlan.partialTitle')}
          extra={overview.isError || modelQuery.isError ? (
            <Button size="small" onClick={retryFailed}>{t('workPlan.retry')}</Button>
          ) : undefined}
          className="work-plan-notice"
        >
          <span data-testid="work-plan-partial">{t('workPlan.partialDescription')}</span>
        </Notice>
      ) : null}

      {showUnknownNotice ? (
        <Notice
          tone="info"
          className="work-plan-notice"
        >
          <span data-testid="work-plan-unknown">{t('dependencyFocus.planUnknown')}</span>
        </Notice>
      ) : null}

      {pendingBreakdown ? (
        <section className="obs-focus work-plan-callout" data-tone="personal" data-testid="work-plan-pending-callout" role="status">
          <h2 className="obs-focus-title">{t('dependencyFocus.planApproval')}</h2>
          <p className="obs-focus-copy">
            {formatPendingBreakdownDetail(pendingBreakdown, t, language, nowUnixMs, displayTimeZone)}
          </p>
          <button
            type="button"
            className="work-plan-callout-btn"
            data-testid="work-plan-pending-open"
            onClick={() => open(`/inbox?${scopeQuery}&detail=${encodeURIComponent(pendingBreakdown.inboxDetailKey)}`)}
          >
            {t('workPlan.pendingBreakdown.open')}
          </button>
        </section>
      ) : null}

      <div className="work-plan-filters" data-testid="work-plan-filters">
        <div className="work-plan-segment" role="group" aria-label={t('workPlan.filterLabel')}>
          {WORK_PLAN_FILTERS.map((filterId) => {
            const detail = derived.filters[filterId];
            const count = detail.count !== null && queryLower ? detail.items.filter(matchesSearch).length : detail.count;
            const countText = count === null ? '—' : String(count);
            return (
              <button
                key={filterId}
                type="button"
                className="work-plan-segment-option"
                data-testid={`work-plan-filter-${filterId}`}
                data-count={count ?? undefined}
                aria-pressed={activeFilter === filterId ? 'true' : 'false'}
                onClick={() => setFilter(filterId)}
              >
                {`${t(`workPlan.filters.${filterId}`)} ${countText}`}
              </button>
            );
          })}
        </div>

        {derived.activeStreamId ? (
          <button
            type="button"
            className="work-plan-stream-chip"
            data-testid="work-plan-stream-reset"
            onClick={() => focusWorkstream(null)}
          >
            {t('workPlan.clearStreamScope', {
              name: workLabel(derived.activeStreamTitle ?? derived.activeStreamId, {
                language,
                recordedTitle: Boolean(derived.activeStreamTitle),
                fallback: humanText('workstreamUnnamed', language),
              }).text,
            })}
          </button>
        ) : null}

        <button
          type="button"
          className="work-plan-historical-toggle"
          data-testid="work-plan-toggle-historical"
          aria-pressed={showHistorical}
          onClick={() => setShowHistorical((prev) => !prev)}
        >
          {showHistorical
            ? t('projectOverview.historical.toggleHide')
            : t('projectOverview.historical.toggleShow', { count: derived.historicalWorks.length })}
        </button>

        {showProgress ? <CompletionLegend /> : null}
        {showSearch ? (
          <Input
            allowClear
            value={searchText}
            onChange={(e) => rememberPlan(e.target.value, {})}
            aria-label={t('dependencyFocus.planSearch')}
            placeholder={t('dependencyFocus.planSearch')}
            className="work-plan-search-input"
            data-testid="work-plan-search-bar"
          />
        ) : null}
      </div>

      <div
        data-testid="plan-progress-table"
        data-filter={activeFilter}
        data-visible-count={groups.reduce((total, group) => total + group.visibleTasks.length, 0)}
      >
        <Section
          title={t('workPlan.byWorkstreamTitle')}
          className="work-plan-section"
        >
          {groupedBody}
        </Section>
      </div>

      {showHistorical ? (
        <div className="work-plan-historical" data-testid="work-plan-historical-section">
          <Section
            title={t('projectOverview.historical.title')}
            count={filteredHistoricalWorks.length}
            className="work-plan-section"
          >
            <p className="work-plan-historical-note">{t('projectOverview.historical.hiddenNote')}</p>
            <div className="work-plan-table">
              <DataTable
                columns={[
                  { key: 'task' },
                  { key: 'status', width: language.startsWith('zh') ? 112 : 148, align: 'right' as const },
                ]}
                rows={filteredHistoricalWorks.map((item) => {
                  const titleText = item.title
                    ? workLabel(item.title, { language, recordedTitle: true }).text
                    : t('workPlan.taskUnnamed');
                  return {
                    key: item.id,
                    testId: `work-plan-historical-row-${item.id}`,
                    onOpen: () => open(taskPath(project, item.id)),
                    cells: [
                      <div className="work-plan-task">
                        <span className="work-plan-task-title">{titleText}</span>
                        {item.ownerName ? (
                          <span className="work-plan-owner">
                            {t('dependencyFocus.planOwner', { name: item.ownerName })}
                          </span>
                        ) : null}
                      </div>,
                      <Tag color="default">{t(`projectOverview.historical.states.${item.state}`)}</Tag>,
                    ],
                  };
                })}
                navigationWidth={36}
                stickyNavigation={false}
                empty={(
                  <div className="work-plan-empty">
                    {t(derived.historicalWorks.length === 0
                      ? 'projectOverview.historical.emptyNone'
                      : 'projectOverview.historical.emptyMatch')}
                  </div>
                )}
              />
            </div>
          </Section>
        </div>
      ) : null}

      {(() => {
        const pendingProposals = (planningQuery.data?.result.data?.items ?? []).filter((item) =>
          item.state === 'awaiting_review' || item.state === 'rejected' || item.state === 'submitted' || item.state === 'pending',
        ).length;
        const hasPendingDiagnostics = planningQuery.isError || planningQuery.data?.result.data?.items.some((item) => item.state === 'rejected') === true;
        const isOpen = diagnosticsExpanded ?? hasPendingDiagnostics;
        return (
          <section className="work-plan-diagnostics" data-testid="work-plan-observations">
            <button
              type="button"
              className="work-plan-diagnostics-summary"
              data-testid="work-plan-diagnostics-toggle"
              aria-expanded={isOpen}
              onClick={() => setDiagnosticsExpanded(!isOpen)}
            >
              <span className="work-plan-diagnostics-label">
                {isOpen
                  ? <ChevronDownIcon size={14} strokeWidth={1.6} aria-hidden="true" />
                  : <ChevronRightIcon size={14} strokeWidth={1.6} aria-hidden="true" />}
                <span>{t('workPlan.diagnosticsSummary')}</span>
              </span>
              {pendingProposals > 0 ? (
                <span className="work-plan-diagnostics-badge" data-testid="work-plan-diagnostics-badge">
                  {t('workPlan.diagnosticsPendingBadge', { count: pendingProposals })}
                </span>
              ) : null}
            </button>
            {isOpen ? (
              <div className="work-plan-observations">
                <PlanningChanges key={`changes:${project}:${streamParam ?? ''}`} project={project} stream={streamParam} />
                <SourceReadiness key={`materials:${project}:${streamParam ?? ''}`} project={project} stream={streamParam} workId={null} />
              </div>
            ) : null}
          </section>
        );
      })()}

      <footer className="work-plan-coverage-footer" data-testid="work-plan-coverage">
        {freshness ? <FreshnessBadge freshness={freshness} /> : null}
        {overviewCoverage ? (
          <div data-testid="coverage-summary">
            {overviewCoverage.works_total == null
              ? t('projectOverview.coverage.readUnknownTotal', { enumerated: overviewCoverage.works_enumerated })
              : t('projectOverview.coverage.readOfTotal', {
                enumerated: overviewCoverage.works_enumerated,
                total: overviewCoverage.works_total,
                count: overviewCoverage.works_enumerated,
              })}
          </div>
        ) : null}
        {failedStreams.length > 0 ? (
          <div data-testid="coverage-failed-summary">
            {t('projectOverview.coverage.failedSummary', { count: failedStreams.length })}
          </div>
        ) : null}
        {failedStreams.map((stream) => {
          const streamName = stream.workstream_id && overviewNames[stream.workstream_id]
            ? workLabel(overviewNames[stream.workstream_id], {
              language,
              recordedTitle: true,
              fallback: t('projectOverview.coverage.someWorkstream'),
            }).text
            : t('projectOverview.coverage.someWorkstream');
          return (
            <div key={stream.workstream_id} className="work-plan-coverage-stream" data-testid={`coverage-stream-${stream.workstream_id}`}>
              <span>{streamName}</span>
              <Tag color="error">{t('coverage.scope.failed')}</Tag>
              <span>
                {stream.read_at_unix_ms == null
                  ? freshnessWord(t, 'not_measured')
                  : formatUnixMs(stream.read_at_unix_ms, language)}
              </span>
            </div>
          );
        })}
        {truncated ? (
          <div data-testid="work-plan-coverage-unread">
            {t('projectOverview.coverage.unread')}
          </div>
        ) : null}
        {derived.coverage.modelPartialParts.length > 0 ? (
          <div data-testid="work-plan-coverage-model-partial">
            {t('projectOverview.modelCoveragePartial', { parts: partNames(derived.coverage.modelPartialParts, t) })}
          </div>
        ) : null}
        {derived.coverage.modelUnreadParts.length > 0 ? (
          <div data-testid="work-plan-coverage-model-unread">
            {t('projectOverview.modelCoverageUnread', { parts: partNames(derived.coverage.modelUnreadParts, t) })}
          </div>
        ) : null}
        {derived.coverage.modelRestrictedParts.length > 0 ? (
          <div data-testid="work-plan-coverage-model-restricted">
            {t('projectOverview.modelCoverageRestricted', { parts: partNames(derived.coverage.modelRestrictedParts, t) })}
          </div>
        ) : null}
      </footer>
    </div>
  );
}
