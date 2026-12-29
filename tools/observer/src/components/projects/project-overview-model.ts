import { completionCountsForTasks, incompleteWorkScope, rowOutcome, workProgress } from './work-progress';
import type { CompletionCounts } from '../display/CompletionBar';
import { groupWorks } from '../../core/observation';
import { readsAsName } from '../../core/observation/owner';
import { at } from '../../lib/json';
import { followUp } from '../../core/overview/execution';

export type FollowUpReason = NonNullable<ReturnType<typeof followUp>>;
import {
  deriveOverview,
  OVERVIEW_PARTS,
  type CountDetails,
  type CoverageIssue,
  type DerivedTask,
  type OverviewDecision,
  type OverviewDerivation,
  type OverviewMember,
  type OverviewTask,
  type OverviewPart,
  type PersonRef,
  type ReadSlice,
} from '../../core/overview';
import type {
  PlaneFreshness,
  TeamFreshness,
  TeamOverviewResponse,
  TeamWork,
} from '../../lib/types';
import {
  deriveProjectListItem,
  type ProjectHealth,
  type ProjectListEntry,
  type ProjectListModel,
  type ProjectPeriodUpdate,
} from './project-list-model';

const DAY_MS = 86_400_000;
const RECENT_UPDATE_LIMIT = 3;

export type ProjectOverviewKpiId = 'verified' | 'claimed' | 'review' | 'decisions';

export interface ProjectOpenDecision {
  id: string | null;
  taskId: string | null;
  taskTitle: string | null;
  question: string | null;
  responders: PersonRef[];
  responderNames: string[];
  createdAtUnixMs: number | null;
  durationDays: number | null;
  /** Matches InboxPage's `?detail=` key when an accountable member is identified. */
  inboxDetailKey: string | null;
}

export interface ProjectOverviewWorkstream {
  id: string;
  title: string | null;
  tasks: DerivedTask[];
  /** Four-segment counts; null whenever any task status in this workstream is unknown or tasks are incomplete. */
  counts: CompletionCounts | null;
  blockedTasks: DerivedTask[];
}

export interface ProjectPeriodUpdateView {
  id: string | null;
  periodLabel: string | null;
  startsOn: string | null;
  endsOn: string | null;
  status: 'ok' | 'risk' | 'off' | 'unknown';
  summary: string | null;
  authorName: string | null;
  recordedAtUnixMs: number | null;
}

export interface ProjectOverviewVerdict {
  kind: 'update' | 'stale-update' | 'facts' | 'unknown';
  health: ProjectHealth;
  latestUpdate: ProjectPeriodUpdateView | null;
  daysSinceLastUpdate: number | null;
  factCounts: {
    total: number | null;
    verified: number | null;
    review: number | null;
    decisions: number | null;
  };
}

export interface ProjectOverviewReviewMetric extends CountDetails<DerivedTask> {
  reviewerNames: string[];
  reviewerUnknown: boolean;
  oldestDays: number | null;
}

export interface ProjectOverviewDecisionMetric extends CountDetails<ProjectOpenDecision> {
  oldestDays: number | null;
}

export type HistoricalWorkState = 'archived' | 'retired' | 'cancelled' | 'historical';

export interface HistoricalWorkEntry {
  id: string;
  title: string | null;
  workstreamId: string | null;
  state: HistoricalWorkState;
  ownerName: string | null;
}

export type DeliverabilityStatus = 'ready' | 'blocked' | 'in_progress' | 'unknown';

export interface ProjectDeliverability {
  status: DeliverabilityStatus;
  verifiedCount: number | null;
  totalCount: number | null;
  personalBaselineVerifiedCount: number;
}

export type ProjectTopRiskKind =
  | 'follow_up'
  | 'returned'
  | 'review'
  | 'stalled'
  | 'waiting'
  | 'decision';

export interface ProjectTopRisk {
  kind: ProjectTopRiskKind;
  taskId: string | null;
  taskTitle: string | null;
  followUpReason: FollowUpReason | null;
  downstreamCount: number;
  waitDays: number | null;
  decision: ProjectOpenDecision | null;
}

export interface ProjectOverviewModel {
  health: ProjectHealth;
  lead: { id: string | null; name: string | null };
  groupName: string | null;
  taskCount: CountDetails<DerivedTask>;
  workstreamCount: number | null;
  verdict: ProjectOverviewVerdict;
  deliverability: ProjectDeliverability;
  topRisk: ProjectTopRisk | null;
  historicalWorks: HistoricalWorkEntry[];
  feedbackTasks: DerivedTask[];
  kpis: {
    verified: CountDetails<DerivedTask>;
    claimed: CountDetails<DerivedTask>;
    review: ProjectOverviewReviewMetric;
    decisions: ProjectOverviewDecisionMetric;
  };
  workstreams: ProjectOverviewWorkstream[];
  recentUpdates: {
    items: ProjectPeriodUpdateView[];
    total: number | null;
    coverage: 'complete' | 'partial' | 'unread' | 'absent';
  };
  coverage: {
    modelPartialParts: OverviewPart[];
    modelUnreadParts: OverviewPart[];
    modelRestrictedParts: OverviewPart[];
    orderingIncomparable: boolean;
    hasUnknownFacts: boolean;
  };
  derived: OverviewDerivation | null;
}

function cleanId(value: string | null | undefined): string | null {
  return typeof value === 'string' && value.trim().length > 0 ? value.trim() : null;
}

function cleanText(value: unknown): string | null {
  return typeof value === 'string' && value.trim().length > 0 ? value.trim() : null;
}

// A restricted activity feed can leave the composite without a clock. The
// runtime query time bounds this report only when both reads identify it.
export function matchingGroupedReport(source: OverviewTask, work?: TeamWork) {
  const summary = at(work, ['observation_summary']);
  const runtime = at(summary, ['runtime']);
  const report = at(summary, ['report']);
  const observedAt = at(runtime, ['as_of_unix_ms']);
  if (!work || !source.contractHash || source.contractHash !== work.contract_hash
    || !source.workstreamId || source.workstreamId !== work.workstream_id
    || source.runtimeState !== work.status || at(runtime, ['value']) !== work.status
    || at(summary, ['phase', 'value']) !== source.phase
    || at(report, ['value', 'contract_matches_current']) !== true
    || at(report, ['as_of_unix_ms']) !== source.report?.reportedAtUnixMs) return null;
  return {
    observedAt: typeof observedAt === 'number' && at(report, ['value', 'stale']) === (source.report?.stale === true)
      ? observedAt : null,
    actorId: cleanText(at(report, ['value', 'origin', 'actor_id'])),
  };
}

// A task report can request feedback without opening an inbox question.
// Disclose only tasks for which both project reads still show the same report.
function userFeedbackTasks(
  model: ProjectListModel | undefined,
  overview: TeamOverviewResponse | undefined,
  tasks: Map<string, DerivedTask>,
): DerivedTask[] {
  if (!model?.ok || !overview?.ok || model.project !== overview.project
    || model.input.tasks.coverage !== 'complete' || model.ordering === 'incomparable'
    || overview.coverage.scope.status !== 'succeeded' || overview.coverage.scope.truncated
    || overview.coverage.failed || overview.coverage.truncated) return [];

  const viewer = model.input.options.views?.me;
  const person = overview.identity?.person_id;
  if (viewer && (viewer.projectId !== model.project || (person != null && viewer.personId !== person))) return [];

  const grouped = overview.freshness.authoritative;
  const current = model.freshness.authoritative;
  const activity = model.input.activity;
  const restrictedActivity = current.status === 'not_measured' && current.comparison !== 'incomparable'
    && activity?.coverage !== 'complete' && activity?.reason === 'permission-restricted';
  if (grouped.status !== 'measured' || (current.status !== 'measured' && !restrictedActivity)) return [];
  if (['project_revision', 'source_snapshot_id', 'coordinator_epoch'].some(key =>
    grouped[key] != null && current[key] != null && grouped[key] !== current[key])) return [];

  const works = new Map(overview.works.map(work => [work.key, work]));
  const rows = model.input.tasks.items ?? [];
  if (works.size !== overview.works.length || tasks.size !== rows.length) return [];
  const result: DerivedTask[] = [];
  for (const source of rows) {
    if (!source.id) continue;
    const task = tasks.get(source.id);
    if (!task || task.status !== 'waiting' || source.projectId !== model.project
      || source.phase !== 'waiting_user' || source.definitionState !== 'enabled'
      || !['claimed', 'in_progress', 'blocked', 'unclaimed'].includes(source.runtimeState ?? '')
      || source.executionHealth?.state !== 'waiting' || source.executionHealth.reason !== 'structured_wait'
      || source.report?.completed !== false || source.report.stale) continue;
    const reported = source.report.reportedAtUnixMs;
    const work = works.get(source.id);
    const observed = matchingGroupedReport(source, work)?.observedAt;
    if (!work || observed == null || validTimestamp(reported, observed) == null) continue;
    const owner = at(work, ['observation_summary', 'owner']);
    const sameOwner = task.owner && at(owner, ['reason']) == null
      && at(owner, ['value', 'person_id']) === task.owner.id;
    result.push({ ...task, title: work.title, owner: sameOwner ? task.owner : null });
  }
  return result;
}

function cleanName(value: string | null | undefined): string | null {
  const trimmed = cleanText(value);
  return trimmed && readsAsName(trimmed) ? trimmed : null;
}

function validIsoDate(value: string | null | undefined): value is string {
  return typeof value === 'string'
    && /^\d{4}-\d{2}-\d{2}$/.test(value)
    && Number.isFinite(Date.parse(`${value}T00:00:00Z`));
}

/** Deterministic ISO week number for a Mon–Sun 7-day period when no explicit periodLabel was supplied. */
export function isoWeekNumber(startsOn: string | null | undefined, endsOn: string | null | undefined): number | null {
  if (!validIsoDate(startsOn) || !validIsoDate(endsOn)) return null;
  const startMs = Date.parse(`${startsOn}T00:00:00Z`);
  const endMs = Date.parse(`${endsOn}T00:00:00Z`);
  if (Math.round((endMs - startMs) / DAY_MS) !== 6) return null;
  const date = new Date(startMs);
  if (date.getUTCDay() !== 1) return null;
  const thursday = new Date(startMs + 3 * DAY_MS);
  const yearStart = Date.UTC(thursday.getUTCFullYear(), 0, 1);
  return Math.floor((thursday.getTime() - yearStart) / (7 * DAY_MS)) + 1;
}

function validTimestamp(value: number | null | undefined, maxUnixMs?: number): number | null {
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) return null;
  if (maxUnixMs !== undefined && value > maxUnixMs) return null;
  return value;
}

function elapsedDays(startedAtUnixMs: number | null, nowUnixMs: number | null): number | null {
  if (startedAtUnixMs === null || nowUnixMs === null || startedAtUnixMs > nowUnixMs) return null;
  return Math.floor((nowUnixMs - startedAtUnixMs) / DAY_MS);
}

function unknownDetails<T>(part: OverviewPart, reason: string, items: T[] = []): CountDetails<T> {
  return { count: null, items, unknownItems: [{ part, reason }] };
}

function resolveMemberName(members: readonly OverviewMember[], personId: string | null): string | null {
  if (!personId) return null;
  const found = members.find((member) => cleanId(member.personId) === personId);
  return cleanName(found?.displayName);
}

function normalizeUpdate(
  update: ProjectPeriodUpdate,
  members: readonly OverviewMember[],
  nowUnixMs: number | null,
): ProjectPeriodUpdateView {
  const status = update.status === 'ok' || update.status === 'risk' || update.status === 'off'
    ? update.status
    : 'unknown';
  const startsOn = validIsoDate(update.startsOn) ? update.startsOn : null;
  const endsOn = validIsoDate(update.endsOn) ? update.endsOn : null;
  const explicitLabel = cleanText(update.periodLabel);
  const authorName = cleanName(update.authorName) ?? resolveMemberName(members, cleanId(update.authorPersonId));
  return {
    id: cleanId(update.id),
    periodLabel: explicitLabel,
    startsOn,
    endsOn,
    status,
    summary: cleanText(update.summary),
    authorName,
    recordedAtUnixMs: validTimestamp(update.recordedAtUnixMs, nowUnixMs ?? undefined),
  };
}

function sortUpdatesDescending(
  updates: readonly ProjectPeriodUpdate[],
  nowUnixMs: number | null,
): ProjectPeriodUpdate[] {
  return [...updates].sort((left, right) => {
    const endCompare = (right.endsOn ?? '').localeCompare(left.endsOn ?? '');
    if (endCompare !== 0) return endCompare;
    const startCompare = (right.startsOn ?? '').localeCompare(left.startsOn ?? '');
    if (startCompare !== 0) return startCompare;
    return (validTimestamp(right.recordedAtUnixMs, nowUnixMs ?? undefined) ?? -1)
      - (validTimestamp(left.recordedAtUnixMs, nowUnixMs ?? undefined) ?? -1);
  });
}

function deriveDecisionsMetric(
  slice: ReadSlice<OverviewDecision> | undefined,
  tasksById: ReadonlyMap<string, DerivedTask>,
  members: readonly OverviewMember[],
  nowUnixMs: number | null,
): ProjectOverviewDecisionMetric {
  if (!slice || slice.coverage === 'unread') {
    return { ...unknownDetails<ProjectOpenDecision>('decisions', 'decisions-unread'), oldestDays: null };
  }
  const issues: CoverageIssue[] = [];
  if (slice.coverage !== 'complete') {
    issues.push({ part: 'decisions', reason: slice.reason });
  }
  const items: ProjectOpenDecision[] = [];
  for (const [index, decision] of slice.items.entries()) {
    const state = decision?.state ?? '';
    if (!['open', 'replied', 'cancelled'].includes(state)) {
      issues.push({ part: 'decisions', reason: 'decision-state-unknown', index, taskId: cleanId(decision?.taskId) });
      continue;
    }
    if (state !== 'open') continue;
    if (decision.current == null) {
      issues.push({ part: 'decisions', reason: 'decision-current-unknown', index, taskId: cleanId(decision?.taskId) });
      continue;
    }
    if (decision.current === false) continue;

    const decisionId = cleanId(decision.id);
    const taskId = cleanId(decision.taskId);
    const task = taskId ? tasksById.get(taskId) ?? null : null;
    const responderIds = Array.isArray(decision.allowedResponderIds)
      ? decision.allowedResponderIds.map(cleanId).filter((value): value is string => value !== null)
      : [];
    const responders: PersonRef[] = responderIds.map((personId) => ({
      id: personId,
      displayName: resolveMemberName(members, personId),
    }));
    const responderNames = responders
      .map((person) => person.displayName)
      .filter((name): name is string => name !== null);
    const createdAtUnixMs = validTimestamp(decision.createdAtUnixMs, nowUnixMs ?? undefined);
    const durationDays = elapsedDays(createdAtUnixMs, nowUnixMs);
    const firstResponderId = responders[0]?.id ?? null;
    const isOwnTask = task?.owner?.id != null && firstResponderId != null && task.owner.id === firstResponderId;
    const kind = isOwnTask ? 'answer' : 'decision';
    const inboxDetailKey = firstResponderId != null && (decisionId != null || taskId != null)
      ? `${kind}:${decisionId ?? `task:${taskId}`}:${firstResponderId}`
      : null;

    items.push({
      id: decisionId,
      taskId,
      taskTitle: task?.title ?? null,
      question: cleanText(decision.question),
      responders,
      responderNames,
      createdAtUnixMs,
      durationDays,
      inboxDetailKey,
    });
  }

  // Longest-waiting decisions rise to the top; unknown ages stay at the end in recorded order.
  const ordered = items
    .map((item, index) => ({ item, index }))
    .sort((left, right) => {
      const a = left.item.durationDays;
      const b = right.item.durationDays;
      if (a === null && b === null) return left.index - right.index;
      if (a === null) return 1;
      if (b === null) return -1;
      return b - a || left.index - right.index;
    })
    .map((entry) => entry.item);

  const days = ordered.map((item) => item.durationDays).filter((value): value is number => value !== null);
  const oldestDays = ordered.length > 0 && days.length === ordered.length ? Math.max(...days) : null;

  return {
    count: issues.length > 0 ? null : ordered.length,
    items: ordered,
    unknownItems: issues,
    oldestDays,
  };
}

function deriveReviewMetric(
  derived: OverviewDerivation | null,
): ProjectOverviewReviewMetric {
  if (!derived) {
    return {
      ...unknownDetails<DerivedTask>('reviewRounds', 'overview-model-unread'),
      reviewerNames: [],
      reviewerUnknown: false,
      oldestDays: null,
    };
  }
  const base = derived.taskCounts.byStatus.review;
  const reviewWaits = derived.waits.filter((wait) => wait.kind === 'review');
  const reviewerNames: string[] = [];
  const seenReviewers = new Set<string>();
  let reviewerUnknown = false;
  for (const wait of reviewWaits) {
    if (wait.waitingOnUnknown || wait.waitingOn.length === 0) {
      reviewerUnknown = true;
      continue;
    }
    for (const person of wait.waitingOn) {
      const name = cleanName(person.displayName);
      if (name) {
        if (!seenReviewers.has(name)) {
          seenReviewers.add(name);
          reviewerNames.push(name);
        }
      } else {
        reviewerUnknown = true;
      }
    }
  }
  const durations = reviewWaits.map((wait) => wait.durationDays).filter((value): value is number => value !== null);
  const oldestDays = reviewWaits.length > 0 && durations.length === reviewWaits.length
    ? Math.max(...durations)
    : null;
  return {
    ...base,
    reviewerNames,
    reviewerUnknown,
    oldestDays,
  };
}

function deriveWorkstreams(
  overview: TeamOverviewResponse | undefined,
  derived: OverviewDerivation | null,
  tasksComplete: boolean,
  model: ProjectListModel | undefined,
): ProjectOverviewWorkstream[] {
  if (!overview) return [];
  const grouped = groupWorks(overview.works ?? [], overview.workstreams ?? []);
  const derivedById = new Map<string, DerivedTask>();
  for (const task of derived?.tasks ?? []) {
    if (task.id) derivedById.set(task.id, task);
  }
  const tasksWithWaits = new Set(derived?.waits.map((wait) => wait.task.id));

  const streamOrder: string[] = [];
  const streamTasks = new Map<string, DerivedTask[]>();
  let progress: ReturnType<typeof workProgress> | undefined;
  const approved = new Set<DerivedTask>();
  for (const stream of overview.workstreams ?? []) {
    if (!stream.id || streamTasks.has(stream.id)) continue;
    streamOrder.push(stream.id);
    streamTasks.set(stream.id, []);
  }
  for (const work of grouped.works) {
    const streamId = work.workstream_id;
    if (!streamTasks.has(streamId)) {
      streamOrder.push(streamId);
      streamTasks.set(streamId, []);
    }
    const derivedTask = derivedById.get(work.key) ?? {
      id: work.key,
      title: cleanText(work.title),
      owner: null,
      agentName: null,
      agentActive: null,
      projectId: overview.project,
      groupId: null,
      goalIds: null,
      commitments: null,
      verifiedAtUnixMs: null,
      status: 'unknown' as const,
      unknownReasons: ['overview-model-unread'],
      verification: {
        everyCriterionSupported: null,
        independentReviewApproved: null,
        integrated: null,
      },
    };
    // Keep the original status for verification, delivery and risk. Only
    // the progress bar needs to distinguish open work from an unread task.
    if (derivedTask.status === 'unknown' && derivedTask.unknownReasons.includes('verification-incomplete')) {
      progress ??= workProgress(overview.project, overview, model, tasksComplete);
      const { source, review } = progress.facts(work.key, work);
      if (rowOutcome(derivedTask.status, source, review) === 'approved') approved.add(derivedTask);
    }
    streamTasks.get(streamId)!.push(derivedTask);
  }

  return streamOrder.map((streamId) => {
    const tasks = streamTasks.get(streamId) ?? [];
    const blockedTasks = tasks.filter((task) => task.id !== null
      && (tasksWithWaits.has(task.id) || (tasksComplete && task.status === 'waiting')));
    return {
      id: streamId,
      title: grouped.titles[streamId] ?? null,
      tasks,
      counts: completionCountsForTasks(
        tasks.map((task) => ({ status: task.status, outcome: approved.has(task) ? 'approved' : null })),
        tasksComplete && derived !== null,
      ),
      blockedTasks,
    };
  });
}

function normalizeHistoricalState(raw: unknown): HistoricalWorkState {
  if (typeof raw !== 'string') return 'historical';
  const lowered = raw.trim().toLowerCase();
  if (lowered === 'archived') return 'archived';
  if (lowered === 'retired' || lowered === 'deprecated') return 'retired';
  if (lowered === 'cancelled' || lowered === 'canceled') return 'cancelled';
  return 'historical';
}

/** Extract opt-in archived/retired/cancelled works returned alongside active overview data. */
export function extractHistoricalWorks(
  overview?: TeamOverviewResponse,
  model?: ProjectListModel,
): HistoricalWorkEntry[] {
  const byId = new Map<string, HistoricalWorkEntry>();
  const addEntry = (raw: unknown) => {
    if (!raw || typeof raw !== 'object') return;
    const item = raw as Record<string, unknown>;
    const id = cleanId(
      typeof item.id === 'string'
        ? item.id
        : (typeof item.key === 'string' ? item.key : undefined),
    );
    if (!id) return;
    const rawTitle = cleanText(typeof item.title === 'string' ? item.title : null);
    const title = rawTitle && rawTitle !== id ? rawTitle : null;
    const workstreamId = cleanId(
      typeof item.workstreamId === 'string'
        ? item.workstreamId
        : (typeof item.workstream_id === 'string' ? item.workstream_id : undefined),
    );
    const state = normalizeHistoricalState(
      item.definitionState ?? item.definition_state ?? item.status ?? item.runtimeState,
    );
    const rawOwner = typeof item.ownerName === 'string'
      ? item.ownerName
      : (typeof item.owner_person === 'string' ? item.owner_person : null);
    const trimmedOwner = cleanText(rawOwner);
    const ownerName = trimmedOwner && !/^(?:[A-Z]+[-_.]\d+|[A-Z0-9]{26})$/.test(trimmedOwner)
      ? cleanName(trimmedOwner)
      : null;
    const existing = byId.get(id);
    if (!existing) {
      byId.set(id, { id, title, workstreamId, state, ownerName });
      return;
    }
    byId.set(id, {
      id,
      title: existing.title ?? title,
      workstreamId: existing.workstreamId ?? workstreamId,
      state: existing.state !== 'historical' ? existing.state : state,
      ownerName: existing.ownerName ?? ownerName,
    });
  };

  if (model && 'historicalWorks' in model && Array.isArray((model as { historicalWorks?: unknown }).historicalWorks)) {
    for (const item of (model as { historicalWorks: unknown[] }).historicalWorks) {
      addEntry(item);
    }
  }
  if (overview && 'historicalWorks' in overview && Array.isArray((overview as { historicalWorks?: unknown }).historicalWorks)) {
    for (const item of (overview as { historicalWorks: unknown[] }).historicalWorks) {
      addEntry(item);
    }
  }
  return [...byId.values()];
}

function downstreamCountsByProvider(
  model: ProjectListModel | undefined,
): Map<string, number> {
  const counts = new Map<string, Set<string>>();
  const slice = model?.input?.dependencies;
  if (!slice || slice.coverage === 'unread') return new Map();
  for (const dep of slice.items) {
    if (dep.satisfied === true) continue;
    const providerId = cleanId(dep.providerTaskId);
    const consumerId = cleanId(dep.consumerTaskId);
    if (!providerId || !consumerId) continue;
    let set = counts.get(providerId);
    if (!set) {
      set = new Set<string>();
      counts.set(providerId, set);
    }
    set.add(consumerId);
  }
  return new Map([...counts.entries()].map(([id, consumers]) => [id, consumers.size]));
}

function deriveTopRisk({
  derived,
  model,
  decisions,
  orderingIncomparable,
  titleByTaskId,
}: {
  derived: OverviewDerivation | null;
  model: ProjectListModel | undefined;
  decisions: ProjectOverviewDecisionMetric;
  orderingIncomparable: boolean;
  titleByTaskId: ReadonlyMap<string, string>;
}): ProjectTopRisk | null {
  if (!derived || orderingIncomparable) return null;
  const downstream = downstreamCountsByProvider(model);
  const taskTitle = (taskId: string | null, fallback: string | null): string | null =>
    (taskId ? titleByTaskId.get(taskId) : undefined) ?? cleanText(fallback);

  if (model?.freshness.authoritative.status === 'measured') {
    const attention = derived.tasks.flatMap((task) => {
      const reason = followUp(task.executionHealth);
      if (!task.id || !reason || task.status === 'verified') return [];
      return [{ task, reason } as const];
    });
    const urgent = attention.find(({ reason }) => reason === 'recovery') ?? attention[0];
    if (urgent) {
      return {
        kind: 'follow_up',
        taskId: urgent.task.id,
        taskTitle: taskTitle(urgent.task.id, urgent.task.title),
        followUpReason: urgent.reason,
        downstreamCount: urgent.task.id ? (downstream.get(urgent.task.id) ?? 0) : 0,
        waitDays: null,
        decision: null,
      };
    }
  }

  const returned = derived.tasks
    .filter((task) => task.status === 'returned' && task.id)
    .sort((left, right) => (downstream.get(right.id ?? '') ?? 0) - (downstream.get(left.id ?? '') ?? 0));
  if (returned[0]) {
    const task = returned[0];
    return {
      kind: 'returned',
      taskId: task.id,
      taskTitle: taskTitle(task.id, task.title),
      followUpReason: null,
      downstreamCount: task.id ? (downstream.get(task.id) ?? 0) : 0,
      waitDays: null,
      decision: null,
    };
  }

  const reviewWaits = derived.waits
    .filter((wait) => wait.kind === 'review' && wait.task.id)
    .sort((left, right) => {
      const downDiff = (downstream.get(right.task.id ?? '') ?? 0) - (downstream.get(left.task.id ?? '') ?? 0);
      if (downDiff !== 0) return downDiff;
      return (right.durationDays ?? -1) - (left.durationDays ?? -1);
    });
  if (reviewWaits[0]) {
    const wait = reviewWaits[0];
    return {
      kind: 'review',
      taskId: wait.task.id,
      taskTitle: taskTitle(wait.task.id, wait.task.title),
      followUpReason: null,
      downstreamCount: wait.task.id ? (downstream.get(wait.task.id) ?? 0) : 0,
      waitDays: wait.durationDays,
      decision: null,
    };
  }

  const stalled = derived.tasks
    .filter((task) => task.status === 'stalled' && task.id)
    .sort((left, right) => (downstream.get(right.id ?? '') ?? 0) - (downstream.get(left.id ?? '') ?? 0));
  if (stalled[0]) {
    const task = stalled[0];
    return {
      kind: 'stalled',
      taskId: task.id,
      taskTitle: taskTitle(task.id, task.title),
      followUpReason: null,
      downstreamCount: task.id ? (downstream.get(task.id) ?? 0) : 0,
      waitDays: null,
      decision: null,
    };
  }

  const otherWaits = derived.waits
    .filter((wait) => wait.kind !== 'decision' && wait.task.id)
    .sort((left, right) => {
      const downDiff = (downstream.get(right.task.id ?? '') ?? 0) - (downstream.get(left.task.id ?? '') ?? 0);
      if (downDiff !== 0) return downDiff;
      return (right.durationDays ?? -1) - (left.durationDays ?? -1);
    });
  if (otherWaits[0]) {
    const wait = otherWaits[0];
    return {
      kind: 'waiting',
      taskId: wait.task.id,
      taskTitle: taskTitle(wait.task.id, wait.task.title),
      followUpReason: null,
      downstreamCount: wait.task.id ? (downstream.get(wait.task.id) ?? 0) : 0,
      waitDays: wait.durationDays,
      decision: null,
    };
  }

  const topDecision = decisions.items[0];
  if (topDecision) {
    return {
      kind: 'decision',
      taskId: topDecision.taskId,
      taskTitle: taskTitle(topDecision.taskId, topDecision.taskTitle) ?? topDecision.question,
      followUpReason: null,
      downstreamCount: topDecision.taskId ? (downstream.get(topDecision.taskId) ?? 0) : 0,
      waitDays: topDecision.durationDays,
      decision: topDecision,
    };
  }

  return null;
}

function deriveDeliverability({
  derived,
  orderingIncomparable,
  health,
  taskCount,
  verified,
  review,
  decisions,
  topRisk,
}: {
  derived: OverviewDerivation | null;
  orderingIncomparable: boolean;
  health: ProjectHealth;
  taskCount: CountDetails<DerivedTask>;
  verified: CountDetails<DerivedTask>;
  review: ProjectOverviewReviewMetric;
  decisions: ProjectOverviewDecisionMetric;
  topRisk: ProjectTopRisk | null;
}): ProjectDeliverability {
  const totalCount = taskCount.count;
  const verifiedCount = verified.count;
  const personalBaselineVerifiedCount = verified.items.filter((task) => task.verification.personalBaseline === true).length;
  if (!derived || orderingIncomparable || totalCount === null || verifiedCount === null || totalCount === 0) {
    return { status: 'unknown', verifiedCount, totalCount, personalBaselineVerifiedCount };
  }
  const hasBlocker = topRisk !== null
    || health === 'off'
    || health === 'risk'
    || (review.count !== null && review.count > 0)
    || (decisions.count !== null && decisions.count > 0);
  if (hasBlocker) {
    return { status: 'blocked', verifiedCount, totalCount, personalBaselineVerifiedCount };
  }
  if (verifiedCount >= totalCount) {
    return { status: 'ready', verifiedCount, totalCount, personalBaselineVerifiedCount };
  }
  return { status: 'in_progress', verifiedCount, totalCount, personalBaselineVerifiedCount };
}

const PLANE_KEYS = ['report_received', 'authoritative', 'page_read'] as const;

/** Merge the existing overview and overview-model freshness planes without inventing measurements. */
export function mergeProjectFreshness(
  overviewFreshness: TeamFreshness | undefined,
  modelFreshness: TeamFreshness | undefined,
): TeamFreshness | undefined {
  const sources = [overviewFreshness, modelFreshness].filter((item): item is TeamFreshness => Boolean(item));
  if (sources.length === 0) return undefined;
  if (sources.length === 1) return sources[0];
  const plane = (key: (typeof PLANE_KEYS)[number]): PlaneFreshness => {
    const planes = sources.map((source) => source[key]);
    const status = planes.some((entry) => entry?.status === 'failed') ? 'failed'
      : planes.some((entry) => entry?.status === 'stale') ? 'stale'
        : planes.some((entry) => entry?.status === 'measured') ? 'measured'
          : 'not_measured';
    const times = planes
      .map((entry) => entry?.at_unix_ms)
      .filter((value): value is number => typeof value === 'number' && Number.isFinite(value));
    return { status, ...(times.length > 0 ? { at_unix_ms: Math.max(...times) } : {}) };
  };
  return {
    report_received: plane('report_received'),
    authoritative: plane('authoritative'),
    page_read: plane('page_read'),
  };
}

/** Shared by the overview and work plan so an optional permission gap
 * is visible without turning confirmed task facts into a read failure. */
export function projectModelCoverage(model: ProjectListModel | undefined, derived: OverviewDerivation | null) {
  const modelPartialParts: OverviewPart[] = [];
  const modelUnreadParts: OverviewPart[] = [];
  const modelRestrictedParts: OverviewPart[] = [];
  if (!model) return { modelPartialParts, modelUnreadParts, modelRestrictedParts };
  for (const part of OVERVIEW_PARTS) {
    if (part === 'approvals') continue;
    const slice = model.input[part];
    const detail = model.coverage?.[part];
    if ((part === 'members' || part === 'activity')
      && (detail?.reason === 'permission-restricted'
        || (slice?.coverage !== 'complete' && slice?.reason === 'permission-restricted'))) {
      modelRestrictedParts.push(part);
    } else if (detail?.status === 'unread' || slice?.coverage === 'unread') {
      modelUnreadParts.push(part);
    } else if (detail?.status === 'partial' || slice?.coverage === 'partial') {
      // Bounded history only affects status when a task needs older activity.
      if (part === 'activity' && slice?.coverage === 'partial' && slice.reason === 'truncated'
        && !derived?.tasks.some((task) => task.unknownReasons.includes('activity-incomplete'))) continue;
      modelPartialParts.push(part);
    }
  }
  return { modelPartialParts, modelUnreadParts, modelRestrictedParts };
}

/**
 * Derive the complete Project Overview view model from already-read responses.
 * Pure, deterministic, no wall-clock reads: every count shares the exact array rendered by its detail view.
 */
export function deriveProjectOverview({
  projectKey,
  projectEntry,
  overview,
  model,
  timeZone = 'UTC',
  referenceUnixMs,
}: {
  projectKey: string;
  projectEntry?: ProjectListEntry;
  overview?: TeamOverviewResponse;
  model?: ProjectListModel;
  timeZone?: string;
  referenceUnixMs?: number | null;
}): ProjectOverviewModel {
  const entry: ProjectListEntry = projectEntry ?? { key: projectKey };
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

  const members = usableModel?.input.members.coverage === 'unread' ? [] : (usableModel?.input.members.items ?? []);
  const tasksById = new Map<string, DerivedTask>();
  for (const task of derived?.tasks ?? []) {
    if (task.id) tasksById.set(task.id, task);
  }

  const listItem = deriveProjectListItem(entry, usableModel, timeZone, nowUnixMs);
  const health: ProjectHealth = orderingIncomparable ? 'unknown' : listItem.health;

  const leadId = cleanId(entry.leadPersonId);
  const leadName = listItem.leadName ?? resolveMemberName(members, leadId);
  const groupName = listItem.groupName;

  const tasksComplete = Boolean(derived && usableModel?.input.tasks.coverage === 'complete' && !orderingIncomparable);
  const taskCount: CountDetails<DerivedTask> = derived && !orderingIncomparable
    ? derived.taskCounts.all
    : unknownDetails<DerivedTask>('tasks', orderingIncomparable ? 'ordering-incomparable' : 'tasks-unread', derived?.tasks ?? []);

  const verified: CountDetails<DerivedTask> = derived && !orderingIncomparable
    ? derived.taskCounts.byStatus.verified
    : unknownDetails<DerivedTask>('tasks', orderingIncomparable ? 'ordering-incomparable' : 'tasks-unread', derived?.taskCounts.byStatus.verified.items ?? []);

  const claimed: CountDetails<DerivedTask> = derived && !orderingIncomparable
    ? derived.taskCounts.byStatus.claimed
    : unknownDetails<DerivedTask>('tasks', orderingIncomparable ? 'ordering-incomparable' : 'tasks-unread', derived?.taskCounts.byStatus.claimed.items ?? []);

  const review = orderingIncomparable
    ? {
      ...deriveReviewMetric(derived),
      count: null,
      unknownItems: [{ part: 'reviewRounds' as const, reason: 'ordering-incomparable' }],
    }
    : deriveReviewMetric(derived);

  const decisionsRaw = deriveDecisionsMetric(usableModel?.input.decisions, tasksById, members, nowUnixMs);
  const decisions: ProjectOverviewDecisionMetric = orderingIncomparable
    ? {
      ...decisionsRaw,
      count: null,
      unknownItems: [{ part: 'decisions', reason: 'ordering-incomparable' }],
    }
    : decisionsRaw;

  const overviewScopeFailed = incompleteWorkScope(overview);
  const workstreams = deriveWorkstreams(
    overview?.project === projectKey ? overview : undefined, derived, tasksComplete && !overviewScopeFailed, usableModel,
  );
  const workstreamCount = !overview || overviewScopeFailed ? null : workstreams.length;

  // Recent period updates (up to 3, sorted newest first).
  const rawUpdates = usableModel?.periodUpdates;
  let recentUpdates: ProjectOverviewModel['recentUpdates'];
  if (!usableModel || rawUpdates === undefined) {
    recentUpdates = { items: [], total: null, coverage: usableModel ? 'absent' : 'unread' };
  } else if (rawUpdates.coverage === 'unread') {
    recentUpdates = { items: [], total: null, coverage: 'unread' };
  } else {
    const sorted = sortUpdatesDescending(rawUpdates.items, nowUnixMs)
      .map((item) => normalizeUpdate(item, members, nowUnixMs));
    recentUpdates = {
      items: sorted.slice(0, RECENT_UPDATE_LIMIT),
      total: rawUpdates.coverage === 'complete' ? sorted.length : null,
      coverage: rawUpdates.coverage,
    };
  }

  const currentUpdate = listItem.updateId
    ? rawUpdates?.items?.find((update) => update.id === listItem.updateId)
    : undefined;
  const latestUpdate = currentUpdate
    ? normalizeUpdate(currentUpdate, members, nowUnixMs)
    : recentUpdates.items[0] ?? null;
  let verdictKind: ProjectOverviewVerdict['kind'];
  if (orderingIncomparable || listItem.summary.kind === 'unknown') {
    verdictKind = 'unknown';
  } else if (listItem.summary.kind === 'update' && latestUpdate) {
    verdictKind = 'update';
  } else if (listItem.summary.kind === 'last-update') {
    verdictKind = 'stale-update';
  } else {
    verdictKind = 'facts';
  }

  const verdict: ProjectOverviewVerdict = {
    kind: verdictKind,
    health,
    latestUpdate,
    daysSinceLastUpdate: listItem.summary.kind === 'last-update' ? listItem.summary.days : null,
    factCounts: {
      total: taskCount.count,
      verified: verified.count,
      review: review.count,
      decisions: decisions.count,
    },
  };

  const coverage = projectModelCoverage(usableModel, derived);

  const hasUnknownFacts = orderingIncomparable
    || health === 'unknown'
    || verified.count === null
    || claimed.count === null
    || review.count === null
    || decisions.count === null
    || workstreams.some((stream) => stream.counts === null)
    || (usableModel?.freshness.authoritative.status === 'not_measured' && coverage.modelRestrictedParts.length === 0);

  const historicalWorks = extractHistoricalWorks(overview, usableModel);
  const titleByTaskId = new Map<string, string>();
  for (const work of overview?.works ?? []) {
    const title = cleanText(work.title);
    if (work.key && title && title !== work.key) titleByTaskId.set(work.key, title);
  }
  const topRisk = deriveTopRisk({
    derived,
    model: usableModel,
    decisions,
    orderingIncomparable,
    titleByTaskId,
  });
  const deliverability = deriveDeliverability({
    derived,
    orderingIncomparable,
    health,
    taskCount,
    verified,
    review,
    decisions,
    topRisk,
  });

  return {
    health,
    lead: { id: leadId, name: leadName },
    groupName,
    taskCount,
    workstreamCount,
    verdict,
    deliverability,
    topRisk,
    historicalWorks,
    feedbackTasks: userFeedbackTasks(usableModel, overview, tasksById),
    kpis: { verified, claimed, review, decisions },
    workstreams,
    recentUpdates,
    coverage: {
      ...coverage,
      orderingIncomparable,
      hasUnknownFacts,
    },
    derived,
  };
}
