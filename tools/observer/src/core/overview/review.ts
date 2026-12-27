import type { OverviewInput, OverviewReviewRound } from './types';

export function isReviewPhase(phase?: string | null): boolean {
  return phase === 'ready_for_review' || phase === 'reviewing';
}

/** Select the latest round before checking its binding. Never fall back to an older decision. */
export function latestReviewRound(
  rounds: OverviewInput['reviewRounds'],
  taskId: string,
): OverviewReviewRound | null {
  if (rounds.coverage !== 'complete') return null;
  let latest: OverviewReviewRound | null = null;
  let highest = 0;
  for (const round of rounds.items) {
    if (round.taskId !== taskId) continue;
    const index = round.roundIndex;
    if (!['open', 'approved', 'rejected', 'invalidated'].includes(round.state ?? '')
      || round.current == null || index == null || !Number.isSafeInteger(index) || index < 1) return null;
    if (index < highest) continue;
    latest = index === highest ? null : round;
    highest = index;
  }
  return latest;
}

export function latestCurrentReview(
  rounds: OverviewInput['reviewRounds'],
  taskId: string,
): OverviewReviewRound | null {
  const latest = latestReviewRound(rounds, taskId);
  return latest?.current === true && (latest.state === 'approved' || latest.state === 'rejected') ? latest : null;
}
