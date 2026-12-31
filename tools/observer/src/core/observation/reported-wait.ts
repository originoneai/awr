import type { TeamFreshness, WorkSnapshotData } from '../../lib/types';
import { reportPrecedesEvent } from '../overview/execution';

export type ReportedWaitState = 'current' | 'previous' | 'unconfirmed';

// The work-wide wait and the executor's progress can come from different
// checkpoints. Only the matching report can supply the wait's stale flag.
export function reportedWaitState(
  observation: WorkSnapshotData['observation'],
  freshness?: TeamFreshness | null,
): ReportedWaitState {
  const waits = observation?.structured_waits;
  if (waits?.status !== 'provided' || !waits.items?.length || waits.contract_matches_current !== true
    || observation?.runtime?.selected_completion_id) return 'previous';

  if (typeof waits.checkpoint_id !== 'string' || !waits.checkpoint_id.trim()) return 'unconfirmed';
  const progress = observation?.progress;
  const same = waits.checkpoint_id === progress?.checkpoint_id;
  if (same && (progress.stale === true || progress.contract_matches_current === false
    || freshness?.report_received?.status === 'stale')) return 'previous';

  const observedAt = freshness?.authoritative?.at_unix_ms;
  const at = waits.reported_at_unix_ms;
  if (freshness?.authoritative?.status !== 'measured' || observedAt == null || !Number.isSafeInteger(observedAt)
    || at == null || !Number.isSafeInteger(at) || at < 0) return 'unconfirmed';
  const limit = observation?.reporting?.stale_after_ms;
  const timed = typeof limit === 'number' && Number.isSafeInteger(limit) && limit > 0;
  if (at > observedAt || (timed && observedAt - at > limit)) return 'previous';
  if (same) {
    return progress.stale === false && progress.contract_matches_current === true && progress.reported_at_unix_ms === at
      && freshness.report_received?.status !== 'failed'
      ? 'current' : 'unconfirmed';
  }
  if (progress?.contract_matches_current === true && progress.stale === false
    && typeof progress.reported_at_unix_ms === 'number'
    && reportPrecedesEvent(at, progress.reported_at_unix_ms, observedAt)) return 'previous';
  if (progress && (typeof progress.checkpoint_id !== 'string' || !progress.checkpoint_id.trim()
    || !reportPrecedesEvent(progress.reported_at_unix_ms, at, observedAt))) return 'unconfirmed';
  return timed ? 'current' : 'unconfirmed';
}
