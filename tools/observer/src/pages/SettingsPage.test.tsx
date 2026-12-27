import { readFileSync } from 'node:fs';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createMemoryRouter, RouterProvider } from 'react-router';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import enUS from '../i18n/en-US';
import zhCN from '../i18n/zh-CN';
import { defaultVisibleText, findHumanLanguageViolations } from '../lib/human-language-guard';
import { revokeObservationReads } from '../lib/queries';
import { routes } from '../router';
import { DEMO_PROJECTS, mockViewport, renderApp } from '../test-utils';

const NOW = 1_795_089_600_000;
const ROLES = ['observer', 'developer', 'reviewer', 'supervisor', 'deliverer', 'administrator'];
const ACTION_CEILINGS: Record<string, string[]> = {
  observer: ['work.read'],
  developer: [
    'work.read', 'session.maintain_own', 'claim.manage_own',
    'execution.request_and_report_own', 'planning.propose', 'delivery.submit_and_request_review',
  ],
  reviewer: ['work.read', 'session.maintain_own', 'review.decide'],
  supervisor: [
    'work.read', 'work.assign', 'session.maintain_own',
    'planning.propose', 'planning.edit_draft', 'planning.approve', 'planning.publish',
    'audit.read_project', 'directory.manage_project',
  ],
  deliverer: ['work.read', 'session.maintain_own', 'delivery.finalize'],
  administrator: ['work.read', 'access.manage_project', 'audit.read_project', 'directory.manage_project'],
};
const DIRECTORY = {
  configured: true,
  organization: '示例组织',
  departments: [{ key: 'group-app', name: '应用小组', parentKey: null }, { key: 'group-platform', name: '平台小组', parentKey: null }],
  updated_at_ms: NOW,
  members: [
    { name: '成员甲', available: true, departments: [{ key: 'group-app', name: '应用小组', parentKey: null }] },
    { name: '成员乙', available: true, departments: [{ key: 'group-app', name: '应用小组', parentKey: null }] },
    { name: '成员丙', available: true, departments: [{ key: 'group-app', name: '应用小组', parentKey: null }] },
    { name: '成员丁', available: true, departments: [{ key: 'group-platform', name: '平台小组', parentKey: null }] },
  ],
};
const HIERARCHICAL_DIRECTORY = {
  configured: true,
  organization: '示例组织',
  departments: [{ key: 'group-app', name: '应用小组', parentKey: 'dept-eng' }],
  allDepartments: [
    { key: 'dept-eng', name: '研发部', parentKey: null },
    { key: 'dept-delivery', name: '客户交付部', parentKey: null },
    { key: 'group-app', name: '应用小组', parentKey: 'dept-eng' },
    { key: 'group-platform', name: '平台小组', parentKey: 'dept-eng' },
    { key: 'group-delivery', name: '交付小组', parentKey: 'dept-delivery' },
  ],
  updated_at_ms: NOW,
  members: [
    { name: '成员甲', available: true, departments: [{ key: 'group-app', name: '应用小组', parentKey: 'dept-eng' }] },
    { name: '成员乙', available: true, departments: [{ key: 'group-app', name: '应用小组', parentKey: 'dept-eng' }] },
    { name: '成员丙', available: true, departments: [{ key: 'group-app', name: '应用小组', parentKey: 'dept-eng' }] },
    { name: '成员丁', available: true, departments: [{ key: 'group-platform', name: '平台小组', parentKey: 'dept-eng' }] },
  ],
};

function json(payload: unknown) {
  return new Response(JSON.stringify(payload), { status: 200, headers: { 'content-type': 'application/json' } });
}

function capabilities(ceilings: Record<string, unknown> | null = ACTION_CEILINGS) {
  return {
    ok: true,
    result: {
      identity: { actor_id: 'synthetic-actor', role: 'reader', business_roles: ['observer'], can_manage_members: true },
      business_role_presets: {
        ...(ceilings !== null ? { action_ceilings: ceilings } : {}),
        explicit_combined_duties: true,
        omitted_on_update: 'preserve_existing_declaration',
        role_names_grant_authority: false,
        roles: ROLES,
        semantics: 'membership_grants_intersect_declared_ceiling_then_one_live_delegation',
      },
    },
  };
}

function capabilitiesWithoutCeilings() {
  return capabilities(null);
}

interface SetupOptions {
  projects?: unknown;
  directory?: unknown;
  capabilities?: unknown;
  pending?: boolean;
  capabilitiesFailure?: { current: boolean };
  directoryFailure?: { current: boolean };
}

function setupSettings(options: SetupOptions = {}) {
  const calls: string[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    calls.push(url);
    if (options.pending && !url.includes('/api/team/projects')) return new Promise<Response>(() => {});
    if (url === '/api/team/shell') return json({ ok: true, source: 'demo', perspective: null });
    if (url.includes('/api/team/projects')) return json(options.projects ?? DEMO_PROJECTS);
    if (url.includes('/api/team/directory')) {
      if (options.directoryFailure?.current) return json({ ok: false, error: { code: 'Unavailable', message: 'private synthetic directory failure' } });
      return json(options.directory ?? { ok: true, data: DIRECTORY });
    }
    if (url.includes('/api/team/read')) {
      const query = JSON.parse(String(init?.body)).query;
      if (query.op === 'capabilities') {
        if (options.capabilitiesFailure?.current) return json({ ok: false, error: { code: 'Unavailable', message: 'private synthetic failure' } });
        return json(options.capabilities ?? capabilities());
      }
    }
    return json({ ok: false, error: { code: 'NoRoute', message: 'Unexpected synthetic route' } });
  });
  vi.stubGlobal('fetch', fetchMock);
  return { calls, fetchMock };
}

async function changeLanguage(language: string) {
  await act(async () => { await i18n.changeLanguage(language); });
}

afterEach(async () => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
  await changeLanguage('zh-CN');
});

describe('project duty guide and organization', () => {
  it.each(['zh-CN', 'en-US'])('keeps personal preferences and status dictionaries out of the duty guide in %s', async (language) => {
    await changeLanguage(language);
    const { calls } = setupSettings();
    renderApp('/settings?scope=demo');
    const page = await screen.findByTestId('page-settings');
    await within(page).findByTestId('settings-organization-tree');
    expect(within(page).getByRole('heading', { name: i18n.t('settings.title'), level: 1 })).toBeTruthy();
    expect(page.querySelector('.obs-page-subtitle')?.textContent).toBe('Team mainline');
    const viewerDuties = within(page).getByTestId('settings-viewer-duties');
    expect(viewerDuties.querySelector('.obs-focus-title')?.textContent).toBe(i18n.t('settings.duties.roles.observer'));
    expect(within(viewerDuties).getByTestId('settings-duty-note').textContent).toContain(i18n.t('settings.dutyNote'));
    expect(within(page).queryByRole('tab')).toBeNull();
    expect(within(page).queryByRole('link')).toBeNull();
    expect(within(page).queryByRole('button')).toBeNull();
    expect(screen.queryByTestId('settings-status-table')).toBeNull();
    expect(calls.some((url) => url.includes('overview-model'))).toBe(false);
  });

  it.each(['/settings', '/settings?scope=missing', '/settings?scope=demo&scope=docs', '/settings?scope=docs&project=demo'])(
    'never assumes a first project for %s', async (path) => {
      const { calls } = setupSettings();
      renderApp(path);
      if (path === '/settings') await screen.findByText(i18n.t('members.chooseProject'));
      else await screen.findByTestId('state-forbidden');
      expect(calls).not.toContain('/api/team/directory');
      expect(screen.queryByTestId('settings-duty-table')).toBeNull();
    },
  );

  it('does not claim a complete personal role list when an entry is outside the project definitions', async () => {
    const response = capabilities();
    response.result.identity.business_roles.push('unknown-role');
    setupSettings({ capabilities: response });
    renderApp('/settings?scope=demo');
    await screen.findByTestId('settings-duty-table');
    expect(screen.queryByTestId('settings-viewer-duties')).toBeNull();
    expect(screen.getByTestId('settings-duty-note')).toBeTruthy();
    expect(document.body.textContent).not.toContain('unknown-role');
  });

  it('does not authorize a project administrator from role or ceiling alone', async () => {
    const response = capabilities();
    response.result.identity = { actor_id: 'viewer', role: 'project_admin', business_roles: ['administrator'], can_manage_members: false };
    const { calls } = setupSettings({ capabilities: response });
    renderApp('/settings?scope=demo');
    await screen.findByTestId('state-forbidden');
    expect(calls).not.toContain('/api/team/directory');
  });

  it.each(['zh-CN', 'en-US'])('shows a single readable list of duties on mobile in %s', async (language) => {
    const viewport = mockViewport(390);
    try {
      await changeLanguage(language);
      setupSettings();
      renderApp('/settings?scope=demo');
      const duties = await screen.findByTestId('settings-duty-table');
      expect(duties.querySelector('table')).toBeNull();
      expect(duties.querySelectorAll('dt')).toHaveLength(ROLES.length);
      expect(duties.querySelector('dd')?.textContent).toBe(i18n.t('settings.duties.abilities.readWork'));
      expect(duties.querySelector('dd')?.textContent).not.toContain(i18n.t('settings.duties.abilities.manageAccess'));
    } finally {
      viewport.restore();
    }
  });

  it('renders the full duty permission matrix from service action_ceilings and never exposes raw action identifiers', async () => {
    setupSettings();
    renderApp('/settings?scope=demo');
    const duty = await screen.findByTestId('settings-duty-table');
    await within(duty).findByTestId('settings-duty-row-readWork');
    expect([...duty.querySelectorAll('thead th')].map((header) => header.textContent))
      .toEqual(['', '只读', '开发', '复核', '主管', '交付', '管理员']);
    const expectedMatrix: Record<string, Record<string, string>> = {
      readWork: { observer: 'true', developer: 'true', reviewer: 'true', supervisor: 'true', deliverer: 'true', administrator: 'true' },
      executeAndSubmit: { observer: 'false', developer: 'true', reviewer: 'false', supervisor: 'false', deliverer: 'false', administrator: 'false' },
      reviewOthers: { observer: 'false', developer: 'false', reviewer: 'true', supervisor: 'false', deliverer: 'false', administrator: 'false' },
      assignAndPlan: { observer: 'false', developer: 'false', reviewer: 'false', supervisor: 'true', deliverer: 'false', administrator: 'false' },
      confirmIntegration: { observer: 'false', developer: 'false', reviewer: 'false', supervisor: 'false', deliverer: 'true', administrator: 'false' },
      manageAccess: { observer: 'false', developer: 'false', reviewer: 'false', supervisor: 'false', deliverer: 'false', administrator: 'true' },
      readAudit: { observer: 'false', developer: 'false', reviewer: 'false', supervisor: 'true', deliverer: 'false', administrator: 'true' },
    };
    for (const [ability, perRole] of Object.entries(expectedMatrix)) {
      for (const [role, allowed] of Object.entries(perRole)) {
        expect(within(duty).getByTestId(`settings-duty-cell-${ability}-${role}`).getAttribute('data-allowed')).toBe(allowed);
      }
    }
    expect(within(duty).queryByTestId('settings-duty-definitions-missing')).toBeNull();
    expect(duty.textContent).not.toContain('observer');
    expect(duty.textContent).not.toContain('business_role_presets');
    expect(duty.textContent).not.toContain('work.read');
    expect(duty.textContent).not.toContain('delivery.finalize');
  });

  it('derives every duty cell dynamically from action_ceilings instead of hardcoding ticks', async () => {
    setupSettings({
      capabilities: capabilities({
        observer: ['work.read', 'audit.read_project'],
        developer: ['work.read', 'claim.manage_own'], // incomplete row 2 (missing 2 of 3 actions)
        reviewer: ['work.read'],
        supervisor: ['work.read', 'directory.manage_project'], // incomplete row 6 (missing access.manage_project)
        deliverer: ['work.read', 'review.decide'], // swapped from finalize to review
        administrator: ['work.read'],
      }),
    });
    renderApp('/settings?scope=demo');
    const duty = await screen.findByTestId('settings-duty-table');
    await within(duty).findByTestId('settings-duty-row-readWork');
    expect(within(duty).getByTestId('settings-duty-cell-readAudit-observer').getAttribute('data-allowed')).toBe('true');
    expect(within(duty).getByTestId('settings-duty-cell-executeAndSubmit-developer').getAttribute('data-allowed')).toBe('false');
    expect(within(duty).getByTestId('settings-duty-cell-reviewOthers-reviewer').getAttribute('data-allowed')).toBe('false');
    expect(within(duty).getByTestId('settings-duty-cell-reviewOthers-deliverer').getAttribute('data-allowed')).toBe('true');
    expect(within(duty).getByTestId('settings-duty-cell-confirmIntegration-deliverer').getAttribute('data-allowed')).toBe('false');
    expect(within(duty).getByTestId('settings-duty-cell-manageAccess-supervisor').getAttribute('data-allowed')).toBe('false');
    expect(within(duty).getByTestId('settings-duty-cell-manageAccess-administrator').getAttribute('data-allowed')).toBe('false');
  });

  it('shows the missing-definition state when the service publishes duty names without action_ceilings', async () => {
    setupSettings({ capabilities: capabilitiesWithoutCeilings() });
    renderApp('/settings?scope=demo');
    const duty = await screen.findByTestId('settings-duty-table');
    await waitFor(() => expect([...duty.querySelectorAll('thead th')].map((header) => header.textContent))
      .toEqual(['', '只读', '开发', '复核', '主管', '交付', '管理员']));
    expect(within(duty).getByTestId('settings-duty-definitions-missing').textContent).toContain('还没有读到职责定义');
    for (const ability of ['看项目和任务', '接任务、推进、提交成果', '复核别人的成果', '派工，批准和发布拆解', '管理成员和权限']) {
      expect(duty.textContent).not.toContain(ability);
    }
    expect(duty.textContent).not.toContain('observer');
    expect(duty.textContent).not.toContain('business_role_presets');
  });

  it('renders only directory organization facts and known member counts when flat', async () => {
    setupSettings();
    renderApp('/settings?scope=demo');
    const organization = await screen.findByTestId('settings-organization-tree');
    expect(organization.getAttribute('data-hierarchy')).toBe('false');
    expect(organization.textContent).toContain('示例组织');
    expect(organization.textContent).toContain('应用小组 · 3 人');
    expect(organization.textContent).toContain('平台小组 · 1 人');
    expect(organization.textContent).not.toContain('研发部');
    expect(organization.textContent).not.toContain('交付小组');
  });

  it('renders a true nested department tree from parentKey links without reversing parent and child', async () => {
    setupSettings({ directory: { ok: true, data: HIERARCHICAL_DIRECTORY } });
    renderApp('/settings?scope=demo');
    const organization = await screen.findByTestId('settings-organization-tree');
    expect(organization.getAttribute('data-hierarchy')).toBe('true');
    const topBranches = [...organization.querySelectorAll(':scope > ul > li > ul > li')];
    expect(topBranches).toHaveLength(2);
    expect(topBranches[0].querySelector(':scope > .nd')?.textContent).toBe('研发部');
    const engChildren = [...topBranches[0].querySelectorAll(':scope > ul > li > .nd')].map((node) => node.textContent);
    expect(engChildren).toEqual(['应用小组 · 3 人', '平台小组 · 1 人']);
    expect(topBranches[1].querySelector(':scope > .nd')?.textContent).toBe('客户交付部');
    const deliveryChildren = [...topBranches[1].querySelectorAll(':scope > ul > li > .nd')].map((node) => node.textContent);
    expect(deliveryChildren).toEqual(['交付小组']);
  });

  it('fails closed when the directory hierarchy contains a cycle or self-parent', async () => {
    setupSettings({
      directory: {
        ok: true,
        data: {
          ...DIRECTORY,
          allDepartments: [
            { key: 'dept-a', name: '部门甲', parentKey: 'dept-b' },
            { key: 'dept-b', name: '部门乙', parentKey: 'dept-a' },
          ],
          departments: [{ key: 'dept-a', name: '部门甲', parentKey: 'dept-b' }],
          members: [],
        },
      },
    });
    const cyclic = renderApp('/settings?scope=demo');
    await screen.findByTestId('settings-organization-read-failed');
    expect(screen.queryByTestId('settings-organization-tree')).toBeNull();
    expect(screen.getByTestId('page-settings').getAttribute('data-state')).toBe('partial');
    cyclic.unmount();

    setupSettings({
      directory: {
        ok: true,
        data: {
          ...DIRECTORY,
          allDepartments: [{ key: 'dept-self', name: '自环部门', parentKey: 'dept-self' }],
          departments: [{ key: 'dept-self', name: '自环部门', parentKey: 'dept-self' }],
          members: [],
        },
      },
    });
    renderApp('/settings?scope=demo');
    await screen.findByTestId('settings-organization-read-failed');
    expect(screen.queryByTestId('settings-organization-tree')).toBeNull();
  });

  it('escapes untrusted names and keeps the complete department name', async () => {
    const project = 'project/with ?';
    const markup = '<img src=x onerror=alert(1)>';
    const longName = '很长的部门名称'.repeat(20);
    setupSettings({
      projects: { ...DEMO_PROJECTS, projects: [{ key: project, title: 'Synthetic project' }] },
      directory: { ok: true, data: { ...DIRECTORY, organization: markup, departments: [{ key: 'group', name: longName }], members: [] } },
    });
    renderApp('/settings');
    const organization = await screen.findByTestId('settings-organization-tree');
    expect(organization.textContent).toContain('组织名称未知');
    expect(organization.textContent).toContain(longName);
    expect(organization.textContent).not.toContain(markup);
    expect(organization.querySelector('img')).toBeNull();
    expect(organization.querySelector('.settings-org-node-label')?.classList.contains('settings-org-node-label')).toBe(true);
    expect(organization.querySelector('[data-truncate]')).toBeNull();
  });
});

describe('settings read failures and revocation', () => {
  it('drops previously loaded duty rows and headers as soon as their read fails', async () => {
    const failure = { current: false };
    setupSettings({ capabilitiesFailure: failure });
    const { queryClient } = renderApp('/settings?scope=demo');
    const loadedDuty = await screen.findByTestId('settings-duty-table');
    await within(loadedDuty).findByTestId('settings-duty-row-readWork');
    expect(loadedDuty.textContent).toContain('只读');
    expect(loadedDuty.textContent).toContain('看项目和任务');
    failure.current = true;
    await act(async () => { await queryClient.refetchQueries({ queryKey: ['team', 'capabilities', 'demo'] }); });
    await screen.findByText(i18n.t('activity.identityReadFailed'));
    expect(screen.queryByTestId('settings-duty-table')).toBeNull();
    expect(screen.queryByTestId('settings-organization-tree')).toBeNull();
    expect(document.body.textContent).not.toContain('private synthetic failure');
  });

  it('drops previously loaded organization tree as soon as directory read fails', async () => {
    const failure = { current: false };
    setupSettings({ directory: { ok: true, data: HIERARCHICAL_DIRECTORY }, directoryFailure: failure });
    const { queryClient } = renderApp('/settings?scope=demo');
    const loadedTree = await screen.findByTestId('settings-organization-tree');
    expect(loadedTree.textContent).toContain('研发部');
    expect(loadedTree.textContent).toContain('应用小组 · 3 人');
    failure.current = true;
    await act(async () => { await queryClient.refetchQueries({ queryKey: ['team', 'directory', 'demo'] }); });
    await screen.findByTestId('settings-organization-read-failed');
    expect(screen.queryByTestId('settings-organization-tree')).toBeNull();
    expect(screen.getByTestId('page-settings').querySelector('.obs-page-subtitle')?.textContent).toBe('Team mainline');
    expect(document.body.textContent).not.toContain('示例组织');
    expect(document.body.textContent).not.toContain('研发部');
    expect(document.body.textContent).not.toContain('应用小组');
    expect(document.body.textContent).not.toContain('private synthetic directory failure');
  });

  it.each(['zh-CN', 'en-US'])('discloses absent, malformed and partial definitions in %s', async (language) => {
    await changeLanguage(language);
    for (const [response, testId] of [
      [capabilitiesWithoutCeilings(), 'settings-duty-definitions-missing'],
      [capabilities({ observer: 'work.read' }), 'settings-duty-read-failed'],
      [capabilities({ observer: ['work.read'] }), 'settings-duty-cell-readWork-developer'],
    ] as const) {
      setupSettings({ capabilities: response, directory: { ok: true, data: { ...DIRECTORY, configured: false } } });
      const view = renderApp('/settings?scope=demo');
      await screen.findByTestId(testId);
      await screen.findByTestId('settings-organization-empty');
      expect(screen.getByTestId('page-settings').getAttribute('data-state')).toBe('partial');
      expect(document.body.textContent).not.toContain('work.read');
      view.unmount();
    }
  });

  it.each(['zh-CN', 'en-US'])('clears all records and stops every read after revocation in %s', async (language) => {
    await changeLanguage(language);
    const { fetchMock } = setupSettings();
    const { queryClient } = renderApp('/settings?scope=demo');
    expect(await screen.findByTestId('settings-organization-tree')).toBeTruthy();
    const before = fetchMock.mock.calls.length;
    revokeObservationReads(queryClient);
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    expect(screen.queryByTestId('page-settings')).toBeNull();
    expect(document.body.textContent).not.toContain('示例组织');
    expect(document.body.textContent).not.toContain('应用小组');
    expect(fetchMock.mock.calls.length).toBe(before);
  });

  it('retries only the unavailable directory read', async () => {
    const failure = { current: true };
    const { calls } = setupSettings({ directoryFailure: failure });
    renderApp('/settings?scope=demo');
    const notice = await screen.findByTestId('settings-organization-read-failed');
    expect(screen.getByTestId('page-settings').getAttribute('data-state')).toBe('partial');
    expect(document.body.textContent).not.toContain('private synthetic');
    failure.current = false;
    calls.length = 0;
    await userEvent.setup().click(within(notice).getByRole('button', { name: '重新读取' }));
    await screen.findByTestId('settings-organization-tree');
    expect(calls).toEqual(['/api/team/directory']);
  });

  it('treats an unauthenticated directory read as revoked and clears content', async () => {
    setupSettings({ directory: { ok: false, error: { code: 'Unauthenticated', message: 'revoked synthetic directory' } } });
    // Isolate the page guard from QueryCache's global session-expiry fallback: both paths
    // must clear protected content, and this test must fail if the directory check is removed.
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const router = createMemoryRouter(routes, { initialEntries: ['/settings?scope=demo'] });
    render(<QueryClientProvider client={queryClient}><RouterProvider router={router} /></QueryClientProvider>);
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    expect(screen.queryByTestId('page-settings')).toBeNull();
    expect(document.body.textContent).not.toContain('示例组织');
    expect(document.body.textContent).not.toContain('revoked synthetic directory');
  });

  it('collects departments that appear only on members', async () => {
    const memberOnly = { key: 'member-only', name: '成员专属小组' };
    setupSettings({
      directory: {
        ok: true,
        data: {
          ...DIRECTORY,
          departments: [DIRECTORY.departments[0]],
          members: [{ name: '成员戊', available: true, departments: [memberOnly] }],
        },
      },
    });
    renderApp('/settings?scope=demo');
    const organization = await screen.findByTestId('settings-organization-tree');
    expect(organization.textContent).toContain('成员专属小组 · 1 人');
  });

  it('does not render empty role names as duty columns', async () => {
    const response = capabilities();
    setupSettings({
      capabilities: {
        ...response,
        result: {
          ...response.result,
          business_role_presets: { ...response.result.business_role_presets, roles: ['', 'observer'] },
        },
      },
    });
    renderApp('/settings?scope=demo');
    const duty = await screen.findByTestId('settings-duty-table');
    await waitFor(() => expect([...duty.querySelectorAll('thead th')].map((header) => header.textContent))
      .toEqual(['', '只读']));
  });
});

describe('settings vocabulary and source craft guards', () => {
  it('has identical Chinese and English settings keys', () => {
    const flatten = (value: unknown, prefix = ''): string[] => Object.entries(value as Record<string, unknown>)
      .flatMap(([key, child]) => typeof child === 'string' ? [`${prefix}${key}`] : flatten(child, `${prefix}${key}.`));
    expect(flatten(enUS.settings).sort()).toEqual(flatten(zhCN.settings).sort());
  });

  it.each(['zh-CN', 'en-US'])('keeps visible copy, titles and accessibility labels in product language in %s', async (language) => {
    await changeLanguage(language);
    const liveCapabilities = JSON.parse(readFileSync('../../crates/awr-server/tests/samples/capabilities-web-read.json', 'utf8'));
    liveCapabilities.identity.can_manage_members = true;
    setupSettings({
      capabilities: { ok: true, result: liveCapabilities },
      directory: { ok: true, data: HIERARCHICAL_DIRECTORY },
    });
    renderApp('/settings?scope=demo');
    await screen.findByTestId('settings-organization-tree');
    await screen.findByTestId('settings-duty-row-readWork');
    const visible = defaultVisibleText(document.body);
    expect(visible).toContain(i18n.t('settings.duties.abilities.readWork'));
    expect(visible).toContain(i18n.t('settings.dutyNote'));
    expect(findHumanLanguageViolations(document.body)).toEqual([]);
    expect(visible).not.toMatch(/\b(?:undefined|null|NaN|business_role_presets|action_ceilings|membership_action_ceiling|protocol_version|parent_id|project_id|work\.read|review\.decide|delivery\.finalize|audit\.read_project)\b/);
  });

  it('keeps inline styles, raw colors and non-token dimensions out of production source', () => {
    const page = readFileSync('src/pages/SettingsPage.tsx', 'utf8');
    const css = readFileSync('src/pages/SettingsPage.css', 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    expect(page).not.toMatch(/\bstyle\s*=/);
    for (const [file, source] of [['SettingsPage.tsx', page], ['SettingsPage.css', css]] as const) {
      expect(source, `${file} has a raw color`).not.toMatch(/#[\da-f]{3,8}\b|\b(?:rgba?|hsla?)\s*\(/i);
      expect(source, `${file} has an untokenized string dimension`).not.toMatch(/['"]\d+(?:px|rem|em|vh|vw)['"]/i);
    }
    const withoutTokenDeclarations = css.replace(/--settings-[\w-]+\s*:\s*[^;]+;/g, '').replace(/@media[^\{]+/g, '').replace(/\b1px\b/g, '');
    expect(withoutTokenDeclarations).not.toMatch(/(?<![\w.-])-?(?:\d+\.\d+|\d+|\.\d+)(?:px|rem|em|vh|vw)\b/i);
    expect(css).not.toContain('text-overflow: ellipsis');
    expect(css).toMatch(/\.settings-page \.obs-data-table table\s*\{[^}]*border-collapse:\s*collapse/s);
    expect(css).toMatch(/\.settings-page \.obs-data-table \.ant-table-tbody > tr:last-child > td\s*\{[^}]*border-bottom:\s*0/s);
  });
});
