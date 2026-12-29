import type { UseQueryOptions } from '@tanstack/react-query';
import type { CompletionCounts } from '../display/CompletionBar';
import { awaitingIntegrationRepair, awaitingProgressReport, followUp, historicalState, pickedUpWithoutProgress, reportPrecedesEvent } from '../../core/overview/execution';
import { isReviewPhase, latestCurrentReview } from '../../core/overview/review';
import { groupWorks } from '../../core/observation';
import { readsAsName, taskOwnerName } from '../../core/observation/owner';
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
  type OverviewReviewRound,
  type OverviewTask,
} from '../../core/overview';
import { ApiError, apiPost, isAuthError } from '../../lib/api';
import { compareAuthoritative, hasAuthoritativeMeasurement } from '../../lib/contract';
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
import { extractHistoricalWorks, matchingGroupedReport, projectModelCoverage, type HistoricalWorkEntry } from './project-overview-model';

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
  tasks?: Array<{ work_id?: string; key?: string; status?: string }>;
}

export interface ProjectGoalsData {
  items: ProjectGoalEntry[];
  total: number;
  next_cursor: string | null;
  truncated?: boolean;
}

// A preview can disprove agreement. Only goals.list can supply the total.
export function goalProgressAgreement(
  model: ProjectListModel | undefined,
  goals: TeamReadResponse<ProjectGoalsData> | undefined,
) {
  if (!model || !goals?.result?.data?.items || model.input.tasks.coverage === 'unread') return null;
  const active = goals.result.data.items.filter(goal => goal.progress && !historicalState(goal.status));
  if (!active.length) return null;

  const runtime = new Map<string, boolean>();
  for (const task of model.input.tasks.items) {
    if (task.id && task.projectId === model.project && (typeof task.runtimeState === 'string'
      || (task.runtimeState === null && task.started === false))) {
      runtime.set(task.id, task.runtimeState === 'completed');
    }
  }
  const previewConflict = active.some(goal => goal.tasks?.some(link => {
    const done = runtime.get(link.work_id ?? link.key ?? '');
    return done != null && link.status != null && link.status !== 'cancelled'
      && done !== (link.status === 'completed');
  }));
  const source = model.freshness.authoritative;
  const summary = goals.freshness?.authoritative;
  const measured = hasAuthoritativeMeasurement(source) && hasAuthoritativeMeasurement(summary);
  const newerGoal = measured && compareAuthoritative(summary, source) === 'keep';
  const newerModel = measured && compareAuthoritative(source, summary) === 'keep';

  // Activity restrictions can leave the model without a revision. For a
  // partial preview watch the completion set, not the clock of each poll.
  const incomplete = active.some(goal => goal.tasks_next_cursor || !goal.tasks || goal.tasks.some(link => !link.status));
  const completed = [...runtime].filter(([, done]) => done).map(([id]) => id);
  const allVisible = model.input.tasks.coverage === 'complete' && runtime.size === model.input.tasks.items.length;
  const completions = incomplete && allVisible ? JSON.stringify(completed.sort()) : null;
  // Even a paged goal cannot contain more closed or open work than the
  // entire visible project. Stale receipts still have a completed runtime.
  const outsideProject = incomplete && allVisible
    && active.some(({ progress }) => {
      if (!progress) return false;
      const closed = progress.completed + progress.stale_completions;
      return closed > completed.length || progress.active_tasks - closed > runtime.size - completed.length;
    });
  const conflict = previewConflict || outsideProject || model.ordering === 'incomparable'
    || (measured && compareAuthoritative(source, summary) === 'incomparable')
    || (incomplete && (newerGoal || newerModel));
  return { conflict, completions, summary, newerGoal, measured };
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
  /** Display-only facts. Only the derivation can establish verified completion. */
  outcome: 'recorded' | 'approved' | 'integration-rejected' | null;
  simulatedReview: boolean;
  awaitingProgress: boolean;
  agentActive: boolean | null;
  ownerName: string | null;
  ownerId: string | null;
  ownerUnassigned: boolean;
  nextStep: string | null;
  structuredWait: boolean;
  highlighted: boolean;
  attention: ReturnType<typeof followUp>;
}

export interface WorkPlanGroup {
  id: string;
  title: string | null;
  allTasks: WorkPlanTaskRow[];
  visibleTasks: WorkPlanTaskRow[];
  /** Null whenever a row cannot be classified by the plan filters. */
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

// A current review on unfinished work is enough to classify it as open in
// the plan. It grants no completion or verification in the shared overview.
function unknownPlanStatus(task: WorkPlanTaskRow): boolean {
  return task.status === 'unknown' && task.outcome !== 'approved';
}

function matchesFilter(task: WorkPlanTaskRow, filter: WorkPlanFilterId): boolean {
  switch (filter) {
    case 'all':
      return true;
    case 'open':
      return task.status !== 'verified' && !unknownPlanStatus(task);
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
  if (tasks.some(unknownPlanStatus)) return null;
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

function reviewByTask(model?: ProjectListModel) {
  const rounds = model?.input.reviewRounds;
  const byTask = new Map<string, OverviewReviewRound[]>();
  const decisions = new Map<string, OverviewReviewRound | null>();
  if (!rounds || rounds.coverage === 'unread') return decisions;
  for (const round of rounds.items) {
    if (!round.taskId) continue;
    const list = byTask.get(round.taskId) ?? [];
    list.push(round);
    byTask.set(round.taskId, list);
  }
  for (const [id, items] of byTask) {
    decisions.set(id, latestCurrentReview({ ...rounds, items }, id));
  }
  return decisions;
}

function rowOutcome(
  status: DerivedTaskStatus, source: OverviewTask | undefined, review: OverviewReviewRound | null | undefined,
): WorkPlanTaskRow['outcome'] {
  if (status === 'waiting' && source && awaitingIntegrationRepair(source)) return 'integration-rejected';
  if (!source || (status !== 'unknown' && status !== 'claimed')
    || review === null || review?.state === 'rejected') return null;
  const health = source.executionHealth;
  if (source.runtimeState === 'completed') {
    return !health || (health.state === 'completed' && health.reason === 'recorded_completion') ? 'recorded' : null;
  }
  if (review?.state !== 'approved' || health?.state === 'recovery' || source.externalWait
    || !['claimed', 'in_progress', 'unclaimed'].includes(source.runtimeState ?? '')) return null;
  // A previous review does not resolve a new dependency or decision.
  if (['waiting_dependency', 'waiting_user', 'blocked', 'reworking'].includes(source.phase ?? '')) return null;
  const reviewWait = health?.reason === 'review_pending' || health?.reason === 'reported_ready'
    || (health?.reason === 'structured_wait' && isReviewPhase(source.phase));
  if (health?.state === 'waiting' && !reviewWait) return null;
  return 'approved';
}

function rowOwner(task: DerivedTask | undefined, source: OverviewTask | undefined, modelNewer: boolean, work?: TeamWork) {
  const reportedOwner = at(work, ['observation_summary', 'owner']);
  const reason = at(reportedOwner, ['reason']);
  const reportedId = cleanText(at(reportedOwner, ['value', 'person_id']));
  const missing = reason === 'not_recorded' && at(reportedOwner, ['value']) === null;
  if (source?.ownerPersonId === null || (reportedOwner !== undefined && !missing && (!reportedId || reason != null))) {
    return { ownerId: null, ownerName: null };
  }
  // An absent record is distinct from explicit unassignment or restricted visibility.
  const owner = source ? task?.owner : null;
  const useModel = Boolean(source && (modelNewer || missing));
  const ownerId = useModel || reportedOwner === undefined ? owner?.id ?? null : reportedId;
  const modelName = owner && owner.id === ownerId ? taskOwnerName(task) : null;
  const canReadGrouped = reportedId ? reportedId === ownerId : !useModel && !ownerId && reportedOwner === undefined;
  const groupedName = canReadGrouped
    ? cleanName(at(reportedOwner, ['value', 'display_name'])) ?? cleanName(statementText(work?.owner_person)) : null;
  const ownerName = modelName ?? groupedName;
  return { ownerId, ownerName: ownerName === ownerId ? null : ownerName };
}

// Only the grouped list retains the reason for an empty owner. The model's
// null corroborates that record but cannot establish an unassignment by itself.
function explicitlyUnassigned(work?: TeamWork, source?: OverviewTask): boolean {
  if (!work || source?.ownerPersonId !== null || source.ownerLabel != null
    || !source.workstreamId || !source.contractHash || work.owner_person !== null
    || (source.runtimeState !== undefined && (source.runtimeState ?? 'unknown') !== work.status)
    || at(work, ['historical_responsibility']) != null
    || [source.definitionState, source.runtimeState, work.status].some((state) =>
      ['archived', 'cancelled', 'canceled', 'retired', 'deprecated'].includes(state ?? ''))) return false;
  const summary = at(work, ['observation_summary']);
  return at(summary, ['version']) === 1 && at(summary, ['owner', 'reason']) === 'unassigned'
    && at(summary, ['owner', 'value']) === null;
}

/**
 * Derive the complete Project Work Plan view model from already-read responses.
 * Pure, deterministic, no wall-clock reads: every filter count shares the exact task array
 * rendered when that filter is active.
 */
export function deriveWorkPlan({
  projectKey,
  overview: groupedOverview,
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
  const overview = groupedOverview?.project === projectKey ? groupedOverview : undefined;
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

  const normalizedStreamFilter = cleanText(streamFilter);
  const overviewScopeFailed = Boolean(
    overview && (overview.coverage.scope.status === 'failed' || overview.coverage.failed > 0 || overview.coverage.truncated),
  );
  const modelTasksComplete = Boolean(
    derived && usableModel?.input.tasks.coverage === 'complete' && !orderingIncomparable,
  );

  const modelPlane = usableModel?.freshness.authoritative;
  const groupedPlane = overview?.freshness.authoritative;
  const current = !orderingIncomparable && modelPlane?.status !== 'stale' && modelPlane?.status !== 'failed';
  // Activity can be viewer-only even with a complete task read. Compare versions
  // only when both responses include an authoritative measurement.
  const measured = hasAuthoritativeMeasurement(modelPlane) && hasAuthoritativeMeasurement(groupedPlane);
  const modelNewer = measured && compareAuthoritative(modelPlane, groupedPlane) === 'keep';
  const useFacts = current && modelTasksComplete
    && (!measured || compareAuthoritative(groupedPlane, modelPlane) === 'replace');
  const reviewsByTask = reviewByTask(useFacts ? usableModel : undefined);
  const otherWaits = new Set(derived?.waits.map((wait) => wait.task.id));
  const activity = usableModel?.input.activity;
  const restrictedActivity = modelPlane?.status === 'not_measured' && modelPlane.comparison !== 'incomparable'
    && activity && activity.coverage !== 'complete' && activity.reason === 'permission-restricted'
    && !overviewScopeFailed && groupedPlane?.status === 'measured' && hasAuthoritativeMeasurement(groupedPlane);
  const tasks = usableModel?.input.tasks;
  const restricted = tasks && tasks.coverage !== 'complete' && tasks.reason === 'permission-restricted';
  const derivedById = new Map<string, DerivedTask>();
  const sources = new Map<string, OverviewTask>();
  for (const task of derived?.tasks ?? []) {
    if (task.id && (task.projectId === null || task.projectId === projectKey)) derivedById.set(task.id, task);
  }
  for (const task of tasks?.items ?? []) {
    if (task.id && task.projectId === projectKey) sources.set(task.id, task);
  }

  const viewer = usableModel?.input.options.views?.me;
  const sameOwnerRead = overview?.ok && usableModel?.ok && !overviewScopeFailed
    && useFacts && measured && !modelNewer && groupedPlane?.status === 'measured'
    && !overview.coverage.scope.truncated && usableModel.coverage?.tasks?.status === 'complete'
    && (!viewer || (viewer.projectId === projectKey
      && (overview.identity?.person_id == null || viewer.personId === overview.identity.person_id)))
    && sources.size === tasks?.items?.length
    && new Set(overview.works.map((work) => work.key)).size === overview.works.length;

  function buildRow(id: string, work?: TeamWork): WorkPlanTaskRow {
    const raw = sources.get(id);
    // A partial model has no shared revision. Do not carry a rejection across
    // a grouped read that already records completion or a replacement request.
    const groupedOutcome = at(work, ['observation_summary', 'outcome']);
    const conflict = raw && awaitingIntegrationRepair(raw) && !modelNewer && work
      && (work.status !== raw.runtimeState || (groupedOutcome !== undefined
        && (at(groupedOutcome, ['reason']) != null
          || at(groupedOutcome, ['value', 'integration', 'current_binding']) !== true
          || at(groupedOutcome, ['value', 'integration', 'state']) !== 'rejected')));
    const matches = !work || (!conflict && (!raw?.contractHash || raw.contractHash === work.contract_hash)
      && (!raw?.workstreamId || raw.workstreamId === work.workstream_id));
    const source = useFacts && matches ? raw : undefined;
    // Older project-scoped responses can omit the row's project id. Their
    // status is usable on its own, but cannot be joined to a second read.
    const task = useFacts && (source || !work) ? derivedById.get(id) : undefined;
    const review = source ? reviewsByTask.get(id) : undefined;
    // A visible rejection may have been replaced by a hidden or newer round.
    const status = task?.status === 'returned' && review === null ? 'unknown' : task?.status ?? 'unknown';
    const outcome = rowOutcome(status, source, review);
    const settled = outcome !== null || status === 'verified';
    // The task read supplies both status and instruction. Only the legacy
    // grouped format can hold a next step absent from the report schema.
    const report = source?.report;
    const legacyAction = report && !Object.hasOwn(report, 'nextAction') && !modelNewer
      && at(work, ['observation_summary']) === undefined
      && groupedPlane?.status !== 'failed' && groupedPlane?.status !== 'stale';
    const next = report?.stale ? null : legacyAction ? work?.next_step : report?.nextAction;
    const health = task?.executionHealth;
    const structuredWait = status === 'waiting' && health?.state === 'waiting'
      && health.reason === 'structured_wait' && !legacyAction && report?.completed === false && !report.stale;
    // A restricted activity feed may hide the model clock. The grouped clock
    // applies only to the exact same task report, even across a stale boundary.
    const grouped = review && source && !modelNewer && groupedPlane?.status === 'measured'
      ? matchingGroupedReport(source, work) : null;
    const observedAt = modelPlane?.at_unix_ms ?? (restrictedActivity ? grouped?.observedAt : null);
    const decidedAt = review?.decidedAtUnixMs;
    const beforeReview = reportPrecedesEvent(report?.reportedAtUnixMs, decidedAt, observedAt);
    const reviewed = review != null && isReviewPhase(source?.phase);
    // Once a claim expires, the list may carry another participant's report.
    // A reviewer's own next step is not a handoff from the executor.
    const reviewerReport = reviewed && grouped?.actorId != null && grouped.actorId === review.reviewerActorId
      && review.reviewerRole !== 'author_reviewer' && source?.lastCheckpointAtUnixMs !== report?.reportedAtUnixMs;
    const noOtherWait = source?.externalWait === null && !otherWaits.has(id)
      && usableModel?.input.dependencies.coverage === 'complete' && usableModel.input.decisions.coverage === 'complete'
      && decidedAt != null && (health?.wait_since_unix_ms == null || health.wait_since_unix_ms < decidedAt);
    // Only the detail read names the current waiting party. Retire old advice
    // without clearing a dependency or a later wait.
    const previousInstruction = structuredWait && beforeReview && source?.phase === 'waiting_dependency' && noOtherWait;
    const returnedRequest = reviewed && status === 'returned' && noOtherWait && (beforeReview || reviewerReport)
      && health?.state === 'waiting' && ['structured_wait', 'reported_ready', 'review_pending'].includes(health.reason ?? '');
    const keepHandoff = (outcome === 'approved' || (reviewed && (structuredWait || status === 'returned')))
      && !legacyAction && report?.completed === false && !beforeReview && !reviewerReport;
    return {
      id,
      title: cleanText(work?.title) ?? cleanText(task?.title),
      workstreamId: work?.workstream_id ?? '__ungrouped__',
      status,
      outcome,
      simulatedReview: review?.reviewerRole === 'simulated_member_reviewer'
        && (outcome === 'approved' || status === 'returned'),
      awaitingProgress: pickedUpWithoutProgress(task),
      attention: settled || returnedRequest ? null : followUp(health),
      highlighted: status === 'returned' || outcome === 'integration-rejected',
      agentActive: task?.agentActive ?? null,
      ...(restricted && !task ? { ownerId: null, ownerName: null } : rowOwner(task, source, modelNewer, work)),
      ownerUnassigned: Boolean(sameOwnerRead && task && explicitlyUnassigned(work, source)),
      nextStep: !task || previousInstruction || ((settled || reviewed) && !keepHandoff) || source?.runtimeState === 'completed'
        || awaitingProgressReport(health) ? null : cleanText(next),
      structuredWait,
    };
  }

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
      streamRowsById.get(wsId)!.push(buildRow(work.key, work));
    }
  } else if (derived) {
    const fallbackRows = [...derivedById.keys()].map((id) => buildRow(id));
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
  const hasUnknownStatus = allTasks.some(unknownPlanStatus);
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
