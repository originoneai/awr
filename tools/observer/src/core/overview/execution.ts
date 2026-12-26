import type { DerivedTask, OverviewTask } from './types';

/** A follow-up is advisory. It grants no control over the work. */
export interface ExecutionHealth {
  state: string;
  reason?: string;
  needs_attention: boolean;
  wait_review_due: boolean;
  wait_since_unix_ms: number | null;
}

/** A decision supersedes an instruction only when the service timestamps establish that order. */
export function reportPrecedesReview(
  reportedAt: unknown,
  decidedAt: number | null | undefined,
  observedAt: number | null | undefined,
): boolean {
  return typeof reportedAt === 'number' && Number.isSafeInteger(reportedAt) && reportedAt >= 0
    && decidedAt != null && Number.isSafeInteger(decidedAt) && reportedAt < decidedAt
    && observedAt != null && Number.isSafeInteger(observedAt) && decidedAt <= observedAt;
}

export function awaitingProgressReport(health?: ExecutionHealth | null) {
  return health?.state === 'unknown' && health.reason === 'awaiting_progress_report';
}

/** A failed merge can still need attention after the executor releases the task. */
export function awaitingIntegrationRepair(task: OverviewTask) {
  return task.integrationRejected === true && task.integrated === false
    && ['unclaimed', 'claimed', 'in_progress', 'blocked'].includes(task.runtimeState ?? '')
    && task.definitionState !== 'draft' && !historicalState(task.definitionState)
    && task.executionHealth?.state !== 'recovery' && task.executionHealth?.state !== 'completed';
}

/** This wait was reported for the work, not inferred from an outstanding claim. */
export function waitingAfterRelease(task: OverviewTask) {
  return task.runtimeState === 'unclaimed' && task.definitionState !== 'draft'
    && task.executionHealth?.state === 'waiting'
    && ['structured_wait', 'reported_blocker', 'reported_dependency'].includes(task.executionHealth.reason ?? '')
    && ['blocked', 'waiting_dependency', 'waiting_user'].includes(task.phase ?? '')
    && task.report?.completed === false && task.report.stale !== true;
}

/** Pickup is a display fact. It does not establish progress or a reported completion. */
export function pickedUpWithoutProgress(task?: DerivedTask | null) {
  return task?.status === 'unknown'
    && task.unknownReasons.length === 1 && task.unknownReasons[0] === 'execution-unconfirmed'
    && awaitingProgressReport(task.executionHealth);
}

export function followUp(health?: ExecutionHealth | null) {
  if (health?.needs_attention !== true) return null;
  switch (health.state) {
    case 'recovery': return 'recovery';
    case 'silent': return 'execution_silent';
    case 'activity_without_progress': return 'activity_without_progress';
    case 'waiting':
      if (health.wait_review_due !== true) return null;
      if (health.reason === 'review_pending') return 'review_due';
      if (health.reason === 'reported_ready') return 'reported_ready';
      if (health.reason === 'reported_dependency') return 'dependency_due';
      return 'wait_review_due';
    default: return null;
  }
}

export function historicalState(status?: string | null) {
  switch (status?.trim().toLowerCase()) {
    case 'cancelled':
    case 'canceled': return 'cancelled';
    case 'archived':
    case 'retired': return 'archived';
    default: return null;
  }
}
