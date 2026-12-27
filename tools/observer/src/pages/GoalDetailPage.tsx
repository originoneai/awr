import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Button } from 'antd';
import type { TFunction } from 'i18next';
import { useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useNavigate, useParams, useSearchParams } from 'react-router';
import { FreshnessBadge, freshnessIsHealthy } from '../components/FreshnessBadge';
import { AcceptanceList, type AcceptanceItem, type AcceptanceItemStatus } from '../components/display/AcceptanceList';
import { CompletionBar, type CompletionCounts } from '../components/display/CompletionBar';
import { DataTable, type DataTableRow } from '../components/display/DataTable';
import { EmptyState } from '../components/display/EmptyState';
import { Notice } from '../components/display/Notice';
import { PageHeader } from '../components/display/PageHeader';
import { Section } from '../components/display/Section';
import { HealthTag, TaskStatusTag, type HealthStatus } from '../components/display/StatusTag';
import { goalEffortText, goalProgressText, type GoalEffort, type GoalProgress } from '../components/projects/goal-progress';
import { historicalState } from '../core/overview/execution';
import { ObservationForbidden, PartialFailure } from '../components/states';
import { documentTitle, readableNarrative, workLabel } from '../core/observation';
import { readsAsName } from '../core/observation/owner';
import { hasObservationValue } from '../core/observation/values';
import { deriveOverview, type DerivedTask, type DerivedTaskStatus, type DerivedWait } from '../core/overview';
import { humanText } from '../i18n/human-language';
import { ApiError, apiPost, isAuthError } from '../lib/api';
import { projectLabel } from '../lib/project-label';
import { projectPath } from '../lib/project-path';
import {
  overviewModelQueryOptions,
  projectDocumentsQueryOptions,
  projectsQueryOptions,
  queryKeys,
  readQueryDefaults,
  revokeObservationReads,
  SNAPSHOT_POLL_INTERVAL_MS,
} from '../lib/queries';
import { useProjectNavigation } from '../lib/project-navigation';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import { taskPath } from '../lib/task-path';
import type { ProjectDocument, TeamProject, TeamReadResponse } from '../lib/types';
import { documentDetailPath } from './DocumentDetailPage';
import './GoalDetailPage.css';

interface GoalTaskRecord {
  outcome?: {
    completion_status: 'current' | 'stale' | 'not_completed' | 'cancelled';
    independently_verified: boolean;
    return_count: number | null;
    rework_count: number | null;
  };
  work_id: string;
  key?: string;
  title: string;
  status: string;
}

interface DemoCriterionRecord {
  criterion_id?: string;
  text: string;
  state?: string;
  evidence?: string;
}

interface RawGoalRecord {
  progress?: GoalProgress;
  effort?: GoalEffort;
  kind?: string;
  goal_id: string;
  key?: string;
  project_id?: string;
  title: string;
  status: string;
  health?: string;
  summary?: string | null;
  trend?: { direction?: string; label?: string } | null;
  department?: { id: string; name: string } | null;
  departments?: Array<{ id?: string; name?: string } | string>;
  department_reason?: string | null;
  criteria?: DemoCriterionRecord[];
  success_criteria?: string[];
  tasks?: GoalTaskRecord[];
  task_total?: number;
  hidden_task_count?: number;
  uncovered?: boolean;
}

interface GoalOrphanRecord {
  kind?: string;
  goal_id: string;
  reason: 'unknown_goal' | 'cancelled_goal' | 'archived_goal' | string;
  task: GoalTaskRecord;
}

interface GoalInspectData {
  goal?: RawGoalRecord | null;
  orphan_work?: GoalOrphanRecord[];
  total?: number;
  next_cursor?: string | null;
  truncated?: boolean;
  as_of?: {
    at_unix_ms: number;
    source_snapshot_id?: string;
    project_revision?: string;
  };
}

interface GoalsListData {
  items?: Array<RawGoalRecord | GoalOrphanRecord>;
  total?: number;
  next_cursor?: string | null;
  truncated?: boolean;
  as_of?: {
    at_unix_ms: number;
    source_snapshot_id?: string;
    project_revision?: string;
  };
}

function isBoundedSelector(value: string): boolean {
  return value.length > 0 && value.length <= 128 && !/[\x00-\x1f\x7f]/.test(value);
}

function mapRawTaskStatus(status: string | null | undefined): DerivedTaskStatus {
  const normalized = (status ?? '').trim().toLowerCase();
  switch (normalized) {
    case 'verified':
      return 'verified';
    case 'completed':
    case 'done':
    case 'claimed':
      return 'claimed';
    case 'returned':
    case 'reworking':
      return 'returned';
    case 'blocked':
      return 'waiting';
    case 'review':
    case 'reviewing':
    case 'ready_for_review':
    case 'delivered':
      return 'review';
    case 'running':
    case 'in_progress':
    case 'implementing':
    case 'testing':
    case 'starting':
    case 'integrating':
      return 'running';
    case 'stalled':
      return 'stalled';
    case 'waiting':
    case 'waiting_user':
    case 'waiting_dependency':
      return 'waiting';
    case 'ready':
      return 'ready';
    case 'planned':
    case 'draft':
    case 'open':
      return 'planned';
    default:
      return 'unknown';
  }
}

function isBlockedTaskStatus(status: DerivedTaskStatus): boolean {
  return status === 'returned' || status === 'stalled' || status === 'waiting';
}

function riskOrderOf(status: DerivedTaskStatus): number {
  switch (status) {
    case 'returned': return 0;
    case 'stalled': return 1;
    case 'waiting': return 2;
    case 'review': return 3;
    case 'claimed': return 4;
    case 'running': return 5;
    case 'ready': return 6;
    case 'planned': return 7;
    case 'unknown': return 8;
    case 'verified': return 9;
  }
}

function mapCriterionState(state: string | undefined): AcceptanceItemStatus {
  switch ((state ?? '').toLowerCase()) {
    case 'ok':
    case 'passed':
    case 'supported':
    case 'verified':
      return 'supported';
    case 'fail':
    case 'failed':
    case 'off':
      return 'failed';
    case 'wait':
    case 'waiting':
    case 'risk':
      return 'waiting';
    default:
      return 'notStarted';
  }
}

function normalizeHealth(value: string | undefined): HealthStatus | null {
  if (value === 'ok' || value === 'risk' || value === 'off' || value === 'none' || value === 'info') {
    return value;
  }
  return null;
}

type GoalStatusKey =
  | 'active'
  | 'confirmed'
  | 'proposed'
  | 'cancelled'
  | 'archived'
  | 'ok'
  | 'risk'
  | 'off'
  | 'not_updated';

const KNOWN_GOAL_STATUSES: ReadonlySet<string> = new Set<GoalStatusKey>([
  'active', 'confirmed', 'proposed', 'cancelled', 'archived',
  'ok', 'risk', 'off', 'not_updated',
]);

function goalStatusText(status: string, t: TFunction): string {
  const key = historicalState(status) ?? status.toLowerCase();
  if (KNOWN_GOAL_STATUSES.has(key)) {
    return t(`goalDetail.statusLabels.${key as GoalStatusKey}`);
  }
  return t('goalDetail.statusLabels.unknown');
}

function goalLifecycleHealth(status: string): HealthStatus {
  switch (status.toLowerCase()) {
    case 'confirmed':
    case 'ok':
      return 'ok';
    case 'active':
      return 'info';
    case 'risk':
    case 'proposed':
    case 'not_updated':
      return 'risk';
    case 'cancelled':
    case 'off':
      return 'off';
    default:
      return 'none';
  }
}

function findGoalSourceDocument(documents: readonly ProjectDocument[]): ProjectDocument | null {
  if (documents.length === 0) return null;
  const byPath = documents.find((doc) => typeof doc.path === 'string' && /(?:^|\/)goals\.md$/i.test(doc.path));
  if (byPath) return byPath;
  const byName = documents.find((doc) => {
    const haystack = `${doc.name ?? ''} ${doc.summary ?? ''}`.toLowerCase();
    return haystack.includes('目标') || haystack.includes('goal');
  });
  return byName ?? null;
}

function safeDisplayText(value: string | null | undefined, language: string, fallback: string): string {
  if (!value) return fallback;
  return readableNarrative(value, language)
    ?? (hasObservationValue(value) ? humanText('contentUnavailable', language) : fallback);
}

function formatTaskWaitSummary(wait: DerivedWait, language: string, t: TFunction): string | null {
  const parts: string[] = [];
  const kindKey = wait.kind === 'review' || wait.kind === 'decision' || wait.kind === 'dependency' || wait.kind === 'external'
    ? wait.kind
    : null;
  const namedWaiters = wait.waitingOn
    .map((person) => person.displayName)
    .filter((name): name is string => Boolean(name && readsAsName(name)));
  if (namedWaiters.length > 0) {
    parts.push(t('goalDetail.waitingOn', { names: namedWaiters.join(t('common.listSeparator')) }));
  } else if (kindKey) {
    parts.push(t(`goalDetail.waitKinds.${kindKey}`));
  }
  if (wait.what) {
    const cleanWhat = readableNarrative(wait.what, language);
    if (cleanWhat) parts.push(cleanWhat);
  }
  if (typeof wait.durationDays === 'number' && Number.isFinite(wait.durationDays) && wait.durationDays > 0) {
    parts.push(t('goalDetail.waitDays', { count: wait.durationDays }));
  }
  return parts.length > 0 ? parts.join(' · ') : null;
}

export function GoalDetailPage() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const { goal } = useParams();
  const [searchParams] = useSearchParams();
  const { projectKey } = useScope();
  const { revoked } = useRevocation();

  const goalId = goal ?? '';
  const projects = useQuery(projectsQueryOptions(revoked));
  const projectList = projects.data?.projects ?? [];
  const defaultProject = projectList.length === 1 ? projectList[0].key : '';
  const project = projectKey || searchParams.get('scope') || defaultProject || '';

  const scopeKey = `${project}\0${goalId}`;
  const [deniedScope, setDeniedScope] = useState<string | null>(null);
  const denied = revoked || isAuthError(projects.error) || deniedScope === scopeKey;

  useEffect(() => {
    if (!denied) return;
    for (const queryKey of [
      ['team', 'goal.inspect', project],
      ['team', 'goals.list', project],
      ['team', 'documents.list', project],
      queryKeys.overviewModel(project || null),
    ]) {
      void queryClient.cancelQueries({ queryKey });
      queryClient.removeQueries({ queryKey });
    }
  }, [denied, project, queryClient]);

  const projectEntryIndex = projectList.findIndex((entry: TeamProject) => entry.key === project);
  const projectEntry = projectEntryIndex >= 0 ? projectList[projectEntryIndex] : undefined;
  const currentProjectLabel = projectEntry ? projectLabel(projectEntry, projectEntryIndex + 1) : null;
  const { back, fromProject } = useProjectNavigation(project);
  const backHref = project ? projectPath(project) : '/projects';
  const backLabel = fromProject ? t('projectViews.return') : currentProjectLabel
    ? t('goalDetail.backToProject', { project: currentProjectLabel })
    : t('goalDetail.backToProjects');

  if (denied) {
    return (
      <div className="goal-detail-page" data-testid="page-goal">
        <PageHeader
          variant="detail"
          title={t('goalDetail.fallbackTitle')}
          onBack={() => back(backHref)}
          backLabel={backLabel}
        />
        <ObservationForbidden />
      </div>
    );
  }

  return (
    <GoalDetailContent
      project={project}
      goalId={goalId}
      scopeKey={scopeKey}
      projectList={projectList}
      projectsPending={projects.isPending}
      onDenied={() => setDeniedScope(scopeKey)}
    />
  );
}

function GoalDetailContent({
  project,
  goalId,
  scopeKey,
  projectList,
  projectsPending,
  onDenied,
}: {
  project: string;
  goalId: string;
  scopeKey: string;
  projectList: readonly TeamProject[];
  projectsPending: boolean;
  onDenied: () => void;
}) {
  const { t, i18n } = useTranslation();
  const language = i18n.language;
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { revoked } = useRevocation();

  const validGoalId = isBoundedSelector(goalId);
  const activeScopeRef = useRef(scopeKey);
  const loadMoreEpochRef = useRef(0);

  const [extraTasks, setExtraTasks] = useState<GoalTaskRecord[]>([]);
  // undefined starts at the first page. A null continuation means the last page was read.
  const [pageCursor, setPageCursor] = useState<string | null>();
  const [pageFailed, setPageFailed] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);

  useEffect(() => {
    activeScopeRef.current = scopeKey;
    loadMoreEpochRef.current += 1;
    setExtraTasks([]);
    setPageCursor(undefined);
    setPageFailed(false);
    setLoadingMore(false);
  }, [scopeKey]);

  const goalInspectQuery = useQuery({
    queryKey: ['team', 'goal.inspect', project, goalId] as const,
    queryFn: ({ signal }) =>
      apiPost<TeamReadResponse<GoalInspectData>>(
        '/api/team/read',
        {
          project,
          query: {
            protocol_version: 1,
            op: 'goal.inspect',
            goal_id: goalId,
            limit: 50,
          },
        },
        signal,
      ),
    enabled: Boolean(project) && validGoalId && !revoked,
    meta: { failureScope: 'object' },
    ...readQueryDefaults,
    refetchInterval: SNAPSHOT_POLL_INTERVAL_MS,
    retry: (count, error) => !(error instanceof ApiError && ['Unsupported', 'InvalidInput', 'NotFound', 'Forbidden'].includes(error.code))
      && count < 1,
  });

  const inspectUnsupported = goalInspectQuery.error instanceof ApiError && goalInspectQuery.error.code === 'Unsupported';
  // Demo and privacy-preserving servers may answer Forbidden for an unknown goal_id even when
  // the viewer can read the project's goals; probe goals.list to separate unknown goal from true denial.
  const inspectObjectForbidden = goalInspectQuery.error instanceof ApiError && goalInspectQuery.error.code === 'Forbidden';
  const shouldProbeGoalsList = inspectUnsupported || inspectObjectForbidden;

  const goalsListQuery = useQuery({
    queryKey: ['team', 'goals.list', project] as const,
    queryFn: ({ signal }) =>
      apiPost<TeamReadResponse<GoalsListData>>(
        '/api/team/read',
        {
          project,
          query: {
            protocol_version: 1,
            op: 'goals.list',
            limit: 50,
          },
        },
        signal,
      ),
    enabled: Boolean(project) && validGoalId && shouldProbeGoalsList && !revoked,
    meta: { failureScope: 'object' },
    ...readQueryDefaults,
    refetchInterval: SNAPSHOT_POLL_INTERVAL_MS,
    retry: false,
  });

  const inspectSessionExpired = goalInspectQuery.error instanceof ApiError
    && (goalInspectQuery.error.code === 'Unauthenticated' || goalInspectQuery.error.code === 'SessionExpired');
  const inspectConfirmedForbidden = inspectObjectForbidden
    && !goalsListQuery.isPending
    && !goalsListQuery.isSuccess;

  const accessDenied = revoked
    || inspectSessionExpired
    || inspectConfirmedForbidden
    || isAuthError(goalsListQuery.error);

  const overviewQuery = useQuery({
    ...overviewModelQueryOptions(project || null, revoked),
    enabled: Boolean(project) && !revoked && !accessDenied,
    meta: { failureScope: 'object' },
  });

  const documentsQuery = useQuery({
    ...projectDocumentsQueryOptions(project, '', null, revoked),
    enabled: Boolean(project) && !revoked && !accessDenied,
    meta: { failureScope: 'object' },
  });

  useEffect(() => {
    if (!accessDenied) return;
    loadMoreEpochRef.current += 1;
    setExtraTasks([]);
    setPageCursor(undefined);
    setPageFailed(false);
    setLoadingMore(false);
    onDenied();
  }, [accessDenied, onDenied]);

  const inspectData = !goalInspectQuery.isError ? goalInspectQuery.data?.result?.data : undefined;
  const listData = !goalsListQuery.isError ? goalsListQuery.data?.result?.data : undefined;

  const listGoalMatch = useMemo<RawGoalRecord | null>(() => {
    const items = listData?.items ?? [];
    for (const item of items) {
      if ('goal_id' in item && item.goal_id === goalId && item.kind !== 'orphan_work') {
        return item as RawGoalRecord;
      }
    }
    return null;
  }, [goalId, listData]);

  const rawGoal: RawGoalRecord | null = inspectData?.goal?.goal_id === goalId ? inspectData.goal : listGoalMatch;
  const orphanWork: GoalOrphanRecord[] = inspectData?.orphan_work ?? [];
  const asOf = inspectData?.as_of ?? listData?.as_of;
  const freshness = goalInspectQuery.data?.freshness ?? goalsListQuery.data?.freshness ?? overviewQuery.data?.freshness;
  const nextCursor = pageCursor === undefined ? inspectData?.next_cursor : pageCursor;
  const truncated = Boolean(nextCursor);

  const { overviewTasksById, waitsByTaskId } = useMemo(() => {
    const tasksMap = new Map<string, DerivedTask>();
    const waitsMap = new Map<string, DerivedWait>();
    const data = !overviewQuery.isError && overviewQuery.data?.ordering !== 'incomparable'
      && overviewQuery.data?.project === project && overviewQuery.data.input
      ? overviewQuery.data
      : undefined;
    if (!data) return { overviewTasksById: tasksMap, waitsByTaskId: waitsMap };
    try {
      const derived = deriveOverview(data.input);
      for (const task of derived.tasks) {
        if (task.id) tasksMap.set(task.id, task);
      }
      for (const wait of derived.waits) {
        const taskId = wait.task.id;
        if (!taskId) continue;
        const existing = waitsMap.get(taskId);
        if (!existing || (wait.durationDays ?? -1) > (existing.durationDays ?? -1)) {
          waitsMap.set(taskId, wait);
        }
      }
    } catch {
      // Ignore malformed optional overview enrichment; goal.inspect remains primary.
    }
    return { overviewTasksById: tasksMap, waitsByTaskId: waitsMap };
  }, [overviewQuery.data, overviewQuery.isError, project]);

  const supportingTasks = useMemo(() => {
    const initial = rawGoal?.tasks ?? [];
    const seen = new Set<string>();
    const merged: GoalTaskRecord[] = [];
    for (const item of [...initial, ...extraTasks]) {
      if (seen.has(item.work_id)) continue;
      seen.add(item.work_id);
      merged.push(item);
    }
    return merged;
  }, [extraTasks, rawGoal]);

  const sourceDoc = useMemo(() => {
    if (documentsQuery.isError) return null;
    return findGoalSourceDocument(documentsQuery.data?.result?.data?.items ?? []);
  }, [documentsQuery.data, documentsQuery.isError]);

  const projectEntryIndex = projectList.findIndex((entry: TeamProject) => entry.key === project);
  const projectEntry = projectEntryIndex >= 0 ? projectList[projectEntryIndex] : undefined;
  const currentProjectLabel = projectEntry
    ? projectLabel(projectEntry, projectEntryIndex + 1)
    : null;
  const { back, fromProject, detailState, open } = useProjectNavigation(project);
  const backHref = project ? projectPath(project) : '/projects';
  const backLabel = fromProject ? t('projectViews.return') : currentProjectLabel
    ? t('goalDetail.backToProject', { project: currentProjectLabel })
    : t('goalDetail.backToProjects');

  async function loadMoreTasks() {
    if (!project || !validGoalId || !nextCursor || loadingMore || accessDenied) return;
    const requestScope = scopeKey;
    const requestEpoch = loadMoreEpochRef.current;
    setLoadingMore(true);
    setPageFailed(false);
    try {
      const response = await apiPost<TeamReadResponse<GoalInspectData>>(
        '/api/team/read',
        {
          project,
          query: {
            protocol_version: 1,
            op: 'goal.inspect',
            goal_id: goalId,
            cursor: nextCursor,
            limit: 50,
          },
        },
      );
      if (activeScopeRef.current !== requestScope || loadMoreEpochRef.current !== requestEpoch) return;
      const page = response.result?.data;
      if (page?.goal?.goal_id !== goalId || page.next_cursor === nextCursor
        || page.as_of?.project_revision !== inspectData?.as_of?.project_revision
        || page.as_of?.source_snapshot_id !== inspectData?.as_of?.source_snapshot_id) {
        setPageFailed(true);
        return;
      }
      const more = page.goal.tasks ?? [];
      setExtraTasks((current) => [...current, ...more]);
      setPageCursor(page.next_cursor ?? null);
    } catch (error) {
      if (activeScopeRef.current !== requestScope || loadMoreEpochRef.current !== requestEpoch) return;
      if (isAuthError(error)) {
        setExtraTasks([]);
        setPageCursor(undefined);
        if (error instanceof ApiError && (error.code === 'Unauthenticated' || error.code === 'SessionExpired')) {
          revokeObservationReads(queryClient);
        }
        onDenied();
        return;
      }
      setPageFailed(true);
    } finally {
      if (activeScopeRef.current === requestScope && loadMoreEpochRef.current === requestEpoch) {
        setLoadingMore(false);
      }
    }
  }

  const retryLoad = () => {
    loadMoreEpochRef.current += 1;
    setExtraTasks([]);
    setPageCursor(undefined);
    setPageFailed(false);
    setLoadingMore(false);
    void Promise.all([
      goalInspectQuery.refetch(),
      inspectUnsupported ? goalsListQuery.refetch() : Promise.resolve(),
      overviewQuery.refetch(),
      documentsQuery.refetch(),
    ]);
  };

  if (accessDenied) {
    return (
      <div className="goal-detail-page" data-testid="page-goal">
        <PageHeader
          variant="detail"
          title={t('goalDetail.fallbackTitle')}
          onBack={() => back(backHref)}
          backLabel={backLabel}
        />
        <ObservationForbidden />
      </div>
    );
  }

  const bothUnsupported = inspectUnsupported
    && goalsListQuery.error instanceof ApiError
    && goalsListQuery.error.code === 'Unsupported';

  const notFoundFromError = (goalInspectQuery.error instanceof ApiError
    && (goalInspectQuery.error.code === 'NotFound' || goalInspectQuery.error.code === 'InvalidInput'))
    || !validGoalId || Boolean(inspectData?.goal && inspectData.goal.goal_id !== goalId);

  const notFoundFromList = shouldProbeGoalsList
    && goalsListQuery.isSuccess
    && !listGoalMatch
    && !listData?.truncated;

  const isLoading = projectsPending
    || (Boolean(project) && validGoalId && goalInspectQuery.isPending && !rawGoal)
    || (shouldProbeGoalsList && goalsListQuery.isPending && !rawGoal);

  const noProject = !projectsPending && !project;
  const isNotFound = !isLoading && !noProject && !bothUnsupported && !rawGoal && (notFoundFromError || notFoundFromList);
  const isReadError = !isLoading && !noProject && !bothUnsupported && !isNotFound && !rawGoal
    && (goalInspectQuery.isError || goalsListQuery.isError);

  const goalTitle = rawGoal
    ? safeDisplayText(rawGoal.title, language, t('goalDetail.fallbackTitle'))
    : t('goalDetail.fallbackTitle');

  const health = normalizeHealth(rawGoal?.health);
  const statusTag = rawGoal ? (
    <span data-testid="goal-status-badge">
      {health ? (
        <HealthTag status={health} />
      ) : (
        <HealthTag status={goalLifecycleHealth(rawGoal.status)} label={goalStatusText(rawGoal.status, t)} />
      )}
    </span>
  ) : undefined;

  const historicalTasks = supportingTasks.filter((item) => historicalState(item.status));
  const enrichedTasks = supportingTasks.filter((item) => !historicalState(item.status)).map((item, originalIndex) => {
    const derivedTask = overviewTasksById.get(item.work_id);
    const completed = item.outcome?.completion_status === 'current';
    const stale = item.outcome?.completion_status === 'stale';
    // A goal receipt confirms completion without identifying the review method.
    const derivedStatus: DerivedTaskStatus = completed ? 'claimed'
      : stale ? 'unknown'
      : derivedTask?.status ?? mapRawTaskStatus(item.status);
    const wait = completed || stale ? undefined : waitsByTaskId.get(item.work_id);
    return { item, originalIndex, derivedTask, derivedStatus, wait };
  });

  const sortedTasks = [...enrichedTasks].sort((a, b) => {
    const byRisk = riskOrderOf(a.derivedStatus) - riskOrderOf(b.derivedStatus);
    if (byRisk !== 0) return byRisk;
    const waitDiff = (b.wait?.durationDays ?? -1) - (a.wait?.durationDays ?? -1);
    if (waitDiff !== 0) return waitDiff;
    return a.originalIndex - b.originalIndex;
  });

  const taskRows: DataTableRow[] = sortedTasks.map(({ item, derivedTask, derivedStatus, wait }, index) => {
    const title = workLabel(item.title, {
      language,
      recordedTitle: true,
      fallback: t('goalDetail.unnamedTask'),
    }).text;
    const href = taskPath(project, item.work_id);
    const ownerName = derivedTask?.owner?.displayName && readsAsName(derivedTask.owner.displayName)
      ? derivedTask.owner.displayName
      : null;
    const waitNote = wait ? formatTaskWaitSummary(wait, language, t) : null;
    const redundantReview = derivedStatus === 'review' && waitNote === t('goalDetail.waitKinds.review');
    const outcome = item.outcome;
    const receipt = outcome?.completion_status === 'current'
      ? t('goals.recorded')
      : outcome?.completion_status === 'stale' ? t('goals.checkAgain') : null;

    return {
      key: item.work_id,
      testId: `goal-task-row-${index}`,
      onOpen: () => open(href),
      cells: [
        <div className="goal-detail-task-cell">
          <Link className="goal-detail-link" to={href} state={detailState} title={title} data-testid={`goal-task-link-${index}`}>
            {title}
          </Link>
          {outcome?.return_count ? (
            <span className="goal-detail-task-wait">
              {t('goals.returns', { returned: outcome.return_count, rework: outcome.rework_count })}
            </span>
          ) : null}
          {waitNote && !redundantReview ? (
            <span className="goal-detail-task-wait" data-testid={`goal-task-wait-${index}`}>
              {waitNote}
            </span>
          ) : null}
        </div>,
        receipt ? <span>{receipt}</span> : <TaskStatusTag status={derivedStatus} live={derivedTask?.agentActive === true} />,
        <span className="goal-detail-muted">{ownerName ?? '—'}</span>,
      ],
    };
  });

  const counts: CompletionCounts = { verified: 0, reported: 0, inProgress: 0, notStarted: 0 };
  let activeMovingCount = 0;
  let blockedCount = 0;
  for (const { derivedStatus } of enrichedTasks) {
    if (derivedStatus === 'verified') {
      counts.verified += 1;
    } else if (derivedStatus === 'claimed') {
      counts.reported += 1;
      activeMovingCount += 1;
    } else if (isBlockedTaskStatus(derivedStatus)) {
      counts.inProgress += 1;
      blockedCount += 1;
    } else if (derivedStatus === 'running' || derivedStatus === 'review') {
      counts.inProgress += 1;
      activeMovingCount += 1;
    } else {
      counts.notStarted += 1;
    }
  }

  const visibleTaskTotal = inspectData?.total ?? rawGoal?.task_total ?? supportingTasks.length;
  const hiddenTaskCount = rawGoal?.hidden_task_count ?? 0;
  const complete = !truncated && !hiddenTaskCount && Boolean(rawGoal?.tasks)
    && visibleTaskTotal === supportingTasks.length
    && enrichedTasks.every(({ derivedStatus }) => derivedStatus !== 'unknown');

  const structuredCriteria: AcceptanceItem[] = (rawGoal?.criteria ?? []).map((item, index) => ({
    key: item.criterion_id ?? `criterion-${index}`,
    title: safeDisplayText(item.text, language, t('common.notProvided')),
    evidence: item.evidence ? safeDisplayText(item.evidence, language, '') || undefined : undefined,
    status: mapCriterionState(item.state),
  }));

  const plainCriteria: string[] = (rawGoal?.success_criteria ?? [])
    .map((line) => safeDisplayText(line, language, ''))
    .filter(Boolean);

  const hasCriteria = structuredCriteria.length > 0 || plainCriteria.length > 0;

  const departmentDisplay = (() => {
    if (rawGoal?.department?.name) {
      return safeDisplayText(rawGoal.department.name, language, '') || null;
    }
    const list = (rawGoal?.departments ?? [])
      .map((entry) => typeof entry === 'string' ? entry : entry.name ?? '')
      .map((name) => safeDisplayText(name, language, ''))
      .filter(Boolean);
    return list.length > 0 ? list.join(' · ') : null;
  })();

  const sourceDocTitle = sourceDoc
    ? documentTitle(sourceDoc.name, sourceDoc.path, { language, position: sourceDoc.document_position }).text
    : null;
  const sourceDocHref = sourceDoc?.path
    ? documentDetailPath(project, sourceDoc)
    : null;

  const hasPartialFailure = Boolean(rawGoal && overviewQuery.isError);
  const orphanReason = orphanWork[0]?.reason;
  const orphanNoticeKey = orphanReason === 'cancelled_goal'
    ? 'goalDetail.orphanNoticeCancelled'
    : orphanReason === 'archived_goal'
      ? 'goalDetail.orphanNoticeArchived'
      : 'goalDetail.orphanNoticeUnknown';

  const summaryText = rawGoal?.summary ? safeDisplayText(rawGoal.summary, language, '') : '';
  const trendLabel = rawGoal?.trend?.label ? safeDisplayText(rawGoal.trend.label, language, '') : '';

  const priorityNotice = orphanWork.length > 0
    ? t(orphanNoticeKey, { count: orphanWork.length })
    : rawGoal?.uncovered
      ? t('goalDetail.uncoveredNotice')
      : null;

  const showFooter = hasPartialFailure || truncated || Boolean(freshness && !freshnessIsHealthy(freshness));

  const issue = structuredCriteria.find(item => item.status === 'failed' && item.evidence)
    ?? structuredCriteria.find(item => item.status === 'waiting' && item.evidence);
  const focusTitle = summaryText || issue?.evidence;
  const risk = health ?? goalLifecycleHealth(rawGoal?.status ?? '');
  const progress = rawGoal?.progress;
  const canCountTasks = !progress && complete && visibleTaskTotal > 0 && !historicalTasks.length;
  const showCounts = canCountTasks && enrichedTasks.every(({ item }) => !item.outcome);
  const progressText = progress ? goalProgressText(progress, hiddenTaskCount, t)
    : canCountTasks && enrichedTasks.every(({ item }) => item.outcome)
      ? t('goals.completed', {
        done: enrichedTasks.filter(({ item }) => item.outcome?.completion_status === 'current').length,
        total: visibleTaskTotal,
      }) : null;
  const showFacts = Boolean(progressText) || showCounts || departmentDisplay || sourceDocHref || (!focusTitle && trendLabel);

  const goalBody = (
    <>
      {focusTitle ? (
        <section className="obs-focus" data-tone={risk === 'risk' || risk === 'off' || issue ? 'attention' : 'normal'}>
          <div className="obs-focus-label">
            {statusTag}
            {trendLabel ? <span className="goal-detail-trend">{trendLabel}</span> : null}
          </div>
          <h2 className="obs-focus-title" data-testid="goal-summary">{focusTitle}</h2>
          {issue?.evidence && issue.evidence !== focusTitle ? (
            <p className="obs-focus-copy">{issue.evidence}</p>
          ) : null}
        </section>
      ) : null}

      {showFacts ? (
        <div className="goal-detail-lead" data-testid="goal-lead-strip">
          <div className="goal-detail-facts" data-testid="goal-facts-strip">
            {!focusTitle && trendLabel ? <span className="goal-detail-trend">{trendLabel}</span> : null}
            {progressText ? <span>{progressText}</span> : null}
            {showCounts ? (
              <>
                <div className="goal-detail-bar-wrap">
                  <CompletionBar counts={counts} showSummary={false} />
                </div>
                <span data-testid="goal-fact-verified">
                  {t('goalDetail.facts.verified', { verified: counts.verified, total: visibleTaskTotal })}
                </span>
                {activeMovingCount > 0 ? (
                  <span data-testid="goal-fact-in-progress">
                    {t('goalDetail.facts.inProgress', { count: activeMovingCount })}
                  </span>
                ) : null}
                {blockedCount > 0 ? (
                  <span className="goal-detail-fact--blocked" data-testid="goal-fact-blocked">
                    {t('goalDetail.facts.blocked', { count: blockedCount })}
                  </span>
                ) : null}
              </>
            ) : null}
            {departmentDisplay ? <span>{departmentDisplay}</span> : null}
            {sourceDocHref && sourceDocTitle ? (
              <Link className="goal-detail-source-link" to={sourceDocHref} state={detailState} data-testid="goal-source-pointer">
                {t('goalDetail.facts.sourceDocument', { title: sourceDocTitle })}
              </Link>
            ) : null}
          </div>
        </div>
      ) : null}

      {progress && progress.active_tasks > 0 && rawGoal?.effort ? (
        <div className="goal-detail-facts">{goalEffortText(rawGoal.effort, progress.shared_tasks, t, language)}</div>
      ) : null}

      {priorityNotice ? (
        <Notice tone="warning">{priorityNotice}</Notice>
      ) : null}

      <div className={hasCriteria ? 'goal-detail-body' : 'goal-detail-body goal-detail-body--single'}>
        <Section
          title={t('goalDetail.tasksTitle')}
          count={progress?.active_tasks ?? (truncated ? undefined : enrichedTasks.length)}
        >
          <DataTable
            columns={[
              { key: 'title', title: t('goalDetail.taskColumns.title') },
              { key: 'status', title: t('goalDetail.taskColumns.status'), width: 140 },
              { key: 'owner', title: t('goalDetail.taskColumns.owner'), width: 140, hideOnSmall: true },
            ]}
            rows={taskRows}
            empty={<EmptyState title={t(truncated ? 'goalDetail.truncatedNotice'
              : historicalTasks.length ? 'goals.noCurrentTasks' : 'goalDetail.tasksEmpty')} />}
          />
          {historicalTasks.length ? (
            <details className="goal-detail-table-note">
              <summary>{t('goals.pastTasks', { count: historicalTasks.length })}</summary>
              <ul>{historicalTasks.map((task) => (
                <li key={task.work_id}>
                  {workLabel(task.title, { language, recordedTitle: true, fallback: t('goalDetail.unnamedTask') }).text}
                  {' · '}{t(`goalDetail.statusLabels.${historicalState(task.status) ?? 'unknown'}`)}
                </li>
              ))}</ul>
            </details>
          ) : null}

          {hiddenTaskCount > 0 ? (
            <div className="goal-detail-table-note" data-testid="goal-hidden-tasks-note">
              {t('goalDetail.hiddenTasksNotice', { count: hiddenTaskCount })}
            </div>
          ) : null}

          {pageFailed ? (
            <Notice tone="warning">{t('projectViews.goalPageFailed')}</Notice>
          ) : truncated ? (
            <div className="goal-detail-table-note">{t('goalDetail.truncatedNotice')}</div>
          ) : null}

          {pageFailed ? (
            <Button onClick={retryLoad}>{t('projects.retry')}</Button>
          ) : nextCursor ? (
            <div className="goal-detail-load-more">
              <Button loading={loadingMore} onClick={() => void loadMoreTasks()}>
                {loadingMore ? t('goalDetail.loadingMoreTasks') : t('goalDetail.loadMoreTasks')}
              </Button>
            </div>
          ) : null}
        </Section>

        {hasCriteria ? (
          <Section title={t('goalDetail.criteriaTitle')}>
            {structuredCriteria.length > 0 ? (
              <AcceptanceList items={structuredCriteria} />
            ) : (
              <ul className="goal-detail-criteria-list" data-testid="goal-success-criteria">
                {plainCriteria.map((criterion, index) => (
                  <li key={index} className="goal-detail-criteria-item">{criterion}</li>
                ))}
              </ul>
            )}
          </Section>
        ) : null}
      </div>

      {showFooter ? (
        <footer className="goal-detail-footer" data-testid="goal-coverage-footer">
          {hasPartialFailure ? (
            <div data-testid="goal-coverage-text">{t('goalDetail.coveragePartial')}</div>
          ) : truncated ? (
            <div data-testid="goal-coverage-text">{t('goalDetail.coverageTruncated')}</div>
          ) : null}
          {freshness && !freshnessIsHealthy(freshness) ? <FreshnessBadge freshness={freshness} /> : null}
        </footer>
      ) : null}
    </>
  );

  return (
    <div className="goal-detail-page" data-testid="page-goal">
      <PageHeader
        variant="detail"
        title={goalTitle}
        subtitle={!focusTitle ? statusTag : undefined}
        onBack={() => back(backHref)}
        backLabel={backLabel}
      />

      {isLoading ? (
        <div className="goal-detail-state-card" data-testid="goal-loading">
          <span className="goal-detail-state-text">{t('goalDetail.loading')}</span>
        </div>
      ) : noProject ? (
        projectList.length > 1 ? (
          <Notice tone="info" title={t('projectViews.pickProject')}>
            {projectList.map((entry, index) => (
              <p key={entry.key}><Link to={{ search: new URLSearchParams({ scope: entry.key }).toString() }}>{projectLabel(entry, index + 1)}</Link></p>
            ))}
          </Notice>
        ) : <div className="goal-detail-state-card" data-testid="goal-empty">
          <EmptyState
            title={t('goalDetail.noProjectTitle')}
            description={t('goalDetail.noProjectDescription')}
          />
          <Button onClick={() => navigate('/projects')}>{t('goalDetail.backToProjects')}</Button>
        </div>
      ) : bothUnsupported ? (
        <div className="goal-detail-state-card" data-testid="goal-unsupported">
          <Notice tone="info" title={t('goalDetail.unsupportedTitle')}>
            {t('goalDetail.unsupportedDescription')}
          </Notice>
          <Button onClick={() => back(backHref)}>{backLabel}</Button>
        </div>
      ) : isNotFound ? (
        <div className="goal-detail-state-card" data-testid="goal-not-found">
          <EmptyState
            title={t('goalDetail.notFoundTitle')}
            description={t('goalDetail.notFoundDescription')}
          />
          <Button onClick={() => back(backHref)}>{backLabel}</Button>
        </div>
      ) : isReadError ? (
        <div className="goal-detail-state-card" data-testid="goal-error">
          <Notice
            tone="warning"
            extra={<Button onClick={retryLoad}>{t('goalDetail.retry')}</Button>}
          >
            {t('goalDetail.readFailed')}
          </Notice>
        </div>
      ) : hasPartialFailure ? (
        <PartialFailure confirmedAtUnixMs={asOf?.at_unix_ms}>
          {goalBody}
        </PartialFailure>
      ) : (
        goalBody
      )}
    </div>
  );
}
