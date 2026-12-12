import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe } from 'jest-axe';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from './i18n';
import { defaultVisibleText, findHumanLanguageViolations } from './lib/human-language-guard';
import { inboxProjectReadQueryOptions } from './lib/inbox-queries';
import { queryKeys, revokeObservationReads } from './lib/queries';
import type { TeamOverviewModelResponse } from './lib/types';
import type { OverviewInput, OverviewPart } from './core/overview';
import {
  DAY,
  NOW,
  approval,
  baseTask,
  complete,
  decision,
  makeInput,
  reviewRound,
} from './core/overview/__tests__/factories';
import { DEMO_OVERVIEW, DEMO_PROJECTS, mockViewport, renderApp } from './test-utils';

const PARTS: OverviewPart[] = ['tasks', 'dependencies', 'decisions', 'reviewRounds', 'handoffs', 'approvals', 'members', 'activity'];
const PROJECTS = { ...DEMO_PROJECTS, projects: [{ key: 'demo', title: 'Customer Portal', role: 'developer' }] };

function response(input: OverviewInput): TeamOverviewModelResponse {
  return {
    ok: true,
    project: 'demo',
    // The render clock advances from this real answer moment to the fixture's explicit derivation clock.
    read_at_unix_ms: Date.now(),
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

function pageInput(): OverviewInput {
  return makeInput({
    tasks: complete([
      baseTask('answer-task', {
        projectId: 'demo', ownerPersonId: 'person-a', agentName: 'Desk Agent', started: true, agentActive: false,
      }),
      baseTask('other-task', {
        projectId: 'demo', ownerPersonId: 'person-b', agentName: null, started: true, agentActive: false,
      }),
      baseTask('assignment-task', {
        projectId: 'demo', ownerPersonId: 'person-a', agentName: null, started: false, agentActive: false,
      }),
      baseTask('review-task', {
        projectId: 'demo', ownerPersonId: 'person-b', started: true, agentActive: false,
        submittedResultAtUnixMs: NOW - DAY,
      }),
      baseTask('outside-task', {
        projectId: 'demo', ownerPersonId: 'person-a', agentName: null,
        externalWait: { party: 'Outside Example', sinceUnixMs: NOW - 8 * DAY },
      }),
    ]),
    decisions: complete([
      decision('answer-task', {
        id: 'answer-record', allowedResponderIds: ['person-a'], createdAtUnixMs: NOW - 2 * DAY,
        question: 'Should the empty state explain the next step?', impact: 'Three downstream checks can continue.',
      }),
      decision('other-task', {
        id: 'other-record', allowedResponderIds: ['person-b'], createdAtUnixMs: NOW - 9 * DAY,
        question: 'Should this result be reworked?',
      }),
    ]),
    reviewRounds: complete([reviewRound('review-task', 'open', {
      reviewerPersonId: 'person-a', authorPersonId: 'person-b',
    })]),
    handoffs: complete([{
      id: 'assignment-record', taskId: 'assignment-task', kind: 'responsibility', status: 'proposed', pending: true,
      fromPersonId: 'person-b', toPersonId: 'person-a', updatedAtUnixMs: NOW,
    }]),
    approvals: complete([
      approval('lesson-confirmation', 'person-a', {
        id: 'lesson-record', projectId: 'demo', title: 'Check the interface version first', sinceUnixMs: NOW - 6 * DAY,
      }),
      approval('plan-approval', 'person-a', {
        id: 'plan-record', projectId: 'demo', title: 'Recovery work breakdown', sinceUnixMs: NOW - DAY,
      }),
    ]),
    options: {
      nowUnixMs: NOW,
      stalledAfterDays: 3,
      views: { me: { personId: 'person-a', projectId: 'demo' } },
    },
  });
}

function json(payload: unknown) {
  return new Response(JSON.stringify(payload), { status: 200, headers: { 'content-type': 'application/json' } });
}

function setup({
  input = pageInput(),
  modelPayload,
  projectsPayload = PROJECTS,
  initialPath = '/inbox?scope=demo&item=answer-record&kind=decision',
  shell,
}: {
  input?: OverviewInput;
  modelPayload?: unknown;
  projectsPayload?: unknown;
  initialPath?: string;
  /** The shell read's reply; unset keeps the unrouted default (an unpinned deployment). */
  shell?: unknown;
} = {}) {
  let currentModel: unknown = modelPayload === undefined ? response(input) : modelPayload;
  const calls: Array<{ method: string; url: string; op?: string }> = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const op = init?.body ? JSON.parse(String(init.body)).query?.op : undefined;
    calls.push({ method: init?.method ?? 'GET', url, op });
    if (url.includes('/api/team/projects')) return json(projectsPayload);
    if (url.includes('/api/team/overview-model')) return json(currentModel);
    if (url.includes('/api/team/overview')) return json({ ...DEMO_OVERVIEW, identity: { actor_id: 'anon', client_id: 'personal' } });
    if (shell !== undefined && url.includes('/api/team/shell')) return json(shell);
    return json({ ok: false, error: { code: 'NoRoute', message: 'Synthetic missing read' } });
  });
  vi.stubGlobal('fetch', fetchMock);
  const rendered = renderApp(initialPath);
  return {
    ...rendered,
    calls,
    fetchMock,
    setModel(value: unknown) { currentModel = value; },
  };
}

afterEach(async () => {
  vi.unstubAllGlobals();
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

describe('read-only pending detail', () => {
  it.each(['zh-CN', 'en-US'])('shows the decision, evidence and recovery on a narrow screen in %s', async (language) => {
    await i18n.changeLanguage(language);
    const viewport = mockViewport(390);
    try {
      const input = pageInput();
      if (input.tasks.coverage === 'complete') {
        input.tasks.items[0].report = { completed: false, reportedAtUnixMs: NOW - 2 * DAY + 60 * 60 * 1000 };
      }
      if (input.decisions.coverage === 'complete') {
        Object.assign(input.decisions.items[0], { description: 'Two options are still under consideration.' });
      }
      const { calls } = setup({ input });
      const article = await screen.findByTestId('inbox-focus');
      const page = screen.getByTestId('page-inbox');
      expect(within(article).getByRole('heading', { level: 1 }).textContent).toBe('Should the empty state explain the next step?');
      expect(article.querySelector('header')?.dataset.tone).toBe('personal');
      expect(article.querySelector('header')?.contains(screen.getByTestId('inbox-impact'))).toBe(true);
      expect(within(article).getAllByRole('heading', { level: 2 })).toHaveLength(1);
      expect(article.textContent).toContain('Customer Portal');
      expect(article.textContent).toContain('Two options are still under consideration.');
      expect(screen.getByTestId('inbox-impact').textContent).toContain('Three downstream checks can continue.');
      expect(screen.getByTestId('inbox-basis').textContent).toContain(i18n.t('inbox.page.ageDays', { count: 2 }));
      expect(screen.getByTestId('inbox-task-link').getAttribute('href')).toBe('/tasks/answer-task?scope=demo');
      expect(within(page).getByTestId('freshness-badge')).toBeTruthy();
      expect(within(page).getByRole('link', { name: i18n.t('inbox.page.back') }).getAttribute('href')).toBe('/workbench');
      const connect = within(page).getByRole('link', { name: i18n.t('inbox.page.connection') });
      const address = new URL(connect.getAttribute('href')!, 'http://localhost');
      expect(address.pathname).toBe('/agent-connect');
      expect(address.searchParams.get('scope')).toBe('demo');
      const target = new URL(address.searchParams.get('returnTo')!, address);
      expect(target.pathname).toBe('/inbox');
      expect(target.searchParams.get('scope')).toBe('demo');
      expect(target.searchParams.get('detail')).toBe('answer:answer-record:person-a');
      expect(within(page).queryByRole('button')).toBeNull();
      expect(within(page).queryByRole('textbox')).toBeNull();
      expect(page.querySelector('details')).toBeNull();
      expect(calls.filter((call) => call.method !== 'GET' && call.op !== 'capabilities')).toEqual([]);
      expect(findHumanLanguageViolations(page)).toEqual([]);
      expect((await axe(page)).violations).toEqual([]);
    } finally {
      viewport.restore();
    }
  });

  it('keeps old list bookmarks and filters on My work without selecting any item', async () => {
    const { router } = setup({ initialPath: '/inbox?scope=demo&tab=needs-me&chain=2' });
    await waitFor(() => expect(router.state.location.pathname).toBe('/workbench'));
    expect(router.state.location.search).toBe('?scope=demo&tab=needs-me&chain=2');
    expect(screen.queryByTestId('page-inbox')).toBeNull();
  });

  it('returns to the filtered history entry after following a link from My work', async () => {
    const { router } = setup({ initialPath: '/workbench?scope=demo&filter=mine' });
    await act(async () => {
      await router.navigate('/inbox?scope=demo&item=answer-record', { state: { from: '/workbench?scope=demo&filter=mine' } });
    });
    const page = await screen.findByTestId('page-inbox');
    await within(page).findByTestId('inbox-focus');
    const back = within(page).getByRole('link', { name: i18n.t('inbox.page.back') });
    back.focus();
    await userEvent.keyboard('{Enter}');
    await waitFor(() => expect(router.state.location.pathname).toBe('/workbench'));
    expect(router.state.location.search).toBe('?scope=demo&filter=mine');
    expect(router.state.historyAction).toBe('POP');
  });

  it('returns to the original project and preserves the pending item when opening its task', async () => {
    const { router } = setup({ initialPath: '/projects/demo?tab=plan&filter=waiting' });
    await act(async () => {
      await router.navigate('/inbox?scope=demo&item=answer-record', { state: { fromProject: 'demo' } });
    });
    await userEvent.click(await screen.findByTestId('inbox-task-link'));
    expect(router.state.location.pathname).toBe('/tasks/answer-task');
    expect(router.state.location.state).toMatchObject({ fromProject: 'demo' });
    await act(async () => { await router.navigate(-1); });
    const page = await screen.findByTestId('page-inbox');
    await within(page).findByTestId('inbox-focus');
    await userEvent.click(within(page).getByRole('link', { name: i18n.t('projectViews.return') }));
    await waitFor(() => expect(router.state.location.pathname).toBe('/projects/demo'));
    expect(router.state.location.search).toBe('?tab=plan&filter=waiting');
    expect(router.state.historyAction).toBe('POP');
  });

  it.each([
    ['item=assignment-record&kind=handoff', 'Synthetic assignment-task'],
    ['item=lesson-record&kind=lesson-confirmation', 'Check the interface version first'],
    ['detail=plan-approval:plan-record:person-a', 'Recovery work breakdown'],
    ['item=round-review-task-open&kind=review', 'Synthetic review-task'],
    ['detail=answer:answer-record:person-a', 'Should the empty state explain the next step?'],
    ['item=answer-record', 'Should the empty state explain the next step?'],
  ])('opens exactly the linked item for %s', async (query, expected) => {
    setup({ initialPath: `/inbox?scope=demo&${query}` });
    const focus = await screen.findByTestId('inbox-focus');
    expect(within(focus).getByRole('heading', { level: 1 }).textContent).toBe(expected);
    expect(within(focus).queryByRole('button')).toBeNull();
    expect(within(focus).getByTestId('inbox-next')).toBeTruthy();
    if (query.includes('kind=review')) {
      expect(within(focus).getByTestId('inbox-task-link').getAttribute('href'))
        .toBe('/tasks/review-task?scope=demo&round=round-review-task-open');
    }
  });

  it('retains prefixed approval IDs after a large composed read, reordering and removal', async () => {
    const input = pageInput();
    const items = Array.from({ length: 125 }, (_, index) =>
      approval('plan-approval', 'person-a', { projectId: 'demo', id: `plan:row-${index}`, title: `Branch changes version ${index}` }));
    input.approvals = complete(items);
    const path = '/inbox?scope=demo&detail=plan-approval%3Aplan%3Arow-124%3Aperson-a';
    const { queryClient, router, setModel, calls } = setup({ input, initialPath: path });
    const heading = () => within(screen.getByTestId('inbox-focus')).getByRole('heading', { level: 1 });
    await screen.findByTestId('inbox-focus');
    expect(heading().textContent).toBe('Branch changes version 124');
    const update = async (rows: typeof items) => {
      setModel(response({ ...input, approvals: complete(rows) }));
      await act(async () => { await queryClient.refetchQueries({ queryKey: ['team', 'overview-model-inbox'] }); });
    };
    await update([...items].reverse());
    expect(heading().textContent).toBe('Branch changes version 124');
    await update(items.slice(0, -1));
    await screen.findByTestId('inbox-unavailable');
    expect(screen.queryByTestId('inbox-focus')).toBeNull();
    expect(router.state.location.pathname + router.state.location.search).toBe(path);
    expect(calls.some((call) => call.url.includes('/api/team/action'))).toBe(false);
  });

  it('does not issue a planning query or manufacture an intended recipient when approvals cannot be read', async () => {
    const input = pageInput();
    input.approvals = { coverage: 'unread', reason: 'not-read' };
    const { calls } = setup({ input, initialPath: '/inbox?scope=demo&item=plan-record' });
    await screen.findByTestId('inbox-partial');
    expect(screen.queryByTestId('inbox-focus')).toBeNull();
    expect(calls.some((call) => call.op === 'planning.candidates')).toBe(false);
  });

  it('identifies a named colleague without showing them as the viewer or inviting a reply', async () => {
    setup({ initialPath: '/inbox?detail=answer:other-record:person-b' });
    expect((await screen.findByTestId('inbox-not-mine')).textContent).toContain('Reviewer Two');
    expect(screen.queryByTestId('inbox-next')).toBeNull();
    expect(screen.queryByRole('link', { name: i18n.t('inbox.page.connection') })).toBeNull();
  });

  it.each([
    'scope=demo&detail=bogus&tab=needs-me',
    'scope=demo&detail=',
    'scope=another&item=answer-record',
    'scope=demo&item=answer-record&kind=review',
    'scope=demo&detail=plan-approval:plan-record:person-b',
    'scope=demo&item=plan-record&item=answer-record',
  ])('does not rewrite or substitute an invalid link for %s', async (search) => {
    const { router } = setup({ initialPath: `/inbox?${search}` });
    await screen.findByTestId('inbox-unavailable');
    expect(screen.queryByTestId('inbox-focus')).toBeNull();
    expect(router.state.location.search).toBe(`?${search}`);
  });

  it('hides changed decisions without picking another question on the same task', async () => {
    const input = pageInput();
    input.decisions = complete([
      decision('answer-task', { id: 'answer-record', current: false }),
      decision('answer-task', { id: 'newer', question: 'Who will check the new plan?' }),
    ]);
    setup({ input });
    await screen.findByTestId('inbox-unavailable');
    expect(screen.queryByText('Who will check the new plan?')).toBeNull();
  });

  it('keeps long business terms and negatives without truncation and suppresses diagnostic text', async () => {
    const input = pageInput();
    const question = `<b>${'Additional checks '.repeat(30)}do not send version 8</b>`;
    input.decisions = complete([decision('answer-task', {
      id: 'answer-record', question, impact: 'client[secret]=synthetic-private-record',
    })]);
    setup({ input });
    const focus = await screen.findByTestId('inbox-focus');
    const heading = within(focus).getByRole('heading', { level: 1 });
    expect(heading.textContent).toBe(question);
    expect(heading.querySelector('b')).toBeNull();
    expect(heading.hasAttribute('data-truncate')).toBe(false);
    expect(focus.textContent).not.toMatch(/synthetic-private-record|answer-record/);
  });

  it('keeps the time unknown for a future report and a future wait', async () => {
    setup({ modelPayload: { ...response(pageInput()), read_at_unix_ms: Date.now() + 40 * DAY } });
    const focus = await screen.findByTestId('inbox-focus');
    expect(focus.querySelector('header')?.textContent).toContain(i18n.t('inbox.page.ageUnknown'));
    expect(screen.getByTestId('inbox-basis').textContent).toContain(i18n.t('inbox.page.ageUnknown'));
  });

  it('uses the deployment time zone at a calendar boundary', async () => {
    const now = Date.parse('2026-01-15T00:10:00Z');
    for (const [zone, day] of [['UTC', 1], ['Asia/Taipei', 0]] as const) {
      const input = pageInput();
      input.options.nowUnixMs = now;
      if (input.decisions.coverage === 'complete') input.decisions.items[0].createdAtUnixMs = now - 3600000;
      const page = setup({ input, shell: { ok: true, source: 'demo', organizationName: null, perspective: null, displayTimeZone: zone } });
      const focus = await screen.findByTestId('inbox-focus');
      await waitFor(() => expect(page.queryClient.getQueryState(queryKeys.shell)?.status).toBe('success'));
      await waitFor(() => expect(focus.querySelector('header')?.textContent)
        .toContain(day ? i18n.t('inbox.page.ageDays', { count: day }) : i18n.t('inbox.page.ageToday')));
      page.unmount();
    }
  });

  it.each(['zh-CN', 'en-US'])('keeps unavailable, incomplete and failed states distinct in %s', async (language) => {
    await i18n.changeLanguage(language);
    const anonymous = pageInput();
    anonymous.options.views = {};
    const partial = pageInput();
    partial.decisions = { coverage: 'partial', reason: 'read-failed', items: [] };
    const denied = { ok: false, error: { code: 'Forbidden', message: 'private-raw-diagnostic' } };
    for (const [modelPayload, testId] of [
      [response(makeInput({ options: anonymous.options })), 'inbox-unknown'],
      [response(makeInput({ options: pageInput().options })), 'inbox-unavailable'],
      [response(partial), 'inbox-partial'],
      [denied, 'state-forbidden'],
      [{ ok: false, error: { code: 'InternalError', message: 'private-raw-diagnostic' } }, 'inbox-failed'],
      [{ ...response(pageInput()), project: 'other' }, 'inbox-failed'],
      [{ ...response(pageInput()), input: { ...pageInput(), approvals: { coverage: 'complete' } } }, 'inbox-failed'],
    ] as const) {
      const rendered = setup({ modelPayload });
      await screen.findByTestId(testId);
      const page = screen.getByTestId('page-inbox');
      expect(within(page).queryByTestId('inbox-focus')).toBeNull();
      expect(defaultVisibleText(page)).not.toMatch(/undefined|null|NaN|private-raw-diagnostic|Should the empty state/);
      expect(findHumanLanguageViolations(page)).toEqual([]);
      rendered.unmount();
    }
  });

  it('keeps known details visible with an explicit warning for incomplete data', async () => {
    const input = pageInput();
    input.handoffs = { coverage: 'unread', reason: 'read-failed' };
    setup({ input });
    await screen.findByTestId('inbox-focus');
    expect(screen.getByTestId('inbox-partial').textContent).toBe(i18n.t('inbox.page.incomplete'));
  });

  it('clears the selected item immediately on revocation and refuses future reads', async () => {
    const { queryClient, fetchMock } = setup();
    await screen.findByTestId('inbox-focus');
    const options = inboxProjectReadQueryOptions('demo');
    await act(async () => { revokeObservationReads(queryClient); });
    await screen.findByTestId('state-forbidden');
    expect(screen.queryByTestId('inbox-focus')).toBeNull();
    expect(queryClient.getQueryData(options.queryKey)).toBeUndefined();
    const calls = fetchMock.mock.calls.length;
    await expect(options.queryFn({ signal: new AbortController().signal, client: queryClient }))
      .rejects.toThrow('Observation access revoked');
    expect(fetchMock.mock.calls.length).toBe(calls);
  });
});
