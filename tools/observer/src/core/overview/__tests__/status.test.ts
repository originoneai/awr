import { describe, expect, it } from 'vitest';
import { deriveOverview, TASK_STATUSES } from '../index';
import type { OverviewInput, OverviewTask } from '../index';
import {
  DAY,
  NOW,
  baseTask,
  complete,
  decision,
  dependency,
  makeInput,
  reviewRound,
  startedTask,
  supportedAcceptance,
} from './factories';

function one(task: OverviewTask, overrides: Partial<OverviewInput> = {}) {
  const result = deriveOverview(makeInput({
    tasks: complete([task]),
    ...overrides,
  }));
  return result.tasks[0];
}

function verifiedTask() {
  return startedTask('verified', {
    acceptance: supportedAcceptance(2),
    report: { completed: true, reportedAtUnixMs: NOW - DAY },
    submittedResultAtUnixMs: NOW - 2 * DAY,
    integrated: true,
    agentActive: false,
  });
}

function verifiedInput(rounds = [reviewRound('verified', 'approved')]) {
  return { reviewRounds: complete(rounds) };
}

describe('nine task states', () => {
  it('derives verified only from criterion evidence, independent approval and integration together', () => {
    const task = one(verifiedTask(), verifiedInput());
    expect(task.status).toBe('verified');
    expect(task.verification).toEqual({
      everyCriterionSupported: true,
      independentReviewApproved: true,
      integrated: true,
    });
  });

  it.each([true, null])('counts a recorded simulated completion over an earlier wait (integrated: %s)', (integrated) => {
    const task = startedTask('handoff', {
      runtimeState: 'completed', phase: 'waiting_dependency', integrated, agentActive: false,
      acceptance: undefined, simulatedCompletion: true,
      executionHealth: { state: 'completed', reason: 'recorded_completion', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    });
    const round = reviewRound('handoff', 'approved', { reviewerRole: 'simulated_member_reviewer', independent: undefined });
    const rounds = { reviewRounds: complete([round]) };
    expect(one(task, rounds)).toMatchObject({ status: 'claimed', verification: { independentReviewApproved: null, integrated } });
    expect(one({ ...task, report: null }, rounds).status).toBe('claimed');
    for (const change of [
      { simulatedCompletion: false }, { runtimeState: 'claimed' }, { executionHealth: undefined },
      { integrated: false }, { integrationRejected: true },
    ]) expect(one({ ...task, ...change }, rounds).status).toBe('unknown');
    expect(one(task, { reviewRounds: { coverage: 'partial', reason: 'permission-restricted', items: [round] } }).status).toBe('unknown');
    for (const [state, expected] of [['rejected', 'returned'], ['open', 'review'], ['invalidated', 'unknown']] as const) {
      expect(one(task, { reviewRounds: complete([{ ...round, state }]) }).status).toBe(expected);
    }
  });

  it('does not upgrade a simulated receipt to independent approval even with full evidence and conflicting flags', () => {
    const round = reviewRound('verified', 'approved', { reviewerRole: 'simulated_member_reviewer', independent: true });
    const derived = one({
      ...verifiedTask(), runtimeState: 'completed', simulatedCompletion: true,
      executionHealth: { state: 'completed', reason: 'recorded_completion', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    }, verifiedInput([round]));
    expect(derived.status).toBe('claimed');
    expect(derived.verification.independentReviewApproved).not.toBe(true);
  });

  it.each(['reviewing', 'ready_for_review', 'waiting_dependency', 'blocked', 'testing', undefined])(
    'never treats a simulated approval as independent in phase %s', (phase) => {
      const round = reviewRound('verified', 'approved', { reviewerRole: 'simulated_member_reviewer', independent: true });
      const result = one({
        ...verifiedTask(), phase, runtimeState: 'claimed', report: { completed: false },
      }, verifiedInput([round]));
      expect(result.status).not.toBe('verified');
      expect(result.verification.independentReviewApproved).toBeNull();
    },
  );

  it('preserves a recorded verification separately from the identity of the reviewer', () => {
    const reviews = verifiedInput([reviewRound('verified', 'approved', { reviewerRole: 'simulated_member_reviewer' })]);
    const recorded = { ...verifiedTask(), verifiedAtUnixMs: NOW - 1000 };
    const verified = { status: 'verified', verification: { independentReviewApproved: null } };
    expect(one(recorded, reviews)).toMatchObject(verified);
    expect(one({ ...recorded, runtimeState: 'completed', completionVerified: true }, reviews)).toMatchObject(verified);
    for (const change of [
      { verifiedAtUnixMs: null }, { verifiedAtUnixMs: NOW + 1 }, { report: { completed: false } },
      { runtimeState: 'claimed' }, { runtimeState: 'completed' }, { integrated: false }, { acceptance: [] },
    ]) {
      const result = one({ ...recorded, ...change }, reviews);
      expect(result.status).not.toBe('verified');
      expect(result.verification.independentReviewApproved).toBeNull();
    }
  });

  it.each(['ready_for_review', 'reviewing'])('keeps live waits after the review in %s', (phase) => {
    const task = startedTask('export', {
      runtimeState: 'claimed', phase,
      executionHealth: {
        state: 'waiting', reason: 'structured_wait', needs_attention: true, wait_review_due: true,
        wait_since_unix_ms: NOW - 200,
      },
    });
    const reviewRounds = complete([reviewRound('export', 'approved', { decidedAtUnixMs: NOW - 100 })]);
    expect(one(task, { reviewRounds, decisions: complete([decision('export')]) }).status).toBe('waiting');
    expect(one(task, { reviewRounds, dependencies: complete([dependency('export', 'file')]) }).status).toBe('waiting');
    expect(one({ ...task, externalWait: { party: 'Supplier' } }, { reviewRounds }).status).toBe('waiting');
    task.executionHealth!.wait_since_unix_ms = NOW - 100;
    expect(one(task, { reviewRounds }).status).toBe('waiting');
  });

  it('derives reported complete without a submitted result as claimed', () => {
    const task = one(startedTask('claimed', {
      report: { completed: true, reportedAtUnixMs: NOW - DAY },
      submittedResultAtUnixMs: null,
      agentActive: false,
    }));
    expect(task.status).toBe('claimed');
    expect(one(startedTask('claimed', { report: { completed: true, reportedAtUnixMs: NOW - DAY } }), {
      reviewRounds: complete([reviewRound('claimed', 'open')]),
    }).status).toBe('review');
  });

  it('uses the latest current rejected round for returned', () => {
    const task = one(startedTask('returned', { submittedResultAtUnixMs: NOW - DAY }), {
      reviewRounds: complete([
        reviewRound('returned', 'approved', { id: 'historical', roundIndex: 1, current: false }),
        reviewRound('returned', 'rejected', { id: 'current', roundIndex: 2 }),
      ]),
    });
    expect(task.status).toBe('returned');
  });

  it('uses the latest current open round for review', () => {
    const task = one(startedTask('review', { submittedResultAtUnixMs: NOW - DAY }), {
      reviewRounds: complete([
        reviewRound('review', 'rejected', { id: 'historical', roundIndex: 1, current: false }),
        reviewRound('review', 'open', { id: 'current', roundIndex: 2 }),
      ]),
    });
    expect(task.status).toBe('review');
  });

  it('uses fresh report or activity time for running', () => {
    expect(one(startedTask('running')).status).toBe('running');
    const noReportTime = startedTask('running', { report: { completed: false, reportedAtUnixMs: null } });
    expect(one(noReportTime, {
      activity: complete([{ id: 'event', taskId: 'running', atUnixMs: NOW - 1000 }]),
    }).status).toBe('running');
  });

  it('applies the caller threshold at the exact boundary and has no hidden default', () => {
    const old = startedTask('stalled', {
      report: { completed: false, reportedAtUnixMs: NOW - 3 * DAY },
    });
    expect(one(old).status).toBe('stalled');
    expect(one(old, { options: { nowUnixMs: NOW, stalledAfterDays: 4 } }).status).toBe('running');
    expect(one(old, { options: { nowUnixMs: NOW, stalledAfterDays: 2 } }).status).toBe('stalled');
    expect(() => deriveOverview(makeInput({ options: { nowUnixMs: NOW } as OverviewInput['options'] })))
      .toThrow('stalled threshold');
  });

  it('distinguishes started dependency waits, outside waits and decision waits', () => {
    expect(one(startedTask('waiting'), { dependencies: complete([dependency('waiting', 'provider')]) }).status)
      .toBe('waiting'); // The wait is known; its graph impact remains unknown and is tested separately.
    const tasks = [startedTask('consumer'), baseTask('provider')];
    expect(deriveOverview(makeInput({
      tasks: complete(tasks), dependencies: complete([dependency('consumer', 'provider')]),
    })).tasks[0].status).toBe('waiting');
    expect(one(baseTask('outside', {
      externalWait: { party: 'Outside Example', what: 'Confirm a synthetic value', sinceUnixMs: NOW - DAY },
    })).status).toBe('waiting');
    expect(one(baseTask('decider'), { decisions: complete([decision('decider')]) }).status).toBe('waiting');
  });

  it('uses present work state after a delivery is withdrawn, even when the last report says delivered', () => {
    const reopened = baseTask('revision', {
      definitionState: 'enabled', runtimeState: 'unclaimed', phase: 'delivered',
      acceptance: undefined, acceptanceCount: 2, integrated: undefined, submittedResultAtUnixMs: undefined,
      report: { completed: true, reportedAtUnixMs: NOW - DAY },
      executionHealth: { state: 'inactive', reason: 'claim_not_live', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    });
    const retired = reviewRound('revision', 'approved', { current: false });
    const earlier = { reviewRounds: complete([retired]) };
    expect(one(reopened, earlier).status).toBe('ready');

    const waiting = baseTask('consumer', {
      ...reopened, id: 'consumer',
      report: { completed: true, stale: true, reportedAtUnixMs: NOW - DAY },
      executionHealth: { state: 'waiting', reason: 'structured_wait', needs_attention: false, wait_review_due: false, wait_since_unix_ms: NOW - DAY },
    });
    const result = deriveOverview(makeInput({
      tasks: complete([reopened, waiting]),
      dependencies: complete([dependency('consumer', 'revision')]),
      reviewRounds: complete([retired, reviewRound('consumer', 'approved', { current: false })]),
    }));
    expect(result.tasks.map(task => task.status)).toEqual(['ready', 'waiting']);
    expect(result.taskCounts.byStatus.claimed.count).toBe(0);
    expect(result.taskCounts.byStatus.verified.count).toBe(0);
  });

  it('requires positive evidence of a retired approval before dismissing a delivery report', () => {
    const task = baseTask('revision', {
      definitionState: 'enabled', runtimeState: 'unclaimed', phase: 'delivered',
      report: { completed: true, reportedAtUnixMs: NOW - DAY },
      submittedResultAtUnixMs: undefined, integrated: undefined,
      executionHealth: { state: 'inactive', reason: 'claim_not_live', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    });
    const old = reviewRound('revision', 'approved', { current: false });
    const retired = { reviewRounds: complete([old]) };
    expect(one(task).status).toBe('unknown');
    expect(one(task, { reviewRounds: { coverage: 'partial', reason: 'permission-restricted', items: [old] } }).status).toBe('unknown');
    expect(one(task, { reviewRounds: complete([{ ...old, current: true }]) }).status).toBe('unknown');
    expect(one({ ...task, integrated: true }, retired).status).toBe('unknown');
    expect(one({ ...task, integrated: false }, retired).status).toBe('unknown');
    expect(one({ ...task, integrated: false, integrationRejected: true }, retired).status).toBe('waiting');
    expect(one({ ...task, submittedResultAtUnixMs: NOW - 500 }, retired).status).toBe('unknown');
    expect(one({ ...task, runtimeState: 'claimed', started: true }, retired).status).toBe('unknown');
    expect(one({ ...task, executionHealth: { ...task.executionHealth!, state: 'recovery' } }, retired).status).toBe('unknown');
    expect(one(task, { reviewRounds: complete([old, reviewRound('revision', 'open', { roundIndex: 2 })]) }).status).toBe('review');
  });

  it('distinguishes ready from planned using written criteria and upstream state', () => {
    expect(one(baseTask('ready')).status).toBe('ready');
    expect(one(baseTask('planned', { acceptance: [] })).status).toBe('planned');
    expect(deriveOverview(makeInput({
      tasks: complete([baseTask('consumer'), baseTask('provider')]),
      dependencies: complete([dependency('consumer', 'provider')]),
    })).tasks[0].status).toBe('planned');
    expect(deriveOverview(makeInput({
      tasks: complete([baseTask('consumer'), baseTask('provider')]),
      dependencies: complete([dependency('consumer', 'provider', { satisfied: true })]),
    })).tasks[0].status).toBe('ready');
  });

  it('exports exactly the nine prototype statuses, with unknown kept separate', () => {
    expect(TASK_STATUSES).toEqual([
      'verified', 'claimed', 'returned', 'review', 'running', 'stalled', 'waiting', 'ready', 'planned',
    ]);
    expect(one(baseTask('unknown', { started: undefined })).status).toBe('unknown');
  });
});

describe('verified and unknown guards', () => {
  it.each([
    ['one criterion lacks evidence', verifiedTask(), [reviewRound('verified', 'approved')], (task: OverviewTask) => {
      task.acceptance = [{ evidence: [{ passed: true, current: true }] }, { evidence: [] }];
    }],
    ['evidence passed only on an old candidate', verifiedTask(), [reviewRound('verified', 'approved')], (task: OverviewTask) => {
      task.acceptance = [{ evidence: [{ passed: true, current: false }] }];
    }],
    ['review is not independent', verifiedTask(), [reviewRound('verified', 'approved', { independent: false })], undefined],
    ['reviewer is the author', verifiedTask(), [reviewRound('verified', 'approved', { reviewerPersonId: 'person-a' })], undefined],
    ['result is not integrated', verifiedTask(), [reviewRound('verified', 'approved')], (task: OverviewTask) => {
      task.integrated = false;
    }],
    ['integration is unknown', verifiedTask(), [reviewRound('verified', 'approved')], (task: OverviewTask) => {
      task.integrated = undefined;
    }],
  ])('does not call a task verified when %s', (_name, original, rounds, mutate) => {
    const task = structuredClone(original);
    mutate?.(task);
    const result = one(task, { reviewRounds: complete(rounds) });
    expect(result.status).not.toBe('verified');
    expect(result.status).toBe('unknown');
  });

  it('withholds conflicting or incomplete review decisions regardless of response order', () => {
    const approved = reviewRound('verified', 'approved');
    const rejected = reviewRound('verified', 'rejected');
    const histories: OverviewInput['reviewRounds'][] = [
      complete([rejected, approved]), complete([approved, rejected]),
      complete([approved, { ...rejected, roundIndex: null }]),
      complete([approved, { ...rejected, roundIndex: 2, current: null }]),
      { coverage: 'partial', reason: 'permission-restricted', items: [approved] },
      { coverage: 'partial', reason: 'truncated', items: [rejected] },
    ];
    for (const reviewRounds of histories) {
      const task = one(verifiedTask(), { reviewRounds });
      expect(task.status).toBe('unknown');
      expect(task.verification.independentReviewApproved).toBeNull();
    }
  });

  it('does not reuse an older decision when the latest round lost its binding', () => {
    const latest = reviewRound('verified', 'approved', { roundIndex: 2, current: false });
    for (const state of ['approved', 'rejected']) {
      const task = one(verifiedTask(), verifiedInput([latest, reviewRound('verified', state)]));
      expect(task.status).toBe('unknown');
      expect(task.verification.independentReviewApproved).not.toBe(true);
    }
  });

  it('keeps activity time unknown rather than converting it to zero age', () => {
    expect(one(startedTask('unknown-time', { report: { completed: false, reportedAtUnixMs: null } })).status)
      .toBe('unknown');
  });

  it('does not call an old task stalled while newer activity may be unread', () => {
    const old = startedTask('partial-activity', {
      report: { completed: false, reportedAtUnixMs: NOW - 10 * DAY },
    });
    expect(one(old).status).toBe('stalled');
    expect(one(old, { activity: { coverage: 'unread', reason: 'read-failed' } }).status).toBe('unknown');
  });

  it('keeps recent rework in progress after the execution ends without counting a live agent', () => {
    const task = startedTask('revision', {
      runtimeState: 'claimed',
      phase: 'reworking',
      report: { completed: false, reportedAtUnixMs: NOW - 75_000 },
      lastCheckpointAtUnixMs: NOW - 75_000,
      executionHealth: { state: 'inactive', reason: 'execution_ended', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    });
    const limited = { activity: { coverage: 'unread', reason: 'permission-restricted' } } as const;
    expect(one(task, limited)).toMatchObject({ status: 'running', agentActive: false });
    expect(one(task, { decisions: complete([decision('revision')]) }).status).toBe('waiting');
    expect(one({ ...task, report: null, lastCheckpointAtUnixMs: null }).status).toBe('unknown');
    const old = { ...task, lastCheckpointAtUnixMs: NOW - 3 * DAY, report: { completed: false, reportedAtUnixMs: NOW - 3 * DAY } };
    expect(one(old).status).toBe('stalled');
    expect(one(old, limited).status).toBe('unknown');
    expect(one({ ...old, lastCheckpointAtUnixMs: NOW - 1000 }).status).not.toBe('stalled');
    expect(one({ ...task, report: { completed: false, reportedAtUnixMs: NOW + 1 } }).status).toBe('unknown');
  });

  it('shows reported waits after a merge or an ended attempt without inventing a dependency or completion', () => {
    const task = startedTask('search', {
      runtimeState: 'claimed', phase: 'waiting_dependency', acceptance: undefined, acceptanceCount: 1,
      report: { completed: false, reportedAtUnixMs: NOW - 60_000 },
      executionHealth: { state: 'inactive', reason: 'execution_ended', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    });
    const merged = startedTask('filters', {
      ...task, id: 'filters', integrated: true,
      executionHealth: { ...task.executionHealth!, state: 'waiting', reason: 'reported_ready' },
    });
    const approval = reviewRound('filters', 'approved', { reviewerRole: 'simulated_member_reviewer', independent: undefined });
    const result = deriveOverview(makeInput({
      tasks: complete([task, merged]), reviewRounds: complete([approval]),
      activity: { coverage: 'partial', reason: 'permission-restricted', items: [] },
    }));
    expect(result.tasks.map(({ status }) => status)).toEqual(['waiting', 'waiting']);
    expect(result.tasks[1].verification).toEqual({ integrated: true, independentReviewApproved: null, everyCriterionSupported: null });
    expect(result.taskCounts.byStatus.verified.count).toBe(0);
    expect(result.waits).toEqual([]);
    expect(result.chains).toEqual([]);
    for (const phase of ['waiting_user', 'blocked']) {
      expect(one({ ...task, phase }).status).toBe('waiting');
    }
    expect(one(merged, { reviewRounds: complete([reviewRound('filters', 'open')]) }).status).toBe('review');
    expect(one(merged, { reviewRounds: complete([reviewRound('filters', 'rejected')]) }).status).toBe('returned');
    expect(one({ ...task, executionHealth: { ...task.executionHealth!, state: 'recovery' } }).status).toBe('unknown');
    const stale = { ...task, report: { completed: false, stale: true, reportedAtUnixMs: NOW - 20 * 60_000 } };
    expect(one(stale).status).not.toBe('waiting');
    expect(one({ ...stale, executionHealth: { ...task.executionHealth!, state: 'waiting', reason: 'open_wait' } }).status).toBe('waiting');
    expect(one({ ...task, report: { completed: false, reportedAtUnixMs: NOW - 4 * DAY } }).status).toBe('stalled');
    expect(one({ ...task, report: { completed: false, reportedAtUnixMs: NOW + 1 } }).status).toBe('unknown');
    expect(one({ ...task, report: null }).status).toBe('unknown');
  });

  it.each([
    ['structured_wait', 'waiting_dependency'],
    ['reported_dependency', 'waiting_dependency'],
    ['reported_blocker', 'blocked'],
    ['reported_ready', 'ready_for_review'],
  ])('does not carry a stale wait report forward from %s after the dependency clears', (reason, phase) => {
    const reportedAtUnixMs = NOW - 30 * 60_000;
    const consumer = startedTask('packing', {
      runtimeState: 'claimed', phase,
      report: { completed: false, stale: true, reportedAtUnixMs },
      executionHealth: { state: 'waiting', reason, needs_attention: false, wait_review_due: false, wait_since_unix_ms: reportedAtUnixMs },
    });
    const dependencyStatus = (satisfied: boolean) => deriveOverview(makeInput({
      tasks: complete([consumer, startedTask('stock')]),
      dependencies: complete([dependency('packing', 'stock', { satisfied })]),
    })).tasks[0].status;
    expect(dependencyStatus(false)).toBe('waiting');
    expect(dependencyStatus(true)).toBe('unknown');
  });

  it.each(['structured_wait', 'reported_ready'])('requires current evidence for %s after approval and a stale wait report', (reason) => {
    const reportedAtUnixMs = NOW - 30 * 60_000;
    const reviewRounds = complete([reviewRound('packing', 'approved', { decidedAtUnixMs: reportedAtUnixMs - 60_000 })]);
    const health = { state: 'waiting', reason, needs_attention: false, wait_review_due: false, wait_since_unix_ms: reportedAtUnixMs };
    const task = startedTask('packing', {
      runtimeState: 'claimed', phase: 'ready_for_review', executionHealth: health,
      report: { completed: false, stale: true, reportedAtUnixMs },
    });
    const newer = { ...health, reason: 'structured_wait', wait_since_unix_ms: NOW - 1000 };
    expect(one({ ...task, executionHealth: newer }, { reviewRounds }).status).toBe('waiting');
    expect(one(task, { reviewRounds, decisions: complete([decision('packing')]) }).status).toBe('waiting');
    expect(one(task, { reviewRounds }).status).toBe('unknown');
  });

  it('keeps independent blockers and a renewed handoff visible after a stale wait report', () => {
    const report = { completed: false, stale: true, reportedAtUnixMs: NOW - 30 * 60_000 };
    const task = startedTask('packing', {
      runtimeState: 'claimed', phase: 'waiting_dependency', report,
      executionHealth: { state: 'waiting', reason: 'structured_wait', needs_attention: false,
        wait_review_due: false, wait_since_unix_ms: report.reportedAtUnixMs },
    });
    expect(one({ ...task, runtimeState: 'blocked' }).status).toBe('waiting');
    expect(one(task, { decisions: complete([decision('packing')]) }).status).toBe('waiting');
    expect(one(task, { reviewRounds: complete([reviewRound('packing', 'open')]) }).status).toBe('review');
    expect(one({ ...task, executionHealth: { ...task.executionHealth!, wait_since_unix_ms: NOW - 1000 } }).status).toBe('waiting');
    const released = { ...task, runtimeState: 'unclaimed', started: false, agentActive: false };
    const renewed = { ...report, stale: false, reportedAtUnixMs: NOW - 1000 };
    expect(one({ ...released, report: renewed }).status).toBe('waiting');
    expect(one(released).status).toBe('unknown');
  });

  it('keeps rejected integration separate from a review return and gives completion and recovery priority', () => {
    const task = baseTask('sync', {
      runtimeState: 'unclaimed', started: false, integrationRejected: true, integrated: false,
      phase: 'integrating', report: { completed: false, reportedAtUnixMs: NOW - 1000 },
      executionHealth: { state: 'progressing', reason: 'recent_progress_report', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    });
    const rounds = { reviewRounds: complete([reviewRound('sync', 'approved')]) };
    const result = deriveOverview(makeInput({ tasks: complete([task]), ...rounds }));
    expect(result.tasks[0]).toMatchObject({ status: 'waiting', verification: { integrated: false } });
    expect(result.waits).toEqual([]);
    expect(result.taskCounts.byStatus.verified.count).toBe(0);
    expect(one({ ...task, integrationRejected: undefined }, rounds).status).toBe('unknown');
    expect(one({ ...task, executionHealth: { ...task.executionHealth!, state: 'recovery' } }, rounds).status).toBe('unknown');
    expect(one({ ...task, runtimeState: 'completed', completionVerified: true }, rounds).status).toBe('verified');
    expect(one(task, { reviewRounds: complete([reviewRound('sync', 'rejected')]) }).status).toBe('returned');
    expect(one(task, { reviewRounds: complete([reviewRound('sync', 'open')]) }).status).toBe('review');
  });

  it('honors a current structured block after release without reclassifying a completed review wait', () => {
    const task = baseTask('sync', {
      runtimeState: 'unclaimed', started: false, phase: 'blocked', integrated: false,
      report: { completed: false, reportedAtUnixMs: NOW - 1000 },
      executionHealth: { state: 'waiting', reason: 'structured_wait', needs_attention: false, wait_review_due: false, wait_since_unix_ms: NOW - 1000 },
    });
    const rounds = { reviewRounds: complete([reviewRound('sync', 'approved')]) };
    expect(one(task, rounds).status).toBe('waiting');
    expect(one({ ...task, executionHealth: { ...task.executionHealth!, reason: 'reported_blocker' } }, rounds).status).toBe('waiting');
    expect(one({ ...task, report: { ...task.report, stale: true } }, rounds).status).toBe('unknown');
    expect(one({ ...task, phase: 'ready_for_review' }, rounds).status).toBe('unknown');
    expect(one({ ...task, report: null }, rounds).status).toBe('unknown');
    expect(one({ ...task, report: { completed: false, reportedAtUnixMs: NOW - 4 * DAY } }, rounds).status).toBe('unknown');
    expect(one({ ...task, report: { completed: false, reportedAtUnixMs: NOW + 100 } }, rounds).status).toBe('unknown');
  });

  it('ignores valid project-level audit events with null taskId instead of marking activity unknown', () => {
    const derived = deriveOverview(makeInput({
      tasks: complete([startedTask('running-task')]),
      activity: complete([{ id: 'evt-project', taskId: null, atUnixMs: NOW - 1000 }]),
    }));
    expect(derived.coverage.complete).toBe(true);
    expect(derived.coverage.parts.activity.issues).toEqual([]);
    expect(derived.tasks[0].status).toBe('running');
  });

  it('classifies a completed task with only an invalidated review round as claimed rather than unknown', () => {
    const task = startedTask('invalidated-done', {
      report: { completed: true, reportedAtUnixMs: NOW - 1000 },
      submittedResultAtUnixMs: null,
    });
    const derived = deriveOverview(makeInput({
      tasks: complete([task]),
      reviewRounds: complete([reviewRound('invalidated-done', 'invalidated')]),
    }));
    expect(derived.tasks[0].status).toBe('claimed');
    expect(derived.coverage.complete).toBe(true);
  });

  it('derives ready vs planned from acceptanceCount on unstarted live tasks and keeps draft planned', () => {
    const ready = one(baseTask('lumen-ready', { acceptance: undefined, acceptanceCount: 3, definitionState: 'enabled' }));
    const plannedZero = one(baseTask('lumen-zero', { acceptance: undefined, acceptanceCount: 0, definitionState: 'enabled' }));
    const draft = one(baseTask('lumen-draft', { acceptance: undefined, acceptanceCount: 2, definitionState: 'draft' }));
    expect(ready.status).toBe('ready');
    expect(plannedZero.status).toBe('planned');
    expect(draft.status).toBe('planned');
  });

  it('derives recorded completion without review as claimed (never verified), Personal synced statuses truthfully, and paused Team work as stalled', () => {
    const recordedDone = one(startedTask('hist-done', {
      runtimeState: 'completed',
      report: null,
      submittedResultAtUnixMs: undefined,
      agentActive: false,
      executionHealth: { state: 'completed', reason: 'recorded_completion', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    }));
    const simulatedOnlyDone = one(startedTask('sim-done', {
      runtimeState: 'completed',
      report: { completed: true, reportedAtUnixMs: NOW - 1000 },
      submittedResultAtUnixMs: undefined,
      agentActive: false,
      executionHealth: { state: 'completed', reason: 'recorded_completion', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    }), {
      reviewRounds: complete([reviewRound('sim-done', 'approved', { reviewerRole: 'simulated_member_reviewer', independent: undefined })]),
    });
    const draftInactive = one(startedTask('draft-blocked', {
      definitionState: 'draft',
      runtimeState: 'blocked',
      report: null,
      agentActive: false,
      executionHealth: { state: 'inactive', reason: 'work_inactive', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    }));
    const personalPlanned = one(baseTask('personal-planned', {
      definitionState: 'enabled',
      runtimeState: 'planned',
      acceptance: undefined,
      acceptanceCount: 3,
      report: null,
      agentActive: false,
      executionHealth: { state: 'inactive', reason: 'no_active_session', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    }));
    const personalReady = one(baseTask('personal-ready', {
      definitionState: 'enabled',
      runtimeState: 'ready',
      acceptance: undefined,
      acceptanceCount: 2,
      report: null,
      agentActive: false,
      executionHealth: { state: 'inactive', reason: 'no_active_session', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    }));
    const personalInProgress = one(startedTask('personal-in-prog', {
      definitionState: 'enabled',
      runtimeState: 'in_progress',
      acceptance: undefined,
      acceptanceCount: 3,
      report: null,
      lastCheckpointAtUnixMs: null,
      agentActive: false,
      executionHealth: { state: 'inactive', reason: 'no_active_session', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    }));
    const personalBlocked = one(startedTask('personal-blocked', {
      definitionState: 'enabled',
      runtimeState: 'blocked',
      acceptance: undefined,
      acceptanceCount: 1,
      report: null,
      lastCheckpointAtUnixMs: null,
      agentActive: false,
      executionHealth: { state: 'inactive', reason: 'no_active_session', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    }));
    const pausedTeamWork = one(startedTask('paused-team', {
      definitionState: 'enabled',
      runtimeState: 'claimed',
      report: { completed: false, reportedAtUnixMs: NOW - 3 * DAY },
      lastCheckpointAtUnixMs: NOW - 3 * DAY,
      agentActive: false,
      executionHealth: { state: 'inactive', reason: 'no_active_session', needs_attention: false, wait_review_due: false, wait_since_unix_ms: null },
    }));
    expect(recordedDone.status).toBe('claimed');
    expect(simulatedOnlyDone.status).toBe('claimed');
    expect(draftInactive.status).toBe('planned');
    expect(personalPlanned.status).toBe('planned');
    expect(personalReady.status).toBe('ready');
    expect(personalInProgress.status).toBe('running');
    expect(personalInProgress.agentActive).toBe(false);
    expect(personalBlocked.status).toBe('waiting');
    expect(pausedTeamWork.status).toBe('stalled');
  });
});
