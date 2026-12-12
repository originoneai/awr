import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe, toHaveNoViolations } from 'jest-axe';
import { describe, expect, it, vi } from 'vitest';
import i18n from './i18n';
import { defaultVisibleText, findForbiddenVisibleText } from './lib/human-language-guard';
import {
  DEMO_OVERVIEW,
  DEMO_PROJECTS,
  demoWorkSnapshot,
  renderApp,
  mockViewport,
} from './test-utils';

expect.extend(toHaveNoViolations);

const FULL_SESSION_ID = 'ws_secret_full_session_id';

const OVERVIEW = {
  ...DEMO_OVERVIEW,
  identity: {
    actor_id: 'lin-agent-x',
    client_id: 'lin-grok-x',
    role: 'developer',
    business_roles: ['observer'],
    can_manage_members: false,
    can_read_project_audit: false,
    membership_action_ceiling: ['work.read', 'review.decide'],
    project_actions: ['work.read'],
    person_id: 'verified-member',
    person_display_name: 'Lin Li',
  },
  mcp_url: 'http://127.0.0.1:9000/v1/projects/demo/mcp',
  interaction_mode: 'mcp',
  works: [{ key: 'W1', title: 'Task one', workstream_id: 'WS1', status: 'unknown', owner_person: null, agent: null, next_step: null, detail_loaded: false, contract_hash: 'c1' }],
};

const PROJECTS = {
  ...DEMO_PROJECTS,
  session: {
    session_id: FULL_SESSION_ID,
    created_at_ms: 1761830000000,
    expires_at_ms: 1761860000000,
    last_seen_ms: 1761835000000,
    ok: true,
    projects: ['demo'],
  },
};

function setupAccount(overview = OVERVIEW) {
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    calls.push({ url, init });
    if (url.includes('/api/team/projects')) return jsonResponse(PROJECTS);
    if (url.includes('/api/team/overview')) return jsonResponse(overview);
    if (url.includes('/api/team/session/revoke') || url.includes('/api/team/logout')) return jsonResponse({ ok: true });
    if (url.includes('/api/team/read')) {
      const request = JSON.parse(String(init?.body)) as { query: { op: string; work_id?: string } };
      if (request.query.op === 'work.snapshot') return jsonResponse(demoWorkSnapshot(request.query.work_id ?? ''));
    }
    return jsonResponse({ ok: false, error: { code: 'NoRoute', message: url } });
  });
  vi.stubGlobal('fetch', fetchMock);
  return { calls, fetchMock };
}

function jsonResponse(payload: unknown) {
  return new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  });
}

describe('agent-connect page (AWR-OBS-008)', () => {
  it('describes connection permissions from the overview identity without internal identifiers', async () => {
    const { calls } = setupAccount();
    renderApp('/agent-connect?scope=demo');
    const card = await screen.findByTestId('connect-capabilities');
    await waitFor(() => expect(screen.getByTestId('connect-allowed').textContent).toBe('查看授权的任务'));
    expect(screen.getByText('开发者')).toBeTruthy();
    expect(screen.getByText('观察者')).toBeTruthy();
    expect(card.textContent).toContain('Lin Li');
    expect(card.textContent).not.toContain('做出评审结论');
    expect(card.textContent).not.toContain('verified-member');
    expect(findForbiddenVisibleText(defaultVisibleText(card))).toEqual([]);
    for (const hidden of ['lin-agent-x', 'lin-grok-x', 'work.read']) expect(defaultVisibleText(card)).not.toContain(hidden);
    expect(document.querySelector('[data-testid="technical-details"]')).toBeNull();
    for (const exact of ['lin-agent-x', 'lin-grok-x', 'work.read']) expect(card.textContent).not.toContain(exact);
    // Identity comes from the overview only: no work.next read for it.
    expect(calls.filter((call) => String(call.init?.body ?? '').includes('work.next')).length).toBe(0);
  });

  it('shows a duty identical to the account role only once', async () => {
    setupAccount({ ...OVERVIEW, identity: { ...OVERVIEW.identity, business_roles: ['developer'] } });
    renderApp('/agent-connect?scope=demo');
    const card = await screen.findByTestId('connect-capabilities');
    expect(screen.getAllByText('开发者')).toHaveLength(1);
    expect(card.textContent).not.toContain('项目职责');
    expect(screen.getByTestId('connect-allowed').textContent).toBe('查看授权的任务');
  });

  it('shows no self-reported agent name in the identity card', async () => {
    setupAccount();
    renderApp('/agent-connect?scope=demo');
    await screen.findByTestId('connect-capabilities');
    // The real snapshot has no actor_name under observation.client
    // ({capabilities, model, product, version}); the viewer's own
    // self-reported name has no read source and must not appear.
    expect(document.querySelector('[data-testid="connect-capabilities"]')?.textContent).not.toContain('Lin Agent');
  });

  it('the account page does not poll a work.snapshot for a self-reported name', async () => {
    const { calls } = setupAccount();
    renderApp('/account?scope=demo');
    await screen.findByTestId('account-session-card');
    // There is no viewer-self-reported-name read source, so no such poll.
    expect(calls.filter((call) => String(call.init?.body ?? '').includes('work.snapshot')).length).toBe(0);
  });

  it('shows the MCP connect guide with a credential row that displays no credential', async () => {
    setupAccount();
    renderApp('/agent-connect?scope=demo');
    expect(await screen.findByText('http://127.0.0.1:9000/v1/projects/demo/mcp')).toBeTruthy();
    expect(screen.getByTestId('credential-row').textContent).toBe(i18n.t('agentConnect.credentialRow'));
    expect(document.body.textContent).not.toContain(FULL_SESSION_ID);
  });

  it('the copy button copies exactly the MCP address without duplicate copy controls or dead tabs', async () => {
    setupAccount();
    const user = userEvent.setup();
    const written: string[] = [];
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async (text: string) => { written.push(text); } } });
    renderApp('/agent-connect?scope=demo');
    await user.click(await screen.findByRole('button', { name: /^复\s*制$/ }));
    await waitFor(() => expect(written.length).toBe(1));
    expect(written[0]).toBe('http://127.0.0.1:9000/v1/projects/demo/mcp');
    expect(written[0]).not.toContain(FULL_SESSION_ID);
    expect(screen.queryByRole('button', { name: '复制完整连接说明' })).toBeNull();
    expect(screen.queryByRole('tab', { name: '连接记录' })).toBeNull();
    expect(document.body.textContent).not.toContain('暂时无法读取连接记录');
  });

  it('links to connection management without putting account actions into the connect guide', async () => {
    setupAccount();
    renderApp('/agent-connect?scope=demo');
    await screen.findByTestId('page-agent-connect');
    expect((await screen.findByTestId('connect-revocation-note')).textContent).toBe('在账户与连接中查看和断开已有连接。');
    expect(screen.getAllByRole('link', { name: '账户与连接' }).some((link) => link.getAttribute('href') === '/account?scope=demo')).toBe(true);
    expect(screen.queryByRole('button', { name: /撤销独立连接|撤销代理连接|失效/ })).toBeNull();
  });

  it('passes axe on the agent-connect page', async () => {
    setupAccount();
    const { container } = renderApp('/agent-connect?scope=demo');
    await screen.findByTestId('connect-capabilities');
    expect(await axe(container)).toHaveNoViolations();
  });
});

describe('account page (AWR-OBS-008)', () => {
  it('uses the shell identity only for an unambiguous project and clears it on a stale link', async () => {
    const reads: string[] = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes('/api/team/projects')) return jsonResponse(PROJECTS);
      if (url === '/api/team/read') {
        const request = JSON.parse(String(init?.body));
        reads.push(request.query.op);
        return jsonResponse({ ok: true, result: { identity: OVERVIEW.identity } });
      }
      return jsonResponse({ ok: false, error: { code: 'NoRoute' } });
    }));
    const { router } = renderApp('/account?scope=demo');
    const card = await screen.findByTestId('account-session-card');
    await waitFor(() => expect(card.querySelector('h2')?.textContent).toBe('Lin Li'));
    expect(card.textContent).not.toContain('verified-member');
    expect(reads).toEqual(['capabilities']);
    await act(() => router.navigate('/account?scope=demo&project=docs'));
    await screen.findByText(i18n.t('agentConnect.lostAccess'));
    expect(screen.getByTestId('account-session-card').textContent).not.toContain('Lin Li');
  });

  it('shows session created and expires as distinct rows, never the full session id', async () => {
    setupAccount();
    renderApp('/account?scope=demo');
    await screen.findByTestId('account-session-card');
    expect(document.body.textContent).not.toContain(FULL_SESSION_ID);
    expect(document.body.textContent).not.toContain('secret-token');
    // The created and expires rows are distinct values, not one another.
    const card = document.querySelector('[data-testid="account-session-card"]')!;
    await waitFor(() => expect(card.textContent).not.toContain('未测量'));
    // Both rows are real, distinct times, not one another.
    expect(card.textContent).toContain('2025/10/30');
    const times = card.textContent.match(/\d{4}\/\d{2}\/\d{2} \d{2}:\d{2}:\d{2}/g) ?? [];
    expect(times.length).toBeGreaterThanOrEqual(3);
    expect(new Set(times).size).toBe(times.length);
    expect(card.textContent).toContain('登录时间');
    expect(card.textContent).toContain('到期时间');
    expect(card.textContent).toContain('最近使用');
  });

  it('offers no "all connections" wording or duplicate revoke-connections button', async () => {
    setupAccount();
    renderApp('/account?scope=demo');
    await screen.findByTestId('account-session-card');
    expect(document.body.textContent).not.toContain('全部连接');
    expect(document.body.textContent).not.toContain('all connections');
    expect(screen.queryByRole('button', { name: '撤销全部连接' })).toBeNull();
    expect(screen.queryByRole('button', { name: '撤销连接' })).toBeNull();
  });

  it('a successful all_mine revocation puts the page into the revoked state and silences reads', async () => {
    const { calls } = setupAccount();
    const user = userEvent.setup();
    renderApp('/account?scope=demo');
    await screen.findByTestId('account-session-card');
    await user.click(screen.getByRole('button', { name: '退出所有关联浏览器' }));
    await waitFor(() => {
      const call = calls.find((entry) => entry.url === '/api/team/session/revoke' && entry.init?.method === 'POST');
      expect(call).toBeTruthy();
      expect(JSON.parse(String(call?.init?.body))).toEqual({ all_mine: true });
    });
    // After the success, the page is revoked: forbidden state, no more reads.
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    const settled = calls.length;
    await new Promise((resolve) => setTimeout(resolve, 1200));
    expect(calls.length).toBe(settled);
  });

  it('states the revocation boundary without claiming restart or multi-instance revocation', async () => {

    setupAccount();
    renderApp('/account?scope=demo');
    await screen.findByTestId('account-session-card');
    expect(document.body.textContent).toContain('退出使用同一口令的浏览器登录');
    expect(document.body.textContent).toContain('请联系管理员');
    expect(document.querySelector('[data-testid="technical-details"]')).toBeNull();
  });

  it('the resume entry is read-only (no claim command fires)', async () => {
    const { calls } = setupAccount();
    const user = userEvent.setup();
    renderApp('/account?scope=demo');
    const resumeLink = await screen.findByRole('link', { name: '继续查看我的工作' });
    expect(resumeLink.getAttribute('href')).toContain('/workbench');
    await user.click(resumeLink);
    expect(calls.filter((call) => String(call.init?.body ?? '').includes('"claim')).length).toBe(0);
  });

  it('a revoked session shows the forbidden state on the account page', async () => {
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, init });
      return new Response(JSON.stringify({ ok: false, error: { code: 'Unauthenticated', message: 'revoked' } }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      });
    });
    vi.stubGlobal('fetch', fetchMock);
    renderApp('/account?scope=demo');
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    const settled = calls.length;
    await new Promise((resolve) => setTimeout(resolve, 1200));
    expect(calls.length).toBe(settled);
  });
});

describe('agent-connect and account review round 2', () => {
  it('lists only project permissions confirmed for the current account', async () => {
    const custom = {
      ...OVERVIEW,
      identity: { ...OVERVIEW.identity, can_manage_members: true, can_read_project_audit: false },
    };
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes('/api/team/projects')) return jsonResponse(PROJECTS);
      if (url.includes('/api/team/overview')) return jsonResponse(custom);
      return jsonResponse({ ok: false, error: { code: 'NoRoute' } });
    });
    vi.stubGlobal('fetch', fetchMock);
    renderApp('/agent-connect?scope=demo');
    await screen.findByTestId('connect-capabilities');
    await waitFor(() => expect(screen.getByTestId('connect-allowed').textContent).toBe('查看授权的任务、管理项目成员与权限'));
    expect(screen.queryByTestId('connect-not-included')).toBeNull();
  });

  it.each([
    ['unknown project actions are counted without exposing identifiers', { project_actions: ['work.read', 'future.thing'] }, '查看授权的任务、另有 1 项其他操作'],
    ['a role ceiling alone confirms nothing', { project_actions: undefined }, '尚未确认项目级操作'],
    ['no project actions does not imply denied task access', { project_actions: [] }, '尚未确认项目级操作'],
    ['an explicit negative flag is not contradicted by a stale listing', { project_actions: ['access.manage_project'] }, '尚未确认项目级操作'],
    ['older services may still confirm audit permission', { project_actions: undefined, can_read_project_audit: true }, '查看项目活动与审计记录'],
  ])('%s', async (_name, identity, expected) => {
    const custom = { ...OVERVIEW, identity: { ...OVERVIEW.identity, ...identity } };
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes('/api/team/projects')) return jsonResponse(PROJECTS);
      if (url.includes('/api/team/overview')) return jsonResponse(custom);
      return jsonResponse({ ok: false, error: { code: 'NoRoute' } });
    }));
    renderApp('/agent-connect?scope=demo');
    await waitFor(() => expect(screen.getByTestId('connect-allowed').textContent).toBe(expected));
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('connect-capabilities')))).toEqual([]);
    expect(screen.queryByTestId('connect-not-included')).toBeNull();
  });

  it('reads in English with nothing for the guard to flag', async () => {
    setupAccount();
    renderApp('/agent-connect?scope=demo');
    await screen.findByTestId('connect-capabilities');
    await act(() => i18n.changeLanguage('en-US'));
    await waitFor(() => expect(screen.getByTestId('connect-allowed').textContent).toBe('View authorized work'));
    expect(screen.queryByTestId('connect-not-included')).toBeNull();
    expect(screen.getByTestId('connect-revocation-note').textContent).toContain('View and disconnect existing connections');
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('page-agent-connect')))).toEqual([]);
    await act(() => i18n.changeLanguage('zh-CN'));
  });

  it('consolidates account sign-in and connections into two cards while preserving sign-in when revoked', async () => {
    setupAccount();
    renderApp('/account?scope=demo');
    await screen.findByTestId('account-session-card');
    await screen.findByTestId('account-connections');
    expect(document.querySelectorAll('[data-testid="page-account"] .ant-card').length).toBe(2);
    expect(screen.getByRole('link', { name: '连接我的 Agent' })).toBeTruthy();
    expect(screen.getByLabelText('访问口令')).toBeTruthy();
  });

  it('a revoked session shows the forbidden state on /agent-connect and silences reads', async () => {
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, init });
      return jsonResponse({ ok: false, error: { code: 'Unauthenticated', message: 'revoked' } });
    });
    vi.stubGlobal('fetch', fetchMock);
    renderApp('/agent-connect?scope=demo');
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    const settled = calls.length;
    await new Promise((resolve) => setTimeout(resolve, 1200));
    expect(calls.length).toBe(settled);
  });

  it('no part of session.session_id appears in the account page DOM', async () => {
    setupAccount();
    renderApp('/account?scope=demo');
    // Wait for the session data to actually load before asserting: an
    // unloaded page would pass vacuously (the reviewer's fault survived).
    await screen.findAllByText(/2025/);
    expect(document.body.textContent).not.toContain(FULL_SESSION_ID);
    // Only distinctive fragments, not words that are legal in English UI.
    for (const part of ['secret_full', 'full_session', 'session_id', 'ws_secret']) {
      expect(document.body.textContent).not.toContain(part);
    }
  });

  it('a service without connection support shows an unavailable state without inventing connections', async () => {
    setupAccount();
    renderApp('/account?scope=demo');
    expect(await screen.findByText('暂时无法读取连接，请稍后刷新')).toBeTruthy();
    expect(screen.queryByRole('button', { name: /撤销独立连接|撤销代理连接|撤销单个连接/ })).toBeNull();
  });

  it('keeps account permissions in product language without diagnostic controls', async () => {

    setupAccount();
    renderApp('/account?scope=demo');
    await screen.findAllByText(/2025/);
    expect(findForbiddenVisibleText(defaultVisibleText(document.body))).toEqual([]);
    expect(document.querySelector('[data-testid="technical-details"]')).toBeNull();
    expect(document.body.textContent).not.toContain('OAuth');
    expect(document.body.textContent).not.toContain('client_id');
  });
});

describe('personal connection recovery', () => {
  it.each(['/account', '/agent-connect'])('omits browser account actions for a bound project identity on %s', async (path) => {
    const requests: string[] = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      requests.push(url);
      if (url.includes('/api/team/projects')) return jsonResponse({
        ok: true, projects: [DEMO_PROJECTS.projects[0]], browser_access: false,
      });
      if (url.startsWith('/api/team/overview?')) return jsonResponse(OVERVIEW);
      return jsonResponse({ ok: false, error: { code: 'Unsupported' } });
    }));
    renderApp(path + '?scope=demo');
    await screen.findByText(i18n.t('agentConnect.boundAccount'));
    expect(requests).not.toContain('/api/team/connections/list');
    expect(screen.queryByTestId('account-session-card')).toBeNull();
    expect(screen.queryByTestId('account-revoke-all-mine')).toBeNull();
    expect(screen.queryByLabelText('访问口令')).toBeNull();
    if (path === '/agent-connect') {
      expect(screen.getByText(i18n.t('agentConnect.unverified'))).toBeTruthy();
      expect(screen.getByText(OVERVIEW.mcp_url)).toBeTruthy();
    }
  });

  function setup(projects = DEMO_PROJECTS.projects, overview: object = OVERVIEW, connections: object = { items: [], next_cursor: null }) {
    const reads: string[] = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes('/api/team/projects')) return jsonResponse({ ...PROJECTS, projects });
      if (url.startsWith('/api/team/overview?')) return jsonResponse(overview);
      if (url === '/api/team/connections/list') {
        reads.push(JSON.parse(String(init?.body)).project);
        return jsonResponse({ ok: true, data: connections });
      }
      return jsonResponse({ ok: false, error: { code: 'NoRoute' } });
    }));
    return reads;
  }

  it.each(['/account', '/agent-connect'])('requires an explicit choice at %s when there are several projects', async (path) => {
    const reads = setup();
    const user = userEvent.setup();
    renderApp(path);
    const chooser = await screen.findByTestId('connection-project');
    expect(reads).toEqual([]);
    await user.click(chooser.querySelectorAll('button')[1]);
    await waitFor(() => expect(reads).toEqual(['docs']));
    expect(document.querySelector('[data-agent-connection-address]')).toBeNull();
  });

  it.each(['/account', '/agent-connect'])('keeps switching available on a compact %s page without a shell switcher', async (path) => {
    const viewport = mockViewport(390);
    try {
      const reads = setup();
      const user = userEvent.setup();
      renderApp(path + '?scope=demo');
      await waitFor(() => expect(reads).toEqual(['demo']));
      expect(await screen.findByText('Team mainline')).toBeTruthy();
      await user.click(screen.getByRole('button', { name: '切换项目' }));
      const chooser = await screen.findByTestId('connection-project');
      await user.click(chooser.querySelectorAll('button')[1]);
      await waitFor(() => expect(reads).toEqual(['demo', 'docs']));
    } finally {
      viewport.restore();
    }
  });

  it.each(['/account?scope=gone', '/agent-connect?scope=gone', '/agent-connect?project=gone', '/agent-connect?scope=demo&project=gone', '/agent-connect?scope=demo&scope=gone'])('keeps a stale or ambiguous link from opening another project at %s', async (path) => {
    const reads = setup([DEMO_PROJECTS.projects[0]]);
    renderApp(path);
    await screen.findByText(i18n.t('agentConnect.lostAccess'));
    expect(reads).toEqual([]);
    expect(document.querySelector('[data-agent-connection-address]')).toBeNull();
  });

  it.each(['en-US', 'zh-CN'])('uses the only project, separates browser and agent access and returns to the same item on a narrow screen in %s', async (language) => {
    const viewport = mockViewport(390);
    await act(() => i18n.changeLanguage(language));
    try {
      const reads = setup([DEMO_PROJECTS.projects[0]], OVERVIEW, { items: [{ kind: 'browser', state: 'active' }], next_cursor: null });
      const original = '/inbox?scope=demo&detail=return%3A123';
      renderApp('/agent-connect?returnTo=' + encodeURIComponent(original));
      expect(await screen.findByText(i18n.t('agentConnect.noGrant'))).toBeTruthy();
      expect(reads).toEqual(['demo']);
      expect(screen.getByRole('link', { name: i18n.t('agentConnect.returnTo') }).getAttribute('href')).toBe(original);
      expect(screen.getByText(i18n.t('agentConnect.separate'))).toBeTruthy();
      expect(screen.getByTestId('connect-capabilities').textContent).toContain('Lin Li');
    } finally {
      viewport.restore();
      await act(() => i18n.changeLanguage('zh-CN'));
    }
  });

  it.each(['https://team.example/v1/projects/other/mcp', 'https://team.example/v1/projects/demo/mcp?secret=hidden',
    'https://fake:secret@team.example/v1/projects/demo/mcp', 'http://team.example/v1/projects/demo/mcp'])('rejects an unsafe or mismatched service address %s', async (mcp_url) => {
    setup(undefined, { ...OVERVIEW, mcp_url });
    renderApp('/agent-connect?scope=demo');
    await screen.findByText(i18n.t('agentConnect.unavailable'));
    expect(document.querySelector('[data-agent-connection-address]')).toBeNull();
    expect(document.body.textContent).not.toContain(mcp_url);
  });

  it('does not confuse expired access or an unfinished list with confirmed access, or return to a different project', async () => {
    setup(undefined, OVERVIEW, { items: [{ kind: 'agent', state: 'active', expires_at_ms: 1 }], next_cursor: 'more' });
    renderApp('/agent-connect?scope=demo&returnTo=' + encodeURIComponent('/inbox?scope=docs&detail=private'));
    await screen.findByText(i18n.t('agentConnect.unverified'));
    expect(screen.queryByText(i18n.t('agentConnect.returnTo'))).toBeNull();
    expect(screen.queryByText(i18n.t('agentConnect.noGrant'))).toBeNull();
    expect(document.querySelector('[data-agent-connection-address]')).toBeTruthy();
  });

  it('keeps setup available without repeating it when an active authorization exists', async () => {
    setup(undefined, OVERVIEW, { items: [{ kind: 'agent', state: 'active', expires_at_ms: Date.now() + 3600000 }], next_cursor: null });
    renderApp('/agent-connect?scope=demo');
    await screen.findByText(i18n.t('agentConnect.hasGrant'));
    const setupDetails = screen.getByText(i18n.t('agentConnect.another')).closest('details')!;
    expect(setupDetails.open).toBe(false);
    await userEvent.setup().click(setupDetails.querySelector('summary')!);
    expect(setupDetails.open).toBe(true);
    expect(setupDetails.textContent).toContain(OVERVIEW.mcp_url);
  });
});
