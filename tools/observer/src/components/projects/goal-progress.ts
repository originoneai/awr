import type { TFunction } from 'i18next';
import type { UsageRollupSummary } from '../../lib/types';

export interface GoalProgress {
  active_tasks: number;
  completed: number;
  independently_verified: number;
  personal_verified?: number;
  stale_completions: number;
  return_count: number;
  rework_count: number;
  shared_tasks: number;
}

export interface GoalEffort extends UsageRollupSummary {
  coverage: {
    duration_status: 'complete' | 'partial' | 'not_collected';
    usage_status: 'complete' | 'partial' | 'not_collected';
    tasks_without_sessions: number;
  };
}

export function goalProgressText(progress: GoalProgress, hidden: number, t: TFunction) {
  const personalVerified = progress.personal_verified ?? 0;
  // Goal receipts combine several review methods, including simulated reviews.
  // Only the completion and personal baseline counts have an unambiguous meaning here.
  return [
    progress.active_tasks
      ? personalVerified > 0
        ? t('goals.completedWithPersonal', {
          done: progress.completed,
          total: progress.active_tasks,
          personal: personalVerified,
        })
        : t('goals.completed', {
          done: progress.completed, total: progress.active_tasks,
        })
      : t('goals.noCurrentTasks'),
    hidden > 0 ? t('goals.visibleOnly') : null,
    progress.stale_completions ? t('goals.stale', { count: progress.stale_completions }) : null,
    progress.return_count ? t('goals.returns', { returned: progress.return_count, rework: progress.rework_count }) : null,
  ].filter(Boolean).join(' · ');
}

/** Use the full authorized rollup. Previews and parallel sessions cannot be added together. */
export function goalEffortText(effort: GoalEffort, shared: number, t: TFunction, language: string) {
  const { tokens, duration, coverage } = effort;
  const number = new Intl.NumberFormat(language);
  const amount = (value: number | null) => value == null ? t('goals.unrecorded') : number.format(value);
  const time = (ms: number) => ms > 0 && ms < 60_000 ? t('goals.underMinute')
    : t('goals.minutes', { value: number.format(Math.floor(ms / 60_000)) });
  const timed = duration.summed_ms != null && duration.wall_clock_ms != null
    ? t('goals.duration', { summed: time(duration.summed_ms), elapsed: time(duration.wall_clock_ms) })
    : t('goals.noDuration');
  const usage = tokens.status === 'not_collected' ? t('goals.noUsage')
    : t('goals.usage', { input: amount(tokens.input_tokens), output: amount(tokens.output_tokens) });
  return [
    coverage.duration_status === 'partial' ? t('goals.partial', { text: timed }) : timed,
    coverage.usage_status === 'partial' ? t('goals.partial', { text: usage }) : usage,
    coverage.tasks_without_sessions ? t('goals.missing', { count: coverage.tasks_without_sessions }) : null,
    shared ? t('goals.shared', { count: shared }) : null,
    t('goals.noBill'),
  ].filter(Boolean).join(' · ');
}
