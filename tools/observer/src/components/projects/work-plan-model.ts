import type { UseQueryOptions } from '@tanstack/react-query';
import type { CompletionCounts } from '../display/CompletionBar';
import { awaitingProgressReport, followUp, pickedUpWithoutProgress } from '../../core/overview/execution';
import { groupWorks } from '../../core/observation';
import { readsAsName } from '../../core/observation/owner';
import { statementText } from '../../core/observation/values';
import {
  deriveOverview,
  type CountDetails,
  type CoverageIssue,
  type DerivedTask,
  type DerivedTaskStatus,
  type OverviewApproval,
  type OverviewDerivation,
  type OverviewPart,
} from '../../core/overview';
import { ApiError, apiPost, isAuthError } from '../../lib/api';
import { at } from '../../lib/json';
import { readQueryDefaults, SNAPSHOT_POLL_INTERVAL_MS } from '../../lib/queries';
import type {
  PlanningCandidatesData,
  TeamOverviewResponse,
  TeamReadResponse,
  TeamWork,
} from '../../lib/types';
import type { GoalProgress } from './goal-progress';
import type { ProjectListModel } from './project-list-model';
import { extractHistoricalWorks, projectModelCoverage, type HistoricalWorkEntry } from './project-overview-model';

export const WORK_PLAN_FILTERS = ['all', 'open', 'review', 'claimed', 'done'] as const;
export type WorkPlanFilterId = (typeof WORK_PLAN_FILTERS)[number];

export interface ProjectGoalEntry {
  kind?: 'goal' | 'orphan_work';
  task_total?: number;
  progress?: GoalProgress;
  hidden_task_count?: number;
  tasks_next_cursor?: string | null;
  goal_id: string;
  project_id?: string;
  title: string;
  status?: string | null;
  health?: string | null;
  tasks?: Array<{ work_id?: string; key?: string }>;
}

export interface ProjectGoalsData {
  items: ProjectGoalEntry[];
  total: number;
  next_cursor: string | null;
  truncated?: boolean;
}

export interface WorkPlanPendingBreakdown {
  goalTitle: string | null;
  taskCount: number | null;
  authorName: string | null;
  proposedAtUnixMs: number | null;
  inboxDetailKey: string;
}

export interface WorkPlanTaskRow {
  id: string;
  title: string | null;
  workstreamId: string;
  status: DerivedTaskStatus;
  awaitingProgress: boolean;
  agentActive: boolean | null;
  ownerName: string | null;
  ownerId: string | null;
  nextStep: string | null;
  highlighted: boolean;
  attention: ReturnType<typeof followUp>;
}

export interface WorkPlanGroup {
  id: string;
  title: string | null;
  allTasks: WorkPlanTaskRow[];
  visibleTasks: WorkPlanTaskRow[];
  /** Null whenever task statuses are incomplete or any task in the group has an unknown status. */
  counts: CompletionCounts | null;
  /** Null when scope coverage is incomplete; otherwise allTasks.length. */
  totalCount: number | null;
}

export interface WorkPlanModel {
  allTasks: WorkPlanTaskRow[];
  historicalWorks: HistoricalWorkEntry[];
  filters: Record<WorkPlanFilterId, CountDetails<WorkPlanTaskRow>>;
  groups: WorkPlanGroup[];
  visibleGroups: WorkPlanGroup[];
  totalVisibleTasks: number;
  pendingBreakdown: WorkPlanPendingBreakdown | null;
  activeStreamId: string | null;
  activeStreamTitle: string | null;
  coverage: {
    overviewScopeFailed: boolean;
    modelPartialParts: OverviewPart[];
    modelUnreadParts: OverviewPart[];
    modelRestrictedParts: OverviewPart[];
    orderingIncomparable: boolean;
    hasUnknownStatus: boolean;
    hasUnknownFacts: boolean;
  };
  derived: OverviewDerivation | null;
}

export function asWorkPlanFilter(value: string | null): WorkPlanFilterId {
  return value && (WORK_PLAN_FILTERS as readonly string[]).includes(value)
    ? (value as WorkPlanFilterId)
    : 'all';
}

export function projectGoalsQueryOptions(project: string, revoked: boolean, cursor: string | null = null) {
  return {
    queryKey: ['team', 'goals.list', project, ...(cursor ? [cursor] : [])] as const,
    meta: { failureScope: 'object' },
    queryFn: ({ signal }: { signal: AbortSignal }) =>
      apiPost<TeamReadResponse<ProjectGoalsData>>(
        '/api/team/read',
        { project, query: { protocol_version: 1, op: 'goals.list', limit: 20, max_context_bytes: 262144, ...(cursor ? { cursor } : {}) } },
        signal,
      ),
    enabled: Boolean(project) && !revoked,
    ...readQueryDefaults,
    retry: (count: number, error: unknown) =>
      !isAuthError(error)
      && !(error instanceof ApiError && (error.code === 'Unsupported' || error.code === 'CursorExpired'))
      && count < 1,
    refetchInterval: SNAPSHOT_POLL_INTERVAL_MS,
  } satisfies UseQueryOptions<TeamReadResponse<ProjectGoalsData>>;
}

function cleanText(value: unknown): string | null {
  return typeof value === 'string' && value.trim().length > 0 ? value.trim() : null;
}

function cleanName(value: unknown): string | null {
  const trimmed = cleanText(value);
  return trimmed && readsAsName(trimmed) ? trimmed : null;
}

function validTimestamp(value: number | null | undefined, maxUnixMs?: number): number | null {
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) return null;
  if (maxUnixMs !== undefined && value > maxUnixMs) return null;
  return value;
}

/** Extract the quoted goal title from a plan-approval summary like '“完善异常恢复”拆成了 4 件事'. */
function extractBreakdownGoalTitle(rawTitle: string | null): string | null {
  if (!rawTitle) return null;
  const quoted = /^[“"「]([^”"」]+)[”"」]/.exec(rawTitle);
  if (quoted && quoted[1].trim().length > 0) return quoted[1].trim();
  return rawTitle;
}

function matchesFilter(task: WorkPlanTaskRow, filter: WorkPlanFilterId): boolean {
  switch (filter) {
    case 'all':
      return true;
    case 'open':
      return task.status !== 'verified' && task.status !== 'unknown';
    case 'review':
      return task.status === 'review';
    case 'claimed':
      return task.status === 'claimed';
    case 'done':
      return task.status === 'verified';
  }
}

function completionCountsForTasks(
  tasks: readonly WorkPlanTaskRow[],
  statusesComplete: boolean,
): CompletionCounts | null {
  if (!statusesComplete) return null;
  if (tasks.some((task) => task.status === 'unknown')) return null;
  let verified = 0;
  let reported = 0;
  let inProgress = 0;
  let notStarted = 0;
  for (const task of tasks) {
    if (task.status === 'verified') verified += 1;
    else if (task.status === 'claimed') reported += 1;
    else if (task.status === 'ready' || task.status === 'planned') notStarted += 1;
    else inProgress += 1;
  }
  return { verified, reported, inProgress, notStarted };
}

function isPendingCandidate(item: PlanningCandidatesData['items'][number]): boolean {
  return item.state === 'drafting'
    && item.baseline.matches_current
    && !item.rejection?.value
    && !item.approval.value
    && !item.publication.value
    && !item.activation.value;
}

function derivePendingBreakdown({
  projectKey,
  planningCandidates,
  approvals,
  viewer,
  nowUnixMs,
}: {
  projectKey: string;
  planningCandidates?: PlanningCandidatesData;
  approvals: readonly OverviewApproval[];
  viewer: string | null;
  nowUnixMs: number | null;
}): WorkPlanPendingBreakdown | null {
  if (!viewer || !planningCandidates) return null;
  // Only a unique, current approval addressed to the viewer can link into their inbox.
  // The server identifies a planning approval as plan:<candidate_id>.
  const mine = approvals.filter((entry) => entry.kind === 'plan-approval'
    && entry.projectId === projectKey && entry.recipientPersonId === viewer);
  if (mine.length !== 1) return null;
  const [approval] = mine;
  const matching = planningCandidates.items.filter((item) => item.candidate_id
    && approval.id === `plan:${item.candidate_id}`);
  if (matching.length !== 1 || !isPendingCandidate(matching[0])) return null;
  const [candidate] = matching;

  const candidateTitle = 'title' in candidate
    ? cleanText((candidate as { title?: unknown }).title)
    : null;
  const approvalTitle = extractBreakdownGoalTitle(cleanText(approval?.title));
  const goalTitle = candidateTitle ?? approvalTitle ?? null;

  const added = candidate.current_diff.counts.added;
  const taskCount = added > 0 ? added : null;
  const authorName = cleanName(candidate.author.display_name);
  const proposedAtUnixMs = validTimestamp(candidate.updated_at_unix_ms, nowUnixMs ?? undefined)
    ?? validTimestamp(approval.sinceUnixMs, nowUnixMs ?? undefined);
  const inboxDetailKey = `plan-approval:${approval.id}:${viewer}`;

  return {
    goalTitle,
    taskCount,
    authorName,
    proposedAtUnixMs,
    inboxDetailKey,
  };
}

function rowStatus(
  task: DerivedTask | undefined, model: ProjectListModel | undefined,
): Pick<WorkPlanTaskRow, 'status' | 'awaitingProgress' | 'attention' | 'highlighted'> {
  const comparable = model?.ordering !== 'incomparable';
  const freshness = model?.freshness.authoritative.status;
  const status: DerivedTaskStatus = comparable ? task?.status ?? 'unknown' : 'unknown';
  return {
    status,
    awaitingProgress: comparable && freshness !== 'failed' && freshness !== 'stale'
      && task?.projectId === model?.project && pickedUpWithoutProgress(task),
    attention: comparable ? followUp(task?.executionHealth) : null,
    highlighted: status === 'returned',
  };
}

function rowOwner(task: DerivedTask | undefined, model: ProjectListModel | undefined, work?: TeamWork) {
  // Independently refreshed reads can straddle a handoff.
  const reportedOwner = at(work, ['observation_summary', 'owner']);
  const owner = task && task.projectId === model?.project ? task.owner : null;
  const ownerId = reportedOwner === undefined ? owner?.id ?? null : cleanText(at(reportedOwner, ['value', 'person_id']));
  if (reportedOwner !== undefined && (!ownerId || at(reportedOwner, ['reason']) != null)) {
    return { ownerId: null, ownerName: null };
  }
  const modelName = owner && owner.id === ownerId
    ? cleanName(owner.displayName) ?? cleanName(task?.ownerDisplayName) : null;
  const ownerName = modelName ?? cleanName(statementText(work?.owner_person));
  return { ownerId, ownerName: ownerName === ownerId ? null : ownerName };
}

function buildRowFromWork(
  work: TeamWork,
  derivedTask: DerivedTask | undefined,
  model: ProjectListModel | undefined,
): WorkPlanTaskRow {
  return {
    id: work.key,
    title: cleanText(work.title) ?? cleanText(derivedTask?.title),
    workstreamId: work.workstream_id,
    ...rowStatus(derivedTask, model),
    agentActive: derivedTask?.agentActive ?? null,
    ...rowOwner(derivedTask, model, work),
    nextStep: awaitingProgressReport(derivedTask?.executionHealth) ? null : cleanText(work.next_step),
  };
}

function buildRowFromDerived(
  derivedTask: DerivedTask,
  model: ProjectListModel | undefined,
): WorkPlanTaskRow | null {
  const id = cleanText(derivedTask.id);
  if (!id) return null;
  return {
    id,
    title: cleanText(derivedTask.title),
    workstreamId: '__ungrouped__',
    ...rowStatus(derivedTask, model),
    agentActive: derivedTask.agentActive ?? null,
    ...rowOwner(derivedTask, model),
    nextStep: null,
  };
}

/**
 * Derive the complete Project Work Plan view model from already-read responses.
 * Pure, deterministic, no wall-clock reads: every filter count shares the exact task array
 * rendered when that filter is active.
 */
export function deriveWorkPlan({
  projectKey,
  overview,
  model,
  planningCandidates,
  streamFilter = null,
  activeFilter = 'all',
  referenceUnixMs = null,
}: {
  projectKey: string;
  overview?: TeamOverviewResponse;
  model?: ProjectListModel;
  planningCandidates?: PlanningCandidatesData;
  streamFilter?: string | null;
  activeFilter?: WorkPlanFilterId;
  referenceUnixMs?: number | null;
}): WorkPlanModel {
  const usableModel = model?.project === projectKey && model.input && model.input.options ? model : undefined;
  const orderingIncomparable = usableModel?.ordering === 'incomparable';
  const nowUnixMs = typeof referenceUnixMs === 'number' && Number.isFinite(referenceUnixMs)
    ? referenceUnixMs
    : usableModel?.input.options.nowUnixMs ?? null;

  let derived: OverviewDerivation | null = null;
  if (usableModel) {
    try {
      derived = deriveOverview(usableModel.input);
    } catch {
      derived = null;
    }
  }

  const derivedById = new Map<string, DerivedTask>();
  for (const task of derived?.tasks ?? []) {
    if (task.id) derivedById.set(task.id, task);
  }

  const normalizedStreamFilter = cleanText(streamFilter);
  const overviewScopeFailed = Boolean(
    overview && (overview.coverage.scope.status === 'failed' || overview.coverage.failed > 0 || overview.coverage.truncated),
  );
  const modelTasksComplete = Boolean(
    derived && usableModel?.input.tasks.coverage === 'complete' && !orderingIncomparable,
  );

  // Build ordered workstream groups from overview (or fall back to derived tasks when overview failed).
  const streamOrder: string[] = [];
  const streamTitleById = new Map<string, string | null>();
  const streamRowsById = new Map<string, WorkPlanTaskRow[]>();

  if (overview) {
    const grouped = groupWorks(overview.works ?? [], overview.workstreams ?? []);
    for (const stream of overview.workstreams ?? []) {
      if (!stream.id || streamRowsById.has(stream.id)) continue;
      streamOrder.push(stream.id);
      streamTitleById.set(stream.id, cleanText(grouped.titles[stream.id]));
      streamRowsById.set(stream.id, []);
    }
    for (const work of grouped.works) {
      const wsId = work.workstream_id;
      if (!streamRowsById.has(wsId)) {
        streamOrder.push(wsId);
        streamTitleById.set(wsId, cleanText(grouped.titles[wsId]));
        streamRowsById.set(wsId, []);
      }
      streamRowsById.get(wsId)!.push(buildRowFromWork(work, derivedById.get(work.key), usableModel));
    }
  } else if (derived) {
    const fallbackRows = derived.tasks
      .map((task) => buildRowFromDerived(task, usableModel))
      .filter((row): row is WorkPlanTaskRow => row !== null);
    if (fallbackRows.length > 0) {
      streamOrder.push('__ungrouped__');
      streamTitleById.set('__ungrouped__', null);
      streamRowsById.set('__ungrouped__', fallbackRows);
    }
  }

  // Apply optional ?stream= scope when the requested stream exists (or filter to empty if explicitly scoped).
  const scopedStreamIds = normalizedStreamFilter
    ? streamOrder.filter((id) => id === normalizedStreamFilter)
    : streamOrder;
  const activeStreamId = normalizedStreamFilter;
  const activeStreamTitle = normalizedStreamFilter
    ? (streamTitleById.get(normalizedStreamFilter) ?? null)
    : null;

  const allTasks = scopedStreamIds.flatMap((id) => streamRowsById.get(id) ?? []);
  const hasUnknownStatus = allTasks.some((task) => task.status === 'unknown');
  const allCountComplete = Boolean(
    !orderingIncomparable
    && !overviewScopeFailed
    && (overview !== undefined || modelTasksComplete)
    && (!usableModel || usableModel.input.tasks.coverage === 'complete'),
  );
  const statusesComplete = allCountComplete && modelTasksComplete && !hasUnknownStatus;

  const makeFilterDetails = (filterId: WorkPlanFilterId): CountDetails<WorkPlanTaskRow> => {
    const items = allTasks.filter((task) => matchesFilter(task, filterId));
    const complete = filterId === 'all' ? allCountComplete : statusesComplete;
    const unknownItems: CoverageIssue[] = complete
      ? []
      : [{
        part: 'tasks',
        reason: orderingIncomparable
          ? 'ordering-incomparable'
          : overviewScopeFailed
            ? 'overview-scope-incomplete'
            : hasUnknownStatus
              ? 'task-status-unknown'
              : 'tasks-incomplete',
      }];
    return {
      count: complete ? items.length : null,
      items,
      unknownItems,
    };
  };

  const filters: Record<WorkPlanFilterId, CountDetails<WorkPlanTaskRow>> = {
    all: makeFilterDetails('all'),
    open: makeFilterDetails('open'),
    review: makeFilterDetails('review'),
    claimed: makeFilterDetails('claimed'),
    done: makeFilterDetails('done'),
  };

  const groups: WorkPlanGroup[] = scopedStreamIds.map((streamId) => {
    const tasks = streamRowsById.get(streamId) ?? [];
    const visibleTasks = tasks.filter((task) => matchesFilter(task, activeFilter));
    return {
      id: streamId,
      title: streamTitleById.get(streamId) ?? null,
      allTasks: tasks,
      visibleTasks,
      counts: completionCountsForTasks(tasks, statusesComplete),
      totalCount: allCountComplete ? tasks.length : null,
    };
  });

  const visibleGroups = groups.filter((group) => group.visibleTasks.length > 0);
  const totalVisibleTasks = visibleGroups.reduce((sum, group) => sum + group.visibleTasks.length, 0);

  const approvals = usableModel?.input.approvals.coverage !== 'complete' || orderingIncomparable
    ? []
    : (usableModel?.input.approvals.items ?? []);
  const pendingBreakdown = derivePendingBreakdown({
    projectKey,
    planningCandidates,
    approvals,
    viewer: cleanText(usableModel?.input.options.views?.me?.personId),
    nowUnixMs,
  });

  const coverage = projectModelCoverage(usableModel, derived);

  const hasUnknownFacts = orderingIncomparable
    || hasUnknownStatus
    || !statusesComplete
    || (usableModel
      ? usableModel.freshness.authoritative.status === 'not_measured' && coverage.modelRestrictedParts.length === 0
      : overview?.freshness.authoritative.status === 'not_measured');

  const allHistorical = extractHistoricalWorks(overview, usableModel);
  const historicalWorks = normalizedStreamFilter
    ? allHistorical.filter((item) => item.workstreamId === normalizedStreamFilter)
    : allHistorical;

  return {
    allTasks,
    historicalWorks,
    filters,
    groups,
    visibleGroups,
    totalVisibleTasks,
    pendingBreakdown,
    activeStreamId,
    activeStreamTitle,
    coverage: {
      overviewScopeFailed,
      ...coverage,
      orderingIncomparable,
      hasUnknownStatus,
      hasUnknownFacts,
    },
    derived,
  };
}
