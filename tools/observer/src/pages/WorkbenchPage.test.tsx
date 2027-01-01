import { QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { OVERVIEW_PARTS, type OverviewInput } from '../core/overview';
import i18n from '../i18n';
import { CraftThemeProvider } from '../components/CraftThemeProvider';
import { DisplayTimeZoneProvider } from '../lib/display-clock';
import { readWorkSuggestions } from '../components/workbench/today-queries';
import { PerspectiveProvider } from '../lib/perspective/PerspectiveProvider';
import { unknownPerspectiveFacts } from '../lib/perspective/types';
import { createAppQueryClient, revokeObservationReads } from '../lib/queries';
import { RevocationProvider } from '../lib/revocation';
import { ScopeProvider } from '../lib/scope';
import { stubFetch } from '../test-utils';
import { myWorkInput } from '../test-fixtures/workbench';
import { WorkbenchPage } from './WorkbenchPage';

const PROJECT = { key: 'demo', title: 'Synthetic Project', role: 'developer' };

function responseFor(source: OverviewInput, key = 'demo') {
  const input = structuredClone(source);
  input.tasks = { ...input.tasks, items: input.tasks.items?.map((item) => ({ ...item, projectId: key })) ?? [] };
  input.approvals = { ...input.approvals, items: input.approvals.items?.map((item) => ({ ...item, projectId: key })) ?? [] };
  input.options.views = { ...input.options.views, me: { personId: input.options.views?.me?.personId, projectId: key } };
  return {
    ok: true,
    project: key,
    read_at_unix_ms: input.options.nowUnixMs,
    input,
    coverage: Object.fromEntries(OVERVIEW_PARTS.map((part) => [part, {
      status: input[part].coverage,
      ...(input[part].coverage === 'complete' ? {} : { reason: input[part].reason }),
      missing: [],
    }])),
    freshness: {
      report_received: { status: 'not_measured' },
      authoritative: { status: 'measured', project_revision: '42', at_unix_ms: input.options.nowUnixMs },
      page_read: { status: 'measured', at_unix_ms: input.options.nowUnixMs },
    },
  };
}

function emptyInput() {
  return myWorkInput({
    tasks: { coverage: 'complete', items: [] },
    dependencies: { coverage: 'complete', items: [] },
    decisions: { coverage: 'complete', items: [] },
    reviewRounds: { coverage: 'complete', items: [] },
    handoffs: { coverage: 'complete', items: [] },
    approvals: { coverage: 'complete', items: [] },
    activity: { coverage: 'complete', items: [] },
  });
}

function renderWorkbench(queryClient = createAppQueryClient({ retry: false }), pinnedZone: string | null = null, entry = '/workbench') {
  const utils = render(
    <QueryClientProvider client={queryClient}>
      <CraftThemeProvider>
        <RevocationProvider>
          <MemoryRouter initialEntries={[entry]}>
            <ScopeProvider>
              <PerspectiveProvider facts={unknownPerspectiveFacts()}>
                <DisplayTimeZoneProvider timeZone={pinnedZone}>
                  <WorkbenchPage />
                </DisplayTimeZoneProvider>
              </PerspectiveProvider>
            </ScopeProvider>
          </MemoryRouter>
        </RevocationProvider>
      </CraftThemeProvider>
    </QueryClientProvider>,
  );
  return { queryClient, ...utils };
}

function suggestions(overrides: Record<string, unknown> = {}) {
  return {
    ok: true, result: {
      project_revision: '42', protocol_version: 1,
      data: {
        identity: { person_id: 'person-a' }, items: [], next_cursor: null, execution_authorized: false,
        coverage: { items_complete: true, resume_complete: true }, ...overrides,
      },
    },
  };
}

function stubModel(input: OverviewInput, extra: Record<string, unknown> = {}) {
  return stubFetch({
    '/api/team/overview-model': { ...responseFor(input), ...extra },
    '/api/team/read': suggestions(),
    '/api/team/projects': { ok: true, projects: [PROJECT] },
  });
}

beforeEach(async () => {
  await i18n.changeLanguage('zh-CN');
});

describe('WorkbenchPage seven read states in Chinese and English', () => {
  it.each(['zh-CN', 'en-US'] as const)('renders data, empty, partial and unknown in %s', async (language) => {
    await i18n.changeLanguage(language);
    stubModel(myWorkInput());
    const populated = renderWorkbench();
    expect(await screen.findByTestId('workbench-frame')).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId('workbench-frame').getAttribute('data-state')).toBe('data'));
    populated.unmount();

    stubModel(emptyInput());
    const empty = renderWorkbench();
    await waitFor(() => expect(screen.getByTestId('workbench-frame').getAttribute('data-state')).toBe('empty'));
    expect(screen.getAllByTestId('obs-empty-state').length).toBeGreaterThan(0);
    empty.unmount();

    stubModel(myWorkInput({ dependencies: { coverage: 'partial', reason: 'read-failed', items: [] } }));
    const partial = renderWorkbench();
    expect((await screen.findByTestId('workbench-frame')).getAttribute('data-state')).toBe('partial');
    expect(screen.getByTestId('workbench-partial')).toBeTruthy();
    expect(document.body.textContent).not.toMatch(/\b(?:read-failed|coverage)\b/);
    partial.unmount();

    stubModel(myWorkInput(), { ordering: 'incomparable' });
    const unknown = renderWorkbench();
    expect((await screen.findByTestId('workbench-frame')).getAttribute('data-state')).toBe('unknown');
    expect(screen.getByTestId('workbench-ordering-unknown')).toBeTruthy();
    unknown.unmount();
  });

  it.each([
    ['zh-CN', (day: number) => `Owner One · 今天，11 月 ${day} 日`],
    ['en-US', (day: number) => `Owner One · Today, November ${day}`],
  ] as const)('words the header day on the display clock in the display zone, not the real read moment, in %s', async (language, subtitle) => {
    await i18n.changeLanguage(language);
    const input = myWorkInput();
    // A fixture clock a day and a half behind the read, like the canonical demo: the reference clock
    // sits on the fixture day (2026-11-19 12:00 UTC) and the header reads that day in the pinned zone.
    // UTC-11 is still the 19th and UTC+14 is already the 20th; the real read moment would say the
    // 20th and the 21st.
    const readAt = input.options.nowUnixMs + 36 * 60 * 60_000;
    stubModel(input, { read_at_unix_ms: readAt });
    vi.useFakeTimers({ toFake: ['Date'] });
    try {
      vi.setSystemTime(readAt + 5 * 60_000);
      for (const [zone, day] of [['Pacific/Pago_Pago', 19], ['Pacific/Kiritimati', 20]] as const) {
        const view = renderWorkbench(createAppQueryClient({ retry: false }), zone);
        expect(await screen.findByTestId('workbench-frame')).toBeTruthy();
        expect(screen.getByText(subtitle(day))).toBeTruthy();
        view.unmount();
      }
    } finally {
      vi.useRealTimers();
    }
  });

  it('words the English header month in the display zone at a month edge', async () => {
    await i18n.changeLanguage('en-US');
    const input = myWorkInput();
    // The reference clock sits at 2026-11-30 20:00 UTC: still November 30th at UTC-11, already
    // December 1st at UTC+14, so the month name follows the zone too.
    const reference = Date.UTC(2026, 10, 30, 20, 0);
    const readAfterNowMs = 36 * 60 * 60_000;
    stubModel(input, { read_at_unix_ms: input.options.nowUnixMs + readAfterNowMs });
    vi.useFakeTimers({ toFake: ['Date'] });
    try {
      vi.setSystemTime(reference + readAfterNowMs);
      for (const [zone, month, day] of [['Pacific/Pago_Pago', 'November', 30], ['Pacific/Kiritimati', 'December', 1]] as const) {
        const view = renderWorkbench(createAppQueryClient({ retry: false }), zone);
        expect(await screen.findByTestId('workbench-frame')).toBeTruthy();
        expect(screen.getByText(`Owner One · Today, ${month} ${day}`)).toBeTruthy();
        view.unmount();
      }
    } finally {
      vi.useRealTimers();
    }
  });

  it('ages the frame\'s rows against the display clock, not the read\'s answer moment', async () => {
    const input = myWorkInput();
    // The read answered three days after the derivation clock it carries, and real time is twenty
    // seconds past the answer. The display clock is the fixture clock plus those twenty seconds, so
    // the fixture's minute-old report reads 1 分钟前; against the answer moment it would read 3 天前.
    stubModel(input, { read_at_unix_ms: input.options.nowUnixMs + 3 * 86_400_000 });
    vi.useFakeTimers({ toFake: ['Date'] });
    try {
      vi.setSystemTime(input.options.nowUnixMs + 3 * 86_400_000 + 20_000);
      renderWorkbench();
      expect(await screen.findByTestId('workbench-frame')).toBeTruthy();
      expect(screen.getAllByText(/上次汇报 · 1 分钟前/).length).toBeGreaterThan(0);
      expect(screen.queryByText('3 天前')).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it.each(['zh-CN', 'en-US'] as const)('renders loading and failure in %s', async (language) => {
    await i18n.changeLanguage(language);
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes('/api/team/projects')) {
        return new Response(JSON.stringify({ ok: true, projects: [PROJECT] }), { status: 200, headers: { 'content-type': 'application/json' } });
      }
      return new Promise<Response>(() => {});
    }));
    const loading = renderWorkbench();
    expect(await screen.findByTestId('workbench-loading')).toBeTruthy();
    expect(screen.queryByTestId('obs-empty-state')).toBeNull();
    loading.unmount();

    stubFetch({
      '/api/team/overview-model': { ok: false, error: { code: 'Unavailable', message: 'synthetic failure' } },
      '/api/team/projects': { ok: true, projects: [PROJECT] },
    });
    renderWorkbench();
    expect(await screen.findByTestId('workbench-failed')).toBeTruthy();
    expect(document.body.textContent).not.toContain('Unavailable');
    expect(document.body.textContent).not.toContain('synthetic failure');
  });

  it.each(['zh-CN', 'en-US'] as const)('clears the page and stops the model read immediately after revocation in %s', async (language) => {
    await i18n.changeLanguage(language);
    stubModel(myWorkInput());
    const { queryClient } = renderWorkbench();
    expect(await screen.findByTestId('workbench-frame')).toBeTruthy();
    const callsBefore = vi.mocked(fetch).mock.calls.length;
    act(() => { revokeObservationReads(queryClient); });
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    expect(screen.queryByTestId('workbench-frame')).toBeNull();
    expect(document.body.textContent).not.toContain('Synthetic mine-running');
    expect(vi.mocked(fetch).mock.calls.length).toBe(callsBefore);
  });

  it.each(['zh-CN', 'en-US'] as const)('renders forbidden access without leaking the old model in %s', async (language) => {
    await i18n.changeLanguage(language);
    stubFetch({
      '/api/team/overview-model': { ok: false, error: { code: 'Forbidden', message: 'restricted synthetic scope' } },
      '/api/team/projects': { ok: true, projects: [PROJECT] },
    });
    renderWorkbench();
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    expect(screen.queryByTestId('workbench-frame')).toBeNull();
    expect(document.body.textContent).not.toContain('restricted synthetic scope');
  });
});

describe('project scope selection', () => {
  it('uses the only authorized project when all scope is selected', async () => {
    stubModel(myWorkInput());
    renderWorkbench();
    await screen.findByTestId('workbench-frame');
    const modelCall = vi.mocked(fetch).mock.calls.find(([input]) => String(input).includes('/api/team/overview-model'));
    expect(String(modelCall?.[0])).toContain('project=demo');
  });

  it('shows same-id work in distinct projects without a picker or default project', async () => {
    stubFetch({
      '/api/team/projects': { ok: true, projects: [PROJECT, { key: 'second', title: 'Another project' }] },
      'overview-model?project=demo': responseFor(myWorkInput()),
      'overview-model?project=second': responseFor(myWorkInput(), 'second'),
      '/api/team/read': suggestions(),
    });
    renderWorkbench();
    await waitFor(() => expect(screen.queryAllByText('Synthetic mine-decision').length).toBe(2));
    // 1 of the 8 decide items is promoted to the Top-1 Priority Hero, leaving 7 in decide (4 visible + 3 hidden).
    await userEvent.setup().click(await screen.findByRole('button', { name: '再显示 3 项' }));
    expect(screen.getAllByText('Synthetic mine-running')).toHaveLength(2);
    expect(screen.queryByTestId('workbench-select-project')).toBeNull();
    const paths = screen.getAllByRole('link', { name: /Which synthetic option/ })
      .map((link) => link.getAttribute('href'));
    expect(paths).toEqual([
      '/inbox?scope=demo&item=decision-mine-decision&kind=decision',
      '/inbox?scope=second&item=decision-mine-decision&kind=decision',
    ]);
  });

  it('respects an explicit scope and never falls back to the sole readable project', async () => {
    const calls = stubModel(myWorkInput());
    renderWorkbench(undefined, null, '/workbench?scope=no-such-project');
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    expect(calls.mock.calls.some(([url]) => String(url).includes('overview-model'))).toBe(false);
  });

  it('keeps other projects readable on a local denial and never shows the denied name', async () => {
    stubFetch({
      '/api/team/projects': { ok: true, projects: [PROJECT, { key: 'second', title: 'Restricted project' }] },
      'overview-model?project=demo': responseFor(myWorkInput()),
      'overview-model?project=second': { ok: false, error: { code: 'Forbidden', message: 'Server detail' } },
      '/api/team/read': suggestions(),
    });
    renderWorkbench();
    expect(await screen.findByText('Synthetic mine-running')).toBeTruthy();
    expect(await screen.findByText(/部分项目已无法查看/)).toBeTruthy();
    expect(document.body.textContent).not.toMatch(/Server detail|Restricted project|今天没有/);
  });

  it('fails closed on an unexpected project response and retries the read only', async () => {
    const user = userEvent.setup();
    stubModel(myWorkInput(), { project: 'another' });
    renderWorkbench();
    const retry = await screen.findByRole('button', { name: '重新读取' });
    expect(screen.queryByText('Synthetic mine-running')).toBeNull();
    const calls = stubModel(myWorkInput());
    await user.click(retry);
    expect(await screen.findByText('Synthetic mine-running')).toBeTruthy();
    expect(calls.mock.calls.some(([url]) => String(url).includes('/command'))).toBe(false);
  });

  it.each(['zh-CN', 'en-US'] as const)('distinguishes unconfirmed work from visible older work in %s', async (language) => {
    await i18n.changeLanguage(language);
    const input = emptyInput();
    input.tasks = myWorkInput().tasks;
    input.options.views!.me!.personId = 'person-b';
    input.activity = { coverage: 'partial', reason: 'permission-restricted', items: [] };
    const model = responseFor(input);
    const calls = stubModel(input, {
      freshness: { ...model.freshness, authoritative: { status: 'not_measured' } },
      last_trusted_at_unix_ms: null,
    });
    const first = renderWorkbench();
    const warning = await screen.findByTestId('workbench-ordering-unknown');
    expect(warning.textContent).toBe(i18n.t('workbench.today.unknown'));
    expect(screen.queryByText(i18n.t('workbench.today.empty'))).toBeNull();
    expect(screen.queryByRole('listitem')).toBeNull();
    expect(calls.mock.calls.some(([url]) => String(url).includes('/api/team/read'))).toBe(false);
    first.unmount();

    const older = responseFor(myWorkInput());
    const lastRead = older.read_at_unix_ms - 120_000;
    stubModel(older.input, {
      freshness: { ...older.freshness, authoritative: { status: 'stale', at_unix_ms: lastRead } },
      last_trusted_at_unix_ms: lastRead,
    });
    renderWorkbench();
    expect((await screen.findByTestId('workbench-ordering-unknown')).textContent).toBe(i18n.t('workbench.today.stale'));
    expect(screen.getByText('Synthetic mine-running')).toBeTruthy();
  });

  it('does not label another project’s current rows as previous content', async () => {
    const unread = responseFor(emptyInput(), 'second');
    stubFetch({
      '/api/team/projects': { ok: true, projects: [PROJECT, { key: 'second', title: 'Another project' }] },
      'overview-model?project=demo': responseFor(myWorkInput()),
      'overview-model?project=second': {
        ...unread, freshness: { ...unread.freshness, authoritative: { status: 'stale' } },
      },
      '/api/team/read': suggestions(),
    });
    renderWorkbench();
    expect(await screen.findByText('Synthetic mine-running')).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId('workbench-ordering-unknown').textContent)
      .toBe(i18n.t('workbench.today.unknown')));
  });

  it('never gives an all-clear on a partial, stale or unidentifiable read', async () => {
    for (const scenario of ['stale', 'identity', 'unread']) {
      const input = emptyInput();
      if (scenario === 'identity') input.options.views!.me!.personId = null;
      if (scenario === 'unread') input.approvals = { coverage: 'unread', reason: 'permission-restricted' };
      stubModel(input, scenario === 'stale' ? { freshness: { authoritative: { status: 'stale' } } } : {});
      const view = renderWorkbench();
      expect(await screen.findByTestId('workbench-frame')).toBeTruthy();
      expect(screen.queryByTestId('obs-empty-state')).toBeNull();
      expect(document.body.textContent).not.toContain('今天没有需要你处理的事');
      view.unmount();
    }
  });

  it('uses the bound project and identity when the service suggests available work', async () => {
    const input = emptyInput();
    input.tasks = { coverage: 'complete', items: [{ id: 'draft', ownerPersonId: null, title: 'Write a guide' }] };
    stubFetch({
      '/api/team/projects': { ok: true, projects: [PROJECT] },
      '/api/team/overview-model': responseFor(input),
      '/api/team/read': suggestions({ items: [{
        work_id: 'draft', suggested_action: 'try_claim', dependency_blocked: false, navigation: 'prepare',
        responsibility: { relation: 'pool', owner: null, member_person_id: 'person-a', coordination_allowed_advisory: true,
          current_executor_matches_client: true },
      }] }),
    });
    renderWorkbench();
    expect(await screen.findByText('Write a guide')).toBeTruthy();
    expect(screen.getByText(/可请助手尝试认领/)).toBeTruthy();
    expect(screen.queryByRole('button')).toBeNull();
    const body = vi.mocked(fetch).mock.calls.find(([url]) => String(url).endsWith('/read'))?.[1]?.body;
    expect(JSON.parse(String(body))).toEqual({
      project: 'demo', query: { op: 'work.next', limit: 50, protocol_version: 1 },
    });
  });
});

describe('navigation coverage', () => {
  it.each(['zh-CN', 'en-US'])('shows only the confirmed executor a continuation and preserves the owner in %s', async (language) => {
    await i18n.changeLanguage(language);
    const input = emptyInput();
    const responsibility = {
      relation: 'executing_for_other', member_person_id: 'person-a', owner: 'person-c', pending: null,
      current_executor: { kind: 'agent_run', person_id: 'person-a', agent_id: 'agent-one' },
      current_executor_matches_client: true, coordination_allowed_advisory: true,
    };
    const hint = { workstream_id: 'sales', navigation: 'prepare', suggested_action: 'resume', dependency_blocked: false, responsibility };
    const rejected = [
      ...[
        { relation: 'owned_by_other' }, { relation: 'assigned_to_other' }, { owner: null }, { owner: 'person-b' },
        { member_person_id: 'person-b' }, { current_executor: null }, { current_executor: undefined },
        { pending: { person_id: 'person-b' } }, { pending: undefined },
        { current_executor: { person_id: 'person-b' } }, { current_executor_matches_client: false },
        { current_executor_matches_client: undefined }, { coordination_allowed_advisory: false }, { coordination_allowed_advisory: undefined },
      ].map((change) => ({ ...hint, responsibility: { ...responsibility, ...change } })),
      { ...hint, workstream_id: 'other' }, { ...hint, navigation: 'observe' }, { ...hint, dependency_blocked: true },
      { ...hint, suggested_action: 'try_claim' }, { ...hint, suggested_action: 'observe' },
    ];
    const items = [
      { ...hint, work_id: 'catalog' }, { ...hint, work_id: 'pricing', navigation: 'resume', state: 'claimed' },
      { ...hint, work_id: 'unowned' },
      { ...hint, work_id: 'mine', responsibility: { ...responsibility, owner: 'person-a' } },
      ...rejected.map((item, index) => ({ ...item, work_id: 'other-' + index })),
    ];
    input.tasks = { coverage: 'complete', items: items.map(({ work_id }, index) => ({
      id: work_id, workstreamId: 'sales', ownerPersonId: work_id === 'unowned' ? null : work_id === 'mine' ? 'person-a' : 'person-c',
      title: ['Check catalog', 'Check pricing'][index] ?? 'Other work',
    })) };
    stubFetch({
      '/api/team/projects': { ok: true, projects: [PROJECT] },
      '/api/team/overview-model': responseFor(input),
      '/api/team/read': suggestions({ items }),
    });
    renderWorkbench();
    expect(await screen.findByText('Check catalog')).toBeTruthy();
    expect(screen.getByText('Check pricing')).toBeTruthy();
    expect(screen.getAllByText(i18n.t('workbench.today.next.resume'))).toHaveLength(2);
    expect(screen.getAllByText(i18n.t('workbench.today.owner', { name: 'Owner Three' }))).toHaveLength(2);
    expect(screen.queryByText('Other work')).toBeNull();
    expect(screen.queryByRole('button')).toBeNull();
    expect(document.body.textContent).not.toMatch(/executing_for_other|current_executor|person-[ac]|agent-one/);
  });

  it.each(['zh-CN', 'en-US'])('shows one scoped escalation per task and ignores earlier contracts in %s', async (language) => {
    await i18n.changeLanguage(language);
    const input = emptyInput();
    input.tasks = { coverage: 'complete', items: [
      { id: 'draft', title: 'Check shipping terms', workstreamId: 'ops', contractHash: 'draft-current' },
      { id: 'budget', title: 'Check return policy', workstreamId: 'ops', contractHash: 'budget-current' },
      { id: 'other', title: 'Old terms', workstreamId: 'ops', contractHash: 'replaced' },
    ] };
    const model = responseFor(input);
    const basis = { project_revision: '42', coordinator_epoch: 'team', source_snapshot_id: 'today' };
    Object.assign(model.freshness.authoritative, basis);
    const identity = { person_id: 'person-a', actor_id: 'member', client_id: 'viewer' };
    const item = { item_key: 'first', work_id: 'draft', workstream_id: 'ops', contract_hash: 'draft-current',
      event_kind: 'repeated_return', guidance: { code: 'review_escalation' } };
    vi.stubGlobal('fetch', vi.fn(async (url: string, init: RequestInit) => {
      if (url.includes('/api/team/projects')) return Response.json({ ok: true, projects: [PROJECT] });
      if (url.includes('/api/team/overview-model')) return Response.json(model);
      const { query } = JSON.parse(String(init.body));
      if (query.op === 'work.next') return Response.json(suggestions({ identity }));
      expect(query.op).toBe('work.inbox');
      return Response.json({ ok: true, result: { ...basis, data: { identity, next_cursor: null,
        items: [item, item, { ...item, work_id: 'other', item_key: 'second' },
          { ...item, item_key: 'third', work_id: 'budget', contract_hash: 'budget-current', event_kind: 'reassessment_required' }],
        execution_authorized: false } } });
    }));
    renderWorkbench();
    const message = language === 'zh-CN' ? /已多次退回/ : /Returned more than once/;
    expect(await screen.findByText(message)).toBeTruthy();
    expect(screen.getByText(language === 'zh-CN' ? /修改次数已达上限，需要主管决定是否再改一次/ : /A supervisor needs to decide whether to allow one more revision/)).toBeTruthy();
    expect(screen.getAllByRole('heading', { level: 3 })[0].textContent).toContain('Check return policy');
    expect(screen.getAllByText('Check shipping terms')).toHaveLength(1);
    expect(screen.queryByText('Old terms')).toBeNull();
    expect(screen.getByTestId('workbench-partial')).toBeTruthy();
    expect(document.body.textContent).not.toMatch(/review_escalation|draft-current|repeated_return|reassessment_required/);
  });

  it('rejects identity and revision changes between navigation and inbox reads, then recovers', async () => {
    const authority = { status: 'measured', coordinator_epoch: 'team', source_snapshot_id: 'today', project_revision: '42' } as const;
    const identity = { actor_id: 'member', client_id: 'viewer', person_id: 'person-a' };
    for (const mode of ['identity', 'revision', 'failed', 'current']) {
      const inbox = { ...authority, project_revision: mode === 'revision' ? '43' : '42',
        data: { identity: { ...identity, actor_id: mode === 'identity' ? 'other' : 'member' },
          items: [], execution_authorized: false, next_cursor: null } };
      vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(Response.json(suggestions({ identity })))
        .mockResolvedValueOnce(Response.json(mode === 'failed' ? { ok: false, error: { code: 'ReadTimeout' } } : { ok: true, result: inbox })));
      const read = readWorkSuggestions('demo', 'person-a', '42', new AbortController().signal, authority);
      if (mode === 'identity') await expect(read).rejects.toMatchObject({ code: 'Unauthenticated' });
      else expect((await read).complete).toBe(mode === 'current');
    }
  });

  it('follows an empty first page with a cursor and never mixes identities or project revisions', async () => {
    const start = suggestions({ items: [], next_cursor: 'second', coverage: { items_complete: false, resume_complete: true } });
    for (const scenario of ['stable', 'identity', 'revision', 'cursor-loop']) {
      const end = suggestions({
        items: [{ work_id: 'later' }], coverage: { items_complete: false, resume_complete: true },
        identity: { person_id: scenario === 'identity' ? 'other' : 'person-a' },
        next_cursor: scenario === 'cursor-loop' ? 'second' : null,
      });
      if (scenario === 'revision') end.result.project_revision = '43';
      const calls = vi.fn().mockResolvedValueOnce(Response.json(start)).mockResolvedValueOnce(Response.json(end));
      vi.stubGlobal('fetch', calls);
      const result = await readWorkSuggestions('demo', 'person-a', '42', new AbortController().signal);
      expect(calls).toHaveBeenCalledTimes(2);
      expect(result.complete).toBe(scenario === 'stable');
      if (scenario === 'stable') expect(result.items).toEqual([{ work_id: 'later' }]);
      if (scenario === 'identity' || scenario === 'revision') expect(result.items).toEqual([]);
    }
  });
});
