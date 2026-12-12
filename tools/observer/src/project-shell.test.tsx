import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { defaultVisibleText } from './lib/human-language-guard';
import { demoOverviewModelResponse } from './test-fixtures/overview-model';
import { DEMO_OVERVIEW, DEMO_PROJECTS, renderApp, stubFetch } from './test-utils';

const TAB_LABELS = ['进展', '成果', '资料'];

const RICH_PROJECTS = {
  ...DEMO_PROJECTS,
  projects: [{
    key: 'demo',
    title: 'Team mainline',
    role: 'admin',
    leadPersonId: 'M-001',
    groupName: '应用小组',
  }],
};

function setup(path: string) {
  const model = demoOverviewModelResponse();
  model.input.members = {
    coverage: 'complete',
    items: [{ personId: 'M-001', displayName: '周宁' }],
  };
  stubFetch({
    '/api/team/projects': RICH_PROJECTS,
    '/api/team/overview-model': {
      ...model,
      read_at_unix_ms: Date.now(),
      periodUpdates: {
        coverage: 'complete',
        items: [{
          id: 'U-1',
          periodLabel: '第 47 周',
          startsOn: '2026-11-16',
          endsOn: '2026-11-22',
          status: 'risk',
          summary: '接口复核拖了两天。',
          authorPersonId: 'M-001',
          recordedAtUnixMs: model.input.options.nowUnixMs - 60_000,
        }],
      },
    },
    '/api/team/overview': DEMO_OVERVIEW,
    '/api/team/graph': {
      ok: true, project: 'demo', read_at_unix_ms: 1790000000000,
      as_of: { project_revision: '12', source_snapshot_id: 'source-12', coordinator_epoch: 'current' },
      workstreams: [{ id: 'development', title: 'Development' }],
      items: [{
        work_id: 'synthetic-api', external_key: 'API-001', title: 'Application API',
        workstream_id: 'development', state: 'in_progress', owner: null,
        last_event_at: null, claims: [], dependencies_complete: true, required_dependencies: [],
      }],
    },
  });
  return renderApp(path);
}

describe('ProjectShell', () => {
  it('keeps confirmed people and groups without inventing a date or repeating risk', async () => {
    const user = userEvent.setup();
    const { router } = setup('/projects/demo');
    await waitFor(() => expect(screen.getByTestId('project-title').textContent).toBe('Team mainline'));
    await waitFor(() => expect(screen.getByTestId('project-lead-link').textContent).toContain('周宁'));

    const header = screen.getByTestId('project-header');
    const visible = defaultVisibleText(header);
    expect(visible).toContain('Team mainline');
    expect(visible).not.toContain('交付日期待确认');
    expect(screen.getByTestId('project-verdict-word').textContent).toContain('有风险');
    expect(visible).toContain('负责人');
    expect(visible).toContain('周宁');
    expect(visible).toContain('应用小组');
    // Overview tab omits duplicated task/workstream counts already rendered in the KPI strip below.
    expect(visible).not.toMatch(/\d+\s*件任务/);
    expect(visible).not.toMatch(/\d+\s*条工作线/);
    expect(visible).not.toMatch(/项目键|demo|M-001/);
    expect(document.querySelector('[data-testid="technical-details"]')).toBeNull();
    expect(screen.queryByTestId('technical-project-key')).toBeNull();

    // Back button returns to /projects.
    expect(screen.getByTestId('project-back').textContent).toContain('全部项目');
    await user.click(screen.getByTestId('project-lead-link'));
    expect(router.state.location.pathname).toBe('/people/M-001');
  });

  it('keeps project facts on a legacy plan link inside progress', async () => {
    setup('/projects/demo?tab=plan');
    await waitFor(() => expect(screen.getByTestId('project-title').textContent).toBe('Team mainline'));
    await waitFor(() => {
      const headerText = defaultVisibleText(screen.getByTestId('project-header'));
      expect(headerText).not.toContain('交付日期待确认');
      expect(screen.getByRole('tab', { name: '进展' }).getAttribute('aria-selected')).toBe('true');
      expect(screen.getByTestId('work-plan-page')).toBeTruthy();
    });
  });

  it('keeps three permanent views in the project', async () => {
    setup('/projects/demo');
    await waitFor(() => expect(screen.getByRole('tab', { name: '进展' })).toBeTruthy());
    const tabs = screen.getAllByRole('tab').map((el) => el.textContent?.trim());
    expect(tabs).toEqual(TAB_LABELS);
  });

  it('keeps the active tab in the URL search params and clears overview detail params on switch', async () => {
    const user = userEvent.setup();
    const { router } = setup('/projects/demo?tab=overview&detail=verified');
    await waitFor(() => expect(screen.getByRole('tab', { name: '资料' })).toBeTruthy());
    await user.click(screen.getByRole('tab', { name: '资料' }));
    expect(router.state.location.search).toContain('tab=knowledge');
    expect(router.state.location.search).not.toContain('detail=');
    await waitFor(() =>
      expect(document.querySelector('.ant-tabs-tab-active')?.textContent).toContain('资料'),
    );
  });

  it('restores the active tab from the URL', async () => {
    setup('/projects/demo?tab=knowledge');
    await waitFor(() =>
      expect(document.querySelector('.ant-tabs-tab-active')?.textContent).toContain('资料'),
    );
  });

  it('keeps a scoped legacy work link on the requested task without selecting a replacement', async () => {
    const { router } = setup('/projects/demo?tab=plan&work=missing%25key');
    await waitFor(() => expect(router.state.location.pathname).toBe('/tasks/missing%25key'));
    expect(router.state.location.search).toBe('?scope=demo');
    expect(await screen.findByText('无法查看这条记录，请核对链接或联系项目负责人')).toBeTruthy();
  });

  it('redirects an older review link before starting any disposable project reads', async () => {
    const fetchMock = stubFetch({ '/api/team/projects': RICH_PROJECTS, '/api/team/overview': DEMO_OVERVIEW });
    const { router } = renderApp('/projects/demo?tab=plan&work=order&review_round_id=review%2F4');
    await waitFor(() => expect(router.state.location.pathname).toBe('/tasks/order'));
    expect(router.state.location.search).toBe('?scope=demo&round=review%2F4');
    await screen.findByTestId('page-task-detail');
    const requests = fetchMock.mock.calls.map(([url]) => String(url));
    expect(requests.filter((url) => url.includes('/api/team/overview?'))).toHaveLength(1);
    expect(requests.filter((url) => url.includes('/api/team/overview-model?'))).toHaveLength(1);
    expect(requests.some((url) => url.includes('/api/team/updates'))).toBe(false);
    const goalRequests = vi.mocked(fetch).mock.calls.filter(([url, init]) =>
      String(url).includes('/api/team/read') && JSON.parse(String(init?.body)).query.op === 'goals.list');
    expect(goalRequests).toHaveLength(1);
  });

  it('does not read a task from the first project on an unscoped legacy link', async () => {
    const fetchMock = stubFetch({ '/api/team/projects': DEMO_PROJECTS, '/api/team/overview': DEMO_OVERVIEW });
    renderApp('/tasks/missing');
    expect(await screen.findByText('请选择这条记录所属的项目')).toBeTruthy();
    expect(fetchMock.mock.calls.some(([url]) => String(url).includes('/api/team/overview?'))).toBe(false);
  });

  it('opens the swimlane and dependency map on demand under progress', async () => {
    const user = userEvent.setup();
    const { router } = setup('/projects/demo');
    await user.click(await screen.findByTestId('project-map-link'));
    await screen.findByTestId('project-map-drawing');
    expect(router.state.location.search).toContain('tab=deps');
    expect(router.state.location.search).toContain('view=map');
    await user.click(screen.getByRole('button', { name: '返回进展' }));
    await screen.findByTestId('project-plan-link');
    expect(router.state.location.search).not.toContain('view=');
  });

  it('renders all three shared maps and opens readable work details from the dependencies tab', async () => {
    const user = userEvent.setup();
    const { queryClient } = setup('/projects/demo?tab=deps');
    await user.click(await screen.findByTestId('project-deps-view-map'));
    const body = await screen.findByTestId('project-map-drawing');
    await waitFor(() => expect(body.querySelectorAll('svg').length).toBe(3));
    const query = queryClient.getQueryCache().find({ queryKey: ['team', 'graph', 'demo'] })!;
    expect(query.observers.map((observer) => observer.options.refetchInterval)).toEqual([false]);
    expect(defaultVisibleText(body)).toContain('Application API');
    await waitFor(() => expect(defaultVisibleText(body)).toContain('Team mainline'));
    expect(defaultVisibleText(body)).toContain('Development');
    expect(defaultVisibleText(body)).not.toContain('demo');
    await user.click(body.querySelector('.pm-card')!);
    const drawer = body.querySelector('.pm-drawer')!;
    expect(defaultVisibleText(drawer)).not.toMatch(/in_progress|synthetic-api|node\.milestone/);
    expect(within(drawer as HTMLElement).queryByRole('button', { name: '复制给 Agent' })).toBeNull();
    expect(within(drawer as HTMLElement).getByRole('button', { name: '在图中定位' })).toBeTruthy();
    expect(drawer.querySelector('details[data-testid="technical-details"][open]')).toBeNull();
    expect(screen.queryByTestId('state-empty')).toBeNull();
    expect(screen.queryByTestId('project-deps-not-open')).toBeNull();
  });
});
