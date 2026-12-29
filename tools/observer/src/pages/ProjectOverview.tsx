import { useQuery } from '@tanstack/react-query';
import { Button, Input, Tag } from 'antd';
import type { TFunction } from 'i18next';
import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { useLocation, useNavigate, useSearchParams } from 'react-router';
import { FreshnessBadge, freshnessIsHealthy } from '../components/FreshnessBadge';
import { CompletionBar, CompletionLegend } from '../components/display/CompletionBar';
import { DataTable, type DataTableRow } from '../components/display/DataTable';
import { DisplayIcon } from '../components/display/DisplayIcon';
import { KpiStrip, type KpiMetric } from '../components/display/KpiStrip';
import { Notice } from '../components/display/Notice';
import { RowList, type RowListItem } from '../components/display/RowList';
import { Section } from '../components/display/Section';
import { StatusLamp, TaskStatusTag, healthLampState } from '../components/display/StatusTag';
import { ArrowLeftIcon, ArrowRightIcon } from '../components/icons/prototype-icons';
import {
  mergePeriodUpdatesModel,
  type ProjectListEntry,
  type ProjectListModel,
} from '../components/projects/project-list-model';
import {
  deriveProjectOverview,
  isoWeekNumber,
  mergeProjectFreshness,
  type DeliverabilityStatus,
  type HistoricalWorkEntry,
  type ProjectOpenDecision,
  type ProjectOverviewKpiId,
  type ProjectOverviewModel,
  type ProjectPeriodUpdateView,
  type ProjectTopRisk,
} from '../components/projects/project-overview-model';
import { goalProgressText } from '../components/projects/goal-progress';
import { historicalState } from '../core/overview/execution';
import { goalProgressAgreement, projectGoalsQueryOptions } from '../components/projects/work-plan-model';
import { ObservationForbidden } from '../components/states';
import {
  absoluteTimeText,
  compactTimeText,
  foldOperations,
  groupWorks,
  operationWord,
  rawObservationText,
  workLabel,
  type OperationEvent,
} from '../core/observation';
import { projectOwnerNames, readsAsName } from '../core/observation/owner';
import type { DerivedTask, OverviewPart } from '../core/overview';
import { humanText } from '../i18n/human-language';
import { buildInboxModel, isUsableInboxModel } from '../lib/inbox-model';
import { isAuthError } from '../lib/api';
import { compareAuthoritative } from '../lib/contract';
import { readClockOffsetUnixMs, referenceNowUnixMs, useDisplayTimeZone } from '../lib/display-clock';
import { formatUnixMs } from '../lib/format';
import { freshnessWord } from '../lib/freshness';
import {
  activityQueryOptions,
  capabilitiesQueryOptions,
  overviewModelQueryOptions,
  overviewQueryOptions,
  periodUpdatesQueryOptions,
  projectsQueryOptions,
} from '../lib/queries';
import { useProjectNavigation } from '../lib/project-navigation';
import { useRevocation } from '../lib/revocation';
import { taskPath } from '../lib/task-path';
import type { TeamFreshness } from '../lib/types';
import './ProjectOverview.css';

const RECENT_ACTIVITY_LIMIT = 6;
const WAITING_ANSWERS_LIMIT = 4;
const BLOCKED_TITLES_LIMIT = 2;

const FAILED_FRESHNESS: TeamFreshness = {
  report_received: { status: 'failed' },
  authoritative: { status: 'failed' },
  page_read: { status: 'failed' },
};

const KPI_DETAIL_IDS: readonly ProjectOverviewKpiId[] = ['verified', 'claimed', 'review', 'decisions'];

function asDetailId(value: string | null): ProjectOverviewKpiId | null {
  return value && (KPI_DETAIL_IDS as readonly string[]).includes(value)
    ? (value as ProjectOverviewKpiId)
    : null;
}

function shortTaskTitle(title: string | null, language: string, fallback: string): string {
  if (!title) return fallback;
  const label = workLabel(title, { language, recordedTitle: true, fallback }).text;
  return label.split('：')[0] || label;
}

function fullTaskTitle(title: string | null, language: string, fallback: string): string {
  if (!title) return fallback;
  return workLabel(title, { language, recordedTitle: true, fallback }).text;
}

function formatPeriodLabel(update: ProjectPeriodUpdateView, t: TFunction): string | null {
  if (update.periodLabel) return update.periodLabel;
  const week = isoWeekNumber(update.startsOn, update.endsOn);
  if (week !== null) return t('projectOverview.weekLabel', { week });
  if (update.startsOn && update.endsOn) return `${update.startsOn} – ${update.endsOn}`;
  return update.startsOn ?? update.endsOn ?? null;
}

function formatUpdateTime(
  unixMs: number | null,
  language: string,
  nowUnixMs: number,
  timeZone: string,
): string | null {
  if (unixMs === null) return null;
  return compactTimeText(unixMs, { language, nowUnixMs, timeZone });
}

function formatUpdateRowMeta(
  update: ProjectPeriodUpdateView,
  t: TFunction,
  language: string,
  nowUnixMs: number,
  timeZone: string,
): string | null {
  const period = formatPeriodLabel(update, t);
  const author = update.authorName;
  const time = formatUpdateTime(update.recordedAtUnixMs, language, nowUnixMs, timeZone);
  if (period && author && time) return t('projectOverview.updateMeta', { period, author, time });
  if (period && time) return t('projectOverview.updateMetaNoAuthor', { period, time });
  if (author && time) return t('projectOverview.updateMetaNoPeriod', { author, time });
  if (period && author) return t('projectOverview.verdictBylinePeriodAuthor', { period, author });
  if (period) return t('projectOverview.updateMetaOnlyPeriod', { period });
  return time ?? author ?? null;
}

function formatVerdictByline(
  derived: ProjectOverviewModel,
  t: TFunction,
  language: string,
  nowUnixMs: number,
  timeZone: string,
): string {
  const { verdict } = derived;
  if (verdict.kind === 'update' && verdict.latestUpdate) {
    const period = formatPeriodLabel(verdict.latestUpdate, t);
    const author = verdict.latestUpdate.authorName;
    const time = formatUpdateTime(verdict.latestUpdate.recordedAtUnixMs, language, nowUnixMs, timeZone);
    if (period && author && time) return t('projectOverview.verdictBylinePeriodAuthorTime', { period, author, time });
    if (period && time) return t('projectOverview.verdictBylinePeriodTime', { period, time });
    if (period && author) return t('projectOverview.verdictBylinePeriodAuthor', { period, author });
    if (author && time) return t('projectOverview.verdictBylineAuthorTime', { author, time });
    if (period) return t('projectOverview.verdictBylineOnlyPeriod', { period });
    return t('projectOverview.verdictBylineGenerated');
  }
  if (verdict.kind === 'stale-update') {
    if (verdict.latestUpdate) {
      const period = formatPeriodLabel(verdict.latestUpdate, t);
      const author = verdict.latestUpdate.authorName;
      const time = formatUpdateTime(verdict.latestUpdate.recordedAtUnixMs, language, nowUnixMs, timeZone);
      if (period && author && time) return t('projectOverview.verdictStaleBylinePeriodAuthorTime', { period, author, time });
      if (period && time) return t('projectOverview.verdictStaleBylinePeriodTime', { period, time });
    }
    return t('projectOverview.verdictStaleByline');
  }
  return t('projectOverview.verdictBylineGenerated');
}

function formatVerdictSentence(
  derived: ProjectOverviewModel,
  t: TFunction,
): { text: string; reporterText: boolean } {
  const { verdict } = derived;
  if (verdict.kind === 'update' && verdict.latestUpdate?.summary) {
    return { text: verdict.latestUpdate.summary, reporterText: true };
  }
  if (verdict.kind === 'facts' || verdict.kind === 'stale-update') {
    const { total, verified, review } = verdict.factCounts;
    const confirmed = [
      total === null ? null : t('projects.factSummary', { total }),
      verified === null ? null : t('projectViews.verified', { count: verified }),
      review === null ? null : t('projectViews.review', { count: review }),
    ].filter(Boolean);
    return { text: confirmed.join(' · ') || t('projectOverview.verdictFactsSayPartial'), reporterText: false };
  }
  return { text: t('projectOverview.verdictUnknownSay'), reporterText: false };
}

function partNames(parts: readonly OverviewPart[], t: TFunction): string {
  return parts.map((part) => t(`workbench.home.coverageParts.${part}`)).join(t('common.listSeparator'));
}

/** Delivery progress, recent changes and reports retain their own read coverage. */
export function ProjectOverview({ project }: { project: string }) {
  const { t, i18n } = useTranslation();
  const language = i18n.language;
  const navigate = useNavigate();
  const { open } = useProjectNavigation(project);
  const location = useLocation();
  const { revoked } = useRevocation();
  const [searchParams, setSearchParams] = useSearchParams();
  const [allQuestions, setAllQuestions] = useState(false);
  const [allFeedback, setAllFeedback] = useState(false);
  const [showHistorical, setShowHistorical] = useState(false);
  const [historicalSearch, setHistoricalSearch] = useState('');

  const projects = useQuery(projectsQueryOptions(revoked));
  const overview = useQuery(overviewQueryOptions(project, revoked));
  const modelQuery = useQuery(overviewModelQueryOptions(project || null, revoked));
  const activity = useQuery(activityQueryOptions(project, revoked));
  const permissions = useQuery({
    ...capabilitiesQueryOptions(project, revoked),
    staleTime: 0, refetchOnWindowFocus: true, meta: { failureScope: 'object' },
  });
  const canReadAudit = !permissions.isError && permissions.isFetchedAfterMount
    && permissions.data?.result?.identity?.can_read_project_audit === true;
  const goalCursors: string[] = location.state?.goalCursors ?? [];
  const goals = useQuery(projectGoalsQueryOptions(project, revoked, goalCursors.at(-1)));
  const goalPage = goals.isSuccess ? goals.data.result?.data : undefined;
  const goalPageItems = goalPage?.items ?? [];
  const namedGoals = goalPageItems.filter((goal) => goal.kind !== 'orphan_work' && goal.goal_id && goal.title);
  // Server emits all kind="goal" entries before kind="orphan_work", so once any
  // orphan_work appears on a page, later cursor pages contain no further named goals.
  const pageHasOrphan = goalPageItems.some((item) => item.kind === 'orphan_work');
  const hasMoreNamedGoals = Boolean(goalPage?.next_cursor) && !pageHasOrphan;
  const visibleGoals = namedGoals.filter((goal) => !historicalState(goal.status));
  const pastGoals = namedGoals.filter((goal) => historicalState(goal.status));
  const singleGoalInHeader = visibleGoals.length === 1 && visibleGoals[0].goal_id !== visibleGoals[0].title
    && !hasMoreNamedGoals && !(goalPage?.truncated && !pageHasOrphan) && !goalCursors.length;
  const hasGoalPage = visibleGoals.length > 0 || hasMoreNamedGoals || goalCursors.length > 0;
  function pageGoals(next: string[]) {
    setSearchParams(searchParams, { replace: true, preventScrollReset: true, state: { ...location.state, goalCursors: next } });
  }

  const displayTimeZone = useDisplayTimeZone();
  const projectEntries = projects.data?.projects as ProjectListEntry[] | undefined;
  const projectEntry = projectEntries?.find((item) => item.key === project);
  const rawModelData = modelQuery.data?.project === project && modelQuery.data.input && modelQuery.data.input.options
    ? (modelQuery.data as ProjectListModel)
    : undefined;
  const periodUpdatesBase = periodUpdatesQueryOptions(project || null, null, revoked);
  const periodUpdatesQuery = useQuery({
    ...periodUpdatesBase,
    enabled: periodUpdatesBase.enabled && rawModelData !== undefined && rawModelData.periodUpdates === undefined,
  });
  const modelData = useMemo(
    () => mergePeriodUpdatesModel(rawModelData, periodUpdatesQuery.data),
    [rawModelData, periodUpdatesQuery.data],
  );
  const agreement = useMemo(() => goalProgressAgreement(rawModelData, goals.data), [rawModelData, goals.data]);
  const goalScope = JSON.stringify([project, goalCursors.at(-1)]);
  const [paired, setPaired] = useState<{ scope: string; completions: string | null; summary: TeamFreshness['authoritative'] }>();
  const previous = paired?.scope === goalScope ? paired : null;
  const retried = useRef<string | null>(null);
  const summary = agreement?.summary;
  const sameVersion = previous && previous.summary?.project_revision === summary?.project_revision
    && previous.summary?.source_snapshot_id === summary?.source_snapshot_id
    && previous.summary?.coordinator_epoch === summary?.coordinator_epoch;
  const changed = previous && agreement?.completions != null && agreement.completions !== previous.completions;
  const regressed = previous && compareAuthoritative(previous.summary, summary) === 'keep';
  const checkingGoals = agreement?.conflict || regressed
    || (changed && !agreement.measured && sameVersion);
  const goalArrivedFirst = previous && !regressed && !sameVersion && !changed && !agreement?.measured;
  const { refetch: readGoals } = goals;
  const settled = !revoked && modelQuery.isSuccess && goals.isSuccess && !goals.isFetching;
  useEffect(() => {
    if (!settled || !agreement) return;
    if (!checkingGoals) {
      retried.current = null;
      if (!sameVersion || previous?.completions !== agreement.completions) {
        setPaired({ scope: goalScope, completions: agreement.completions, summary: agreement.summary });
      }
      return;
    }
    // A continuing disagreement gets one additional read for this cursor.
    // A settled request alone cannot establish that its result is current.
    if (agreement.newerGoal || goalArrivedFirst || retried.current === goalScope) return;
    retried.current = goalScope;
    void readGoals({ cancelRefetch: false });
  }, [settled, agreement, checkingGoals, goalScope, goalArrivedFirst, sameVersion, previous, readGoals]);
  const nowUnixMs = referenceNowUnixMs(readClockOffsetUnixMs(modelData));
  const taskOwnerName = useMemo(() => projectOwnerNames(
    modelQuery.isError || overview.isError ? undefined : modelData, overview.data,
  ), [modelQuery.isError, overview.isError, modelData, overview.data]);

  const derived = useMemo(() => deriveProjectOverview({
    projectKey: project,
    projectEntry,
    overview: overview.data,
    model: modelData,
    timeZone: displayTimeZone,
    referenceUnixMs: nowUnixMs,
  }), [project, projectEntry, overview.data, modelData, displayTimeZone, nowUnixMs]);

  // Use the same identity, active task and recipient checks as the inbox. In
  // particular, the first allowed responder may be someone else.
  const myAnswers = useMemo(() => {
    const keys = new Map<string, string>();
    if (!isUsableInboxModel(modelData) || modelQuery.isError || !freshnessIsHealthy(modelData.freshness)
      || derived.coverage.orderingIncomparable || !derived.kpis.decisions.items.length) return keys;
    const { entries } = buildInboxModel({ models: [modelData], projects: [{ key: project, title: null }] });
    for (const entry of entries) {
      if (entry.kind === 'answer' || entry.kind === 'decision') {
        keys.set(JSON.stringify([entry.sourceId, entry.taskId]), entry.key);
      }
    }
    return keys;
  }, [modelData, modelQuery.isError, derived, project]);

  function myAnswerKey(decision: ProjectOpenDecision) {
    return myAnswers.get(JSON.stringify([decision.id, decision.taskId]));
  }

  const foldedActivity = useMemo(() => foldOperations(
    activity.data?.data?.items ?? [],
    { language, gapThresholdMs: 30 * 60 * 1000 },
  ), [activity.data, language]);

  const overviewWorkTitleById = useMemo(() => {
    const map = new Map<string, string>();
    for (const work of overview.data?.works ?? []) {
      if (work.key && typeof work.title === 'string' && work.title.trim()) {
        map.set(work.key, work.title.trim());
      }
    }
    return map;
  }, [overview.data]);

  const modelTaskTitleById = useMemo(() => {
    const map = new Map<string, string>();
    for (const task of modelData?.input?.tasks?.items ?? []) {
      if (typeof task.id === 'string' && task.id && typeof task.title === 'string' && task.title.trim()) {
        map.set(task.id, task.title.trim());
      }
    }
    return map;
  }, [modelData]);

  if (
    revoked
    || isAuthError(projects.error)
    || isAuthError(overview.error)
    || isAuthError(modelQuery.error)
    || isAuthError(periodUpdatesQuery.error)
    || isAuthError(activity.error)
  ) {
    return <ObservationForbidden />;
  }

  const primaryLoading = overview.isPending && modelQuery.isPending;
  const primaryFailed = !primaryLoading && overview.isError && !overview.data && modelQuery.isError && !modelData;
  const partialFailure = !primaryLoading && !primaryFailed && (
    overview.isError
    || modelQuery.isError
    || periodUpdatesQuery.isError
    || Boolean(overview.data && (overview.data.coverage.failed > 0 || overview.data.coverage.truncated || overview.data.coverage.scope.status === 'failed'))
    || derived.coverage.modelPartialParts.length > 0
  );
  const isEmpty = !primaryLoading && !primaryFailed && !partialFailure && !derived.coverage.orderingIncomparable
    && (overview.data?.works.length ?? 0) === 0
    && (overview.data?.workstreams.length ?? 0) === 0
    && overview.isSuccess && modelQuery.isSuccess && activity.isSuccess && !activity.data?.data.next_cursor
    && derived.taskCount.count === 0 && derived.kpis.decisions.count === 0
    && derived.recentUpdates.coverage === 'complete' && !hasGoalPage && !pastGoals.length
    && derived.recentUpdates.items.length === 0
    && derived.kpis.decisions.items.length === 0
    && (foldedActivity.uniqueEvents.length === 0);
  const showUnknownNotice = !primaryLoading && !primaryFailed && !partialFailure && !isEmpty
    && (derived.coverage.orderingIncomparable || derived.coverage.hasUnknownFacts);

  const scopeQuery = `scope=${encodeURIComponent(project)}`;
  const activeDetail = asDetailId(searchParams.get('detail'));

  function setDetailParam(nextDetail: ProjectOverviewKpiId | null) {
    const next = new URLSearchParams(searchParams);
    if (nextDetail === null) next.delete('detail');
    else next.set('detail', nextDetail);
    setSearchParams(next, { state: { ...location.state, projectList: { ...location.state?.projectList, first: false } } });
  }

  function openTab(tab: string, extra?: Record<string, string>) {
    const next = new URLSearchParams(searchParams);
    next.set('tab', tab);
    next.delete('detail');
    next.delete('page');
    next.delete('work');
    next.delete('view');
    if (extra) {
      for (const [k, v] of Object.entries(extra)) next.set(k, v);
    } else {
      next.delete('stream');
    }
    setSearchParams(next, { state: { ...location.state, projectList: { ...location.state?.projectList, first: false } } });
  }

  function openDecision(decision: ProjectOpenDecision) {
    const key = myAnswerKey(decision) ?? decision.inboxDetailKey;
    if (key) {
      open(`/inbox?${scopeQuery}&detail=${encodeURIComponent(key)}`);
      return;
    }
    if (decision.taskId) {
      open(taskPath(project, decision.taskId));
      return;
    }
    if (decision.id) open(`/inbox?${scopeQuery}&item=${encodeURIComponent(decision.id)}`);
  }

  function openTask(task: DerivedTask) {
    if (task.id) open(taskPath(project, task.id));
  }

  function actorText(event: OperationEvent): string {
    const recordedName = typeof event.actor?.display_name === 'string' ? event.actor.display_name.trim() : '';
    const name = recordedName && readsAsName(recordedName) ? recordedName : t('activity.unregisteredName');
    const recordedClient = typeof event.client?.display_name === 'string' ? event.client.display_name.trim() : '';
    if (!recordedClient || !readsAsName(recordedClient)) return name;
    return event.client_id
      ? t('activity.actorByClient', { client: recordedClient, name })
      : t('activity.actorViaClient', { client: recordedClient, name });
  }

  function activityTaskTitle(workId: string | null): string | null {
    if (!workId) return null;
    const raw = overviewWorkTitleById.get(workId) ?? modelTaskTitleById.get(workId);
    if (!raw || raw === workId) return null;
    return workLabel(raw, { language, recordedTitle: true }).text;
  }

  function retryFailed() {
    if (overview.isError) void overview.refetch();
    if (modelQuery.isError) void modelQuery.refetch();
    if (periodUpdatesQuery.isError) void periodUpdatesQuery.refetch();
    if (activity.isError) void activity.refetch();
  }

  if (primaryLoading) {
    return (
      <div className="project-overview" data-testid="page-project-overview">
        <div className="project-overview-state" data-testid="project-overview-loading">
          {t('projectOverview.loading')}
        </div>
      </div>
    );
  }

  if (primaryFailed) {
    return (
      <div className="project-overview" data-testid="page-project-overview">
        <Notice
          tone="warning"
          title={t('projectOverview.failedTitle')}
          extra={<Button size="small" onClick={retryFailed}>{t('projectOverview.retry')}</Button>}
          className="project-overview-notice"
        >
          {t('projectOverview.failedDescription')}
        </Notice>
        <div className="project-coverage-footer" data-testid="project-coverage">
          <FreshnessBadge freshness={FAILED_FRESHNESS} />
        </div>
      </div>
    );
  }

  // Verdict band
  const verdictSentence = formatVerdictSentence(derived, t);
  const verdictByline = formatVerdictByline(derived, t, language, nowUnixMs, displayTimeZone);
  const verdictHealthAttr = derived.verdict.health === 'none' || derived.verdict.health === 'unknown'
    ? undefined
    : derived.verdict.health;
  const verdictLamp = derived.verdict.health === 'unknown' ? 'none' : healthLampState(derived.verdict.health);
  const verdictWord = derived.verdict.health === 'unknown' || derived.verdict.health === 'none'
    ? t('projectViews.riskUnassessed')
    : t(`display.healthStatus.${derived.verdict.health}.label`);

  // 4 KPI metrics (counts share the exact items arrays used by the detail panel)
  const { verified, claimed, review, decisions } = derived.kpis;
  const listSep = t('common.listSeparator');
  const claimedCaption = claimed.count === null
    ? t('projectOverview.countUnknown')
    : claimed.count === 0
      ? t('projectOverview.none')
      : (() => {
        const preview = claimed.items
          .slice(0, 2)
          .map((task) => shortTaskTitle(overviewWorkTitleById.get(task.id ?? '') ?? task.title, language, t('projectOverview.taskUnnamed')))
          .join(listSep);
        if (claimed.items.length <= 2) return preview;
        return language.startsWith('zh')
          ? `${preview} 等 ${claimed.items.length} 件`
          : `${preview} (+${claimed.items.length - 2} more)`;
      })();

  let reviewCaption: string;
  if (review.count === null) {
    reviewCaption = t('projectOverview.countUnknown');
  } else if (review.count === 0) {
    reviewCaption = t('projectOverview.none');
  } else if (review.reviewerNames.length === 1 && !review.reviewerUnknown) {
    reviewCaption = review.oldestDays !== null
      ? t('projectOverview.waitingAllOnOne', { name: review.reviewerNames[0], days: review.oldestDays })
      : t('projectOverview.waitingAllOnOneUnknownAge', { name: review.reviewerNames[0] });
  } else if (review.reviewerNames.length > 0 && !review.reviewerUnknown) {
    const names = review.reviewerNames.join(listSep);
    reviewCaption = review.oldestDays !== null
      ? t('projectOverview.waitingOnMany', { names, days: review.oldestDays })
      : t('projectOverview.waitingOnManyUnknownAge', { names });
  } else {
    reviewCaption = review.oldestDays !== null
      ? t('projectOverview.waitingOnReviewerRole', { days: review.oldestDays })
      : t('projectOverview.waitingOnReviewerRoleUnknownAge');
  }

  const decisionsCaption = decisions.count === null
    ? t('projectOverview.countUnknown')
    : decisions.count === 0
      ? t('projectOverview.none')
      : decisions.oldestDays !== null
        ? t('projectOverview.oldestDays', { days: decisions.oldestDays })
        : t('projectOverview.waitTimeUnknown');

  const kpiItems: KpiMetric[] = [
    {
      key: 'verified',
      label: t('projectOverview.kpiVerified'),
      value: verified.count === null ? '—' : String(verified.count),
      unit: verified.count === null ? undefined : t('projectOverview.unitItem'),
      change: {
        text: derived.taskCount.count !== null
          ? t('projectOverview.totalTasks', { count: derived.taskCount.count })
          : t('projectOverview.totalTasksUnknown'),
      },
      onOpen: verified.count !== null ? () => setDetailParam('verified') : undefined,
    },
    {
      key: 'claimed',
      label: t('projectOverview.kpiClaimed'),
      value: claimed.count === null ? '—' : String(claimed.count),
      unit: claimed.count === null ? undefined : t('projectOverview.unitItem'),
      change: {
        text: claimedCaption,
        tone: claimed.count !== null && claimed.count > 0 ? 'warn' : undefined,
      },
      onOpen: claimed.count !== null && claimed.count > 0 ? () => setDetailParam('claimed') : undefined,
    },
    {
      key: 'review',
      label: t('projectOverview.kpiReview'),
      value: review.count === null ? '—' : String(review.count),
      unit: review.count === null ? undefined : t('projectOverview.unitItem'),
      change: {
        text: reviewCaption,
        tone: review.count !== null && review.count > 0 ? 'bad' : undefined,
      },
      onOpen: review.count !== null && review.count > 0 ? () => setDetailParam('review') : undefined,
    },
    {
      key: 'decisions',
      label: t('projectOverview.kpiDecisions'),
      value: decisions.count === null ? '—' : String(decisions.count),
      unit: decisions.count === null ? undefined : t('projectOverview.unitQuestion'),
      change: { text: decisionsCaption },
      onOpen: decisions.count !== null && decisions.count > 0 ? () => setDetailParam('decisions') : undefined,
    },
  ];

  // A goal only inherits counts from tasks explicitly linked by the project.
  const taskById = new Map(derived.taskCount.items.map((task) => [task.id, task]));
  // Use the project read for both the receipt and its current review. A goal
  // preview can omit tasks and its completion total does not identify reviewers.
  const simulatedCompletions = !modelQuery.isError && claimed.count !== null
    && modelData?.input.tasks.coverage === 'complete' && modelData.input.reviewRounds.coverage === 'complete'
    ? modelData.input.tasks.items.filter((task) => task.id && task.simulatedCompletion === true
      && task.runtimeState === 'completed' && taskById.get(task.id)?.status === 'claimed').length
    : 0;
  const waitingIds = new Set(derived.derived?.waits.map((wait) => wait.task.id));
  const goalRows: RowListItem[] = visibleGoals.map((goal) => {
    const linked = (goal.tasks ?? []).flatMap((link) => {
      const task = taskById.get(link.work_id ?? '') ?? taskById.get(link.key ?? '');
      return task ? [task] : [];
    });
    const complete = !goal.tasks_next_cursor && !goal.hidden_task_count && goal.tasks
      && new Set(linked.map((task) => task.id)).size === linked.length
      && linked.length === (goal.task_total ?? goal.tasks.length)
      && !derived.coverage.orderingIncomparable && linked.every((task) => task.status !== 'unknown');
    const owners = new Set(linked.flatMap((task) => {
      const name = task.owner?.displayName;
      return name && readsAsName(name) ? [name] : [];
    }));
    const waiting = linked.filter((task) => task.id && waitingIds.has(task.id)).length;
    const progress = goal.progress && checkingGoals ? t('projectOverview.completionUnknown')
      : goal.progress ? goalProgressText(goal.progress, goal.hidden_task_count ?? 0, t)
      : !complete ? t('projectViews.tasksPartial')
      : linked.length === 0 ? t('projectViews.noGoalTasks')
        : t('projectViews.goalTasks', { verified: linked.filter((task) => task.status === 'verified').length, total: linked.length });
    return {
      key: goal.goal_id,
      title: goal.title === goal.goal_id ? t('projectViews.goalUnknown')
        : workLabel(goal.title, { language, recordedTitle: true, fallback: t('projectViews.goalUnknown') }).text,
      meta: [
        progress,
        waiting && complete ? t('projectViews.goalWaiting', { count: waiting }) : null,
        owners.size ? t('projectViews.goalOwners', { names: [...owners].join(listSep) }) : null,
      ].filter(Boolean).join(' · '),
      onOpen: () => open(`/goals/${encodeURIComponent(goal.goal_id)}?${scopeQuery}`),
    };
  });

  const topRisk = modelQuery.isError ? null : derived.topRisk;

  function openTopRisk(risk: ProjectTopRisk) {
    if (risk.taskId) {
      open(taskPath(project, risk.taskId));
      return;
    }
    if (risk.decision) {
      openDecision(risk.decision);
    }
  }

  function formatTopRiskReason(risk: ProjectTopRisk): string {
    if (risk.kind === 'follow_up' && risk.followUpReason) {
      return t(`followUp.${risk.followUpReason}`);
    }
    if (risk.kind === 'returned') return t('projectOverview.topRisk.returned');
    if (risk.kind === 'review') {
      if (risk.downstreamCount > 0) {
        return t('projectOverview.topRisk.reviewBlocking', { count: risk.downstreamCount });
      }
      if (risk.waitDays !== null && risk.waitDays > 0) {
        return t('projectOverview.topRisk.reviewDays', { days: risk.waitDays });
      }
      return t('projectOverview.topRisk.review');
    }
    if (risk.kind === 'stalled') return t('projectOverview.topRisk.stalled');
    if (risk.kind === 'waiting') return t('projectOverview.topRisk.waiting');
    return t('projectOverview.topRisk.decision');
  }

  function deliverabilityTagColor(status: DeliverabilityStatus): 'success' | 'warning' | 'processing' | 'default' {
    if (status === 'ready') return 'success';
    if (status === 'blocked') return 'warning';
    if (status === 'in_progress') return 'processing';
    return 'default';
  }

  function deliverabilityLabel(status: DeliverabilityStatus): string {
    if (status === 'ready') return t('projectOverview.deliverability.ready');
    if (status === 'blocked') return t('projectOverview.deliverability.blocked');
    if (status === 'in_progress') return t('projectOverview.deliverability.inProgress');
    return t('projectOverview.deliverability.unknown');
  }

  const historicalQuery = historicalSearch.trim().toLocaleLowerCase();
  const filteredHistoricalWorks = derived.historicalWorks.filter((item: HistoricalWorkEntry) => {
    if (!historicalQuery) return true;
    const title = (item.title ?? '').toLocaleLowerCase();
    const owner = (item.ownerName ?? '').toLocaleLowerCase();
    return title.includes(historicalQuery)
      || owner.includes(historicalQuery)
      || item.id.toLocaleLowerCase().includes(historicalQuery);
  });
  const historicalRows: RowListItem[] = filteredHistoricalWorks.map((item) => ({
    key: item.id,
    title: fullTaskTitle(item.title, language, t('projectOverview.taskUnnamed')),
    meta: item.ownerName ?? undefined,
    trailing: <Tag color="default">{t(`projectOverview.historical.states.${item.state}`)}</Tag>,
    onOpen: () => open(taskPath(project, item.id)),
  }));

  // Workstreams table rows
  const workstreamRows: DataTableRow[] = derived.workstreams.map((stream) => {
    const streamLabel = workLabel(stream.title ?? stream.id, {
      language,
      recordedTitle: Boolean(stream.title),
      fallback: humanText('workstreamUnnamed', language),
    }).text;
    const blockedText = stream.blockedTasks.length > 0
      ? stream.blockedTasks
        .slice(0, BLOCKED_TITLES_LIMIT)
        .map((task) => shortTaskTitle(overviewWorkTitleById.get(task.id ?? '') ?? task.title, language, t('projectOverview.taskUnnamed')))
        .join(listSep)
      : stream.counts === null || partialFailure || derived.coverage.modelUnreadParts.length
        ? t('projectOverview.countUnknown') : t('projectOverview.noBlocked');

    return {
      key: stream.id,
      testId: `workstream-row-${stream.id}`,
      onOpen: () => openTab('plan', { stream: stream.id }),
      cells: [
        <span className="project-stream-name">{streamLabel}</span>,
        stream.counts !== null
          ? <CompletionBar counts={stream.counts} />
          : <span className="project-overview-sm">{t('projectOverview.completionUnknown')}</span>,
        <span className="project-overview-sm">{blockedText}</span>,
      ],
    };
  });

  // Within each group keep the oldest unanswered questions first.
  const orderedDecisions = [...decisions.items]
    .sort((a, b) => Number(Boolean(myAnswerKey(b))) - Number(Boolean(myAnswerKey(a))));
  const railDecisions = allQuestions ? orderedDecisions : orderedDecisions.slice(0, WAITING_ANSWERS_LIMIT);

  const feedback = overview.isError || modelQuery.isError ? [] : derived.feedbackTasks;
  const railFeedback = allFeedback ? feedback : feedback.slice(0, WAITING_ANSWERS_LIMIT);
  const showQuestions = decisions.count !== 0 || railDecisions.length > 0 || feedback.length === 0;

  function waitingMeta(decision: ProjectOpenDecision) {
    const who = myAnswerKey(decision) ? t('projectViews.myAnswer')
      : decision.responderNames.length > 0
        ? t('projectOverview.waitingOnPerson', { name: decision.responderNames.join(listSep) })
        : t('projectOverview.waitingOnAnyone');
    const age = decision.durationDays === null ? t('projectOverview.waitingAgeUnknown')
      : decision.durationDays === 0 ? t('projectViews.lessThanDay')
        : decision.durationDays === 1 ? t('projectOverview.waitingOneDay')
          : t('projectOverview.waitingDays', { days: decision.durationDays });
    return t('projectOverview.waitingMeta', { who, age });
  }

  // KPI detail panel (opens from any clickable KPI; row count === KPI count)
  let detailPanel: ReactNode = null;
  if (activeDetail) {
    const detailTitle = t(`projectOverview.detailTitles.${activeDetail}`);
    if (activeDetail === 'decisions') {
      const items = orderedDecisions;
      const listItems: RowListItem[] = items.map((item, idx) => ({
        key: item.id ?? `decision-${idx}`,
        title: item.question ?? t('projectOverview.questionFallback'),
        meta: waitingMeta(item),
        onOpen: item.id || item.inboxDetailKey || item.taskId ? () => openDecision(item) : undefined,
      }));
      detailPanel = (
        <div
          className="project-metric-detail"
          data-testid="project-overview-metric-detail"
          data-metric={activeDetail}
          data-count={items.length}
        >
          <Section
            title={detailTitle}
            count={items.length}
            className="project-overview-section"
            extra={(
              <div className="project-metric-detail-actions">
                <button type="button" className="project-link-btn" onClick={() => openTab('knowledge')}>
                  {t('projectOverview.openInKnowledge')}
                  <DisplayIcon icon={ArrowRightIcon} />
                </button>
                <button
                  type="button"
                  className="project-link-btn"
                  data-testid="project-overview-detail-back"
                  onClick={() => setDetailParam(null)}
                >
                  <DisplayIcon icon={ArrowLeftIcon} />
                  {t('projectOverview.detailBack')}
                </button>
              </div>
            )}
          >
            <RowList
              items={listItems}
              empty={<div className="project-overview-empty">{t('projectOverview.detailEmpty')}</div>}
            />
          </Section>
        </div>
      );
    } else {
      const tasks = activeDetail === 'verified' ? verified.items
        : activeDetail === 'claimed' ? claimed.items
          : review.items;
      const listItems: RowListItem[] = tasks.map((task, idx) => ({
        key: task.id ?? `${activeDetail}-${idx}`,
        title: fullTaskTitle(overviewWorkTitleById.get(task.id ?? '') ?? task.title, language, t('projectOverview.taskUnnamed')),
        meta: taskOwnerName(task) ?? undefined,
        trailing: <TaskStatusTag status={task.status} />,
        onOpen: task.id ? () => openTask(task) : undefined,
      }));
      detailPanel = (
        <div
          className="project-metric-detail"
          data-testid="project-overview-metric-detail"
          data-metric={activeDetail}
          data-count={tasks.length}
        >
          <Section
            title={detailTitle}
            count={tasks.length}
            className="project-overview-section"
            extra={(
              <div className="project-metric-detail-actions">
                <button type="button" className="project-link-btn" onClick={() => openTab('plan')}>
                  {t('projectOverview.openInPlan')}
                  <DisplayIcon icon={ArrowRightIcon} />
                </button>
                <button
                  type="button"
                  className="project-link-btn"
                  data-testid="project-overview-detail-back"
                  onClick={() => setDetailParam(null)}
                >
                  <DisplayIcon icon={ArrowLeftIcon} />
                  {t('projectOverview.detailBack')}
                </button>
              </div>
            )}
          >
            <RowList
              items={listItems}
              empty={<div className="project-overview-empty">{t('projectOverview.detailEmpty')}</div>}
            />
          </Section>
        </div>
      );
    }
  }

  // Recent activity (at most 6 unique folded operations)
  const activityErrorCode = (activity.error as { code?: string } | null)?.code;
  const activityEvents = foldedActivity.uniqueEvents.slice(0, RECENT_ACTIVITY_LIMIT);
  const hasDuplicateActivity = foldedActivity.disclosures.some((item) => item.code === 'duplicate-id');
  let activityBody: ReactNode;
  if (activity.isPending && !activity.data) {
    activityBody = <div className="project-overview-empty" data-testid="activity-loading">{t('common.loading')}</div>;
  } else if (activityErrorCode === 'Unsupported') {
    activityBody = <div className="project-overview-empty" data-testid="activity-unavailable">{t('projectOverview.activity.unavailable')}</div>;
  } else if (activity.isError && activityEvents.length === 0) {
    activityBody = (
      <div className="project-overview-empty" data-testid="activity-failed">
        {t('activity.readFailed')}
      </div>
    );
  } else if (activityEvents.length === 0 && activity.data?.data.next_cursor != null) {
    activityBody = null;
  } else if (activityEvents.length === 0 && (activity.data?.data.scope === 'self'
    || derived.coverage.modelRestrictedParts.includes('activity'))) {
    activityBody = <div className="project-overview-empty" data-testid="activity-restricted">{t('projectOverview.noVisibleActivity')}</div>;
  } else if (activityEvents.length === 0) {
    activityBody = <div className="project-overview-empty" data-testid="activity-empty">{t('projectOverview.noActivity')}</div>;
  } else {
    activityBody = (
      <ul className="project-activity-rows" data-testid="project-recent-changes">
        {activityEvents.map((event, idx) => {
          const actor = actorText(event);
          const action = operationWord(event.action, { language }).text;
          const taskTitle = activityTaskTitle(event.work_id);
          const validTime = Number.isFinite(event.created_at_unix_ms);
          const when = validTime
            ? compactTimeText(event.created_at_unix_ms, { language, nowUnixMs, timeZone: displayTimeZone })
            : t('activity.timeNotRecorded');
          const exact = validTime
            ? absoluteTimeText(event.created_at_unix_ms, { language, timeZone: displayTimeZone }).text
            : undefined;
          const unknownResult = event.result === 'unknown';
          const inner = (
            <>
              <div className="project-activity-body">
                <div className="project-activity-line">
                  <strong className="project-activity-actor">{actor}</strong>
                  {' '}
                  <span>{action}</span>
                  {unknownResult ? (
                    <>
                      {' · '}
                      <span className="project-overview-dim">{t('recentChanges.unknown')}</span>
                    </>
                  ) : null}
                </div>
                {taskTitle ? <div className="project-activity-task">{taskTitle}</div> : null}
              </div>
              <span className="project-activity-when" title={exact}>{when}</span>
            </>
          );
          return (
            <li key={event.id ?? `evt-${idx}`} className="project-activity-item" data-testid="project-activity-row">
              {event.work_id ? (
                <button
                  type="button"
                  className="project-activity-control"
                  onClick={() => open(taskPath(project, event.work_id!))}
                >
                  {inner}
                </button>
              ) : (
                <div className="project-activity-control">{inner}</div>
              )}
            </li>
          );
        })}
      </ul>
    );
  }

  // Past updates (recent 3 periods)
  const updateItems: RowListItem[] = derived.recentUpdates.items.map((update, idx) => ({
    key: update.id ?? `upd-${idx}`,
    leading: <StatusLamp lamp={healthLampState(update.status === 'unknown' ? 'none' : update.status)} />,
    title: <span data-reporter-text="">{update.summary ?? t('projectOverview.updateSummaryFallback')}</span>,
    meta: formatUpdateRowMeta(update, t, language, nowUnixMs, displayTimeZone) ?? undefined,
    onOpen: update.id ? () => open(`/updates/${encodeURIComponent(update.id!)}?${scopeQuery}`) : undefined,
  }));

  // Coverage & freshness footer disclosures (preserving all existing read coverage testIds)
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

  return (
    <div className="project-overview" data-testid="page-project-overview">
      {partialFailure ? (
        <Notice
          tone="warning"
          title={t('projectOverview.partialTitle')}
          extra={overview.isError || modelQuery.isError || periodUpdatesQuery.isError ? (
            <Button size="small" onClick={retryFailed}>{t('projectOverview.retry')}</Button>
          ) : undefined}
          className="project-overview-notice"
        >
          <span data-testid="project-overview-partial">{t('projectOverview.partialDescription')}</span>
        </Notice>
      ) : null}

      {isEmpty ? (
        <Notice
          tone="info"
          title={t('projectOverview.emptyTitle')}
          className="project-overview-notice"
        >
          <span data-testid="project-overview-empty">{t('projectOverview.emptyDescription')}</span>
        </Notice>
      ) : null}

      <section className="project-inst" data-testid="project-instrument">
        <div className="project-inst-body" data-questions={railDecisions.length > 0 || feedback.length > 0}>
          <section className="project-rail" data-testid="project-waiting-answers">
            {showQuestions ? <div className="project-rail-head">
              <h2>{t('projectOverview.waitingAnswersTitle')}</h2>
              <span className="project-rail-count" data-testid="project-waiting-answers-count">
                {decisions.count === null ? '—' : decisions.count}
              </span>
            </div> : null}
            {decisions.count === null && railDecisions.length === 0 ? (
              <div className="project-overview-empty" data-testid="project-waiting-answers-unknown">
                {t('projectOverview.waitingAnswersUnknown')}
              </div>
            ) : showQuestions && railDecisions.length === 0 ? (
              <div className="project-overview-empty" data-testid="project-waiting-answers-empty">
                {t('projectOverview.noWaitingAnswers')}
              </div>
            ) : (
              railDecisions.map((decision, idx) => {
                return (
                  <button
                    key={decision.id ?? `rail-decision-${idx}`}
                    type="button"
                    className="project-answer-card"
                    data-personal={myAnswerKey(decision) ? true : undefined}
                    data-testid="project-waiting-answer-item"
                    disabled={!decision.id && !decision.inboxDetailKey && !decision.taskId}
                    onClick={() => openDecision(decision)}
                  >
                    <span className="project-answer-title">
                      {decision.question ?? t('projectOverview.questionFallback')}
                    </span>
                    <span className="project-answer-age">
                      {waitingMeta(decision)}
                    </span>
                    {decision.id || decision.inboxDetailKey || decision.taskId ? <DisplayIcon icon={ArrowRightIcon} /> : null}
                  </button>
                );
              })
            )}
            {decisions.items.length > WAITING_ANSWERS_LIMIT ? (
              <button type="button" className="project-link-btn" aria-expanded={allQuestions}
                onClick={() => setAllQuestions(value => !value)}>
                {t(allQuestions ? 'projectViews.fewerQuestions' : 'projectViews.allQuestions')}
              </button>
            ) : null}
            {feedback.length > 0 ? (
              <div className="project-rail-head">
                <h2>{t('projectOverview.feedbackTitle')}</h2>
                <span className="project-rail-count">{feedback.length}</span>
              </div>
            ) : null}
            {railFeedback.map(task => {
              const owner = taskOwnerName(task);
              return (
                <button
                  key={task.id}
                  type="button"
                  className="project-answer-card"
                  data-testid="project-feedback-item"
                  onClick={() => openTask(task)}
                >
                  <span className="project-answer-title">
                    {fullTaskTitle(task.title, language, t('projectOverview.taskUnnamed'))}
                  </span>
                  {owner ? <span className="project-answer-age">{owner}</span> : null}
                  <DisplayIcon icon={ArrowRightIcon} />
                </button>
              );
            })}
            {feedback.length > WAITING_ANSWERS_LIMIT ? (
              <button type="button" className="project-link-btn" aria-expanded={allFeedback}
                onClick={() => setAllFeedback(value => !value)}>
                {t(allFeedback ? 'projectOverview.fewerFeedbackTasks' : 'projectOverview.allFeedbackTasks')}
              </button>
            ) : null}
          </section>
          <div className="project-inst-top" data-health={verdictHealthAttr} data-testid="project-verdict">
            <div className="project-verdict">
              <span className="project-verdict-word" data-health={verdictHealthAttr} data-testid="project-verdict-word">
                <StatusLamp lamp={verdictLamp} />
                {verdictWord}
              </span>
              <p
                className="project-verdict-say"
                data-testid="project-verdict-sentence"
                data-reporter-text={verdictSentence.reporterText ? '' : undefined}
              >
                {verdictSentence.text}
              </p>
              {derived.verdict.kind !== 'unknown' ? (
                <div className="project-verdict-by" data-testid="project-verdict-byline">
                  {derived.recentUpdates.total === 0 ? t('projectViews.noReport') : verdictByline}
                </div>
              ) : null}
              {!isEmpty ? (
                <div
                  className="project-deliverability-banner"
                  data-testid="project-deliverability-banner"
                  data-deliverability={derived.deliverability.status}
                >
                  <div className="project-deliverability-row">
                    <Tag
                      color={deliverabilityTagColor(derived.deliverability.status)}
                      data-testid="project-deliverability-status"
                    >
                      {deliverabilityLabel(derived.deliverability.status)}
                    </Tag>
                    {derived.deliverability.totalCount !== null
                      && derived.deliverability.totalCount > 0
                      && derived.deliverability.verifiedCount !== null ? (
                      <span
                        className="project-deliverability-progress"
                        data-testid="project-deliverability-progress"
                      >
                        {derived.deliverability.personalBaselineVerifiedCount > 0
                          ? t('projectOverview.deliverability.progressSummaryWithPersonal', {
                            verified: derived.deliverability.verifiedCount,
                            total: derived.deliverability.totalCount,
                            personal: derived.deliverability.personalBaselineVerifiedCount,
                          })
                          : t('projectOverview.deliverability.progressSummary', {
                            verified: derived.deliverability.verifiedCount,
                            total: derived.deliverability.totalCount,
                          })}
                      </span>
                    ) : null}
                    {derived.historicalWorks.length > 0
                      && derived.historicalWorks.every((entry) => entry.state === 'archived') ? (
                      <Tag color="default" data-testid="project-personal-baseline-badge">
                        {t('projectOverview.deliverability.personalBaselineCount', {
                          count: derived.historicalWorks.length,
                        })}
                      </Tag>
                    ) : null}
                  </div>
                  {simulatedCompletions > 0 ? (
                    <span className="project-status-note" data-testid="project-simulated-completions">
                      {t('projectOverview.deliverability.simulatedCompleted', { count: simulatedCompletions })}
                    </span>
                  ) : null}
                  {topRisk ? (
                    <div className="project-deliverability-risk">
                      <span className="project-top-risk-label">{t('projectOverview.topRisk.label')}</span>
                      <button
                        type="button"
                        className="project-link-btn project-top-risk-btn"
                        data-testid="project-top-risk"
                        onClick={() => openTopRisk(topRisk)}
                      >
                        {fullTaskTitle(topRisk.taskTitle, language, t('projectOverview.taskUnnamed'))} · {formatTopRiskReason(topRisk)}
                        <DisplayIcon icon={ArrowRightIcon} />
                      </button>
                    </div>
                  ) : derived.deliverability.status === 'ready' ? (
                    <span className="project-top-risk-clear" data-testid="project-top-risk-clear">
                      {t('projectOverview.topRisk.none')}
                    </span>
                  ) : null}
                </div>
              ) : null}
              {showUnknownNotice ? (
                <p className="project-status-note" data-testid="project-overview-unknown">
                  {t('projectOverview.unknownDescription')}
                </p>
              ) : null}
            </div>
          </div>
        </div>
        <div className="project-why" data-testid="project-workstreams">
          {hasGoalPage ? (
            <div data-testid="project-delivery-goals">
              {singleGoalInHeader ? (
                <p className="project-goal-progress">{goalRows[0].meta}</p>
              ) : (
                <>
                  <div className="project-why-head"><h2>{t('projectViews.goals')}</h2></div>
                  <RowList items={goalRows} empty={goals.isPending ? t('common.loading') : t('projectViews.goalPartial')} />
                </>
              )}
              {goals.isError ? <Button onClick={() => void goals.refetch()}>{t('projects.retry')}</Button> : null}
              {goalCursors.length > 0 ? (
                <Button onClick={() => pageGoals(goalCursors.slice(0, -1))}>{t('projectViews.goalPrevious')}</Button>
              ) : null}
              {hasMoreNamedGoals && goalPage?.next_cursor && !goalCursors.includes(goalPage.next_cursor) ? (
                <Button onClick={() => pageGoals([...goalCursors, goalPage.next_cursor!])}>{t('projectViews.goalMore')}</Button>
              ) : null}
            </div>
          ) : null}
          {(!hasGoalPage || workstreamRows.length > 1) && workstreamRows.length > 0 ? (
            <>
              <div className="project-why-head">
                <h2 data-testid="project-workstreams-title">
                  {derived.workstreamCount !== null
                    ? t('projectOverview.streamsTitle', { count: derived.workstreamCount })
                    : t('projectOverview.streamsTitleUnknown')}
                </h2>
                {derived.workstreams.some((stream) => stream.counts) ? <CompletionLegend /> : null}
              </div>
              <div className="project-why-table" data-testid="project-progress-table">
                <DataTable
                  columns={[
                    { key: 'stream', width: 120 },
                    { key: 'completion' },
                    { key: 'blocked', width: 220, hideOnSmall: true },
                  ]}
                  rows={workstreamRows}
                  navigationWidth={36}
                  stickyNavigation={false}
                  empty={<div className="project-overview-empty">{t('projectOverview.streamsEmpty')}</div>}
                />
              </div>
            </>
          ) : null}
          <div className="project-why-foot">
            <button type="button" className="project-link-btn" data-testid="project-plan-link" onClick={() => openTab('plan')}>
              {t('projectViews.plan')}
              <DisplayIcon icon={ArrowRightIcon} />
            </button>
            <button type="button" className="project-link-btn" data-testid="project-map-link" onClick={() => openTab('deps', { view: 'map' })}>
              {t('projectViews.map')}
              <DisplayIcon icon={ArrowRightIcon} />
            </button>
            <button
              type="button"
              className="project-link-btn"
              data-testid="project-deps-link"
              onClick={() => openTab('deps')}
            >
              {t('projectViews.blockers')}
              <DisplayIcon icon={ArrowRightIcon} />
            </button>
            <button
              type="button"
              className="project-link-btn project-historical-toggle"
              data-testid="toggle-historical-works"
              aria-pressed={showHistorical}
              onClick={() => setShowHistorical((prev) => !prev)}
            >
              {showHistorical
                ? t('projectOverview.historical.toggleHide')
                : derived.historicalWorks.length > 0
                  && derived.historicalWorks.every((entry) => entry.state === 'archived')
                  ? t('projectOverview.historical.toggleShowBaseline', { count: derived.historicalWorks.length })
                  : t('projectOverview.historical.toggleShow', { count: derived.historicalWorks.length })}
            </button>
          </div>
        </div>
        {showHistorical ? (
          <section className="project-historical-panel" data-testid="historical-works-panel">
            <div className="project-historical-head">
              <div className="project-historical-title-group">
                <h2>{t('projectOverview.historical.title')}</h2>
                <span className="project-overview-sm">{t('projectOverview.historical.hiddenNote')}</span>
              </div>
              {derived.historicalWorks.length > 0 ? (
                <Input
                  allowClear
                  value={historicalSearch}
                  onChange={(event) => setHistoricalSearch(event.target.value)}
                  aria-label={t('projectOverview.historical.searchLabel')}
                  placeholder={t('projectOverview.historical.searchPlaceholder')}
                  className="project-historical-search"
                  data-testid="historical-works-search"
                />
              ) : null}
            </div>
            <RowList
              items={historicalRows}
              empty={(
                <div className="project-overview-empty">
                  {t(derived.historicalWorks.length === 0
                    ? 'projectOverview.historical.emptyNone'
                    : 'projectOverview.historical.emptyMatch')}
                </div>
              )}
            />
          </section>
        ) : null}
        <details className="project-stats" open={activeDetail ? true : undefined}>
          <summary>{t(pastGoals.length ? 'goals.statsAndHistory' : 'projectViews.metrics')}</summary>
          <KpiStrip items={kpiItems} />
          {pastGoals.length ? (
            <RowList items={pastGoals.map((goal) => ({
              key: goal.goal_id,
              title: goal.title === goal.goal_id ? t('projectViews.goalUnknown')
                : workLabel(goal.title, { language, recordedTitle: true, fallback: t('projectViews.goalUnknown') }).text,
              meta: t(`goalDetail.statusLabels.${historicalState(goal.status) ?? 'unknown'}`),
              onOpen: () => open(`/goals/${encodeURIComponent(goal.goal_id)}?${scopeQuery}`),
            }))} />
          ) : null}
        </details>
      </section>

      {detailPanel}

      <div className="project-overview-cols" data-reports={updateItems.length > 0}>
        <div className="project-overview-stack">
          <div data-testid="project-activity">
            <Section
              title={t('projectViews.changes')}
              className="project-overview-section"
              extra={canReadAudit && (foldedActivity.uniqueEvents.length > RECENT_ACTIVITY_LIMIT || activity.data?.data.next_cursor) ? (
                <button
                  type="button"
                  className="project-link-btn"
                  data-testid="project-activity-all"
                  onClick={() => navigate(`/activity?project=${encodeURIComponent(project)}&${scopeQuery}`)}
                >
                  {t('projectOverview.viewAll')}
                  <DisplayIcon icon={ArrowRightIcon} />
                </button>
              ) : undefined}
            >
              {activityBody}
              {activity.isError && activityEvents.length > 0 ? (
                <div className="project-activity-note" data-testid="activity-partial">
                  {t('activity.partialRead')}
                </div>
              ) : null}
              {activity.data?.data.next_cursor != null ? (
                <div className="project-activity-note" data-testid="activity-more">
                  {t('projectOverview.activity.earlier')}
                </div>
              ) : null}
              {hasDuplicateActivity ? (
                <div className="project-activity-note" data-testid="activity-duplicates">
                  {t('projectOverview.activityDuplicateNote')}
                </div>
              ) : null}
            </Section>
          </div>
        </div>

        {updateItems.length > 0 ? (
          <div className="project-updates-list" data-testid="project-updates">
            <Section
              title={t('projectOverview.pastUpdatesTitle')}
              count={derived.recentUpdates.total ?? undefined}
              className="project-overview-section"
              extra={derived.recentUpdates.total === null || derived.recentUpdates.total > updateItems.length ? (
                <button type="button" className="project-link-btn" onClick={() => open(`/updates?${scopeQuery}`)}>
                  {t('projectViews.history')}
                  <DisplayIcon icon={ArrowRightIcon} />
                </button>
              ) : undefined}
            >
              <RowList items={updateItems} />
            </Section>
          </div>
        ) : null}
      </div>

      {failedStreams.length > 0
        || truncated
        || derived.coverage.modelPartialParts.length > 0
        || derived.coverage.modelUnreadParts.length > 0
        || derived.coverage.modelRestrictedParts.length > 0
        || (overviewCoverage && overviewCoverage.works_total == null)
        || (freshness && !freshnessIsHealthy(freshness)) ? (
        <footer className="project-coverage-footer" data-testid="project-coverage">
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
              <div key={stream.workstream_id} className="project-coverage-stream" data-testid={`coverage-stream-${stream.workstream_id}`}>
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
            <div data-testid="project-coverage-unread">
              {t('projectOverview.coverage.unread')}
            </div>
          ) : null}
          {derived.coverage.modelPartialParts.length > 0 ? (
            <div data-testid="project-coverage-model-partial">
              {t('projectOverview.modelCoveragePartial', { parts: partNames(derived.coverage.modelPartialParts, t) })}
            </div>
          ) : null}
          {derived.coverage.modelUnreadParts.length > 0 ? (
            <div data-testid="project-coverage-model-unread">
              {t('projectOverview.modelCoverageUnread', { parts: partNames(derived.coverage.modelUnreadParts, t) })}
            </div>
          ) : null}
          {derived.coverage.modelRestrictedParts.length > 0 ? (
            <div data-testid="project-coverage-model-restricted">
              {t('projectOverview.modelCoverageRestricted', { parts: partNames(derived.coverage.modelRestrictedParts, t) })}
            </div>
          ) : null}
        </footer>
      ) : null}
    </div>
  );
}
