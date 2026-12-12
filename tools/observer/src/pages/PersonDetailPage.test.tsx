import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe, toHaveNoViolations } from 'jest-axe';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { findHumanLanguageViolations } from '../lib/human-language-guard';
import { revokeObservationReads } from '../lib/queries';
import { DEMO_PROJECTS, mockViewport, renderApp } from '../test-utils';

expect.extend(toHaveNoViolations);

const NOW_MS = 1761840000000;

function json(payload: unknown, status = 200) {
  return new Response(JSON.stringify(payload), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

const DEMO_DIRECTORY = {
  configured: true,
  organization: 'Origin Engineering',
  departments: [
    { key: 'engineering', name: '核心研发组' },
    { key: 'review', name: '质量复核组' },
  ],
  updated_at_ms: NOW_MS,
  members: [
    {
      personId: 'person-taylor',
      name: '林岳',
      available: true,
      duty: '前端负责人',
      departments: [{ key: 'engineering', name: '核心研发组' }],
      projects: [
        { key: 'demo', name: '团队主线' },
        { key: 'docs', name: '文档流' },
      ],
    },
    {
      personId: 'person-riley',
      name: '陈舟',
      available: false,
      departments: [{ key: 'review', name: '质量复核组' }],
    },
  ],
};

function makeOverviewModel(project: string, overrides?: { partial?: boolean; unreadTasks?: boolean }) {
  const complete = <T,>(items: T[]) => ({ coverage: 'complete' as const, items });
  const part = (status: 'complete' | 'partial' | 'unread') => ({ status, missing: [] });
  return {
    ok: true,
    project,
    read_at_unix_ms: NOW_MS,
    input: {
      tasks: overrides?.unreadTasks
        ? { coverage: 'unread' as const, items: [], reason: 'not-read' as const }
        : complete([
            {
              id: 'W-101',
              title: '实现成员详情页',
              ownerPersonId: 'person-taylor',
              agentName: 'Claude Code',
              projectId: 'demo',
              groupId: 'engineering',
              started: true,
              agentActive: true,
              integrated: false,
              submittedResultAtUnixMs: null,
              report: { completed: false, reportedAtUnixMs: NOW_MS - 60_000 },
              acceptance: [],
              externalWait: null,
            },
            {
              id: 'W-102',
              title: '补充接口契约测试',
              ownerPersonId: 'person-taylor',
              agentName: 'Codex',
              projectId: 'demo',
              groupId: 'engineering',
              started: true,
              agentActive: false,
              integrated: true,
              verifiedAtUnixMs: NOW_MS - 3_600_000,
              submittedResultAtUnixMs: NOW_MS - 3_700_000,
              report: { completed: true, reportedAtUnixMs: NOW_MS - 3_700_000 },
              acceptance: [{ evidence: [{ passed: true, current: true }] }],
              externalWait: null,
            },
            {
              id: 'W-201',
              title: '复核发布说明',
              ownerPersonId: 'person-riley',
              agentName: null,
              projectId: 'demo',
              groupId: 'review',
              started: true,
              agentActive: false,
              integrated: false,
              submittedResultAtUnixMs: NOW_MS - 1_200_000,
              report: { completed: true, reportedAtUnixMs: NOW_MS - 1_200_000 },
              acceptance: [{ evidence: [{ passed: true, current: true }] }],
              externalWait: null,
            },
          ]),
      dependencies: complete([]),
      decisions: complete([
        {
          id: 'DEC-1',
          taskId: 'W-101',
          state: 'open',
          current: true,
          question: '确认详情页空状态展示文案',
          impact: null,
          allowedResponderIds: ['person-taylor'],
          createdAtUnixMs: NOW_MS - 600_000,
        },
      ]),
      reviewRounds: complete([
        {
          id: 'RR-1',
          taskId: 'W-201',
          roundIndex: 1,
          state: 'open',
          current: true,
          independent: true,
          authorPersonId: 'person-riley',
          reviewerPersonId: 'person-taylor',
          openedAtUnixMs: NOW_MS - 300_000,
        },
      ]),
      handoffs: complete([]),
      approvals: complete([]),
      members: complete([
        { personId: 'person-taylor', displayName: '林岳', groupId: 'engineering' },
        { personId: 'person-riley', displayName: '陈舟', groupId: 'review' },
      ]),
      activity: complete([]),
      options: {
        nowUnixMs: NOW_MS,
        stalledAfterDays: 7,
        views: { me: { personId: 'person-taylor', projectId: project || 'demo' } },
      },
    },
    coverage: {
      tasks: part(overrides?.unreadTasks ? 'unread' : overrides?.partial ? 'partial' : 'complete'),
      dependencies: part('complete'),
      decisions: part('complete'),
      reviewRounds: part('complete'),
      handoffs: part('complete'),
      approvals: part('complete'),
      members: part('complete'),
      activity: part('complete'),
    },
    freshness: {
      report_received: { status: 'measured', at_unix_ms: NOW_MS - 60_000 },
      authoritative: { status: 'measured', at_unix_ms: NOW_MS },
      page_read: { status: 'measured', at_unix_ms: NOW_MS },
    },
  };
}

const LIVE_HANDOFFS_RESPONSE = {
  ok: true,
  result: {
    protocol_version: 1,
    data: {
      items: [
        {
          handoff_id: 'HO-1',
          work_id: 'W-201',
          work_title: '复核发布说明',
          kind: 'responsibility',
          status: 'proposed',
          effective_status: 'proposed',
          pending: true,
          expired: false,
          from_person_id: 'person-riley',
          to_person_id: 'person-taylor',
          from_display_name: '陈舟',
          to_display_name: '林岳',
          created_at_unix_ms: NOW_MS - 120_000,
          updated_at_unix_ms: NOW_MS - 120_000,
          expires_at_unix_ms: null,
        },
      ],
      total: 1,
      next_cursor: null,
      truncated: false,
      as_of: { at_unix_ms: NOW_MS },
    },
  },
  freshness: {
    report_received: { status: 'not_measured' },
    authoritative: { status: 'measured', at_unix_ms: NOW_MS },
    page_read: { status: 'measured', at_unix_ms: NOW_MS },
  },
};

interface MockOptions {
  directoryResponse?: Response | ((body: Record<string, unknown>) => Response);
  overviewResponse?: Response | ((project: string) => Response);
  connectionsResponse?: Response;
  handoffsResponse?: Response;
  projectsResponse?: Response;
}

function setupPersonMock(options: MockOptions = {}) {
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes('/api/team/projects')) {
      return options.projectsResponse ?? json(DEMO_PROJECTS);
    }
    if (url.includes('/api/team/directory')) {
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
      if (typeof options.directoryResponse === 'function') return options.directoryResponse(body);
      return options.directoryResponse ?? json({ ok: true, data: DEMO_DIRECTORY });
    }
    if (url.includes('/api/team/overview-model')) {
      const parsed = new URL(url, 'http://localhost');
      const project = parsed.searchParams.get('project') ?? '';
      if (typeof options.overviewResponse === 'function') return options.overviewResponse(project);
      return options.overviewResponse ?? json(makeOverviewModel(project));
    }
    if (url.includes('/api/team/connections/list')) {
      return options.connectionsResponse ?? json({
        ok: true,
        data: {
          items: [
            { kind: 'agent', client_name: '林岳 · Claude Code', state: 'active' },
          ],
          next_cursor: null,
        },
      });
    }
    if (url.includes('/api/team/read')) {
      const parsed = init?.body ? (JSON.parse(String(init.body)) as { query?: { op?: string } }) : {};
      if (parsed.query?.op === 'handoff.list') {
        return options.handoffsResponse ?? json(LIVE_HANDOFFS_RESPONSE);
      }
    }
    return json({ ok: false, error: { code: 'NoRoute', message: 'Not stubbed' } });
  });
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

afterEach(async () => {
  vi.unstubAllGlobals();
  await act(async () => {
    await i18n.changeLanguage('zh-CN');
  });
});

describe('PersonDetailPage', () => {
  it('renders person profile, active/assigned tasks, pending reviews/handoffs, and links to tasks and members without unscoped directory probes', async () => {
    const directoryBodies: Array<Record<string, unknown>> = [];
    setupPersonMock({
      directoryResponse: (body) => {
        directoryBodies.push(body);
        if (!body.project) {
          return json({ ok: false, error: { code: 'Unsupported', message: 'Org directory unavailable' } });
        }
        return json({ ok: true, data: DEMO_DIRECTORY });
      },
    });
    const user = userEvent.setup();
    const { container, router } = renderApp('/people/person-taylor?scope=demo');

    const page = await screen.findByTestId('page-person');
    await waitFor(() => expect(page.textContent).toContain('林岳'));
    expect(directoryBodies.length).toBeGreaterThan(0);
    expect(directoryBodies.every((body) => body.project === 'demo')).toBe(true);
    expect(page.textContent).toContain('核心研发组');
    expect(page.textContent).toContain('前端负责人');
    // Defaults to active tasks so historical completed work does not bury current work.
    expect(page.textContent).toContain('实现成员详情页');
    expect(screen.queryByText('补充接口契约测试')).toBeNull();
    expect(page.textContent).toContain('Claude Code');
    // Zero naked KPI strip, zero duplicate profile KV card, zero manual refresh, zero healthy footer.
    expect(page.querySelector('.obs-kpi-strip')).toBeNull();
    expect(page.textContent).not.toContain('成员概览');
    expect(screen.queryByRole('button', { name: '刷新' })).toBeNull();
    expect(screen.queryByTestId('person-coverage-footer')).toBeNull();
    // Never leak internal person IDs or task IDs into human text.
    expect(page.textContent).not.toContain('person-taylor');
    expect(page.textContent).not.toContain('W-101');
    expect(findHumanLanguageViolations(page)).toEqual([]);

    expect(document.querySelector('.ant-menu-item-selected')?.textContent).toContain('项目');
    expect(document.querySelector('.ant-breadcrumb')?.textContent).toContain('成员');

    // Self-owned wait (DEC-1 on W-101) is deduplicated in Needs Attention rather than listed twice.
    const attentionRows = page.querySelectorAll('[data-testid^="person-attention-row-"]');
    const matchingDecisionRows = [...attentionRows].filter((row) => row.textContent?.includes('确认详情页空状态展示文案'));
    expect(matchingDecisionRows).toHaveLength(1);
    const focus = screen.getByTestId('person-attention-row-0');
    expect(focus.getAttribute('data-tone')).toBe('personal');
    expect(focus.querySelector('.obs-focus-title a')?.getAttribute('href')).toBe('/tasks/W-201?scope=demo');
    expect(focus.querySelector('.obs-focus-label')?.textContent).toContain(i18n.t('memberFocus.yourHandoff'));

    // Axe accessibility audit on PersonDetailPage before navigating away.
    const results = await axe(container, { rules: { 'color-contrast': { enabled: false } } });
    expect(results).toHaveNoViolations();

    // Switching to All reveals verified historical tasks as well.
    await user.click(screen.getByRole('button', { name: /全部 \(2\)/ }));
    expect(page.textContent).toContain('补充接口契约测试');
    await user.click(screen.getByRole('button', { name: /进行中 \(1\)/ }));
    expect(screen.getByTestId('person-task-link-0').textContent).toBe('实现成员详情页');
    expect(screen.queryByText('补充接口契约测试')).toBeNull();

    // Clicking a task navigates to /tasks/:task.
    const taskLink = screen.getByTestId('person-task-link-0');
    expect(taskLink.getAttribute('href')).toBe('/tasks/W-101?scope=demo');

    // Back navigation returns to /members.
    await user.click(screen.getByRole('button', { name: /返回成员与 Agent/ }));
    await waitFor(() => expect(router.state.location.pathname).toBe('/members'));
  });

  it('does not select another project for an unscoped person link', async () => {
    const fetchMock = setupPersonMock();
    renderApp('/people/person-taylor');
    expect(await screen.findByText('请选择这条记录所属的项目')).toBeTruthy();
    expect(screen.queryByTestId('person-not-found')).toBeNull();
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes('/api/team/directory'))).toBe(false);
  });

  it('supports /members/:member legacy route and live project-scoped reads with handoff.list', async () => {
    setupPersonMock({
      directoryResponse: (body) => {
        if (!body.project) {
          return json({ ok: false, error: { code: 'Unsupported', message: 'Org directory unavailable' } });
        }
        return json({ ok: true, data: DEMO_DIRECTORY });
      },
    });

    const { router } = renderApp('/members/person-taylor?scope=demo');
    const page = await screen.findByTestId('page-person');
    await waitFor(() => expect(page.textContent).toContain('林岳'));
    await waitFor(() => expect(page.textContent).toContain('来自 陈舟'));
    expect(page.textContent).toContain('复核发布说明');
    expect(page.textContent).toContain('确认详情页空状态展示文案');
    expect(router.state.location.pathname).toBe('/members/person-taylor');
    expect(findHumanLanguageViolations(page)).toEqual([]);
  });

  it('renders an honest empty state with zero unscoped directory probes when no projects exist', async () => {
    const directoryBodies: Array<Record<string, unknown>> = [];
    setupPersonMock({
      projectsResponse: json({ ...DEMO_PROJECTS, projects: [] }),
      directoryResponse: (body) => {
        directoryBodies.push(body);
        return json({ ok: false, error: { code: 'Unsupported', message: 'No org directory' } });
      },
    });
    renderApp('/people/person-taylor');
    expect(await screen.findByTestId('person-empty')).toBeTruthy();
    expect(directoryBodies).toEqual([]);
  });

  it('renders an honest loading state while reads are pending', async () => {
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(() => {})));
    renderApp('/people/person-taylor?scope=demo');
    expect(await screen.findByTestId('person-loading')).toBeTruthy();
    expect(screen.queryByTestId('person-not-found')).toBeNull();
  });

  it('renders an honest not-found state without leaking the raw route id', async () => {
    setupPersonMock();
    renderApp('/people/01JABCDEFGHJKMNPQRSTVWXYZ1?scope=demo');
    const notFound = await screen.findByTestId('person-not-found');
    expect(notFound.textContent).toContain('未找到该成员');
    expect(notFound.textContent).not.toContain('01JABCDEFGHJKMNPQRSTVWXYZ1');
    const page = screen.getByTestId('page-person');
    expect(findHumanLanguageViolations(page)).toEqual([]);
  });

  it('renders ObservationForbidden on 403 Forbidden directory reads', async () => {
    setupPersonMock({
      directoryResponse: json({ ok: false, error: { code: 'Forbidden', message: 'Denied' } }, 403),
    });
    renderApp('/people/person-taylor?scope=demo');
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
  });

  it('renders ObservationForbidden on 401 Unauthenticated directory reads', async () => {
    setupPersonMock({
      directoryResponse: json({ ok: false, error: { code: 'Unauthenticated', message: 'Expired' } }, 401),
    });
    renderApp('/people/person-taylor?scope=demo');
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
  });

  it('renders ObservationForbidden after live session revocation', async () => {
    setupPersonMock();
    const { queryClient } = renderApp('/people/person-taylor?scope=demo');
    await waitFor(() => expect(screen.getByTestId('page-person').textContent).toContain('林岳'));
    act(() => revokeObservationReads(queryClient));
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    expect(screen.queryByText('实现成员详情页')).toBeNull();
  });

  it('renders PartialFailure when directory succeeds but overview read fails', async () => {
    setupPersonMock({
      overviewResponse: json({ ok: false, error: { code: 'ReadTimeout', message: 'Timeout' } }),
    });
    renderApp('/people/person-taylor?scope=demo');
    expect(await screen.findByTestId('state-partial')).toBeTruthy();
    expect(screen.getByTestId('page-person').textContent).toContain('林岳');
    expect(screen.getByTestId('person-tasks-unread')).toBeTruthy();
    expect(screen.queryByText(i18n.t('personDetail.tasksEmpty'))).toBeNull();
    expect(screen.queryByText(i18n.t('personDetail.facts.allClear'))).toBeNull();
  });

  it('displays confirmed numeric load facts for pending and blocked items even when another coverage slice is unread', async () => {
    const partialModel = makeOverviewModel('demo');
    partialModel.input.approvals = { coverage: 'unread', items: [], reason: 'not-read' } as never;
    partialModel.input.dependencies = { coverage: 'unread', items: [], reason: 'not-read' } as never;
    partialModel.coverage.approvals = { status: 'unread', missing: [] };
    partialModel.coverage.dependencies = { status: 'unread', missing: [] };
    setupPersonMock({ overviewResponse: json(partialModel) });
    renderApp('/people/person-taylor?scope=demo');

    const page = await screen.findByTestId('page-person');
    await waitFor(() => expect(page.textContent).toContain('林岳'));
    // Wait-based pending count aligns with MembersPage (2 waits), handoffs surfaced separately (1), blocked (1).
    expect(screen.getByTestId('person-fact-pending').textContent).toContain('2');
    expect(screen.getByTestId('person-fact-handoffs').textContent).toContain('1');
    expect(screen.getByTestId('person-fact-blocked').textContent).toContain('1');
  });

  it('hides the attention section completely when pending and blocked items are both zero', async () => {
    const quietModel = makeOverviewModel('demo');
    quietModel.input.decisions = { coverage: 'complete', items: [] };
    quietModel.input.reviewRounds = { coverage: 'complete', items: [] };
    setupPersonMock({
      overviewResponse: json(quietModel),
      handoffsResponse: json({ ok: true, result: { protocol_version: 1, data: { items: [], total: 0, next_cursor: null, truncated: false } } }),
    });
    renderApp('/people/person-taylor?scope=demo');

    const page = await screen.findByTestId('page-person');
    await waitFor(() => expect(page.textContent).toContain('林岳'));
    expect(page.textContent).toContain('当前无待处理或阻塞');
    expect(page.textContent).not.toContain('需要关注');
  });

  it('supports English i18n and compact mobile viewport cleanly', async () => {
    await act(async () => {
      await i18n.changeLanguage('en-US');
    });
    const viewport = mockViewport(375);
    try {
      setupPersonMock();
      renderApp('/people/person-taylor?scope=demo');
      const page = await screen.findByTestId('page-person');
      await waitFor(() => expect(page.textContent).toContain('Back to Members & Agents'));
      expect(page.textContent).toContain('Assigned tasks');
      expect(page.textContent).toContain('Needs attention');
      expect(await screen.findByText('确认详情页空状态展示文案')).toBeTruthy();
      expect(findHumanLanguageViolations(page)).toEqual([]);
    } finally {
      viewport.restore();
    }
  });
});
