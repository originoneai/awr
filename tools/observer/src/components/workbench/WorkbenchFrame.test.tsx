import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter, useLocation } from 'react-router';
import { beforeEach, describe, expect, it } from 'vitest';
import type { OverviewInput } from '../../core/overview';
import { approval, baseTask, complete, decision, dependency, makeInput, reviewRound, startedTask } from '../../core/overview/__tests__/factories';
import i18n from '../../i18n';
import { defaultVisibleText, findForbiddenVisibleText } from '../../lib/human-language-guard';
import type { TeamOverviewModelResponse, WorkNextItem } from '../../lib/types';
import { demoOverviewModelResponse } from '../../test-fixtures/overview-model';
import { myWorkInput, WORKBENCH_NOW } from '../../test-fixtures/workbench';
import { CraftThemeProvider } from '../CraftThemeProvider';
import { WorkbenchFrame } from './WorkbenchFrame';
import { buildToday, type TodayProject } from './today';

function project(input: Partial<OverviewInput>, hints: WorkNextItem[] = []): TodayProject {
  const facts = makeInput({ ...input, options: myWorkInput().options });
  return {
    name: 'Retail operations',
    read: demoOverviewModelResponse(facts) as unknown as TeamOverviewModelResponse,
    suggestions: { complete: true, items: hints },
  };
}

function Status() {
  const { pathname, search, state } = useLocation();
  return <output data-testid="location" data-path={pathname + search} data-from={state?.from} />;
}

function renderFrame(input: Partial<OverviewInput>, hints: WorkNextItem[] = []) {
  return render(
    <CraftThemeProvider>
      <MemoryRouter initialEntries={['/workbench?scope=demo']}>
        <WorkbenchFrame projects={[project(input, hints)]} />
        <Status />
      </MemoryRouter>
    </CraftThemeProvider>,
  );
}

function suggestion(id: string, relation: WorkNextItem['responsibility']['relation'], action: WorkNextItem['suggested_action']): WorkNextItem {
  return {
    work_id: id, title: id, workstream_id: 'retail', state: null, navigation: 'prepare',
    responsibility: {
      relation, owner: null, version: '1', member_person_id: 'person-a', current_executor_matches_client: true,
      coordination_allowed_advisory: true,
    },
    suggested_action: action, dependency_blocked: false,
    next_query: { protocol_version: 1, op: 'work.prepare', work_id: id, workstream_id: 'retail' },
  };
}

beforeEach(async () => { await i18n.changeLanguage('zh-CN'); });

describe('My work uses the current business object as its unit', () => {
  it.each(['zh-CN', 'en-US'])('orders decisions, work in progress and waits in %s', async (language) => {
    await i18n.changeLanguage(language);
    const input = myWorkInput({ handoffs: complete([]) });
    const { container } = renderFrame(input);
    const groups = screen.getAllByRole('heading', { level: 2 });
    expect(groups.map((element) => element.textContent)).toEqual(language === 'zh-CN'
      ? ['最优先处理', '等我决定', '可以继续', '还在等待']
      : ['Top priority now', 'Needs my decision', 'Work I can continue', 'Still waiting']);
    const hero = screen.getByTestId('workbench-top-priority');
    expect(hero.getAttribute('data-priority-reason')).toBe('urgent_decision');
    expect(hero.textContent).toContain('Which synthetic option should be used?');
    expect(screen.getByText('Which synthetic option should be used?')).toBeTruthy();
    expect(screen.getByText('The next synthetic task can continue.')).toBeTruthy();
    expect(screen.getAllByText('Synthetic mine-decision')).toHaveLength(1);
    expect(screen.getByText('Synthetic mine-running')).toBeTruthy();
    expect(screen.queryByText('Synthetic mine-verified')).toBeNull();
    expect(container.querySelector('.obs-kpi, .obs-chain, .obs-todo-rail, table, .lucide-circle-check')).toBeNull();
    expect(container.textContent).not.toMatch(/我的 Agent|My Agents|复制|Copy/);
    expect(findForbiddenVisibleText(defaultVisibleText(container))).toEqual([]);
  });

  it('keeps an aged wait distinct from silence, omits retired work and clears follow-ups after progress', () => {
    const task = (id: string, state: string, runtimeState = 'claimed') => startedTask(id, {
      runtimeState, report: { completed: false, reportedAtUnixMs: WORKBENCH_NOW - 60_000 },
      executionHealth: { state, needs_attention: state !== 'progressing',
        wait_review_due: state === 'waiting', wait_since_unix_ms: state === 'waiting' ? WORKBENCH_NOW - 86_400_000 : null },
    });
    const today = buildToday([project({ tasks: complete([
      task('waiting', 'waiting'), task('quiet', 'silent'), task('old', 'silent', 'retired'),
      task('busy', 'activity_without_progress'), task('unresolved', 'recovery'),
    ]) })]);
    expect(today.sections.waiting.map((item) => item.attention)).toEqual([
      'recovery', 'wait_review_due', 'execution_silent', 'activity_without_progress',
    ]);
    expect(today.sections.continue).toEqual([]);
    const after = buildToday([project({ tasks: complete([task('quiet', 'progressing')]) })]);
    expect(after.sections.waiting).toEqual([]);
    expect(after.sections.continue.map((item) => item.taskId)).toEqual(['quiet']);
  });

  it('links the question itself and shows its own impact and wait time without repeating a scoped project', () => {
    const now = Date.now();
    const { container } = renderFrame({
      tasks: complete([baseTask('one', { title: 'Return terms' }), startedTask('draft')]),
      decisions: complete([decision('one', {
        id: 'first', question: 'How many days?', impact: 'Two orders are waiting.', createdAtUnixMs: now - 2 * 86_400_000,
      })]),
    });
    const link = screen.getByText('How many days?').closest('a')!;
    expect(link.getAttribute('href')).toBe('/inbox?scope=demo&item=first&kind=decision');
    const question = link.closest('.obs-today-question')!;
    expect(question.textContent).toContain('Two orders are waiting.');
    expect(question.textContent).toContain('已等 2 天');
    expect(screen.getAllByText('Retail operations')).toHaveLength(1);
    expect(container.textContent).not.toMatch(/查看详情|查看进展/);
  });

  it('shows five distinct prerequisites under one deliverable and keeps the supplier of each', () => {
    const providers = Array.from({ length: 5 }, (_, i) => baseTask('part' + i, {
      title: 'Policy example ' + i, ownerPersonId: i === 4 ? null : 'person-c',
    }));
    const dependencies = providers.map((provider) => dependency('guide', provider.id!, { what: provider.title }));
    renderFrame({
      tasks: complete([startedTask('guide', { title: 'Return policy' }), ...providers]),
      dependencies: complete([...dependencies, dependencies[0]]),
    });
    const row = screen.getByText('Return policy').closest('li')!;
    expect(screen.getAllByRole('heading', { level: 3 })).toHaveLength(1);
    expect(within(row).getAllByRole('listitem')).toHaveLength(5);
    expect(within(row).getByText('尚缺 5 项')).toBeTruthy();
    providers.forEach((provider) => expect(row.textContent).toContain(provider.title));
    expect(within(row).getAllByText(/Owner Three/)).toHaveLength(4);
    expect(row.textContent).toContain('提供人待确认');
    expect(within(row).getByRole('link', { name: /查看进展/ }).getAttribute('href')).toBe('/tasks/guide?scope=demo');
  });

  it('keeps distinct questions for one work together and opens only the indicated record', async () => {
    const user = userEvent.setup();
    renderFrame({
      tasks: complete([baseTask('one', { title: 'Return terms' })]),
      decisions: complete([
        decision('one', { id: 'old', current: false, question: 'Superseded version' }),
        decision('one', { id: 'first', question: 'How many days?' }),
        decision('one', { id: 'two /?&', question: 'What about members?' }),
      ]),
    });
    expect(screen.getAllByText('Return terms')).toHaveLength(1);
    expect(screen.queryByText('Superseded version')).toBeNull();
    const link = screen.getByRole('link', { name: /What about members/ });
    link.focus();
    await user.keyboard('{Enter}');
    const location = screen.getByTestId('location');
    expect(location.getAttribute('data-path')).toBe('/inbox?scope=demo&item=two+%2F%3F%26&kind=decision');
    expect(location.getAttribute('data-from')).toBe('/workbench?scope=demo');
  });

  it('preserves each source type, plan prefix and review round without a first-row fallback', () => {
    const input = myWorkInput({
      approvals: complete([approval('plan-approval', 'person-a', { id: 'plan:second' })]),
    });
    renderFrame(input);
    const hrefs = screen.getAllByRole('link').map((anchor) => anchor.getAttribute('href'));
    expect(hrefs).toEqual(expect.arrayContaining([
      '/inbox?scope=demo&item=plan%3Asecond&kind=plan-approval',
      '/inbox?scope=demo&item=round-other-review-open&kind=review',
      '/inbox?scope=demo&item=handoff-one&kind=handoff',
    ]));
    expect(hrefs).not.toContain('/inbox');
  });

  it('falls back to the exact task for a missing source id and never uses a raw id as a label', () => {
    const id = 'work /?';
    renderFrame({
      tasks: complete([baseTask(id, { title: 'A business question' })]),
      decisions: complete([decision(id, { id: null, question: 'Which channel?' })]),
    });
    const link = screen.getByRole('link', { name: /Which channel/ });
    expect(link.getAttribute('href')).toBe('/tasks/work%20%2F%3F?scope=demo');
    expect(document.body.textContent).not.toContain(id);
  });

  it('does not attribute a role-only review to the viewer or invent a reviewer', () => {
    renderFrame({
      tasks: complete([startedTask('draft', { title: 'Draft' })]),
      reviewRounds: complete([reviewRound('draft', 'open', { reviewerPersonId: null })]),
    });
    expect(screen.queryByText('等我决定')).toBeNull();
    expect(screen.getByText('等待复核')).toBeTruthy();
    expect(screen.queryByText(/Reviewer Two/)).toBeNull();
  });

  it('keeps hundreds of past tasks off the home page and discards preparations with no explicit permission', () => {
    const past = Array.from({ length: 694 }, (_, i) => startedTask('history' + i, { runtimeState: 'completed' }));
    const tasks = complete([...past, baseTask('legacy'), baseTask('other'), baseTask('taken', { ownerPersonId: 'person-c' }),
      baseTask('occupied', { ownerPersonId: null }), baseTask('off', { definitionState: 'archived' }),
      baseTask('mine'), baseTask('assigned'), baseTask('free', { ownerPersonId: null }), baseTask('waiting')]);
    const result = buildToday([project({ tasks }, [
      suggestion('legacy', 'owned_by_me', undefined), suggestion('other', 'owned_by_other', 'resume'),
      suggestion('taken', 'pool', 'try_claim'), { ...suggestion('occupied', 'pool', 'try_claim'), state: 'claimed' },
      suggestion('off', 'owned_by_me', 'resume'), suggestion('free', 'pool', 'try_claim'),
      suggestion('assigned', 'assigned_to_me', 'accept_assignment'), suggestion('mine', 'owned_by_me', 'resume'),
      { ...suggestion('waiting', 'owned_by_me', 'resume'), dependency_blocked: true },
    ])]);
    expect(result.sections.continue.map((row) => row.taskId)).toEqual(['mine', 'assigned', 'free']);
    expect(result.sections.waiting.map((row) => row.taskId)).toEqual(['waiting']);
    expect(result.partial).toBe(true);
  });

  it('requires matching identity, advisory rights, executor and navigation before offering work', () => {
    const hint = suggestion('mine', 'owned_by_me', 'resume');
    const input = { tasks: complete([startedTask('mine')]) };
    for (const changed of [
      { ...hint, navigation: 'held' as const },
      { ...hint, navigation: 'observe' as const },
      { ...hint, responsibility: { ...hint.responsibility, member_person_id: undefined } },
      { ...hint, responsibility: { ...hint.responsibility, member_person_id: 'person-c' } },
      { ...hint, responsibility: { ...hint.responsibility, coordination_allowed_advisory: undefined } },
      { ...hint, responsibility: { ...hint.responsibility, current_executor_matches_client: undefined } },
      { ...hint, responsibility: { ...hint.responsibility, current_executor_matches_client: false } },
    ]) {
      const result = buildToday([project(input, [changed])]);
      expect(result.partial).toBe(true);
      expect(result.sections.continue).toEqual([]);
    }
    expect(buildToday([project({}, [hint])]).partial).toBe(true);
  });

  it.each([
    ['recovery_required', 'recovery_required', 'recovery'],
    ['waiting_dependency', 'waiting_dependency', 'blocked'],
    ['waiting_external', 'waiting_external', 'external'],
    ['waiting_context', 'prepare', 'context'],
    ['waiting_admission', 'prepare', 'admission'],
  ] as const)('shows %s only to the confirmed executor as a wait', (action, navigation, next) => {
    const input = { tasks: complete([startedTask('guide', { ownerPersonId: 'person-c', workstreamId: 'retail' })]) };
    const base = suggestion('guide', 'executing_for_other', action);
    const role = { ...base.responsibility, owner: 'person-c', current_executor: { person_id: 'person-a' }, pending: null };
    const hint = { ...base, responsibility: role, dependency_blocked: action === 'waiting_dependency', navigation };
    const { sections } = buildToday([project(input, [hint])]);
    expect(sections.continue).toEqual([]);
    expect(sections.waiting).toMatchObject([{ taskId: 'guide', next, owner: 'Owner Three' }]);
    for (const changed of [
      { ...hint, workstream_id: 'other' }, { ...hint, navigation: 'held' as const },
      ...[
        { owner: 'person-b' }, { member_person_id: 'person-b' }, { current_executor: null },
        { current_executor: { person_id: 'person-b' } }, { current_executor_matches_client: false },
        { coordination_allowed_advisory: false }, { pending: { person_id: 'person-b' } }, { pending: undefined },
      ].map((change) => ({ ...hint, responsibility: { ...role, ...change } })),
    ]) {
      const rejected = buildToday([project(input, [changed])]);
      expect(rejected.sections.waiting).toEqual([]);
      expect(rejected.sections.continue).toEqual([]);
    }
  });

  it('keeps the owner out of another executor’s work while preserving decisions and confirmed recovery', () => {
    const task = startedTask('guide', { workstreamId: 'retail', contractHash: 'current',
      report: { completed: false, nextAction: 'Prepare the catalog', reportedAtUnixMs: WORKBENCH_NOW - 60_000 },
      executionHealth: { state: 'recovery', needs_attention: true, wait_review_due: false, wait_since_unix_ms: null } });
    const input = { tasks: complete([task]) };
    const hint = suggestion('guide', 'executed_by_other', 'observe');
    hint.navigation = 'held';
    hint.responsibility = { ...hint.responsibility, owner: 'person-a', current_executor: { person_id: 'person-c' },
      current_executor_matches_client: false, pending: null };
    for (const action of ['observe', 'resume', 'recovery_required', 'handoff_required'] as const) {
      const result = buildToday([project(input, [{ ...hint, suggested_action: action }])]);
      expect(result.sections.continue).toEqual([]);
      expect(result.sections.waiting).toEqual([]);
    }
    const stale = project({ tasks: complete([{ ...task, executionHealth: undefined }]) }, [hint]);
    stale.read.freshness.authoritative.status = 'stale';
    expect(buildToday([stale]).sections.continue).toEqual([]);
    const history = buildToday([{ ...stale, suggestions: undefined }]);
    expect(history.sections.continue).toMatchObject([{ next: 'active' }]);
    expect(history.topPriority).toBeNull();
    const reminders = project(input, [hint]);
    reminders.suggestions!.events = ['wait_review_due', 'review_returned'].map((event_kind) => ({
      event_kind, item_key: event_kind, title: 'Check catalog', title_truncated: false,
      work_id: 'guide', workstream_id: 'retail', contract_hash: 'current', next_query: hint.next_query,
    }));
    expect(buildToday([reminders]).sections.waiting).toEqual([]);
    const decisionView = buildToday([project({ ...input, decisions: complete([decision('guide')]) }, [hint])]);
    expect(decisionView.sections.decide).toMatchObject([{ taskId: 'guide', next: null }]);
    expect(decisionView.sections.decide[0].attention).toBeFalsy();
    const blocked = buildToday([project(input, [{ ...hint, navigation: 'recovery_required', suggested_action: 'recovery_required' }])]);
    expect(blocked.sections.waiting).toMatchObject([{ taskId: 'guide', next: 'recovery', nextAction: null }]);
  });

  it('shows the missing deliverable and provider even before an assigned task starts', () => {
    const need = dependency('guide', 'policy', { what: 'Signed copy' });
    renderFrame({
      tasks: complete([baseTask('guide'), baseTask('policy', { title: 'Policy', ownerPersonId: 'person-c' })]),
      dependencies: complete([need, need]),
    }, [{
      ...suggestion('guide', 'assigned_to_me', 'waiting_dependency'),
      navigation: 'waiting_dependency', dependency_blocked: true,
    }]);
    expect(screen.queryByText('可以继续')).toBeNull();
    const row = screen.getByText('Synthetic guide').closest('li')!;
    expect(within(row).getAllByRole('listitem')).toHaveLength(1);
    expect(row.textContent).toContain('Policy · Signed copy · 由Owner Three提供');
  });

  it('shows the confirmed deliverable and its gaps together when a decision blocks the same work', () => {
    renderFrame({
      tasks: complete([startedTask('guide'), baseTask('example', { ownerPersonId: 'person-c' })]),
      decisions: complete([decision('guide')]), dependencies: complete([dependency('guide', 'example')]),
    });
    expect(screen.getAllByRole('heading', { level: 2 }).map((heading) => heading.textContent)).toEqual(['最优先处理']);
    expect(screen.getByTestId('workbench-top-priority').getAttribute('data-priority-reason')).toBe('urgent_decision');
    expect(screen.getByText('Synthetic guide')).toBeTruthy();
    expect(document.body.textContent).toContain('Synthetic example');
  });

  it('retains full business text, never exposes diagnostic data, and distinguishes checkpoints from reports', () => {
    const title = 'Returns '.repeat(35) + 'not approved for version 3';
    const { container } = renderFrame({
      tasks: complete([baseTask('save', {
        title, report: null, lastCheckpointAtUnixMs: WORKBENCH_NOW - 9000,
      }), baseTask('bad', { title: '{"session_id":"private"}' })]),
    }, [suggestion('save', 'owned_by_me', 'resume'), suggestion('bad', 'owned_by_me', 'resume')]);
    expect(container.textContent).toContain(title);
    expect(container.textContent).not.toMatch(/session_id|private|上次汇报/);
    expect(container.textContent).toContain('上次保存');
  });

  it('keeps the keyboard expansion state in the return URL without changing the selection', async () => {
    const user = userEvent.setup();
    const tasks = Array.from({ length: 7 }, (_, i) => baseTask('item-' + i));
    renderFrame({ tasks: complete(tasks) }, tasks.map((task) => suggestion(task.id!, 'owned_by_me', 'resume')));
    // 1 item promoted into Top-1 Priority Hero + 4 visible in continue section = 5 visible headings.
    expect(screen.getByTestId('workbench-top-priority').getAttribute('data-priority-reason')).toBe('resume');
    expect(screen.getAllByRole('heading', { level: 3 })).toHaveLength(5);
    const more = screen.getByRole('button', { name: '再显示 2 项' });
    await user.click(more);
    expect(screen.getAllByRole('heading', { level: 3 })).toHaveLength(7);
    expect(screen.getByTestId('location').getAttribute('data-path')).toBe('/workbench?scope=demo&more=continue');
    expect(document.activeElement).toBe(more);
    await user.keyboard('{Enter}');
    expect(screen.getAllByRole('heading', { level: 3 })).toHaveLength(5);
  });

  it('computes deterministic topPriority precedence: urgent decision > recovery > resume > returned', () => {
    const returnedTask = startedTask('ret', { title: 'Fix cancellation bug' });
    const resumeTask = baseTask('res', { title: 'Continue billing integration' });
    const recoveryTask = startedTask('rec', {
      title: 'Check interrupted sync',
      report: { completed: false, reportedAtUnixMs: WORKBENCH_NOW - 60_000 },
      executionHealth: { state: 'recovery', needs_attention: true, wait_review_due: false, wait_since_unix_ms: null },
    });
    const decisionTask = baseTask('dec', { title: 'Confirm rollout window' });

    const onlyReturned = buildToday([project({
      tasks: complete([returnedTask]),
      reviewRounds: complete([reviewRound('ret', 'rejected')]),
    })]);
    expect(onlyReturned.topPriority?.reason).toBe('returned');
    expect(onlyReturned.topPriority?.item.taskId).toBe('ret');

    const withResume = buildToday([project({
      tasks: complete([returnedTask, resumeTask]),
      reviewRounds: complete([reviewRound('ret', 'rejected')]),
    }, [suggestion('res', 'owned_by_me', 'resume')])]);
    expect(withResume.topPriority?.reason).toBe('resume');
    expect(withResume.topPriority?.item.taskId).toBe('res');

    const withRecovery = buildToday([project({
      tasks: complete([returnedTask, resumeTask, recoveryTask]),
      reviewRounds: complete([reviewRound('ret', 'rejected')]),
    }, [suggestion('res', 'owned_by_me', 'resume')])]);
    expect(withRecovery.topPriority?.reason).toBe('recovery');
    expect(withRecovery.topPriority?.item.taskId).toBe('rec');

    const withDecision = buildToday([project({
      tasks: complete([returnedTask, resumeTask, recoveryTask, decisionTask]),
      decisions: complete([decision('dec', { id: 'D-1', question: 'Approve rollout?' })]),
      reviewRounds: complete([reviewRound('ret', 'rejected')]),
    }, [suggestion('res', 'owned_by_me', 'resume')])]);
    expect(withDecision.topPriority?.reason).toBe('urgent_decision');
    expect(withDecision.topPriority?.item.taskId).toBe('dec');
  });

  it.each(['zh-CN', 'en-US'] as const)('shows clear upstream owner and notification expectation on waiting items in %s without action controls', async (language) => {
    await i18n.changeLanguage(language);
    const { container } = renderFrame({
      tasks: complete([
        startedTask('checkout', { title: 'Checkout page wiring' }),
        baseTask('api', { title: 'API confirmation', ownerPersonId: 'person-c' }),
      ]),
      dependencies: complete([dependency('checkout', 'api', { what: 'API confirmation' })]),
    });
    expect(screen.queryByTestId('workbench-top-priority')).toBeNull();
    const notify = screen.getByTestId('obs-today-wait-notify');
    expect(notify.textContent).toContain(language === 'zh-CN' ? '完成后会提醒你' : 'We will notify you once ready');
    expect(container.textContent).toContain('Owner Three');
    expect(container.querySelectorAll('button')).toHaveLength(0);
    expect(container.textContent).not.toMatch(/认领|接单|复制|Claim|Copy/);
    expect(findForbiddenVisibleText(defaultVisibleText(container))).toEqual([]);
  });
});
