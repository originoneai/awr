import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Button, Tag } from 'antd';
import type { TFunction } from 'i18next';
import { useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useNavigate, useParams, useSearchParams } from 'react-router';
import { FreshnessBadge } from '../components/FreshnessBadge';
import { AcceptanceList, type AcceptanceItem, type AcceptanceItemStatus } from '../components/display/AcceptanceList';
import { CompletionBar, type CompletionCounts } from '../components/display/CompletionBar';
import { DataTable, type DataTableRow } from '../components/display/DataTable';
import { EmptyState } from '../components/display/EmptyState';
import { KeyValueTable, type KeyValueItem } from '../components/display/KeyValueTable';
import { KpiStrip, type KpiMetric } from '../components/display/KpiStrip';
import { Notice } from '../components/display/Notice';
import { PageHeader } from '../components/display/PageHeader';
import { Section } from '../components/display/Section';
import { HealthTag, TaskStatusTag, type HealthStatus } from '../components/display/StatusTag';
import { RefreshCwIcon } from '../components/icons/prototype-icons';
import { ObservationForbidden, PartialFailure } from '../components/states';
import { absoluteTimeText, documentTitle, readableNarrative, workLabel } from '../core/observation';
import { readsAsName } from '../core/observation/owner';
import { hasObservationValue } from '../core/observation/values';
import { deriveOverview, type DerivedTask, type DerivedTaskStatus } from '../core/overview';
import { humanText } from '../i18n/human-language';
import { ApiError, apiPost, isAuthError } from '../lib/api';
import { useDisplayTimeZone } from '../lib/display-clock';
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
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import { taskPath } from '../lib/task-path';
import type { ProjectDocument, TeamProject, TeamReadResponse } from '../lib/types';
import { documentDetailPath } from './DocumentDetailPage';
import './GoalDetailPage.css';

interface GoalTaskRecord {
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
    case 'completed':
    case 'done':
      return 'verified';
    case 'claimed':
      return 'claimed';
    case 'returned':
    case 'reworking':
    case 'blocked':
      return 'returned';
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

function goalStatusTone(status: string): 'success' | 'warning' | 'error' | 'processing' | 'default' {
  switch (status.toLowerCase()) {
    case 'confirmed':
    case 'ok':
      return 'success';
    case 'active':
      return 'processing';
    case 'risk':
    case 'proposed':
    case 'not_updated':
      return 'warning';
    case 'cancelled':
    case 'off':
      return 'error';
    default:
      return 'default';
  }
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
  const key = status.toLowerCase();
  if (KNOWN_GOAL_STATUSES.has(key)) {
    return t(`goalDetail.statusLabels.${key as GoalStatusKey}`);
  }
  return t('goalDetail.statusLabels.unknown');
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

export function GoalDetailPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { goal } = useParams();
  const [searchParams] = useSearchParams();
  const { projectKey } = useScope();
  const { revoked } = useRevocation();

  const goalId = goal ?? '';
  const projects = useQuery(projectsQueryOptions(revoked));
  const projectList = projects.data?.projects ?? [];
  const defaultProject = projectList[0]?.key ?? '';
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
  const backHref = project ? projectPath(project) : '/projects';
  const backLabel = currentProjectLabel
    ? t('goalDetail.backToProject', { project: currentProjectLabel })
    : t('goalDetail.backToProjects');

  if (denied) {
    return (
      <div className="goal-detail-page" data-testid="page-goal">
        <PageHeader
          variant="detail"
          title={t('goalDetail.fallbackTitle')}
          onBack={() => navigate(backHref)}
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
  const displayTimeZone = useDisplayTimeZone();

  const validGoalId = isBoundedSelector(goalId);
  const activeScopeRef = useRef(scopeKey);
  const loadMoreEpochRef = useRef(0);

  const [extraTasks, setExtraTasks] = useState<GoalTaskRecord[]>([]);
  const [pageCursor, setPageCursor] = useState<string | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);

  useEffect(() => {
    activeScopeRef.current = scopeKey;
    loadMoreEpochRef.current += 1;
    setExtraTasks([]);
    setPageCursor(null);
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
    setPageCursor(null);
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

  const rawGoal: RawGoalRecord | null = inspectData?.goal ?? listGoalMatch ?? null;
  const orphanWork: GoalOrphanRecord[] = inspectData?.orphan_work ?? [];
  const asOf = inspectData?.as_of ?? listData?.as_of;
  const freshness = goalInspectQuery.data?.freshness ?? goalsListQuery.data?.freshness ?? overviewQuery.data?.freshness;
  const nextCursor = pageCursor !== null ? pageCursor : (inspectData?.next_cursor ?? null);
  const truncated = Boolean(nextCursor);

  const overviewTasksById = useMemo(() => {
    const map = new Map<string, DerivedTask>();
    const data = !isAuthError(overviewQuery.error) && overviewQuery.data?.project === project && overviewQuery.data.input
      ? overviewQuery.data
      : undefined;
    if (!data) return map;
    try {
      const derived = deriveOverview(data.input);
      for (const task of derived.tasks) {
        if (task.id) map.set(task.id, task);
      }
    } catch {
      // Ignore malformed optional overview enrichment; goal.inspect remains primary.
    }
    return map;
  }, [overviewQuery.data, overviewQuery.error, project]);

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
  const backHref = project ? projectPath(project) : '/projects';
  const backLabel = currentProjectLabel
    ? t('goalDetail.backToProject', { project: currentProjectLabel })
    : t('goalDetail.backToProjects');

  async function loadMoreTasks() {
    if (!project || !validGoalId || !nextCursor || loadingMore || accessDenied) return;
    const requestScope = scopeKey;
    const requestEpoch = loadMoreEpochRef.current;
    setLoadingMore(true);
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
      const more = response.result?.data?.goal?.tasks ?? [];
      setExtraTasks((current) => [...current, ...more]);
      setPageCursor(response.result?.data?.next_cursor ?? null);
    } catch (error) {
      if (activeScopeRef.current !== requestScope || loadMoreEpochRef.current !== requestEpoch) return;
      if (isAuthError(error)) {
        setExtraTasks([]);
        setPageCursor(null);
        if (error instanceof ApiError && (error.code === 'Unauthenticated' || error.code === 'SessionExpired')) {
          revokeObservationReads(queryClient);
        }
        onDenied();
        return;
      }
      // Keep already-loaded rows visible for transient read failures so the user can retry.
    } finally {
      if (activeScopeRef.current === requestScope && loadMoreEpochRef.current === requestEpoch) {
        setLoadingMore(false);
      }
    }
  }

  const refreshAll = () => {
    loadMoreEpochRef.current += 1;
    setExtraTasks([]);
    setPageCursor(null);
    setLoadingMore(false);
    void Promise.all([
      goalInspectQuery.refetch(),
      inspectUnsupported ? goalsListQuery.refetch() : Promise.resolve(),
      overviewQuery.refetch(),
      documentsQuery.refetch(),
    ]);
  };

  const headerActions = (
    <div className="goal-detail-actions">
      <Button
        icon={<RefreshCwIcon size={16} strokeWidth={1.5} />}
        aria-label={t('goalDetail.refresh')}
        loading={goalInspectQuery.isFetching || goalsListQuery.isFetching}
        onClick={refreshAll}
      >
        {t('goalDetail.refresh')}
      </Button>
    </div>
  );

  if (accessDenied) {
    return (
      <div className="goal-detail-page" data-testid="page-goal">
        <PageHeader
          variant="detail"
          title={t('goalDetail.fallbackTitle')}
          onBack={() => navigate(backHref)}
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
    || !validGoalId;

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
    <span className="goal-detail-header-badges" data-testid="goal-status-badge">
      {health ? <HealthTag status={health} /> : null}
      {!health || rawGoal.status.toLowerCase() !== health ? (
        <Tag color={goalStatusTone(rawGoal.status)}>
          {goalStatusText(rawGoal.status, t)}
        </Tag>
      ) : null}
    </span>
  ) : undefined;

  const taskRows: DataTableRow[] = supportingTasks.map((item, index) => {
    const derivedTask = overviewTasksById.get(item.work_id);
    const derivedStatus = derivedTask?.status ?? mapRawTaskStatus(item.status);
    const title = workLabel(item.title, {
      language,
      recordedTitle: true,
      fallback: t('goalDetail.unnamedTask'),
    }).text;
    const href = taskPath(project, item.work_id);
    const ownerName = derivedTask?.owner?.displayName && readsAsName(derivedTask.owner.displayName)
      ? derivedTask.owner.displayName
      : null;

    return {
      key: item.work_id,
      testId: `goal-task-row-${index}`,
      onOpen: () => navigate(href),
      cells: [
        <Link className="goal-detail-link" to={href} title={title} data-testid={`goal-task-link-${index}`}>
          {title}
        </Link>,
        <TaskStatusTag status={derivedStatus} live={derivedTask?.agentActive === true} />,
        <span className="goal-detail-muted">{ownerName ?? t('goalDetail.unassignedOwner')}</span>,
      ],
    };
  });

  const counts: CompletionCounts = supportingTasks.reduce<CompletionCounts>(
    (acc, item) => {
      const status = overviewTasksById.get(item.work_id)?.status ?? mapRawTaskStatus(item.status);
      if (status === 'verified') acc.verified += 1;
      else if (status === 'review' || status === 'claimed') acc.reported += 1;
      else if (status === 'running' || status === 'stalled' || status === 'returned' || status === 'waiting') acc.inProgress += 1;
      else acc.notStarted += 1;
      return acc;
    },
    { verified: 0, reported: 0, inProgress: 0, notStarted: 0 },
  );

  const visibleTaskTotal = inspectData?.total ?? rawGoal?.task_total ?? supportingTasks.length;
  const hiddenTaskCount = rawGoal?.hidden_task_count ?? 0;

  const kpiMetrics: KpiMetric[] = [
    { key: 'total', label: t('goalDetail.kpi.totalTasks'), value: String(visibleTaskTotal), emphasized: visibleTaskTotal > 0 },
    { key: 'verified', label: t('goalDetail.kpi.verifiedTasks'), value: String(counts.verified) },
    { key: 'progress', label: t('goalDetail.kpi.inProgressTasks'), value: String(counts.inProgress + counts.reported) },
    { key: 'hidden', label: t('goalDetail.kpi.hiddenTasks'), value: String(hiddenTaskCount) },
  ];

  const structuredCriteria: AcceptanceItem[] = (rawGoal?.criteria ?? []).map((item, index) => ({
    key: item.criterion_id ?? `criterion-${index}`,
    title: safeDisplayText(item.text, language, t('common.notProvided')),
    evidence: item.evidence ? safeDisplayText(item.evidence, language, '') || undefined : undefined,
    status: mapCriterionState(item.state),
  }));

  const plainCriteria: string[] = (rawGoal?.success_criteria ?? [])
    .map((line) => safeDisplayText(line, language, ''))
    .filter(Boolean);

  const departmentDisplay = (() => {
    if (rawGoal?.department?.name) {
      return safeDisplayText(rawGoal.department.name, language, t('goalDetail.departmentNotRegistered'));
    }
    const list = (rawGoal?.departments ?? [])
      .map((entry) => typeof entry === 'string' ? entry : entry.name ?? '')
      .map((name) => safeDisplayText(name, language, ''))
      .filter(Boolean);
    if (list.length > 0) return list.join(' · ');
    return t('goalDetail.departmentNotRegistered');
  })();

  const sourceDocTitle = sourceDoc
    ? documentTitle(sourceDoc.name, sourceDoc.path, { language, position: sourceDoc.document_position }).text
    : null;
  const sourceDocHref = sourceDoc?.path
    ? documentDetailPath(project, sourceDoc)
    : null;

  const coverageItems: KeyValueItem[] = [
    {
      key: 'project',
      label: t('goalDetail.fields.project'),
      value: project ? (
        <Link className="goal-detail-link" to={projectPath(project)}>
          {currentProjectLabel ?? t('members.currentProject')}
        </Link>
      ) : t('common.notProvided'),
    },
    {
      key: 'status',
      label: t('goalDetail.fields.status'),
      value: rawGoal ? goalStatusText(rawGoal.status, t) : t('common.notProvided'),
    },
    {
      key: 'department',
      label: t('goalDetail.fields.department'),
      value: departmentDisplay,
    },
    {
      key: 'sourcePointer',
      label: t('goalDetail.fields.sourcePointer'),
      value: sourceDocHref && sourceDocTitle ? (
        <Link className="goal-detail-link" to={sourceDocHref} data-testid="goal-source-pointer">
          {sourceDocTitle}
        </Link>
      ) : (
        <span className="goal-detail-muted">{t('goalDetail.sourcePointerNotFound')}</span>
      ),
    },
    {
      key: 'recordedAt',
      label: t('goalDetail.fields.recordedAt'),
      value: (
        <span className="goal-detail-tabular">
          {asOf?.at_unix_ms != null
            ? absoluteTimeText(asOf.at_unix_ms, { language, timeZone: displayTimeZone }).text
            : t('common.notProvided')}
        </span>
      ),
    },
  ];
  if (asOf?.project_revision) {
    coverageItems.push({
      key: 'revision',
      label: t('goalDetail.fields.revision'),
      value: <span className="goal-detail-tabular">{asOf.project_revision}</span>,
    });
  }

  const hasPartialFailure = Boolean(rawGoal && overviewQuery.isError);
  const orphanReason = orphanWork[0]?.reason;
  const orphanNoticeKey = orphanReason === 'cancelled_goal'
    ? 'goalDetail.orphanNoticeCancelled'
    : orphanReason === 'archived_goal'
      ? 'goalDetail.orphanNoticeArchived'
      : 'goalDetail.orphanNoticeUnknown';

  const summaryText = rawGoal?.summary ? safeDisplayText(rawGoal.summary, language, '') : '';
  const trendLabel = rawGoal?.trend?.label ? safeDisplayText(rawGoal.trend.label, language, '') : '';

  const goalBody = (
    <>
      <KpiStrip items={kpiMetrics} />

      <div className="goal-detail-grid">
        <Section title={t('goalDetail.summaryTitle')} padded>
          {summaryText ? (
            <p className="goal-detail-summary-text" data-testid="goal-summary">{summaryText}</p>
          ) : (
            <span className="goal-detail-muted">{t('goalDetail.summaryEmpty')}</span>
          )}
          {trendLabel ? <div className="goal-detail-trend">{trendLabel}</div> : null}

          <div style={{ marginTop: 16 }}>
            <h3 style={{ margin: '0 0 8px', fontSize: 14, fontWeight: 500 }}>{t('goalDetail.criteriaTitle')}</h3>
            {structuredCriteria.length > 0 ? (
              <AcceptanceList items={structuredCriteria} />
            ) : plainCriteria.length > 0 ? (
              <ul className="goal-detail-criteria-list" data-testid="goal-success-criteria">
                {plainCriteria.map((criterion, index) => (
                  <li key={index} className="goal-detail-criteria-item">{criterion}</li>
                ))}
              </ul>
            ) : (
              <EmptyState title={t('goalDetail.criteriaEmpty')} />
            )}
          </div>
        </Section>

        <Section title={t('goalDetail.coverageTitle')} padded>
          {supportingTasks.length > 0 ? (
            <div className="goal-detail-coverage-bar">
              <CompletionBar counts={counts} />
            </div>
          ) : null}
          <KeyValueTable items={coverageItems} />
        </Section>
      </div>

      <Section
        title={t('goalDetail.tasksTitle')}
        count={visibleTaskTotal}
      >
        {(rawGoal?.uncovered || hiddenTaskCount > 0 || orphanWork.length > 0 || truncated) ? (
          <div className="goal-detail-notices">
            {rawGoal?.uncovered ? (
              <Notice tone="warning">{t('goalDetail.uncoveredNotice')}</Notice>
            ) : null}
            {orphanWork.length > 0 ? (
              <Notice tone="warning">{t(orphanNoticeKey, { count: orphanWork.length })}</Notice>
            ) : null}
            {hiddenTaskCount > 0 ? (
              <Notice tone="info">{t('goalDetail.hiddenTasksNotice', { count: hiddenTaskCount })}</Notice>
            ) : null}
            {truncated ? (
              <Notice tone="info">{t('goalDetail.truncatedNotice')}</Notice>
            ) : null}
          </div>
        ) : null}

        <DataTable
          columns={[
            { key: 'title', title: t('goalDetail.taskColumns.title') },
            { key: 'status', title: t('goalDetail.taskColumns.status'), width: 140 },
            { key: 'owner', title: t('goalDetail.taskColumns.owner'), width: 160, hideOnSmall: true },
          ]}
          rows={taskRows}
          empty={<EmptyState title={t('goalDetail.tasksEmpty')} />}
        />

        {nextCursor ? (
          <div className="goal-detail-load-more">
            <Button loading={loadingMore} onClick={() => void loadMoreTasks()}>
              {loadingMore ? t('goalDetail.loadingMoreTasks') : t('goalDetail.loadMoreTasks')}
            </Button>
          </div>
        ) : null}
      </Section>

      <footer className="goal-detail-footer" data-testid="goal-coverage-footer">
        <div data-testid="goal-coverage-text">
          {t(hasPartialFailure
            ? 'goalDetail.coveragePartial'
            : truncated
              ? 'goalDetail.coverageTruncated'
              : 'goalDetail.coverageComplete')}
        </div>
        {freshness ? <FreshnessBadge freshness={freshness} /> : null}
      </footer>
    </>
  );

  return (
    <div className="goal-detail-page" data-testid="page-goal">
      <PageHeader
        variant="detail"
        title={goalTitle}
        meta={statusTag}
        actions={headerActions}
        onBack={() => navigate(backHref)}
        backLabel={backLabel}
      />

      {isLoading ? (
        <div className="goal-detail-state-card" data-testid="goal-loading">
          <span className="goal-detail-state-text">{t('goalDetail.loading')}</span>
        </div>
      ) : noProject ? (
        <div className="goal-detail-state-card" data-testid="goal-empty">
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
          <Button onClick={() => navigate(backHref)}>{backLabel}</Button>
        </div>
      ) : isNotFound ? (
        <div className="goal-detail-state-card" data-testid="goal-not-found">
          <EmptyState
            title={t('goalDetail.notFoundTitle')}
            description={t('goalDetail.notFoundDescription')}
          />
          <Button onClick={() => navigate(backHref)}>{backLabel}</Button>
        </div>
      ) : isReadError ? (
        <div className="goal-detail-state-card" data-testid="goal-error">
          <Notice
            tone="warning"
            extra={<Button onClick={refreshAll}>{t('goalDetail.retry')}</Button>}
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
