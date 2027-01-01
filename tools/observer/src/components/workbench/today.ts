import { deriveOverview, type DerivedTask, type OverviewTask, type PersonPendingItem, type WaitKind } from '../../core/overview';
import { followUp, historicalState } from '../../core/overview/execution';
import type { TeamOverviewModelResponse, WorkNextItem } from '../../lib/types';
import type { WorkSuggestions } from './today-queries';

export const SECTIONS = ['decide', 'continue', 'waiting'] as const;
export type Section = (typeof SECTIONS)[number];
export type TopPriorityReason = 'urgent_decision' | 'recovery' | 'resume' | 'returned';

export interface TodayTopPriority {
  item: TodayItem;
  section: Section;
  reason: TopPriorityReason;
}
type PendingKind = 'decision' | 'review' | 'handoff' | 'plan-approval' | 'lesson-confirmation';
type NextStep = 'resume' | 'assigned' | 'available' | 'active' | 'revise' | 'recovery'
  | 'admission' | 'context' | 'blocked' | 'handover' | 'external' | 'submitted';

export interface Question {
  kind: PendingKind;
  source: string | null;
  text?: string | null;
  impact?: string | null;
  since?: number | null;
}

export interface Missing {
  key: string;
  kind: WaitKind;
  what?: string | null;
  since?: number | null;
  providerTitle?: string | null;
  suppliers: (string | null)[];
}

export interface TodayItem {
  key: string;
  project: string;
  projectName: string;
  taskId: string | null;
  title?: string | null;
  owner?: string | null;
  questions: Question[];
  missing: Missing[];
  next: NextStep | null;
  attention?: ReturnType<typeof followUp> | 'reassessment_required' | 'repeated_return' | 'dependency_ready' | 'review_opened' | 'review_returned';
  nextAction?: string | null;
  reportedAt?: number | null;
  savedAt?: number | null;
  clockOffset: number;
}

export interface TodayProject {
  name: string;
  read: TeamOverviewModelResponse;
  suggestions?: WorkSuggestions;
}

function inactive(task: OverviewTask | undefined) {
  return !task || !!task.definitionState && task.definitionState !== 'enabled'
    || task.runtimeState === 'completed' || historicalState(task.runtimeState);
}

function nextStep(task: DerivedTask, raw: OverviewTask, hint: WorkNextItem | undefined, viewer: string): NextStep | null {
  const mine = task.owner?.id === viewer;
  if (hint) {
    const role = hint.responsibility;
    const relation = role?.relation;
    if (!relation || role.member_person_id !== viewer
      || (hint.definition_state && hint.definition_state !== 'enabled')
      || relation === 'assigned_to_other' || relation === 'owned_by_other') return null;
    const matchesClient = role.coordination_allowed_advisory === true && role.current_executor_matches_client === true;
    const canResume = matchesClient && hint.dependency_blocked === false && (hint.navigation === 'prepare' || hint.navigation === 'resume');
    if (relation === 'executing_for_other') {
      // An execution handoff leaves ownership with the original person.
      if (!matchesClient || role.pending !== null || !task.owner?.id || mine || task.owner.id !== role.owner
        || role.current_executor?.person_id !== viewer
        || !raw.workstreamId || raw.workstreamId !== hint.workstream_id) return null;
      switch (hint.suggested_action) {
        case 'resume': return canResume ? 'resume' : null;
        case 'recovery_required': return hint.navigation === 'recovery_required' ? 'recovery' : null;
        case 'waiting_dependency': return hint.navigation === 'waiting_dependency' ? 'blocked' : null;
        case 'waiting_external': return hint.navigation === 'waiting_external' ? 'external' : null;
        case 'waiting_context': return hint.navigation === 'prepare' ? 'context' : null;
        case 'waiting_admission': return hint.navigation === 'prepare' ? 'admission' : null;
        default: return null;
      }
    }
    if (task.owner && !mine) return null;
    const assigned = relation === 'assigned_to_me' || relation === 'owned_by_me';
    if (hint.suggested_action === 'recovery_required' && (mine || assigned)) return 'recovery';
    if (hint.suggested_action === 'handoff_required' && mine) return 'handover';
    if (hint.suggested_action === 'waiting_context' && (mine || assigned)) return 'context';
    if (hint.suggested_action === 'waiting_admission' && (mine || assigned)) return 'admission';
    if (hint.suggested_action === 'waiting_external' && (mine || assigned)) return 'external';
    if (hint.dependency_blocked || hint.suggested_action === 'waiting_dependency') return mine || assigned ? 'blocked' : null;
    if (!canResume) return null;
    if (hint.suggested_action === 'resume' && (relation === 'owned_by_me'
      || relation === 'pool' && hint.navigation === 'resume')) return 'resume';
    if (hint.navigation !== 'prepare' || hint.state === 'claimed') return null;
    if (hint.suggested_action === 'accept_assignment' && relation === 'assigned_to_me') return 'assigned';
    if (hint.suggested_action === 'try_claim' && relation === 'pool' && !task.owner && !role.owner
      && task.agentActive !== true) return 'available';
    return null;
  }
  // Older responses can establish progress or a return for revision, never an open assignment.
  if (!mine) return null;
  if (task.status === 'returned') return 'revise';
  if (raw.report?.completed || raw.phase === 'delivered') return 'submitted';
  if (raw.runtimeState === 'blocked') return 'blocked';
  return task.status === 'running' ? 'active' : null;
}

export function todaySection(item: TodayItem): Section {
  if (item.questions.some((question) => question.kind !== 'handoff' || item.next !== 'assigned')) return 'decide';
  if (item.attention && item.attention !== 'dependency_ready' && item.attention !== 'review_returned') return 'waiting';
  if (item.missing.length || !item.next || ['recovery', 'admission', 'context', 'blocked', 'handover', 'external', 'submitted'].includes(item.next)) return 'waiting';
  return 'continue';
}

function rank(item: TodayItem) {
  if (item.attention === 'reassessment_required' || item.attention === 'recovery') return -1;
  if (item.attention) return 0;
  if (item.questions.length) return item.questions.some((question) => question.kind === 'decision') ? 0 : 1;
  if (item.next === 'available') return 3;
  if (item.next === 'assigned') return 2;
  return 1;
}

function selectTopPriority(sections: Record<Section, TodayItem[]>): TodayTopPriority | null {
  const urgentDecision = sections.decide.find((item) => item.questions.some((question) => question.kind === 'decision'))
    ?? sections.decide[0];
  if (urgentDecision) {
    return { item: urgentDecision, section: 'decide', reason: 'urgent_decision' };
  }

  const allItems: Array<{ item: TodayItem; section: Section }> = [
    ...sections.continue.map((item) => ({ item, section: 'continue' as const })),
    ...sections.waiting.map((item) => ({ item, section: 'waiting' as const })),
  ];
  const recovery = allItems.find(({ item }) =>
    item.next === 'recovery' || item.attention === 'recovery' || item.attention === 'reassessment_required',
  );
  if (recovery) {
    return { ...recovery, reason: 'recovery' };
  }

  const resumable = sections.continue.find((item) =>
    item.next === 'resume' || item.next === 'assigned',
  );
  if (resumable) {
    return { item: resumable, section: 'continue', reason: 'resume' };
  }

  const returned = allItems.find(({ item }) =>
    item.next === 'revise' || item.attention === 'review_returned' || item.attention === 'repeated_return',
  );
  if (returned) {
    return { ...returned, reason: 'returned' };
  }

  return null;
}

export function buildToday(projects: TodayProject[]) {
  const sections: Record<Section, TodayItem[]> = { decide: [], continue: [], waiting: [] };
  let partial = false;
  let missingIdentity = false;
  let stale = false;
  let hasStaleRows = false;
  for (const { read, name, suggestions } of projects) {
    const { input, project } = read;
    const viewer = input.options.views?.me;
    const person = viewer?.personId;
    if (!person?.trim() || viewer?.projectId !== project) {
      missingIdentity = true;
      continue;
    }
    const status = read.freshness?.authoritative?.status;
    const current = status === 'measured' && read.ordering !== 'incomparable';
    stale ||= !current;
    const derived = deriveOverview(input);
    // Work is local to this project, including when another project uses the same task id.
    const rows = new Map<string, TodayItem>();
    const facts = new Map<string, OverviewTask>();
    const tasks = new Map<string, DerivedTask>();
    const hints = new Map<string, WorkNextItem>();
    const ids = new Set<string>();
    const ambiguous = new Set<string>();
    for (const task of input.tasks.coverage === 'unread' ? [] : input.tasks.items) {
      if (!task.id || task.projectId !== project || ids.has(task.id)) {
        if (task.id) ambiguous.add(task.id);
        partial = true;
        continue;
      }
      ids.add(task.id);
      if (!inactive(task)) facts.set(task.id, task);
    }
    for (const task of derived.tasks) {
      if (task.id && facts.has(task.id) && !ambiguous.has(task.id) && task.status !== 'verified') tasks.set(task.id, task);
    }
    partial ||= !suggestions?.complete || derived.views.me.metrics[3].count === null
      || [input.tasks, input.decisions, input.handoffs, input.approvals, input.reviewRounds, input.dependencies]
        .some((slice) => slice.coverage !== 'complete');
    const observing = new Set<string>();
    for (const item of suggestions?.items ?? []) {
      // Even a previous handoff is enough to withhold an owner-only fallback.
      if (item?.responsibility?.relation === 'executed_by_other' && item.responsibility.member_person_id === person) {
        observing.add(item.work_id);
      }
      if (!current) continue;
      if (!item?.work_id || !ids.has(item.work_id) || !item.suggested_action || hints.has(item.work_id)
        || !item.responsibility?.relation || item.responsibility.member_person_id !== person) {
        if (item?.work_id) ambiguous.add(item.work_id);
        partial = true;
      } else if (tasks.has(item.work_id)) {
        hints.set(item.work_id, item);
      }
    }

    function row(task: DerivedTask | null, approval?: PersonPendingItem['approval']) {
      const key = JSON.stringify([project, task ? 'work' : approval?.kind, task?.id ?? approval?.id]);
      const held = rows.get(key);
      if (held) return held;
      const raw = task?.id ? facts.get(task.id) : undefined;
      const item: TodayItem = {
        key, project, projectName: name, taskId: task?.id ?? null, title: task?.title ?? approval?.title,
        owner: task?.owner?.id === person ? null : task?.owner?.displayName,
        questions: [], missing: [], next: null, nextAction: task?.id && observing.has(task.id) ? null : raw?.report?.nextAction,
        reportedAt: raw?.report?.reportedAtUnixMs, savedAt: raw?.lastCheckpointAtUnixMs,
        clockOffset: input.options.nowUnixMs - read.read_at_unix_ms,
      };
      rows.set(key, item);
      return item;
    }

    const decisions = input.decisions.coverage === 'unread' ? [] : input.decisions.items;
    for (const pending of derived.views.me.metrics[3].items as PersonPendingItem[]) {
      const { task, wait, handoff, approval } = pending;
      if (approval ? !approval.id || approval.projectId !== project : !task?.id || !tasks.has(task.id)) {
        partial = true;
        continue;
      }
      const kind = approval?.kind ?? (handoff ? 'handoff' : wait?.kind);
      if (!kind || kind === 'dependency' || kind === 'external') continue;
      const item = row(task, approval);
      const source = approval?.id ?? handoff?.id ?? wait?.sourceId ?? null;
      if (source && item.questions.some((other) => other.kind === kind && other.source === source)) continue;
      const impact = kind === 'decision' && source
        ? decisions.find((record) => record.id === source && record.taskId === task?.id)?.impact : null;
      item.questions.push({
        kind, source, text: wait?.what, impact,
        since: wait?.startedAtUnixMs ?? handoff?.updatedAtUnixMs ?? approval?.sinceUnixMs,
      });
    }
    const blocked = new Map<string, TodayItem>();
    for (const [id, task] of tasks) {
      if (ambiguous.has(id)) continue;
      const raw = facts.get(id)!;
      if (observing.has(id)) {
        const hint = hints.get(id);
        if (hint?.navigation === 'recovery_required' && raw.ownerPersonId === person && hint.responsibility.owner === person
          && raw.workstreamId && hint.workstream_id === raw.workstreamId) row(task).next = 'recovery';
        continue;
      }
      if (current && raw.ownerPersonId === person && followUp(raw.executionHealth)) row(task);
      const next = nextStep(task, raw, hints.get(id), person);
      if (next) {
        const item = row(task);
        item.next = next;
        if (next === 'blocked') blocked.set(id, item);
      } else if (['resume', 'accept_assignment', 'try_claim'].includes(hints.get(id)?.suggested_action ?? '')) partial = true;
    }

    const present = new Set<string>();
    for (const wait of derived.waits) {
      const task = wait.task;
      if (!task.id || !tasks.has(task.id) || task.owner?.id !== person
        || wait.kind !== 'dependency' && wait.waitingOn.some((owner) => owner.id === person)) continue;
      if (wait.providerTask?.id && (!ids.has(wait.providerTask.id) || ambiguous.has(wait.providerTask.id))) {
        partial = true;
        continue;
      }
      const item = row(task);
      const key = JSON.stringify([task.id, wait.kind, wait.sourceId ?? wait.providerTask?.id ?? item.missing.length]);
      if (present.has(key)) continue;
      present.add(key);
      item.missing.push({
        key, kind: wait.kind, what: wait.what, since: wait.startedAtUnixMs, providerTitle: wait.providerTask?.title,
        suppliers: wait.externalParty ? [wait.externalParty] : wait.waitingOn.map((party) => party.displayName),
      });
    }
    // Overview only counts dependency waits for started tasks. An assigned task can also
    // be blocked before it starts. Show its confirmed prerequisites next to that assignment.
    for (const edge of input.dependencies.coverage === 'unread' ? [] : input.dependencies.items) {
      if (edge.satisfied !== false || !edge.consumerTaskId || !edge.providerTaskId) continue;
      const id = edge.consumerTaskId;
      const item = blocked.get(id);
      if (!item || facts.get(id)?.started === true) continue;
      const provider = tasks.get(edge.providerTaskId);
      const key = JSON.stringify([id, 'dependency', edge.id ?? edge.providerTaskId]);
      if (present.has(key)) continue;
      present.add(key);
      item.missing.push({
        key, kind: 'dependency', what: edge.what, since: edge.sinceUnixMs, providerTitle: provider?.title,
        suppliers: provider?.owner?.displayName ? [provider.owner.displayName] : [],
      });
    }
    // Match reminders against the authorized task and version. No reminder
    // changes the recipient of a decision, assignment or review.
    for (const event of current ? suggestions?.events ?? [] : []) {
      if (!event.event_kind) continue;
      const task = tasks.get(event.work_id);
      const raw = facts.get(event.work_id);
      if (!task || !raw || ambiguous.has(event.work_id) || raw.contractHash !== event.contract_hash
        || raw.workstreamId !== event.workstream_id) {
        if (!ids.has(event.work_id) || task) partial = true;
        continue;
      }
      const kind = event.event_kind;
      if (observing.has(event.work_id) && (kind === 'wait_review_due' || kind === 'review_returned')) continue;
      if (kind === 'reassessment_required' || kind === 'repeated_return'
        || kind === 'execution_silent' || kind === 'activity_without_progress'
        || kind === 'wait_review_due' || kind === 'reported_ready' || kind === 'review_returned' || kind === 'review_opened' || kind === 'dependency_ready') {
        if (kind === 'dependency_ready' && !hints.has(event.work_id) && task.owner?.id !== person) continue;
        const item = row(task);
        if (item.attention === 'reassessment_required') continue;
        if (kind === 'review_opened' && item.questions.some((question) => question.kind === 'review')) continue;
        if (kind === 'dependency_ready' && (item.missing.length || item.next === 'blocked')) {
          partial = true;
          continue;
        }
        item.attention = kind === 'wait_review_due' ? followUp(raw.executionHealth) ?? kind : kind;
      }
    }
    // A previous read is only on display if this project contributes an older row.
    hasStaleRows ||= rows.size > 0 && status === 'stale' && read.ordering !== 'incomparable';
    for (const item of rows.values()) {
      const fact = item.taskId && !observing.has(item.taskId) ? facts.get(item.taskId) : undefined;
      if (current && !item.attention && fact?.ownerPersonId === person) item.attention = followUp(fact.executionHealth);
      sections[todaySection(item)].push(item);
    }
  }
  for (const section of SECTIONS) {
    sections[section].sort((a, b) => rank(a) - rank(b)
      || (b.reportedAt ?? b.savedAt ?? 0) - (a.reportedAt ?? a.savedAt ?? 0));
  }
  const topPriority = selectTopPriority(sections);
  return { sections, topPriority, partial, missingIdentity, stale, hasStaleRows };
}
