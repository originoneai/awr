import { deriveOverview, OVERVIEW_PARTS } from '../core/overview';
import type { DerivedTask, DerivedWait, OverviewInput, OverviewPart, OverviewTask, PersonRef } from '../core/overview';
import { taskPath } from './task-path';
import type { PlaneFreshness, TeamFreshness, TeamOverviewModelResponse } from './types';

export type InboxKind = 'decision' | 'answer' | 'review' | 'assignment' | 'plan-approval' | 'lesson';
export type InboxBasisTone = 'ok' | 'bad' | 'info';

/** A basis fact the page words through the vocabulary; never a raw record. */
export type InboxBasisFact =
  | { fact: 'task'; title: string }
  | { fact: 'reportAge'; atUnixMs: number; stale: boolean }
  | { fact: 'noReport' }
  | { fact: 'independentStart' }
  | { fact: 'blockedByDependencies'; count: number };

export interface InboxBasisItem {
  tone: InboxBasisTone;
  fact: InboxBasisFact;
}

export interface InboxEntry {
  key: string;
  kind: InboxKind;
  /** True when this entry waits for the viewer; only those enter the queue. */
  mine: boolean;
  /** Untrusted display text from the records. */
  title: string | null;
  /** A recorded focus description, when the composed read supplies one; the page otherwise uses its template. */
  description: string | null;
  projectName: string | null;
  projectKey: string;
  taskName: string | null;
  taskId: string | null;
  /** Authoritative source record ID (decision_id, handoff_id, candidate_id, lesson_id) when known. */
  sourceId?: string | null;
  executionAgentName: string | null;
  /** The decision question, for the answer and decision kinds. */
  question: string | null;
  /** The impact the decision record itself states, when it states one. */
  impactText: string | null;
  /** How many tasks sit behind the waiting task; null is unknown, never zero-coerced. */
  impactBehindCount: number | null;
  /** Whole elapsed days on the derivation clock; retained for the existing queue ordering only. */
  durationDays: number | null;
  sinceUnixMs: number | null;
  /** Date.now() plus this offset is the entry's explicit derivation clock, not the reply's read time. */
  clockOffsetUnixMs: number;
  /** The member this entry is waiting for. */
  recipient: PersonRef;
  /** Who dispatched the assignment; null for the other kinds. */
  fromPerson: PersonRef | null;
  /** Owner of the task a decision waits on; used to tell an answer from a decision. */
  taskOwner: PersonRef | null;
  basis: InboxBasisItem[];
  /** The derived decision or review, when present. */
  wait: DerivedWait | null;
}

export interface InboxProjectRef {
  key: string;
  title: string | null;
}

export interface InboxModel {
  viewer: PersonRef | null;
  /** The viewer's pending entries, longest wait first; unknown ages last. */
  entries: InboxEntry[];
  /** Every pending entry in the composed planes, including other members'. */
  allEntries: InboxEntry[];
  /** Confirmed count of the viewer's entries; null when no read established a basis. */
  count: number | null;
  /** True when parts of the pending planes stayed unread; the count is a lower bound. */
  partial: boolean;
  /** Whole project reads that failed; those projects' pending items are unknown. */
  failedReads: number;
  /** True when the read model does not say which member is viewing. */
  viewerUnknown: boolean;
}

/** Reads the models that produced a usable overview input. */
export function inboxUsableModels(models: readonly TeamOverviewModelResponse[]): TeamOverviewModelResponse[] {
  // An incomparable ordering means the reply could not confirm its own currency.
  return models.filter((model) => model?.ok === true && model.ordering !== 'incomparable');
}

/**
 * A reply counts as a usable inbox source only when it carries the whole composed
 * plane: every part slice and the derivation options. The derivation is strict; an
 * envelope that fails this check is a failed read, never an application error.
 */
export function isUsableInboxModel(value: unknown): value is TeamOverviewModelResponse {
  if (value == null || typeof value !== 'object') return false;
  const model = value as Partial<TeamOverviewModelResponse>;
  if (model.ok !== true || model.ordering === 'incomparable') return false;
  const input = model.input as Partial<Record<OverviewPart, unknown>> & { options?: unknown } | undefined;
  if (input == null || typeof input !== 'object') return false;
  for (const part of OVERVIEW_PARTS) {
    const slice = input[part] as { coverage?: unknown; items?: unknown } | undefined;
    if (slice == null || typeof slice !== 'object') return false;
    if (slice.coverage === 'unread') continue;
    if (slice.coverage !== 'complete' && slice.coverage !== 'partial') return false;
    if (!Array.isArray(slice.items) || slice.items.some((item) => item == null || typeof item !== 'object')) return false;
  }
  const options = input.options as { nowUnixMs?: unknown; stalledAfterDays?: unknown } | undefined;
  return options != null && typeof options === 'object'
    && typeof options.nowUnixMs === 'number' && Number.isFinite(options.nowUnixMs) && (options.nowUnixMs as number) >= 0
    && typeof options.stalledAfterDays === 'number' && Number.isFinite(options.stalledAfterDays) && (options.stalledAfterDays as number) >= 0;
}

function validId(value: unknown): string | null {
  return typeof value === 'string' && value.trim().length > 0 ? value : null;
}

function personNamed(members: readonly { personId?: string | null; displayName?: string | null }[], personId: string): PersonRef {
  const member = members.find((candidate) => candidate.personId === personId);
  const displayName = member && typeof member.displayName === 'string' && member.displayName.trim() !== ''
    ? member.displayName : null;
  return { id: personId, displayName };
}

/**
 * Waits come first, longest wait first. A lesson confirmation is not a wait: its date is when the
 * session recorded the candidate, so it follows every wait whatever its age (the lead sentence's
 * "oldest wait" excludes it for the same reason). Unknown ages sort last within each group.
 */
function compareEntries(left: InboxEntry, right: InboxEntry): number {
  const leftIsConfirmation = left.kind === 'lesson';
  if (leftIsConfirmation !== (right.kind === 'lesson')) return leftIsConfirmation ? 1 : -1;
  const leftAge = left.durationDays;
  const rightAge = right.durationDays;
  if (leftAge == null && rightAge == null) return left.key.localeCompare(right.key);
  if (leftAge == null) return 1;
  if (rightAge == null) return -1;
  if (rightAge !== leftAge) return rightAge - leftAge;
  return left.key.localeCompare(right.key);
}

const DAY_MS = 86_400_000;

function calendarDayNumber(unixMs: number, timeZone: string): number | null {
  try {
    const parts = new Intl.DateTimeFormat('en-US', {
      year: 'numeric', month: 'numeric', day: 'numeric', timeZone,
    }).formatToParts(new Date(unixMs));
    const values = Object.fromEntries(parts.map((part) => [part.type, part.value]));
    const year = Number(values.year);
    const month = Number(values.month);
    const day = Number(values.day);
    if (!Number.isInteger(year) || !Number.isInteger(month) || !Number.isInteger(day)) return null;
    return Date.UTC(year, month - 1, day) / DAY_MS;
  } catch {
    return null;
  }
}

/** Calendar-date distance in the viewer's zone: Nov 17 to Nov 19 is two days even when only 47 hours elapsed. */
export function inboxCalendarDays(
  atUnixMs: number | null | undefined,
  nowUnixMs: number,
  timeZone: string,
): number | null {
  if (typeof atUnixMs !== 'number' || !Number.isFinite(atUnixMs) || atUnixMs < 0
    || !Number.isFinite(nowUnixMs) || atUnixMs > nowUnixMs) return null;
  const atDay = calendarDayNumber(atUnixMs, timeZone);
  const nowDay = calendarDayNumber(nowUnixMs, timeZone);
  return atDay == null || nowDay == null ? null : nowDay - atDay;
}

function reportBasis(task: OverviewTask | undefined, agentName: string | null, stalledAfterDays: number, nowUnixMs: number): InboxBasisItem[] {
  if (agentName == null) return [];
  const reportedAt = task?.report?.reportedAtUnixMs;
  if (typeof reportedAt !== 'number' || !Number.isFinite(reportedAt) || reportedAt < 0 || reportedAt > nowUnixMs) {
    return [{ tone: 'bad', fact: { fact: 'noReport' } }];
  }
  // Staleness remains an elapsed-time decision; only the human-facing age uses calendar dates.
  const stale = nowUnixMs - reportedAt >= stalledAfterDays * DAY_MS;
  return [{ tone: stale ? 'bad' : 'info', fact: { fact: 'reportAge', atUnixMs: reportedAt, stale } }];
}

interface ProjectEntries {
  entries: InboxEntry[];
  /** Any pending plane (or a pending attribution) stayed unread or partial. */
  pendingPlanesIncomplete: boolean;
  /** Every pending plane is unread: the project established no basis at all. */
  pendingPlanesAllUnread: boolean;
}

function projectEntries(model: TeamOverviewModelResponse, projectName: string | null): ProjectEntries {
  const input = model.input;
  const derived = deriveOverview(input);
  const clockOffsetUnixMs = Number.isFinite(model.read_at_unix_ms)
    ? input.options.nowUnixMs - model.read_at_unix_ms : 0;
  const projectKey = validId(model.project) ?? '';
  const viewer = input.options.views?.me;
  const viewerPersonId = validId(viewer?.personId);
  if (!projectKey || !viewerPersonId || viewer?.projectId !== projectKey) {
    return { entries: [], pendingPlanesIncomplete: true, pendingPlanesAllUnread: true };
  }
  const members = input.members.coverage === 'unread' ? [] : input.members.items;
  const tasksById = new Map<string, DerivedTask>();
  for (const task of derived.tasks) {
    if (task.id != null && !tasksById.has(task.id)) tasksById.set(task.id, task);
  }
  const inputTaskById = new Map<string, OverviewTask>();
  const entries: InboxEntry[] = [];
  let attributionGap = false;
  if (input.tasks.coverage !== 'unread') {
    for (const task of input.tasks.items) {
      const id = validId(task?.id);
      if (!id || task.projectId !== projectKey || inputTaskById.has(id)) {
        if (id) tasksById.delete(id);
        attributionGap = true;
        continue;
      }
      inputTaskById.set(id, task);
      if ((task.definitionState && task.definitionState !== 'enabled')
        || ['completed', 'cancelled', 'canceled', 'archived', 'retired'].includes(task.runtimeState ?? '')
        || tasksById.get(id)?.status === 'verified') tasksById.delete(id);
    }
  }

  // Keep only explicit recipients. A review queue without a named reviewer cannot be assigned here.
  for (const wait of derived.waits) {
    if (wait.kind !== 'decision' && wait.kind !== 'review') continue;
    if (!wait.task.id || !tasksById.has(wait.task.id)) continue;
    if (validId(wait.sourceId) == null || wait.waitingOnUnknown || wait.waitingOn.length === 0) {
      attributionGap = true;
      continue;
    }
    for (const responder of wait.waitingOn) {
      const responderId = validId(responder.id);
      if (responderId == null) continue;
      const task = wait.task;
      const taskId = task.id;
      const kind: InboxKind = wait.kind === 'review' ? 'review'
        : task.owner?.id === responderId ? 'answer' : 'decision';
      const inputTask = taskId == null ? undefined : inputTaskById.get(taskId);
      const agentName = task.agentName;
      const basis: InboxBasisItem[] = kind === 'review' || taskId == null || task.title == null ? [] : [{ tone: 'info', fact: { fact: 'task', title: task.title } }];
      basis.push(...reportBasis(inputTask, agentName, input.options.stalledAfterDays, input.options.nowUnixMs));
      const record = wait.kind === 'decision' ? decisionRecord(input, wait) : undefined;
      entries.push({
        key: `${kind}:${wait.sourceId}:${responderId}`,
        kind,
        mine: responderId === viewerPersonId,
        title: wait.kind === 'review' ? task.title : wait.what,
        description: decisionDescription(record),
        projectName,
        projectKey,
        taskName: task.title,
        taskId,
        sourceId: wait.sourceId ?? null,
        executionAgentName: agentName,
        question: wait.what,
        impactText: decisionImpact(record),
        impactBehindCount: wait.behind.count,
        durationDays: wait.durationDays,
        sinceUnixMs: wait.startedAtUnixMs,
        clockOffsetUnixMs,
        recipient: personNamed(members, responderId),
        fromPerson: null,
        taskOwner: task.owner,
        basis,
        wait,
      });
    }
  }

  // Work assigned to a member and not yet accepted.
  if (input.handoffs.coverage !== 'unread') {
    for (const handoff of input.handoffs.items) {
      if (handoff?.pending === false) continue;
      if (handoff?.pending !== true || validId(handoff.id) == null || validId(handoff.toPersonId) == null) {
        attributionGap = true;
        continue;
      }
      const recipientId = validId(handoff.toPersonId)!;
      const taskId = validId(handoff.taskId);
      const task = taskId == null ? null : tasksById.get(taskId) ?? null;
      if (!task) {
        attributionGap = true;
        continue;
      }
      const basis: InboxBasisItem[] = [];
      if (input.dependencies.coverage === 'complete') {
        const dependencies = input.dependencies.items.filter((item) => item.consumerTaskId === taskId);
        const blocked = dependencies.filter((item) => item.satisfied === false).length;
        if (blocked > 0) basis.push({ tone: 'bad', fact: { fact: 'blockedByDependencies', count: blocked } });
        else if (dependencies.every((item) => item.satisfied === true)) {
          basis.push({ tone: 'ok', fact: { fact: 'independentStart' } });
        }
      }
      const fromId = validId(handoff.fromPersonId);
      entries.push({
        key: `assignment:${handoff.id}:${recipientId}`,
        kind: 'assignment',
        mine: recipientId === viewerPersonId,
        title: task?.title ?? null,
        description: null,
        projectName,
        projectKey,
        taskName: task?.title ?? null,
        taskId,
        sourceId: validId(handoff.id),
        executionAgentName: task?.agentName ?? null,
        question: null,
        impactText: null,
        impactBehindCount: null,
        durationDays: wholeDays(handoff.updatedAtUnixMs, input.options.nowUnixMs),
        sinceUnixMs: handoff.updatedAtUnixMs ?? null,
        clockOffsetUnixMs,
        recipient: personNamed(members, recipientId),
        fromPerson: fromId == null ? null : personNamed(members, fromId),
        taskOwner: task?.owner ?? null,
        basis,
        wait: null,
      });
    }
  }

  // Plan breakdowns awaiting approval and candidate lessons awaiting confirmation.
  if (input.approvals.coverage !== 'unread') {
    for (const approval of input.approvals.items) {
      // Some responses repeat organization-wide rows. Only the owning project can establish visibility.
      if (approval?.projectId != null && approval.projectId !== projectKey) continue;
      if (validId(approval?.id) == null || !approval.projectId || (approval.kind !== 'plan-approval' && approval.kind !== 'lesson-confirmation')) {
        attributionGap = true;
        continue;
      }
      const recipientId = validId(approval.recipientPersonId);
      if (recipientId == null) {
        attributionGap = true;
        continue;
      }
      const kind: InboxKind = approval.kind === 'lesson-confirmation' ? 'lesson' : 'plan-approval';
      const title = typeof approval.title === 'string' && approval.title.trim() !== '' ? approval.title : null;
      entries.push({
        key: `${kind}:${approval.id}:${recipientId}`,
        kind,
        mine: recipientId === viewerPersonId,
        title,
        description: null,
        projectName,
        projectKey,
        taskName: title,
        taskId: null,
        sourceId: validId(approval.id),
        executionAgentName: null,
        question: null,
        impactText: null,
        impactBehindCount: null,
        durationDays: wholeDays(approval.sinceUnixMs, input.options.nowUnixMs),
        sinceUnixMs: approval.sinceUnixMs ?? null,
        clockOffsetUnixMs,
        recipient: personNamed(members, recipientId),
        fromPerson: null,
        taskOwner: null,
        basis: [],
        wait: null,
      });
    }
  }

  const planes = [input.decisions.coverage, input.reviewRounds.coverage, input.handoffs.coverage, input.approvals.coverage];
  return {
    entries,
    pendingPlanesIncomplete: attributionGap || input.tasks.coverage !== 'complete' || planes.some((coverage) => coverage !== 'complete'),
    pendingPlanesAllUnread: planes.every((coverage) => coverage === 'unread'),
  };
}

type InboxDecisionRecord = NonNullable<OverviewInput['decisions']['items']>[number];

function decisionRecord(input: OverviewInput, wait: DerivedWait): InboxDecisionRecord | undefined {
  if (input.decisions.coverage === 'unread') return undefined;
  return input.decisions.items.find((item) => item.id === wait.sourceId && item.taskId === wait.task.id
    && item.current === true && item.state === 'open');
}

function decisionImpact(record: InboxDecisionRecord | undefined): string | null {
  const impact = record?.impact;
  return typeof impact === 'string' && impact.trim() !== '' ? impact : null;
}

function decisionDescription(record: InboxDecisionRecord | undefined): string | null {
  // The canonical read carries this recorded focus text next to the short question. It is
  // deliberately optional: live replies without it keep the page's deterministic template.
  const description = (record as (InboxDecisionRecord & { description?: unknown }) | undefined)?.description;
  return typeof description === 'string' && description.trim() !== '' ? description : null;
}

function wholeDays(sinceUnixMs: number | null | undefined, nowUnixMs: number): number | null {
  if (typeof sinceUnixMs !== 'number' || !Number.isFinite(sinceUnixMs) || sinceUnixMs < 0 || sinceUnixMs > nowUnixMs) return null;
  return Math.floor((nowUnixMs - sinceUnixMs) / 86_400_000);
}

export function buildInboxModel({
  models,
  projects,
  failedReads = 0,
}: {
  models: readonly TeamOverviewModelResponse[];
  projects: readonly InboxProjectRef[];
  failedReads?: number;
}): InboxModel {
  const usable = inboxUsableModels(models);
  const projectTitle = new Map(projects.map((project) => [project.key, project.title]));
  const perProject = usable.map((model) => projectEntries(model, projectTitle.get(model.project) ?? null));

  const viewerPersonId = validId(usable.find((model) => model.input.options.views?.me?.projectId === model.project
    && validId(model.input.options.views?.me?.personId) != null)
    ?.input.options.views?.me?.personId);
  const viewerMembers = usable.flatMap((model) => (model.input.members.coverage === 'unread'
    || model.input.options.views?.me?.personId !== viewerPersonId ? [] : model.input.members.items));

  // Conflicting records for one address cannot be disambiguated by array order.
  const byKey = new Map<string, InboxEntry | null>();
  for (const { entries } of perProject) {
    for (const entry of entries) {
      const address = JSON.stringify([entry.projectKey, entry.key]);
      byKey.set(address, byKey.has(address) ? null : entry);
    }
  }
  const allEntries = [...byKey.values()].filter((entry) => entry !== null).sort(compareEntries);
  const entries = viewerPersonId == null ? [] : allEntries.filter((entry) => entry.mine);

  const basisKnown = perProject.some((project) => !project.pendingPlanesAllUnread);
  const partial = failedReads > 0 || usable.length < models.length || allEntries.length !== byKey.size
    || usable.some((model) => !validId(model.input.options.views?.me?.personId))
    || perProject.some((project) => project.pendingPlanesIncomplete);
  const count = viewerPersonId == null || !basisKnown || (partial && entries.length === 0) ? null : entries.length;

  return {
    viewer: viewerPersonId == null ? null : personNamed(viewerMembers, viewerPersonId),
    entries,
    allEntries,
    count,
    partial,
    failedReads,
    viewerUnknown: viewerPersonId == null,
  };
}

/** The shared shell-and-page label: known counts render, unknown stays unread, partial counts carry "+". */
export function inboxPendingLabel(model: InboxModel): string | null {
  if (model.count == null) return null;
  if (model.count === 0) return '0';
  return `${model.count}${model.partial ? '+' : ''}`;
}

/** The two historical links carry either the full entry key or the source ID. Never parse composite IDs. */
export function resolveInboxSelection(model: InboxModel, requested: URLSearchParams | string | null): InboxEntry | null {
  if (requested == null || model.viewerUnknown) return null;
  const params = typeof requested === 'string' ? new URLSearchParams({ detail: requested }) : requested;
  if (['detail', 'item', 'scope', 'kind'].some((key) => params.getAll(key).length > 1)) return null;
  const detail = params.get('detail');
  const item = params.get('item');
  const project = params.get('scope');
  const kind = params.get('kind');
  if ((detail != null) === (item != null) || !validId(detail ?? item)) return null;
  // An unscoped link could also match a project we could not read.
  if (project == null && model.failedReads > 0) return null;
  const matches = model.allEntries.filter((entry) => {
    if (project != null && project !== entry.projectKey) return false;
    const sourceKind = entry.kind === 'answer' ? 'decision' : entry.kind === 'assignment' ? 'handoff'
      : entry.kind === 'lesson' ? 'lesson-confirmation' : entry.kind;
    if (kind != null && kind !== sourceKind) return false;
    return detail != null ? entry.key === detail : entry.mine && entry.sourceId === item;
  });
  return matches.length === 1 ? matches[0] : null;
}

export function inboxTaskPath(workId: string, project: string, roundId?: string | null): string {
  const path = taskPath(project, workId);
  return roundId ? `${path}&round=${encodeURIComponent(roundId)}` : path;
}

const FRESHNESS_SEVERITY = { measured: 0, stale: 1, not_measured: 2, failed: 3 } as const;

function planeState(value: unknown): keyof typeof FRESHNESS_SEVERITY {
  return (Object.keys(FRESHNESS_SEVERITY) as Array<keyof typeof FRESHNESS_SEVERITY>).includes(value as keyof typeof FRESHNESS_SEVERITY)
    ? value as keyof typeof FRESHNESS_SEVERITY
    : 'not_measured';
}

/** One freshness word for the whole composed read: the worst plane across projects. */
export function aggregateInboxFreshness(models: readonly TeamOverviewModelResponse[]): TeamFreshness | undefined {
  if (models.length === 0) return undefined;
  const planes = ['report_received', 'authoritative', 'page_read'] as const;
  const aggregate = {} as TeamFreshness;
  for (const plane of planes) {
    let worst: keyof typeof FRESHNESS_SEVERITY = 'measured';
    let at: number | null = null;
    for (const model of models) {
      const value = model.freshness?.[plane];
      const status = planeState(value?.status);
      if (FRESHNESS_SEVERITY[status] > FRESHNESS_SEVERITY[worst]) worst = status;
      const time = value?.at_unix_ms;
      if ((status === 'measured' || status === 'stale') && typeof time === 'number' && Number.isFinite(time)) {
        at = at == null ? time : Math.max(at, time);
      }
    }
    const plane_value: PlaneFreshness = { status: worst };
    if (at != null) plane_value.at_unix_ms = at;
    aggregate[plane] = plane_value;
  }
  return aggregate;
}
