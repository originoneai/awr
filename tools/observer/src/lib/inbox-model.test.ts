import { describe, expect, it } from 'vitest';
import type { TeamOverviewModelResponse } from './types';
import type { OverviewInput, OverviewPart } from '../core/overview';
import {
  DAY,
  NOW,
  approval,
  baseTask,
  complete,
  decision,
  makeInput,
  reviewRound,
} from '../core/overview/__tests__/factories';
import {
  buildInboxModel,
  inboxCalendarDays,
  inboxPendingLabel,
  inboxTaskPath,
  resolveInboxSelection,
} from './inbox-model';

const PARTS: OverviewPart[] = ['tasks', 'dependencies', 'decisions', 'reviewRounds', 'handoffs', 'approvals', 'members', 'activity'];

function model(input: OverviewInput, project = 'project-one'): TeamOverviewModelResponse {
  return {
    ok: true,
    project,
    read_at_unix_ms: NOW,
    input,
    coverage: Object.fromEntries(PARTS.map((part) => [part, {
      status: input[part].coverage,
      ...(input[part].coverage === 'complete' ? {} : { reason: input[part].reason }),
      missing: [],
    }])) as unknown as TeamOverviewModelResponse['coverage'],
    freshness: {
      report_received: { status: 'not_measured' },
      authoritative: { status: 'measured', project_revision: '1', at_unix_ms: NOW },
      page_read: { status: 'measured', at_unix_ms: NOW },
    },
  };
}

function input(overrides: Parameters<typeof makeInput>[0] = {}, project = 'project-one') {
  return makeInput({
    options: {
      nowUnixMs: NOW,
      stalledAfterDays: 3,
      views: { me: { personId: 'person-a', projectId: project } },
    },
    ...overrides,
  });
}

function allKindsInput(project = 'project-one') {
  return input({
    tasks: complete([
      baseTask('answer-task', {
        projectId: project, ownerPersonId: 'person-a', agentName: 'Desk Agent', started: true, agentActive: false,
      }),
      baseTask('other-task', {
        projectId: project, ownerPersonId: 'person-b', agentName: null, started: true, agentActive: false,
      }),
      baseTask('assignment-task', {
        projectId: project, ownerPersonId: 'person-a', agentName: null, started: false, agentActive: false,
        acceptance: [{ evidence: [{ passed: false, current: true }] }],
      }),
      baseTask('review-task', {
        projectId: project, ownerPersonId: 'person-b', started: true, agentActive: false,
        submittedResultAtUnixMs: NOW - DAY,
      }),
      baseTask('outside-task', {
        projectId: project, ownerPersonId: 'person-a', agentName: null,
        externalWait: { party: 'Outside Example', sinceUnixMs: NOW - 8 * DAY },
      }),
    ]),
    decisions: complete([
      decision('answer-task', {
        id: 'answer-record', allowedResponderIds: ['person-a'], createdAtUnixMs: NOW - 2 * DAY,
        question: 'Should the empty state explain the next step?', impact: 'The downstream checks can continue.',
      }),
      decision('other-task', {
        id: 'other-record', allowedResponderIds: ['person-b'], createdAtUnixMs: NOW - 9 * DAY,
        question: 'Should this result be reworked?',
      }),
    ]),
    reviewRounds: complete([
      reviewRound('review-task', 'open', { reviewerPersonId: 'person-a', authorPersonId: 'person-b' }),
    ]),
    handoffs: complete([{
      id: 'assignment-record', taskId: 'assignment-task', kind: 'responsibility', status: 'proposed', pending: true,
      fromPersonId: 'person-b', toPersonId: 'person-a', updatedAtUnixMs: NOW,
    }]),
    approvals: complete([
      approval('lesson-confirmation', 'person-a', {
        id: 'lesson-record', projectId: project, title: 'Check the interface version first', sinceUnixMs: NOW - 6 * DAY,
      }),
      approval('plan-approval', 'person-a', {
        id: 'plan-record', projectId: project, title: 'Recovery work breakdown', sinceUnixMs: NOW - DAY,
      }),
    ]),
  }, project);
}

const projects = [
  { key: 'project-one', title: 'Customer Portal' },
  { key: 'project-two', title: 'Notification Service' },
];

describe('cross-project inbox read model', () => {
  it('keeps explicit review duties and decisions, handoffs, plan approvals and lessons', () => {
    const result = buildInboxModel({ models: [model(allKindsInput())], projects });

    expect(result.viewer).toEqual({ id: 'person-a', displayName: 'Owner One' });
    expect(result.entries.map((entry) => [entry.kind, entry.title])).toEqual([
      ['answer', 'Should the empty state explain the next step?'],
      ['review', 'Synthetic review-task'],
      ['plan-approval', 'Recovery work breakdown'],
      ['assignment', 'Synthetic assignment-task'],
      ['lesson', 'Check the interface version first'],
    ]);
    expect(result.entries.map((entry) => entry.durationDays)).toEqual([2, 2, 1, 0, 6]);
    expect(result.entries.some((entry) => entry.wait?.kind === 'review')).toBe(true);
    expect(result.entries.some((entry) => entry.wait?.kind === 'external')).toBe(false);
    expect(result.entries.some((entry) => entry.wait?.kind === 'dependency')).toBe(false);
    expect(result.count).toBe(result.entries.length);
    expect(result.count).toBe(5);
    expect(result.partial).toBe(false);

    const other = result.allEntries.find((entry) => entry.title === 'Should this result be reworked?');
    expect(other?.mine).toBe(false);
    expect(other?.recipient.displayName).toBe('Reviewer Two');
    expect(result.entries.some((entry) => entry.key === other?.key)).toBe(false);
  });

  it('combines projects without a selected scope and deduplicates approvals repeated in each project reply', () => {
    const first = model(allKindsInput());
    const secondInput = input({
      tasks: complete([baseTask('cross-task', {
        projectId: 'project-two', ownerPersonId: 'person-a', agentName: null, started: true,
      })]),
      decisions: complete([decision('cross-task', {
        id: 'cross-record', allowedResponderIds: ['person-a'], createdAtUnixMs: NOW - 4 * DAY,
        question: 'Should the second project keep the old channel?',
      })]),
      // The demo and the real composed plane can repeat an approval already present in another reply.
      approvals: allKindsInput().approvals,
    }, 'project-two');
    const second = model(secondInput, 'project-two');
    const result = buildInboxModel({ models: [first, second], projects });

    expect(result.entries.filter((entry) => entry.kind === 'lesson')).toHaveLength(1);
    expect(result.entries.filter((entry) => entry.kind === 'plan-approval')).toHaveLength(1);
    expect(result.entries.some((entry) => entry.projectName === 'Notification Service'
      && entry.title === 'Should the second project keep the old channel?')).toBe(true);
    expect(result.entries[0].durationDays).toBe(4);
    expect(result.entries.map((entry) => entry.durationDays).slice(0, 4)).toEqual([4, 2, 2, 1]);
    expect(result.entries.at(-1)!.kind).toBe('lesson');
    expect(result.count).toBe(result.entries.length);
  });

  it('uses only the explicit viewer option, never actor ids, owner fields or the wall clock', () => {
    const source = allKindsInput();
    const withoutViewer = structuredClone(source);
    withoutViewer.options.views = {};
    const withDecoyIdentity = Object.assign(model(withoutViewer), {
      identity: { actor_id: 'person-b' },
    });
    const result = buildInboxModel({ models: [withDecoyIdentity], projects });

    expect(result.viewer).toBeNull();
    expect(result.entries).toEqual([]);
    expect(result.count).toBeNull();
    expect(inboxPendingLabel(result)).toBeNull();

    const fixed = buildInboxModel({ models: [model(source)], projects });
    expect(fixed.entries.map((entry) => entry.durationDays)).toEqual([2, 2, 1, 0, 6]);
  });

  it('keeps unknown counts unread, known zero as zero, and partial confirmed counts marked with plus', () => {
    const emptyInput = input();
    const empty = buildInboxModel({ models: [model(emptyInput)], projects });
    expect(empty.count).toBe(0);
    expect(empty.entries).toEqual([]);
    expect(inboxPendingLabel(empty)).toBe('0');

    const partialInput = allKindsInput();
    partialInput.handoffs = { coverage: 'partial', items: [], reason: 'read-failed' };
    const partial = buildInboxModel({ models: [model(partialInput)], projects });
    expect(partial.count).toBe(partial.entries.length);
    expect(partial.count).toBe(4);
    expect(partial.partial).toBe(true);
    expect(inboxPendingLabel(partial)).toBe('4+');

    const unreadInput = input({
      tasks: { coverage: 'unread', reason: 'not-read' },
      decisions: { coverage: 'unread', reason: 'not-read' },
      reviewRounds: { coverage: 'unread', reason: 'not-read' },
      handoffs: { coverage: 'unread', reason: 'not-read' },
      approvals: { coverage: 'unread', reason: 'not-read' },
    });
    const unread = buildInboxModel({ models: [model(unreadInput)], projects });
    expect(unread.count).toBeNull();
    expect(unread.entries).toEqual([]);
    expect(inboxPendingLabel(unread)).toBeNull();

    const failed = buildInboxModel({ models: [], projects, failedReads: 1 });
    expect(failed.count).toBeNull();
    expect(inboxPendingLabel(failed)).toBeNull();
  });

  it('sorts unknown ages last without coercing them to zero or producing NaN', () => {
    const source = allKindsInput();
    if (source.decisions.coverage === 'complete') {
      const other = source.decisions.items.find((item) => item.id === 'answer-record');
      if (other) other.createdAtUnixMs = null;
    }
    if (source.approvals.coverage === 'complete') {
      const lesson = source.approvals.items.find((item) => item.kind === 'lesson-confirmation');
      if (lesson) lesson.sinceUnixMs = null;
    }
    const result = buildInboxModel({ models: [model(source)], projects });
    const unknown = result.entries.find((entry) => entry.kind === 'answer');
    const unknownLesson = result.entries.find((entry) => entry.kind === 'lesson');
    expect(unknown?.durationDays).toBeNull();
    expect(unknownLesson?.durationDays).toBeNull();
    expect(result.entries.filter((entry) => entry.durationDays == null).map((entry) => entry.key))
      .toEqual(result.entries.slice(-2).map((entry) => entry.key));
    expect(result.entries.every((entry) => entry.durationDays === null || Number.isFinite(entry.durationDays))).toBe(true);
  });

  it('preserves exact recipient keys and refuses missing, contradictory or ambiguous addresses', () => {
    const project = 'project-one';
    const result = buildInboxModel({ models: [model(allKindsInput())], projects });
    const other = result.allEntries.find((entry) => !entry.mine)!;
    expect(resolveInboxSelection(result, other.key)).toEqual(other);
    for (const invalid of [null, '', 'bogus', '99', '-1']) {
      expect(resolveInboxSelection(result, invalid)).toBeNull();
    }
    for (const invalid of [
      'item=answer-record&scope=project-two', 'item=answer-record&kind=review',
      'detail=answer:answer-record:person-a&item=answer-record',
      'item=answer-record&item=other-record', 'item=answer-record&scope=project-one&scope=project-two',
      'item=other-record', 'item=&scope=project-one',
    ]) expect(resolveInboxSelection(result, new URLSearchParams(invalid)), invalid).toBeNull();
    const shared = buildInboxModel({
      models: [model(allKindsInput()), model(allKindsInput('project-two'), 'project-two')], projects,
    });
    expect(resolveInboxSelection(shared, 'answer:answer-record:person-a')).toBeNull();
    expect(resolveInboxSelection(shared, new URLSearchParams({ item: 'answer-record' }))).toBeNull();
    for (const entry of shared.entries.filter((row) => row.projectKey === project)) {
      const params = new URLSearchParams({ item: entry.sourceId!, scope: project });
      expect(resolveInboxSelection(shared, params)).toEqual(entry);
      expect(resolveInboxSelection(shared, new URLSearchParams({ detail: entry.key, scope: project }))).toEqual(entry);
    }
  });

  it('does not assign a row index, a task reference or the first record to a missing or conflicting source', () => {
    const source = allKindsInput();
    source.approvals = complete([
      approval('plan-approval', 'person-a', { id: null }),
      approval('lesson-confirmation', 'person-a', { id: 'plan:shared' }),
      approval('plan-approval', 'person-a', { id: 'plan:shared' }),
      approval('plan-approval', 'person-a', { id: 'duplicate', title: 'Original version' }),
      approval('plan-approval', 'person-a', { id: 'duplicate', title: 'Changed version' }),
    ]);
    source.decisions = complete([decision('answer-task', { id: null })]);
    source.handoffs = complete([{ pending: true, toPersonId: 'person-a', taskId: 'assignment-task' }]);
    const result = buildInboxModel({ models: [model(source)], projects });
    expect(result.partial).toBe(true);
    expect(result.entries.some((entry) => !entry.sourceId)).toBe(false);
    expect(resolveInboxSelection(result, 'plan-approval:duplicate:person-a')).toBeNull();
    expect(resolveInboxSelection(result, 'plan-approval:item:0:person-a')).toBeNull();
    expect(resolveInboxSelection(result, new URLSearchParams({ item: 'plan:shared' }))).toBeNull();
    expect(resolveInboxSelection(result, new URLSearchParams({ item: 'plan:shared', kind: 'lesson-confirmation' }))?.kind)
      .toBe('lesson');
  });

  it('requires the original authorized project, one active task and a current pending record', () => {
    for (const change of ['other-project', 'no-viewer', 'duplicate', 'completed', 'cancelled']) {
      const source = allKindsInput();
      if (source.tasks.coverage !== 'complete') throw new Error('Expected task fixture');
      const item = source.tasks.items[0];
      if (change === 'other-project') item.projectId = 'project-two';
      else if (change === 'no-viewer') source.options.views = {};
      else if (change === 'duplicate') source.tasks = complete([...source.tasks.items, { ...item }]);
      else item.runtimeState = change;
      const result = buildInboxModel({ models: [model(source)], projects });
      expect(resolveInboxSelection(result, 'answer:answer-record:person-a'), change).toBeNull();
    }
  });

  it('checks unresolved dependencies for handoffs before work has started', () => {
    const source = allKindsInput();
    source.dependencies = complete([{ id: 'pre', consumerTaskId: 'assignment-task', providerTaskId: 'answer-task', satisfied: false }]);
    const read = () => buildInboxModel({ models: [model(source)], projects }).entries.find((row) => row.kind === 'assignment');
    expect(read()?.basis).toContainEqual({ tone: 'bad', fact: { fact: 'blockedByDependencies', count: 1 } });
    source.dependencies = { coverage: 'unread', reason: 'read-failed' };
    expect(read()?.basis).toEqual([]);
  });

  it('retains the project and exact review round when opening a related task', () => {
    expect(inboxTaskPath('folder/task ?Which one', 'project / two', 'round#1'))
      .toBe('/tasks/folder%2Ftask%20%3FWhich%20one?scope=project%20%2F%20two&round=round%231');
  });

  it('keeps a blank viewer or recipient id unknown instead of matching blanks', () => {
    for (const blank of ['', '   ']) {
      const source = allKindsInput();
      source.options.views = { me: { personId: blank, projectId: 'project-one' } };
      const unknown = buildInboxModel({ models: [model(source)], projects });
      expect(unknown.viewer).toBeNull();
      expect(unknown.count).toBeNull();
      expect(unknown.entries).toEqual([]);
    }

    // A blank recipient id on a pending handoff creates no entry for anybody.
    const blankRecipient = allKindsInput();
    if (blankRecipient.handoffs.coverage === 'complete') {
      blankRecipient.handoffs.items = blankRecipient.handoffs.items.map((handoff) => ({ ...handoff, toPersonId: '   ' }));
    }
    const noAssignment = buildInboxModel({ models: [model(blankRecipient)], projects });
    expect(noAssignment.allEntries.some((entry) => entry.kind === 'assignment')).toBe(false);

    // Contrast: a real viewer id on the same model is identified and the entries appear.
    const contrast = buildInboxModel({ models: [model(allKindsInput())], projects });
    expect(contrast.viewer).toEqual({ id: 'person-a', displayName: 'Owner One' });
    expect(contrast.entries.map((entry) => entry.kind)).toEqual(['answer', 'review', 'plan-approval', 'assignment', 'lesson']);
  });

  it('an incomparable ordering contributes no entries and never identifies the viewer', () => {
    const outOfOrderInput = input({
      tasks: complete([baseTask('cross-task', {
        projectId: 'project-two', ownerPersonId: 'person-b', started: true,
      })]),
      decisions: complete([decision('cross-task', {
        id: 'cross-record', allowedResponderIds: ['person-a'], createdAtUnixMs: NOW - 4 * DAY,
        question: 'Should the out-of-order project surface its question?',
      })]),
    }, 'project-two');
    const outOfOrder = { ...model(outOfOrderInput, 'project-two'), ordering: 'incomparable' as const };

    // (a) Only the comparable project's entries reach the queue.
    const result = buildInboxModel({ models: [model(allKindsInput()), outOfOrder], projects });
    expect(result.entries.map((entry) => entry.kind)).toEqual(['answer', 'review', 'plan-approval', 'assignment', 'lesson']);
    expect(result.allEntries.some((entry) => entry.title === 'Should the out-of-order project surface its question?')).toBe(false);

    // (b) The viewer id lives only in the incomparable reply: the viewer stays unknown.
    const anonymousInput = allKindsInput();
    anonymousInput.options.views = {};
    const unidentified = buildInboxModel({
      models: [model(anonymousInput), { ...model(outOfOrderInput, 'project-two'), ordering: 'incomparable' as const }],
      projects,
    });
    expect(unidentified.viewer).toBeNull();
    expect(unidentified.entries).toEqual([]);
  });

  it('uses one calendar-date rule for the prototype answer, lesson, report and assignment ages', () => {
    const now = Date.parse('2026-11-19T12:00:00.000Z');
    expect(inboxCalendarDays(Date.parse('2026-11-17T12:00:00.000Z'), now, 'UTC')).toBe(2);
    expect(inboxCalendarDays(Date.parse('2026-11-13T12:00:00.000Z'), now, 'UTC')).toBe(6);
    // This is the prototype's 46-hour report interval: two dates, not two completed 24-hour periods.
    expect(inboxCalendarDays(Date.parse('2026-11-17T14:00:00.000Z'), now, 'UTC')).toBe(2);
    expect(inboxCalendarDays(Date.parse('2026-11-19T09:40:00.000Z'), now, 'UTC')).toBe(0);
    // Calendar arithmetic, rather than dividing by 24 hours, also handles a daylight-saving transition.
    expect(inboxCalendarDays(Date.parse('2026-11-01T01:30:00.000Z'), Date.parse('2026-11-02T00:30:00.000Z'), 'America/New_York')).toBe(1);
    expect(inboxCalendarDays(now + 1, now, 'UTC')).toBeNull();
    expect(inboxCalendarDays(null, now, 'UTC')).toBeNull();
    expect(inboxCalendarDays(now, Number.NaN, 'UTC')).toBeNull();
  });

  it('carries the report timestamp, optional description and render-clock offset without deriving a second fact', () => {
    const sourceInput = allKindsInput();
    if (sourceInput.decisions.coverage === 'complete') {
      Object.assign(sourceInput.decisions.items.find((item) => item.id === 'answer-record')!, {
        description: 'A separately recorded focus description',
      });
    }
    const source = model(sourceInput);
    source.read_at_unix_ms = NOW + 60_000;
    const result = buildInboxModel({ models: [source], projects });
    const answer = result.entries.find((entry) => entry.kind === 'answer')!;
    expect(answer.description).toBe('A separately recorded focus description');
    expect(answer.clockOffsetUnixMs).toBe(-60_000);
    expect(answer.basis).toContainEqual({
      tone: 'info',
      fact: { fact: 'reportAge', atUnixMs: NOW - DAY / 24, stale: false },
    });
    expect(result.entries.filter((entry) => entry.kind !== 'answer').every((entry) => entry.description === null)).toBe(true);
  });
  it('measures calendar dates in the viewer zone and at the edges of the clock', () => {
    const now = Date.parse('2026-11-18T00:30:00.000Z');
    const at = Date.parse('2026-11-17T23:30:00.000Z');
    // One hour apart: two dates in UTC, one date in Tokyo.
    expect(inboxCalendarDays(at, now, 'UTC')).toBe(1);
    expect(inboxCalendarDays(at, now, 'Asia/Tokyo')).toBe(0);
    // The same moment is today; the epoch is a valid moment; a negative one and an unknown zone are not.
    expect(inboxCalendarDays(now, now, 'UTC')).toBe(0);
    expect(inboxCalendarDays(0, Date.parse('1970-01-02T00:00:00.000Z'), 'UTC')).toBe(1);
    expect(inboxCalendarDays(-1, now, 'UTC')).toBeNull();
    expect(inboxCalendarDays(at, now, 'Not/AZone')).toBeNull();
  });

  it('calls a report stale exactly at the stalled bound and fresh one millisecond inside it', () => {
    for (const [offset, stale] of [[0, true], [1, false]] as const) {
      const sourceInput = allKindsInput();
      const task = sourceInput.tasks.coverage === 'complete'
        ? sourceInput.tasks.items.find((item) => item.id === 'answer-task')
        : undefined;
      task!.report = { completed: false, reportedAtUnixMs: NOW - 3 * DAY + offset };
      const answer = buildInboxModel({ models: [model(sourceInput)], projects }).entries
        .find((entry) => entry.kind === 'answer')!;
      expect(answer.basis.find((item) => item.fact.fact === 'reportAge'), `offset ${offset}`)
        .toMatchObject({ tone: stale ? 'bad' : 'info', fact: { stale } });
    }
  });
  it('orders waits longest first and every confirmation after them, with unknown ages last in each group', () => {
    const source = allKindsInput();
    if (source.approvals.coverage === 'complete') {
      source.approvals = complete([
        ...source.approvals.items,
        approval('lesson-confirmation', 'person-a', {
          id: 'lesson-unknown-age', projectId: 'project-one', title: 'A lesson whose session date was not recorded', sinceUnixMs: null,
        }),
        approval('plan-approval', 'person-a', {
          id: 'plan-unknown-age', projectId: 'project-one', title: 'A breakdown whose request date was not recorded', sinceUnixMs: null,
        }),
      ]);
    }
    const result = buildInboxModel({ models: [model(source)], projects });
    // The six-day lesson is the oldest entry of all, and still comes after every wait.
    expect(result.entries.map((entry) => [entry.kind, entry.durationDays])).toEqual([
      ['answer', 2],
      ['review', 2],
      ['plan-approval', 1],
      ['assignment', 0],
      ['plan-approval', null],
      ['lesson', 6],
      ['lesson', null],
    ]);
  });
});
