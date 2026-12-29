import type { CompletionCounts } from '../display/CompletionBar';
import type { DerivedTaskStatus, OverviewReviewRound, OverviewTask } from '../../core/overview';
import { awaitingIntegrationRepair } from '../../core/overview/execution';
import { isReviewPhase, latestCurrentReview } from '../../core/overview/review';
import { compareAuthoritative, hasAuthoritativeMeasurement } from '../../lib/contract';
import { at } from '../../lib/json';
import type { TeamOverviewResponse, TeamWork } from '../../lib/types';
import type { ProjectListModel } from './project-list-model';

export type WorkOutcome = 'recorded' | 'approved' | 'integration-rejected' | null;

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

export function rowOutcome(
  status: DerivedTaskStatus, source: OverviewTask | undefined, review: OverviewReviewRound | null | undefined,
): WorkOutcome {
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

export function incompleteWorkScope(overview?: TeamOverviewResponse) {
  const coverage = overview?.coverage;
  return Boolean(coverage && (coverage.scope.status === 'failed' || coverage.scope.truncated
    || coverage.failed > 0 || coverage.truncated));
}

// Match reports and reviews to the same work before using them for display.
export function workProgress(
  projectKey: string, overview: TeamOverviewResponse | undefined,
  model: ProjectListModel | undefined, modelTasksComplete: boolean,
) {
  const orderingIncomparable = model?.ordering === 'incomparable';
  const modelPlane = model?.freshness.authoritative;
  const groupedPlane = overview?.freshness.authoritative;
  const current = !orderingIncomparable && modelPlane?.status !== 'stale' && modelPlane?.status !== 'failed';
  // Activity can be viewer-only even with a complete task read. Compare versions
  // only when both responses include an authoritative measurement.
  const measured = hasAuthoritativeMeasurement(modelPlane) && hasAuthoritativeMeasurement(groupedPlane);
  const modelNewer = measured && compareAuthoritative(modelPlane, groupedPlane) === 'keep';
  const useFacts = current && modelTasksComplete
    && (!measured || compareAuthoritative(groupedPlane, modelPlane) === 'replace');
  const reviewsByTask = reviewByTask(useFacts ? model : undefined);
  const tasks = model?.input.tasks;
  const sources = new Map<string, OverviewTask>();
  for (const task of tasks?.items ?? []) {
    if (task.id && task.projectId === projectKey) sources.set(task.id, task);
  }

  function facts(id: string, work?: TeamWork) {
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
    const review = source ? reviewsByTask.get(id) : undefined;
    // With restricted activity the reads may be unordered. Do not revive an
    // earlier handoff over a completion or a current integration rejection.
    if (!modelNewer && work && review?.state === 'approved' && source?.runtimeState !== 'completed'
      && (work.status === 'completed' || (at(groupedOutcome, ['value', 'integration', 'current_binding']) === true
        && at(groupedOutcome, ['value', 'integration', 'state']) === 'rejected'))) {
      return { source, review: null };
    }
    return { source, review };
  }

  return { facts, modelPlane, groupedPlane, measured, modelNewer, useFacts, sourceCount: sources.size };
}

interface ProgressRow {
  status: DerivedTaskStatus;
  outcome?: WorkOutcome;
}

// An approval proves that work has started. It does not prove delivery.
export function unknownProgress(task: ProgressRow) {
  return task.status === 'unknown' && task.outcome !== 'approved';
}

export function completionCountsForTasks(
  tasks: readonly ProgressRow[],
  statusesComplete: boolean,
): CompletionCounts | null {
  if (!statusesComplete) return null;
  if (tasks.some(unknownProgress)) return null;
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
