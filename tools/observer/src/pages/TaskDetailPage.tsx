import { useQuery } from '@tanstack/react-query';
import { Button, Spin } from 'antd';
import { Fragment, useCallback, useEffect, useMemo, useRef, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useParams, useSearchParams } from 'react-router';
import { Notice } from '../components/display/Notice';
import { PageHeader } from '../components/display/PageHeader';
import { BotIcon } from '../components/icons/prototype-icons';
import { ObservationErrorBoundary } from '../components/ObservationErrorBoundary';
import { projectGoalsQueryOptions, type ProjectGoalEntry } from '../components/projects/work-plan-model';
import { ObservationForbidden } from '../components/states';
import type { TaskFocusFacts } from '../components/TaskFocus';
import { WorkDetailPanel } from '../components/WorkDetailPanel';
import { deriveTrouble, workLabel } from '../core/observation';
import { extractFeedbackDimensions } from '../core/observation/feedback-diagnostic';
import { groupedOwnerMatches, projectOwnerNames, readsAsName } from '../core/observation/owner';
import { reportedWaitState } from '../core/observation/reported-wait';
import { deriveOverview, OVERVIEW_PARTS, type DerivedTask, type DerivedTaskStatus } from '../core/overview';
import {
  awaitingIntegrationRepair, awaitingProgressReport, pickedUpWithoutProgress, reportPrecedesEvent, staleReportedWait, waitingAfterRelease,
} from '../core/overview/execution';
import { isReviewPhase, latestCurrentReview, latestReviewRound } from '../core/overview/review';
import { isAuthError } from '../lib/api';
import { isUsableInboxModel } from '../lib/inbox-model';
import { asObject, at } from '../lib/json';
import { projectLabel } from '../lib/project-label';
import { projectPath } from '../lib/project-path';
import {
  overviewModelQueryOptions,
  overviewQueryOptions,
  projectsQueryOptions,
  requestFreshProjectRead,
  workSnapshotQueryOptions,
} from '../lib/queries';
import { useProjectNavigation } from '../lib/project-navigation';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import type { TeamFreshness, TeamOverviewModelResponse, TeamOverviewResponse, TeamReadResponse, TeamWork, WorkSnapshotData } from '../lib/types';
import './TaskDetailPage.css';

function mapRawTaskStatus(status: string | null | undefined): DerivedTaskStatus {
  const normalized = (status ?? '').trim().toLowerCase();
  switch (normalized) {
    case 'returned':
      return 'returned';
    case 'review':
    case 'reviewing':
    case 'ready_for_review':
      return 'review';
    case 'running':
    case 'in_progress':
    case 'implementing':
    case 'reworking':
    case 'testing':
    case 'starting':
    case 'integrating':
      return 'running';
    case 'stalled':
      return 'stalled';
    case 'blocked':
    case 'waiting':
    case 'waiting_user':
    case 'waiting_dependency':
      return 'waiting';
    case 'ready':
      return 'ready';
    case 'planned':
    case 'draft':
    case 'open':
    case 'unclaimed':
      return 'planned';
    default:
      return 'unknown';
  }
}

const DAY_MS = 86_400_000;
const ABNORMAL_LOCK_STATES = new Set(['stalled', 'abandoned', 'orphaned']);
const OPEN_REVIEW_STATES = new Set(['open', 'pending', 'in_review', 'awaiting_review', 'reviewing']);
const RETURNED_REVIEW_STATES = new Set(['rejected', 'returned', 'changes_requested']);

type Observation = NonNullable<WorkSnapshotData['observation']>;

function needsRecovery(obs: Observation | undefined) {
  if (obs?.execution_health?.state === 'recovery' || at(obs?.runtime, ['recovery_blocked']) === true
    || at(obs?.execution, ['recovery_blocked']) === true || at(obs?.execution, ['state']) === 'unknown') return true;
  for (const facts of [obs?.runtime, obs?.collaboration]) {
    const recovery = asObject(at(facts, ['recovery']));
    if (recovery?.unsettled_execution === true || recovery?.claim_binding_changed === true
      || recovery?.unknown_resource === true) return true;
  }
  return false;
}

// The selected session can be a reviewer's and have no claim. Match the
// work-wide execution to the latest acquisition, never just the last success.
function settledAttempt(obs: Observation, lease: 'live' | 'expired'): boolean {
  const live = lease === 'live';
  const recovery = asObject(at(obs.collaboration, ['recovery']));
  const run = asObject(obs.execution);
  const fence = at(obs.runtime, ['last_fence']);
  const claim = obs.claim;
  return recovery?.expired_claim === !live && recovery.claim_binding_changed === false
    && recovery.unsettled_execution === false && recovery.unknown_resource === false
    && at(obs.collaboration, ['claim_present']) === true && obs.collaboration?.facts_truncated === false
    && obs.runtime?.state === 'claimed' && at(obs.runtime, ['recovery_blocked']) === false
    && typeof fence === 'string' && /^[1-9][0-9]*$/.test(fence) && run?.fence === fence
    && !!obs.work_id && run.work_id === obs.work_id && !!obs.contract_hash && run.contract_hash === obs.contract_hash
    && typeof run.execution_id === 'string' && !!run.execution_id.trim()
    && typeof run.claim_id === 'string' && !!run.claim_id.trim()
    && ((!live && claim === null) || (claim?.id === run.claim_id && claim.state === 'active'
      && claim.lease_live === live && claim.epoch_matches_current === true))
    && run.contract_matches_current === true && run.epoch_matches_current === true
    && run.previous_epoch_review_required === false && run.lease_live === live
    && run.state === 'succeeded' && run.terminal_reported === true
    && run.effects_settled === true && run.recovery_blocked === false;
}

/** A lease can expire without invalidating a review of the current version. */
export function hasAbnormalLock(
  snapshot: WorkSnapshotData | null | undefined,
  derivedStatus: DerivedTaskStatus,
): boolean {
  const runtimeState = (snapshot?.runtime?.state ?? snapshot?.observation?.runtime?.state ?? '').trim().toLowerCase();
  if (derivedStatus === 'verified' || runtimeState === 'completed' || runtimeState === 'verified' || runtimeState === 'done') {
    return false;
  }
  if (ABNORMAL_LOCK_STATES.has(runtimeState)) {
    return true;
  }
  const obs = snapshot?.observation;
  const claim = obs?.claim;
  const execution = asObject(obs?.execution);
  if (needsRecovery(obs) || claim?.epoch_matches_current === false) return true;
  if (obs && (at(obs.runtime, ['recovery', 'expired_claim']) === true
    || at(obs.collaboration, ['recovery', 'expired_claim']) === true)) {
    return runtimeState !== 'claimed' || !settledAttempt(obs, 'expired');
  }
  if (claim?.lease_live !== false) return false;
  if (claim.state !== 'released' || claim.epoch_matches_current !== true) return true;
  // Cancelling before dispatch leaves no terminal report or effects to settle.
  if (execution?.state === 'cancelled' && execution.cancel_requested === true
    && execution.terminal_reported === false && execution.recovery_blocked === false
    && at(obs?.collaboration, ['recovery', 'unsettled_execution']) === false) return false;
  return execution?.effects_settled === false || execution?.terminal_reported === false;
}

/**
 * Resolves an honest task status by preferring complete overview derivation and
 * falling back to authoritative work.snapshot runtime/review/phase facts when the
 * composed overview model left the task status unknown due to unread optional planes.
 */
export function resolveTaskStatus({
  workId,
  derivedTask,
  derivedOverview,
  snapshot,
  waitFreshness,
  fallbackStatus,
  nowUnixMs,
  stalledAfterDays = 1,
}: {
  workId: string;
  derivedTask: DerivedTask | null;
  derivedOverview: ReturnType<typeof deriveOverview> | null;
  snapshot?: WorkSnapshotData | null;
  waitFreshness?: TeamFreshness | null;
  fallbackStatus?: string | null;
  nowUnixMs?: number | null;
  stalledAfterDays?: number;
}): DerivedTaskStatus {
  if (derivedTask?.status && derivedTask.status !== 'unknown') {
    return derivedTask.status;
  }

  const runtimeState = (snapshot?.runtime?.state ?? snapshot?.observation?.runtime?.state ?? '').trim().toLowerCase();
  // A closed run is neither an independent review nor a delivery receipt.
  if (runtimeState === 'completed' || runtimeState === 'verified' || runtimeState === 'done') return 'unknown';
  if (ABNORMAL_LOCK_STATES.has(runtimeState)) return 'stalled';

  const review = snapshot?.observation?.collaboration?.review;
  const snapshotReviewState = review?.current_candidate === false ? '' : (review?.state ?? '').trim().toLowerCase();
  if (OPEN_REVIEW_STATES.has(snapshotReviewState)) return 'review';
  if (RETURNED_REVIEW_STATES.has(snapshotReviewState)) return 'returned';

  const progress = snapshot?.observation?.progress;
  // A historical self-report cannot fill a gap in the current overview.
  const currentReport = progress?.stale !== true && progress?.contract_matches_current !== false
    && waitFreshness !== null && (!waitFreshness || (waitFreshness.authoritative.status === 'measured'
      && !['failed', 'stale'].includes(waitFreshness.report_received.status)));
  const progressPhase = currentReport && typeof progress?.phase === 'string' ? progress.phase.trim().toLowerCase() : '';
  if (progressPhase === 'changes_requested' || progressPhase === 'returned') return 'returned';
  if (progressPhase === 'ready_for_review' || progressPhase === 'in_review') return 'review';

  const activeWait = derivedOverview?.waits.find((wait) => wait.task.id === workId) ?? null;
  const reportedAtRaw = currentReport ? progress?.reported_at_unix_ms : null;
  const reportedAt = typeof reportedAtRaw === 'number' && Number.isFinite(reportedAtRaw) ? reportedAtRaw : null;
  const stalledAfterMs = Math.max(0, stalledAfterDays) * DAY_MS;

  if (
    runtimeState === 'claimed'
    && reportedAt != null
    && nowUnixMs != null
    && nowUnixMs >= reportedAt
    && (nowUnixMs - reportedAt) >= stalledAfterMs
    && (progressPhase === 'waiting_for_answer' || activeWait?.kind === 'decision')
  ) {
    return 'stalled';
  }

  if (activeWait) {
    if (activeWait.kind === 'review') return 'review';
    return 'waiting';
  }

  if (reportedWaitState(snapshot?.observation, waitFreshness) === 'current') {
    return 'waiting';
  }

  if (['waiting_for_answer', 'waiting_user', 'waiting_dependency', 'blocked'].includes(progressPhase)) {
    return 'waiting';
  }
  if (progressPhase === 'in_progress' || progressPhase === 'implementing' || progressPhase === 'testing') {
    return 'running';
  }
  if (progressPhase === 'ready') return 'ready';
  if (progressPhase === 'planned') return 'planned';
  if (progressPhase === 'delivered' || progressPhase === 'completed') return 'claimed';

  // Starting an execution can change the runtime before its first report arrives.
  if (!progress && awaitingProgressReport(snapshot?.observation?.execution_health)) return 'unknown';
  return mapRawTaskStatus(runtimeState || fallbackStatus);
}

interface LinkedGoalRef {
  id: string;
  label: string;
}

function resolveLinkedGoals(
  workId: string,
  derivedTask: DerivedTask | null,
  projectGoals: readonly ProjectGoalEntry[],
  snapshot: WorkSnapshotData | undefined,
  fallbackLabel: (index: number) => string,
): LinkedGoalRef[] {
  const byId = new Map<string, ProjectGoalEntry>();
  for (const goal of projectGoals) {
    if (goal.goal_id) byId.set(goal.goal_id, goal);
  }
  const contractGoals = snapshot?.visible_contract?.goals ?? snapshot?.published_contract?.goals ?? [];

  const goalIds = derivedTask?.goalIds ?? [];
  if (goalIds.length > 0) {
    return goalIds.map((id, idx) => {
      const listedTitle = byId.get(id)?.title?.trim() ?? '';
      const commitmentTitle = derivedTask?.commitments?.find((c) => c.kind === 'goal' && c.id === id)?.title?.trim() ?? '';
      const title = listedTitle || commitmentTitle || fallbackLabel(idx + 1);
      return { id, label: title };
    });
  }

  const matchedFromProject = projectGoals.filter((goal) =>
    Boolean(goal.tasks?.some((item) => item.work_id === workId || item.key === workId)),
  );
  if (matchedFromProject.length > 0) {
    return matchedFromProject.map((goal, idx) => ({
      id: goal.goal_id,
      label: goal.title?.trim() || fallbackLabel(idx + 1),
    }));
  }

  const contractTitles = new Set(
    contractGoals
      .filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
      .map((item) => item.trim()),
  );
  if (contractTitles.size > 0) {
    const matches = new Map<string, ProjectGoalEntry | null>();
    for (const goal of projectGoals) {
      const title = goal.title?.trim();
      if (title && contractTitles.has(title)) matches.set(title, matches.has(title) ? null : goal);
    }
    const matchedByTitle = [...matches.values()].filter((goal) => goal !== null);
    if (matchedByTitle.length > 0) {
      return matchedByTitle.map((goal, idx) => ({
        id: goal.goal_id,
        label: goal.title?.trim() || fallbackLabel(idx + 1),
      }));
    }
  }

  return [];
}

function readTrustedTimestamp(response: unknown): number | null {
  if (!response || typeof response !== 'object') return null;
  const record = response as Record<string, unknown>;
  if (typeof record.last_trusted_at_unix_ms === 'number' && Number.isFinite(record.last_trusted_at_unix_ms)) {
    return record.last_trusted_at_unix_ms;
  }
  const freshness = record.freshness as {
    authoritative?: { at_unix_ms?: unknown };
    page_read?: { at_unix_ms?: unknown };
  } | undefined;
  const authAt = freshness?.authoritative?.at_unix_ms;
  if (typeof authAt === 'number' && Number.isFinite(authAt)) return authAt;
  const pageAt = freshness?.page_read?.at_unix_ms;
  if (typeof pageAt === 'number' && Number.isFinite(pageAt)) return pageAt;
  return null;
}

const SOURCE_KEYS = ['project_revision', 'source_snapshot_id', 'coordinator_epoch'] as const;

/** Match the scoped list and snapshot even if project activity is restricted.
 * These reads alone cannot establish a personal decision or completion. */
function matchingTaskRead(
  project: string,
  work: TeamWork,
  list: TeamOverviewResponse,
  model: TeamOverviewModelResponse,
  snapshot: TeamReadResponse<WorkSnapshotData>,
) {
  if (!isUsableInboxModel(model) || model.project !== project || list.project !== project
    || model.freshness.authoritative.comparison === 'incomparable'
    || model.input.tasks.coverage !== 'complete') return null;
  if (model.freshness.authoritative.status !== 'measured'
    && (model.freshness.authoritative.status !== 'not_measured'
      || model.input.activity.coverage === 'complete' || model.input.activity.reason !== 'permission-restricted'
      || OVERVIEW_PARTS.some((part) => part !== 'activity' && model.input[part].coverage !== 'complete'))) return null;

  const source = list.freshness.authoritative;
  const current = snapshot.freshness.authoritative;
  if (source.status !== 'measured' || current.status !== 'measured'
    || list.coverage?.truncated || list.coverage?.failed > 0
    || (model.input.options.views?.me && model.input.options.views.me.projectId !== project)
    || SOURCE_KEYS.some((key) => !source[key] || source[key] !== current[key] || source[key] !== snapshot.result[key])
    || list.works.filter((row) => row.key === work.key).length !== 1) return null;

  const rows = model.input.tasks.items.filter((row) => row.id === work.key);
  const task = rows[0];
  const data = snapshot.result.data;
  const obs = data.observation;
  const health = obs?.execution_health;
  if (rows.length !== 1 || task.projectId !== project || task.workstreamId !== work.workstream_id
    || !work.contract_hash || task.contractHash !== work.contract_hash || data.contract_hash !== work.contract_hash
    || data.work_id !== work.key || obs?.work_id !== work.key || obs.workstream_id !== work.workstream_id
    || obs.contract_hash !== work.contract_hash || !work.status
    || !health || health.state !== task.executionHealth?.state || health.reason !== task.executionHealth.reason
    || health.state === 'recovery') return null;
  // The grouped list maps an explicit absence of runtime to "unknown".
  // Missing or restricted runtime fields are not evidence of an unstarted task.
  const runtime = asObject(at(work, ['observation_summary', 'runtime']));
  const unstarted = work.status === 'unknown' && runtime?.value === null && runtime.reason === 'no_runtime'
    && task.runtimeState === null && task.started === false && task.agentActive === false
    && data.runtime === null && obs.runtime === null;
  if (!unstarted && (task.runtimeState !== work.status || data.runtime?.state !== work.status
    || obs.runtime?.state !== work.status)) return null;
  return { task, obs, health, current, snapshot, unstarted, model };
}

// A planning session may leave instructions without anyone taking the work.
// Its note is context, never proof of execution or permission to claim.
function intakeOnly({ obs, task, current }: NonNullable<ReturnType<typeof matchingTaskRead>>): boolean {
  const { progress, session, structured_waits: waits } = obs;
  if (session === null && progress === null && task.report === null) {
    return at(obs, ['missing', 'progress']) === 'no_session' && waits?.status !== 'provided';
  }
  const stamp = progress?.reported_at_unix_ms;
  return session?.state === 'ended' && typeof session.id === 'string' && session.id.trim() !== ''
    && at(obs, ['missing', 'progress']) == null && obs.responsibility?.current_executor === null
    && progress?.phase === 'starting' && task.phase === progress.phase
    && progress.contract_matches_current === true && progress.reported_contract_hash === task.contractHash
    && progress.stale === false && task.report?.completed === false && !task.report.stale
    && asObject(progress.origin)?.session_id === session.id
    && Array.isArray(progress.blockers) && progress.blockers.length === 0
    && typeof stamp === 'number' && Number.isSafeInteger(stamp) && stamp >= 0
    && current.at_unix_ms != null && stamp <= current.at_unix_ms && task.report.reportedAtUnixMs === stamp
    && waits?.status === 'provided' && waits.contract_matches_current === true
    && Array.isArray(waits.items) && waits.items.length === 0 && waits.reported_at_unix_ms === stamp
    && typeof progress.checkpoint_id === 'string' && progress.checkpoint_id.trim() !== ''
    && waits.checkpoint_id === progress.checkpoint_id;
}

function hasOtherWait({ task, obs, model }: NonNullable<ReturnType<typeof matchingTaskRead>>) {
  const { dependencies, decisions } = model.input;
  return !!task.externalWait || at(obs, ['waiting_user']) !== false || at(obs, ['dependencies_ready_advisory']) === false
    || dependencies.coverage !== 'complete' || decisions.coverage !== 'complete'
    || !dependencies.items || !decisions.items
    || dependencies.items.some(edge => edge.consumerTaskId === task.id && edge.satisfied === false)
    || decisions.items.some(item => item.taskId === task.id && item.state === 'open' && item.current !== false);
}

// An open review is a current fact even when the report that requested it has aged.
// A role-based request does not identify a specific reviewer.
function hasOpenReview(read: NonNullable<ReturnType<typeof matchingTaskRead>>) {
  const { task, obs, health, current, model, snapshot } = read;
  if (!task.id || health.state !== 'waiting' || health.reason !== 'review_pending' || hasOtherWait(read)) return false;
  const round = latestReviewRound(model.input.reviewRounds, task.id);
  const { review, candidate } = obs.collaboration ?? {};
  const evidence = snapshot.result.data.acceptance_evidence;
  const since = health.wait_since_unix_ms;
  return health.needs_attention === false && health.wait_review_due === false
    && task.runtimeState === 'claimed' && !task.integrated && !task.integrationRejected
    && at(obs, ['dependencies_ready_advisory']) === true
    && !obs.runtime?.selected_completion_id && !obs.collaboration?.integration
    && obs.collaboration?.facts_truncated === false && candidate?.current === true && !!candidate.digest
    && review?.state === 'open' && review.current_candidate === true && review.candidate_digest === candidate.digest
    && !!review.id && round?.id === review.id && round.current === true && round.state === 'open'
    && since != null && Number.isSafeInteger(since) && since >= 0 && since === round.openedAtUnixMs
    && since === task.executionHealth?.wait_since_unix_ms && current.at_unix_ms != null && since <= current.at_unix_ms
    && evidence?.review_state === 'open' && !evidence.facts_truncated && evidence.review_current_candidate === true
    && evidence.candidate_current === true && evidence.candidate_digest === candidate.digest;
}

function confirmedScopedStatus(
  read: NonNullable<ReturnType<typeof matchingTaskRead>>,
  derivedTask: DerivedTask | null,
): 'pickup' | 'running' | 'waiting' | 'ready' | 'planned' | 'review' | null {
  const { task, obs, health, current, snapshot, unstarted, model } = read;
  const report = obs.progress;
  if (snapshot.freshness.report_received.status === 'failed') return null;
  if (hasOpenReview(read)) return 'review';
  if (health.report_stale === true || snapshot.freshness.report_received.status === 'stale') return null;
  if (unstarted) {
    const recovery = asObject(at(obs, ['collaboration', 'recovery']));
    if (health.state !== 'inactive' || health.reason !== 'no_active_session' || health.needs_attention
      || obs.claim !== null || obs.execution !== null || !intakeOnly(read) || at(obs, ['waiting_user']) !== false
      || (recovery && Object.values(recovery).some((flag) => flag === true))
      || obs.collaboration?.review || obs.collaboration?.candidate || obs.collaboration?.integration
      || obs.collaboration?.publication || snapshot.result.data.acceptance_evidence?.candidate_current
      || obs.responsibility?.current_executor != null) return null;
    // Use the same dependency and decision rules as the plan, without granting
    // the rest of this restricted overview the status of a measured read.
    const status = derivedTask?.status ?? deriveOverview(model.input).tasks.find((row) => row.id === task.id)?.status;
    if (status === 'planned') return status;
    return status === 'ready' && at(obs, ['dependencies_ready_advisory']) === true ? status : null;
  }
  if (waitingAfterRelease(task) && report?.phase === task.phase && report?.contract_matches_current === true
    && report.stale === false && typeof report.reported_at_unix_ms === 'number' && report.reported_at_unix_ms >= 0
    && report.reported_at_unix_ms === task.report?.reportedAtUnixMs
    && current.at_unix_ms != null && report.reported_at_unix_ms <= current.at_unix_ms) return 'waiting';
  const session = obs.session;
  if (task.runtimeState !== 'claimed'
    || obs.claim?.state !== 'active' || obs.claim.lease_live !== true || obs.claim.epoch_matches_current !== true
    || session?.state !== 'active' || !session.id || health.lease_live === false) return null;
  if (report === null && task.report === null) {
    if (awaitingProgressReport(health)) return 'pickup';
    // An open question is recorded independently of the first progress report.
    const since = health.wait_since_unix_ms;
    if (health.state === 'waiting' && health.reason === 'open_wait' && asObject(obs)?.waiting_user === true
      && since != null && Number.isSafeInteger(since) && since >= 0 && since === task.executionHealth?.wait_since_unix_ms
      && current.at_unix_ms != null && since <= current.at_unix_ms) return 'waiting';
    return null;
  }
  if (!report || report.contract_matches_current !== true || report.stale !== false
    || typeof report.reported_at_unix_ms !== 'number' || !Number.isFinite(report.reported_at_unix_ms)
    || report.reported_at_unix_ms !== task.report?.reportedAtUnixMs
    || asObject(report.origin)?.session_id !== session.id) return null;
  if (health.state === 'waiting') return 'waiting';
  if (health.state !== 'progressing' && health.state !== 'inactive') return null;
  const status = mapRawTaskStatus(typeof report.phase === 'string' ? report.phase : null);
  return status === 'running' || status === 'waiting' ? status : null;
}

// The last reporter may have been waiting for work that has since landed.
// A historical wait can guide the next check, never establish a current dependency.
function endedDuringDependencyWait(read: NonNullable<ReturnType<typeof matchingTaskRead>>) {
  const { obs, task, current, health } = read;
  const report = obs.progress;
  const waits = obs.structured_waits;
  const time = report?.reported_at_unix_ms;
  const sessionId = at(obs.execution, ['session_id']);
  const live = obs.claim?.lease_live === true;
  return current.at_unix_ms != null && staleReportedWait(task, current.at_unix_ms)
    && settledAttempt(obs, live ? 'live' : 'expired') && !obs.runtime?.selected_completion_id
    && (!live || (health.lease_live === true && obs.session?.state === 'active' && obs.session.id === sessionId))
    && health.needs_attention === false && health.wait_review_due === false
    && !hasOtherWait(read) && !obs.collaboration?.review && !obs.collaboration?.candidate
    && !obs.collaboration?.integration && !obs.collaboration?.publication && !task.integrated && !task.integrationRejected
    && task.phase === 'waiting_dependency' && report?.phase === task.phase && report.stale === true
    && report.contract_matches_current === true && report.reported_contract_hash === task.contractHash
    && typeof sessionId === 'string' && !!sessionId.trim() && at(report.origin, ['session_id']) === sessionId
    && typeof time === 'number' && Number.isSafeInteger(time) && time >= 0 && time <= current.at_unix_ms
    && task.report?.reportedAtUnixMs === time && task.report.completed === false
    && waits?.status === 'provided' && waits.contract_matches_current === true && !!waits.items?.length
    && typeof report.checkpoint_id === 'string' && !!report.checkpoint_id.trim()
    && waits.checkpoint_id === report.checkpoint_id && waits.reported_at_unix_ms === time;
}

// A current review belongs to a version, not to an executor's lease. The
// review can outlast the lease or the report that asked for it.
function reviewedVersion(
  { task, obs, model, snapshot }: NonNullable<ReturnType<typeof matchingTaskRead>>,
  abnormalLock: boolean,
): (NonNullable<TaskFocusFacts['reviewed']> & { decidedAtUnixMs: number | null }) | null {
  const collaboration = obs.collaboration;
  const review = collaboration?.review;
  const candidate = collaboration?.candidate;
  const facts = obs.five_facts;
  const approval = facts?.approved;
  const evidence = snapshot.result.data.acceptance_evidence;
  const released = task.runtimeState === 'unclaimed' && obs.claim?.state === 'released'
    && obs.claim.epoch_matches_current === true && obs.claim.lease_live === false
    && !abnormalLock;
  if (!task.id || (task.runtimeState !== 'claimed' && !released) || obs.runtime?.selected_completion_id
    || (obs.progress?.reported_contract_hash != null && obs.progress.reported_contract_hash !== task.contractHash)
    || obs.claim?.epoch_matches_current === false || needsRecovery(obs)
    || task.integrationRejected || collaboration?.integration?.state === 'rejected'
    || collaboration?.integration?.target_changed) return null;

  const round = latestCurrentReview(model.input.reviewRounds, task.id);
  if (collaboration?.facts_truncated !== false
    || !review?.id || !round || round.id !== review.id || round.state !== review.state
    || !facts || facts.work_id !== task.id || facts.contract_hash !== task.contractHash
    || facts.post_delivery_risk?.has_risk
    || facts.post_delivery_risk?.invalidated_review_round_ids?.includes(review.id)
    || !approval || approval.round_id !== review.id || approval.round_index !== round.roundIndex
    || (round.reviewerActorId && approval.reviewer_actor_id && round.reviewerActorId !== approval.reviewer_actor_id)
    || (evidence && (evidence.facts_truncated || evidence.review_state !== review.state))) return null;

  if (candidate === null) {
    // No repository delivery was requested. Match the readable decision's
    // exact evidence bundle instead of treating a missing version as current.
    const binding = round.approvedBinding;
    const publishedWork = snapshot.result.data.published_contract?.work_id;
    if (collaboration.delivery_required !== false || collaboration.integration !== null
      || (publishedWork != null && publishedWork !== task.id)
      || review.state !== 'approved' || review.candidate_digest !== null || review.current_candidate != null
      || !binding || binding.contractHash !== task.contractHash || !review.bundle_hash || binding.bundleHash !== review.bundle_hash
      || !round.reviewerActorId || round.reviewerActorId !== approval.reviewer_actor_id
      || facts.implemented?.status !== 'satisfied' || facts.merged?.status !== 'not_applicable'
      || facts.post_delivery_risk?.has_risk !== false || facts.released_or_delivered?.status === 'rolled_back'
      || !evidence || evidence.candidate_digest !== null || evidence.candidate_current !== false
      || evidence.review_current_candidate !== false) return null;
  } else if (candidate?.current !== true || !candidate.digest
    || review.current_candidate !== true || review.candidate_digest !== candidate.digest
    || (evidence && (!evidence.candidate_current || !evidence.review_current_candidate
      || evidence.candidate_digest !== candidate.digest))) return null;

  const simulated = round.reviewerRole === 'simulated_member_reviewer';
  if (!round.reviewerRole || !approval.independence_kind || !approval.approval_basis
    || simulated !== (approval.independence_kind === 'simulated_member_independent')
    || simulated !== (approval.approval_basis === 'simulated_member_independent_review')) return null;
  const decidedAtUnixMs = round.decidedAtUnixMs ?? null;
  if (review.state === 'rejected') {
    return approval.status === 'missing' ? { state: 'rejected', simulated, decidedAtUnixMs } : null;
  }
  if (review.state !== 'approved' || approval.status !== (simulated ? 'simulated_only' : 'satisfied')
    || facts.verified?.status !== 'satisfied') return null;
  const missing = facts.missing_required_stages;
  if (!Array.isArray(missing) || missing.some((stage) => !['approved', 'merged', 'released_or_delivered'].includes(stage))) return null;
  const result = { state: 'approved' as const, simulated, decidedAtUnixMs };
  const merge = facts.merged?.status === 'pending' && missing.includes('merged');
  if (missing.includes('approved') && !simulated) return null;
  const integration = collaboration.integration;
  // Even a request for an earlier version can still change the repository.
  if (merge && (integration?.state === 'dispatched' || integration?.state === 'unknown')) {
    return { ...result, next: 'confirmMerge' };
  }
  if (missing.includes('approved')) {
    // Default stages describe formal goal closure. Only the published
    // simulation policy can establish a separate task completion path.
    const contract = snapshot.result.data.published_contract;
    const stages = contract?.required_completion_stages;
    const defaultSimulation = contract?.work_id === task.id
      && contract.completion_policy === 'caller_managed_execution_and_simulated_member_review'
      && (stages === undefined || (Array.isArray(stages) && stages.length === 0));
    if (defaultSimulation && candidate === null && missing.length === 1) {
      return { ...result, next: 'completion' };
    }
    if (defaultSimulation && !abnormalLock && candidate && collaboration.delivery_required === true
      && at(collaboration, ['integration_required']) === true
      && at(collaboration, ['delivery_channel', 'registered_for_candidate']) === true
      && facts.implemented?.status === 'satisfied' && facts.post_delivery_risk?.has_risk === false
      && facts.released_or_delivered?.status === 'not_applicable') {
      if (merge && missing.length === 2 && (integration === null
        || (integration?.current_binding === true && (integration.state === 'prepared' || integration.state === 'leased')))) {
        return { ...result, next: 'merge' };
      }
      if (missing.length === 1 && facts.merged?.status === 'satisfied'
        && integration?.state === 'confirmed' && integration.current_binding === true) {
        return { ...result, next: 'completion' };
      }
    }
    return { ...result, next: merge ? 'approvalAndMerge' : 'approval' };
  }
  if (merge) return { ...result, next: 'merge' };
  return facts.released_or_delivered?.status === 'pending' && missing.includes('released_or_delivered')
    ? { ...result, next: 'delivery' } : result;
}

// A later wait can take priority in the headline while the decision still
// retires the earlier submission request.
function showApproval(
  read: NonNullable<ReturnType<typeof matchingTaskRead>>,
  decision: NonNullable<ReturnType<typeof reviewedVersion>>,
) {
  const { task, obs, health, current, snapshot } = read;
  const { decidedAtUnixMs: decidedAt } = decision;
  if (obs.collaboration?.candidate === null) {
    const since = health.wait_since_unix_ms;
    if (since !== task.executionHealth?.wait_since_unix_ms
      || !reportPrecedesEvent(since ?? task.report?.reportedAtUnixMs, decidedAt, current.at_unix_ms)) return false;
  }
  if (health.needs_attention || task.externalWait !== null
    || at(obs, ['waiting_user']) !== false || at(obs, ['dependencies_ready_advisory']) === false) return false;
  const integrating = task.phase === 'integrating';
  if (!integrating && !isReviewPhase(task.phase)) return false;
  if (health.state === 'waiting') return !integrating && ['structured_wait', 'reported_ready'].includes(health.reason ?? '');

  // Review and delivery can continue after the executor's claim expires.
  // Only a report and its matching empty wait list can accompany the decision.
  const report = obs.progress;
  const waits = obs.structured_waits;
  if (!obs.collaboration?.candidate || obs.claim !== null || !settledAttempt(obs, 'expired')
    || report?.contract_matches_current !== true || !Array.isArray(report.blockers) || report.blockers.length
    || waits?.status !== 'provided' || waits.contract_matches_current !== true
    || !Array.isArray(waits.items) || waits.items.length
    || !waits.checkpoint_id || waits.checkpoint_id !== report.checkpoint_id
    || waits.reported_at_unix_ms !== report.reported_at_unix_ms
    || task.report?.reportedAtUnixMs !== report.reported_at_unix_ms) return false;
  const recent = health.state === 'progressing' && health.reason === 'recent_progress_report';
  if (integrating) {
    // The current session reports the handoff. The version-bound review and
    // confirmed merge establish the outcome, never the reporter's role.
    const session = obs.session;
    return recent && decision.next === 'completion' && task.integrated === true
      && health.wait_review_due === false && !hasOtherWait(read)
      && report.phase === task.phase && report.reported_contract_hash === task.contractHash
      && report.stale === false && !task.report?.stale && snapshot.freshness.report_received.status === 'measured'
      && snapshot.freshness.report_received.at_unix_ms === report.reported_at_unix_ms
      && session?.state === 'active' && ['id', 'actor_id', 'client_id'].every((key) =>
        typeof session[key] === 'string' && session[key].trim() !== ''
        && session[key] === at(report.origin, [key === 'id' ? 'session_id' : key]))
      && reportPrecedesEvent(decidedAt, task.report?.reportedAtUnixMs, current.at_unix_ms);
  }
  const reviewer = obs.five_facts?.approved?.reviewer_actor_id;
  return (recent || (health.state === 'unknown' && health.reason === 'no_live_claim'))
    && !!reviewer && at(report.origin, ['actor_id']) === reviewer && report.phase === 'reviewing'
    && (reportPrecedesEvent(decidedAt, task.report?.reportedAtUnixMs, current.at_unix_ms)
      || reportPrecedesEvent(task.report?.reportedAtUnixMs, decidedAt, current.at_unix_ms));
}

export function TaskDetailPage() {
  const { t, i18n } = useTranslation();
  const { task } = useParams();
  const [searchParams] = useSearchParams();
  const { projectKey } = useScope();
  const { revoked } = useRevocation();
  const projects = useQuery(projectsQueryOptions(revoked));
  const defaultProject = projects.data?.projects.length === 1 ? projects.data.projects[0].key : null;
  const project = projectKey || searchParams.get('scope') || defaultProject || '';
  const { back, fromProject, detailState } = useProjectNavigation(project);
  const reviewRoundId = searchParams.get('round');

  const overview = useQuery({
    ...overviewQueryOptions(project, revoked),
    enabled: Boolean(project) && !revoked,
  });
  const overviewModel = useQuery({
    ...overviewModelQueryOptions(project, revoked),
    enabled: Boolean(project) && !revoked,
  });
  const projectGoals = useQuery(projectGoalsQueryOptions(project, revoked));

  const workId = task ?? '';
  const matchedWork = overview.data?.project === project
    ? overview.data.works.find((item) => item.key === workId)
    : undefined;

  const snapshot = useQuery(workSnapshotQueryOptions(
    matchedWork && project ? project : null,
    matchedWork?.key ?? '',
    matchedWork?.workstream_id ?? '',
    revoked,
  ));

  const derivedOverview = useMemo(
    () => (overviewModel.isSuccess && overviewModel.data?.project === project
      && overviewModel.data.freshness?.authoritative?.status === 'measured' && isUsableInboxModel(overviewModel.data)
      ? deriveOverview(overviewModel.data.input)
      : null),
    [overviewModel.data, overviewModel.isSuccess, project],
  );
  const modelTask = useMemo(
    () => {
      const matches = derivedOverview?.tasks.filter((item) => item.id === workId);
      return matches?.length === 1 && matches[0].projectId === project ? matches[0] : null;
    },
    [derivedOverview, workId, project],
  );

  const readList = overview.refetch;
  const readModel = overviewModel.refetch;
  const readSnapshot = snapshot.refetch;
  const handleRetryTaskReads = useCallback(() => {
    // Each project read consumes its own one-shot cache bypass.
    requestFreshProjectRead(project);
    void readList();
    requestFreshProjectRead(project);
    void readModel();
    void readSnapshot();
  }, [project, readList, readModel, readSnapshot]);

  const forbidden = revoked
    || isAuthError(projects.error)
    || isAuthError(overview.error)
    || isAuthError(overviewModel.error)
    || isAuthError(snapshot.error)
    || (project && projects.isSuccess && !projects.data.projects.some((item) => item.key === project));

  const backHref = project ? `/projects/${encodeURIComponent(project)}?tab=plan` : '/projects';
  const snapshotData = snapshot.isSuccess && snapshot.data.result.data.work_id === workId ? snapshot.data.result.data : undefined;
  const current = overviewModel.data?.freshness?.authoritative;
  const overviewSource = overview.data?.freshness?.authoritative;
  const snapshotSource = snapshot.data?.freshness?.authoritative;
  const modelViewer = overviewModel.data?.input?.options?.views?.me?.personId;
  const person = overview.data?.identity?.person_id;
  // Cross-read agreement matters even if both replies were freshly fetched.
  const scopeConflict = (person != null && modelViewer != null && person !== modelViewer)
    || (snapshotData?.contract_hash && matchedWork?.contract_hash && snapshotData.contract_hash !== matchedWork.contract_hash);
  const conflict = scopeConflict || SOURCE_KEYS.some((key) =>
    new Set([current?.[key], overviewSource?.[key], snapshot.data?.result[key], snapshotSource?.[key]]
      .filter((value) => value != null)).size > 1);
  const observation = snapshotData?.observation;
  const { dimensions, sessionActive } = extractFeedbackDimensions({ observation });
  const retried = useRef<string | null>(null);
  const settled = projects.isSuccess && overview.isSuccess && overviewModel.isSuccess && snapshot.isSuccess
    && !overview.isFetching && !overviewModel.isFetching && !snapshot.isFetching;
  const retryScope = JSON.stringify([project, workId, matchedWork?.workstream_id]);
  const canRefresh = !forbidden && !scopeConflict && dimensions.callerVisibility === 'visible';
  useEffect(() => {
    if (!settled) return;
    // Wait for all three responses. A continuous mismatch gets one automatic
    // retry, even if the project revision keeps advancing during that retry.
    if (!conflict) {
      retried.current = null;
    } else if (canRefresh && retried.current !== retryScope) {
      retried.current = retryScope;
      handleRetryTaskReads();
    }
  }, [settled, conflict, canRefresh, retryScope, handleRetryTaskReads]);

  if (forbidden) return <ObservationForbidden />;
  const lastTrustedAtUnixMs = readTrustedTimestamp(snapshot.data)
    ?? readTrustedTimestamp(overviewModel.data)
    ?? readTrustedTimestamp(overview.data);
  const derivedTask = conflict ? null : modelTask;
  const aligned = derivedTask ? derivedOverview : null;
  const derivedStatus: DerivedTaskStatus = resolveTaskStatus({
    workId,
    derivedTask,
    derivedOverview: aligned,
    snapshot: snapshotData,
    waitFreshness: conflict ? null : snapshot.data?.freshness,
    fallbackStatus: matchedWork?.status,
    nowUnixMs: overviewModel.data?.input?.options?.nowUnixMs ?? null,
    stalledAfterDays: overviewModel.data?.input?.options?.stalledAfterDays ?? 1,
  });
  const abnormalLock = hasAbnormalLock(snapshotData, derivedStatus);
  const matched = !conflict && matchedWork && overview.isSuccess
    && overviewModel.isSuccess && snapshot.isSuccess && dimensions.callerVisibility === 'visible'
    ? matchingTaskRead(project, matchedWork, overview.data, overviewModel.data, snapshot.data)
    : null;
  const scoped = abnormalLock ? null : matched;
  const restricted = !aligned && current?.status === 'not_measured';
  const confirmed = scoped && dimensions.clientCapability !== 'unsupported'
    && (scoped.unstarted || scoped.task.phase === 'ready_for_review'
      || (restricted && (sessionActive || scoped.task.runtimeState === 'unclaimed')))
    ? confirmedScopedStatus(scoped, derivedTask) : null;
  const scopedStatus = restricted ? confirmed : null;
  const previousDependency = !!scoped && derivedStatus === 'unknown' && !scopedStatus
    && dimensions.clientCapability !== 'unsupported' && endedDuringDependencyWait(scoped);
  const decision = matched ? reviewedVersion(matched, abnormalLock) : null;
  const reviewed = matched && decision?.state === 'approved' && !showApproval(matched, decision)
    ? null : decision;
  const review = observation?.collaboration?.review;
  // The latest report may still ask for a review which has already passed.
  const pendingReview = ['review', 'returned'].includes(derivedStatus)
    && (aligned || review?.state !== 'approved' || review.current_candidate !== true);
  const integrationRejection = scoped && awaitingIntegrationRepair(scoped.task)
    && derivedStatus !== 'verified' && !pendingReview
    && scoped.obs.five_facts?.merged?.status !== 'satisfied' && !scoped.obs.runtime?.selected_completion_id
    ? deriveTrouble({ snapshot: snapshotData, readState: 'ready', options: { language: i18n.language } })
      .find((fact) => fact.kind === 'integration-rejected')?.text
    : null;
  const awaitingProgress = scopedStatus === 'pickup' || (derivedStatus === 'unknown' && pickedUpWithoutProgress(derivedTask)
    && overview.isSuccess && overviewSource?.status === 'measured' && snapshotSource?.status === 'measured'
    && !abnormalLock && sessionActive && dimensions.callerVisibility === 'visible'
    && dimensions.clientCapability !== 'unsupported' && observation?.progress === null
    && awaitingProgressReport(observation.execution_health));

  const resolvedTitle = derivedTask?.title ?? matchedWork?.title ?? null;
  const pageTitle = resolvedTitle
    ? workLabel(resolvedTitle, { language: i18n.language, recordedTitle: true }).text
    : t('nav.task');

  const ownerRef = derivedTask?.owner;
  const listedTasks = overviewModel.data?.input?.tasks;
  const sources = restricted && listedTasks?.coverage !== 'unread'
    ? listedTasks?.items?.filter(item => item.id === workId) : undefined;
  const listedId = sources?.length === 1 && sources[0].projectId === project ? sources[0].ownerPersonId : null;
  const listedName = listedId && !conflict && overview.isSuccess && overviewModel.isSuccess
    && overviewModel.data.ordering !== 'incomparable' && current?.comparison !== 'incomparable'
    && overviewSource?.status === 'measured' && groupedOwnerMatches(matchedWork, listedId)
    && typeof matchedWork?.owner_person === 'string' && matchedWork.owner_person.trim() !== listedId
    && readsAsName(matchedWork.owner_person) ? matchedWork.owner_person.trim() : null;
  const ownerName = ownerRef && !overview.isError
    ? projectOwnerNames(overviewModel.data, overview.data)(derivedTask) : listedName;
  // An explicit missing executor must not be filled from another snapshot.
  const responsibility = observation?.responsibility;
  const listedRuntime = asObject(at(matchedWork, ['observation_summary', 'runtime']));
  const awaitingExecutor = responsibility?.current_executor == null
    && (responsibility?.pending != null || observation?.runtime === null
      || (listedRuntime?.value === null && listedRuntime.reason === 'no_runtime')
      || derivedStatus === 'ready' || derivedStatus === 'planned');
  const agentLabel = awaitingExecutor || responsibility?.current_executor === null ? null
    : responsibility && Object.hasOwn(responsibility, 'executor_agent_name')
      ? responsibility.executor_agent_name : derivedTask?.agentName ?? matchedWork?.agent;
  const agentName = typeof agentLabel === 'string' && readsAsName(agentLabel.trim()) ? agentLabel.trim() : null;
  const projectList = projects.data?.projects ?? [];
  const matchedProjectIndex = projectList.findIndex((item) => item.key === project);
  const matchedProject = matchedProjectIndex >= 0 ? projectList[matchedProjectIndex] : null;
  const projectDisplayName = matchedProject ? projectLabel(matchedProject, matchedProjectIndex + 1) : null;
  const linkedGoals = resolveLinkedGoals(
    workId,
    derivedTask,
    projectGoals.isError ? [] : projectGoals.data?.result?.data?.items ?? [],
    snapshotData,
    (index) => t('plan.detail.goalFallback', { index }),
  );

  const metaParts: ReactNode[] = [];
  if (ownerName) {
    metaParts.push(
      <span key="owner" className="task-detail-meta-item" data-testid="task-detail-owner">
        <span className="task-detail-meta-label">{t('plan.detail.ownerLabel')}</span>
        {ownerRef?.id ? (
          <Link
            state={detailState}
            to={`/members/${encodeURIComponent(ownerRef.id)}${project ? `?scope=${encodeURIComponent(project)}` : ''}`}
            className="task-detail-meta-link"
          >
            {ownerName}
          </Link>
        ) : (
          <span>{ownerName}</span>
        )}
      </span>,
    );
  }
  if (agentName) {
    metaParts.push(
      <span key="agent" className="task-detail-agent-chip" data-testid="task-detail-agent">
        <BotIcon size={16} strokeWidth={1.5} aria-hidden="true" />
        <span>{agentName}</span>
      </span>,
    );
  }
  const references: ReactNode[] = [];
  if (linkedGoals.length > 0) {
    references.push(
      <span key="goals" className="task-detail-meta-item" data-testid="task-detail-goals">
        <span className="task-detail-meta-label">{t('plan.detail.goalsLabel')}</span>
        {linkedGoals.map((goal, idx) => (
          <Link
            key={goal.id}
            state={detailState}
            to={`/goals/${encodeURIComponent(goal.id)}?scope=${encodeURIComponent(project)}`}
            className="task-detail-meta-link"
          >
            {goal.label === goal.id ? t('plan.detail.goalFallback', { index: idx + 1 })
              : workLabel(goal.label, { language: i18n.language, fallback: t('plan.detail.goalFallback', { index: idx + 1 }) }).text}
          </Link>
        ))}
      </span>,
    );
  }
  if (project && projectDisplayName) {
    references.unshift(
      <span key="project" className="task-detail-meta-item" data-testid="task-detail-project">
        <span className="task-detail-meta-label">{t('plan.detail.projectLabel')}</span>
        <Link to={projectPath(project)} className="task-detail-meta-link">
          {projectDisplayName}
        </Link>
      </span>,
    );
  }

  const isLoading = projects.isPending || (Boolean(project) && overview.isPending && !matchedWork);

  return (
    <div className="task-detail-page" data-testid="page-task-detail">
      <PageHeader
        variant="detail"
        title={pageTitle}
        meta={!isLoading && metaParts.length > 0 ? (
          <div className="task-detail-meta" data-testid="task-detail-meta">
            {metaParts.map((part, idx) => (
              <Fragment key={idx}>
                {idx > 0 ? <span className="task-detail-meta-sep" aria-hidden="true">·</span> : null}
                {part}
              </Fragment>
            ))}
          </div>
        ) : undefined}
        onBack={() => back(backHref)}
        backLabel={fromProject ? t('projectViews.return') : project ? t('plan.detail.backToPlan') : t('project.backToAll')}
      />

      {isLoading ? (
        <div className="task-detail-loading"><Spin /></div>
      ) : !project && projectList.length > 1 ? (
        <Notice tone="info" title={t('projectViews.pickProject')}>
          {projectList.map((entry, index) => {
            const next = new URLSearchParams(searchParams);
            next.set('scope', entry.key);
            return <p key={entry.key}><Link to={{ search: next.toString() }}>{projectLabel(entry, index + 1)}</Link></p>;
          })}
        </Notice>
      ) : !matchedWork ? (
        <Notice tone="warning">{overview.isError || overview.data?.coverage?.truncated
          ? t('workPlan.partialDescription') : t('projectViews.unavailable')}</Notice>
      ) : (
        <>
          {conflict && dimensions.callerVisibility !== 'permission_restricted' ? (
            <div data-testid="task-version-conflict">
              <Notice
                tone="warning"
                title={t('plan.detail.feedback.cannotConfirmProgress')}
                extra={(
                  <Button
                    size="small"
                    onClick={handleRetryTaskReads}
                    data-testid="conflict-retry-button"
                  >
                    {t('plan.detail.feedback.retry')}
                  </Button>
                )}
              >
                {lastTrustedAtUnixMs != null ? (
                  <span data-testid="conflict-last-trusted-at">
                    {t('plan.detail.feedback.lastTrustedAt', {
                      time: new Intl.DateTimeFormat(i18n.language, { dateStyle: 'medium', timeStyle: 'short' })
                        .format(lastTrustedAtUnixMs),
                    })}
                  </span>
                ) : null}
              </Notice>
            </div>
          ) : null}
          {!overviewModel.isPending && abnormalLock ? (
            <Notice tone="warning">{t('inbox.page.recovery')}</Notice>
          ) : null}

          <ObservationErrorBoundary
            serverReceived={Boolean(snapshotData?.observation?.progress)}
            lastTrustedAtUnixMs={lastTrustedAtUnixMs}
            diagnosticContext={{ project, workId }}
            onRetry={handleRetryTaskReads}
            resetKey={`${project}:${workId}`}
          >
            <WorkDetailPanel
              key={JSON.stringify([project, workId, reviewRoundId])}
              project={project}
              work={matchedWork}
              overview={aligned && overviewModel.isSuccess ? overviewModel.data.input : undefined}
              focus={{
                status: reviewed?.state === 'rejected' ? 'returned'
                  : scopedStatus === 'pickup' ? 'unknown' : scopedStatus ?? derivedStatus,
                reviewDecisionAtUnixMs: decision?.decidedAtUnixMs,
                reviewed,
                previousDependency,
                unstarted: confirmed === 'ready',
                awaitingProgress: !integrationRejection && awaitingProgress,
                integrationRejection,
                waits: aligned?.waits.filter((wait) => wait.task === derivedTask) ?? [],
                unavailable: !overviewModel.isPending && !aligned && !scopedStatus && !previousDependency && !integrationRejection && !reviewed,
                loading: overviewModel.isPending,
              }}
              references={references.length ? references : undefined}
              reviewRoundId={reviewRoundId}
              hideHeader
              hideGoals={linkedGoals.length > 0}
              revisionConflict={conflict}
              lastTrustedAtUnixMs={lastTrustedAtUnixMs}
              onRetry={handleRetryTaskReads}
            />
          </ObservationErrorBoundary>
        </>
      )}
    </div>
  );
}
