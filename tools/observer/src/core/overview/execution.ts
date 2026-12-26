import type { DerivedTask } from './types';

/** A follow-up is advisory. It grants no control over the work. */
export interface ExecutionHealth {
  state: string;
  reason?: string;
  needs_attention: boolean;
  wait_review_due: boolean;
  wait_since_unix_ms: number | null;
}

export function awaitingProgressReport(health?: ExecutionHealth | null) {
  return health?.state === 'unknown' && health.reason === 'awaiting_progress_report';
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
