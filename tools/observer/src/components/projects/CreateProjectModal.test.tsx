import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../../i18n';
import { defaultVisibleText, findForbiddenVisibleText } from '../../lib/human-language-guard';
import { DEMO_PROJECTS, renderApp } from '../../test-utils';

function json(payload: unknown) {
  return new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  });
}

afterEach(async () => {
  vi.unstubAllGlobals();
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

describe('ProjectsPage CreateProjectModal (M2-2)', () => {
  it('hides the create button in demo mode and for non-admin live users', async () => {
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes('/api/team/shell')) return json({ ok: true, source: 'live', perspective: null });
      if (url.includes('/api/team/projects')) return json({ ...DEMO_PROJECTS, can_create_project: false });
      return json({ ok: false, error: { code: 'Unsupported' } });
    }));
    renderApp('/projects');
    await screen.findByTestId('page-projects');
    expect(screen.queryByTestId('create-project-trigger')).toBeNull();
  });

  it('creates a dynamic project in live admin mode with zero forbidden jargon in zh-CN and en-US', async () => {
    const user = userEvent.setup();
    const calls: Array<{ url: string; body?: string }> = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, body: typeof init?.body === 'string' ? init.body : undefined });
      if (url.includes('/api/team/shell')) return json({ ok: true, source: 'live', perspective: null });
      if (url.includes('/api/team/projects/create')) {
        return json({
          ok: true,
          project: { key: 'payments-v2', title: 'Payments v2' },
        });
      }
      if (url.includes('/api/team/projects')) return json({ ...DEMO_PROJECTS, can_create_project: true });
      return json({ ok: false, error: { code: 'Unsupported' } });
    }));

    const { router } = renderApp('/projects');
    const trigger = await screen.findByTestId('create-project-trigger');
    await user.click(trigger);

    const modal = await screen.findByTestId('create-project-modal');
    expect(findForbiddenVisibleText(defaultVisibleText(modal))).toEqual([]);

    await act(async () => { await i18n.changeLanguage('en-US'); });
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('create-project-modal')))).toEqual([]);
    await act(async () => { await i18n.changeLanguage('zh-CN'); });

    await user.type(screen.getByLabelText('项目名称'), 'Payments v2');
    expect((screen.getByLabelText('项目短标识') as HTMLInputElement).value).toBe('payments-v2');
    await user.click(screen.getByRole('button', { name: '创建项目' }));

    await waitFor(() => {
      const post = calls.find((c) => c.url === '/api/team/projects/create');
      expect(post).toBeDefined();
      expect(JSON.parse(post?.body ?? '{}')).toEqual({
        title: 'Payments v2',
        key: 'payments-v2',
      });
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/projects/payments-v2');
    });
  });

  it('surfaces a friendly duplicate-key error when the server returns ProjectAlreadyExists', async () => {
    const user = userEvent.setup();
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes('/api/team/shell')) return json({ ok: true, source: 'live', perspective: null });
      if (url.includes('/api/team/projects/create')) {
        return json({ ok: false, error: { code: 'ProjectAlreadyExists', message: 'exists' } });
      }
      if (url.includes('/api/team/projects')) return json({ ...DEMO_PROJECTS, can_create_project: true });
      return json({ ok: false, error: { code: 'Unsupported' } });
    }));

    renderApp('/projects');
    await user.click(await screen.findByTestId('create-project-trigger'));
    await user.type(screen.getByLabelText('项目名称'), 'Existing');
    await user.click(screen.getByRole('button', { name: '创建项目' }));

    expect(await screen.findByText('这个项目短标识已被使用，请换一个')).toBeTruthy();
  });

  it('imports a local personal project with Strategy A preview, zero forbidden jargon, and atomic apply', async () => {
    const user = userEvent.setup();
    const calls: Array<{ url: string; body?: string }> = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, body: typeof init?.body === 'string' ? init.body : undefined });
      if (url.includes('/api/team/shell')) return json({ ok: true, source: 'live', perspective: null });
      if (url.includes('/api/team/projects/import/preview')) {
        return json({
          ok: true,
          preview: {
            suggested_key: 'checkout-local',
            suggested_title: 'Checkout Local',
            source_project_key: 'checkout-local',
            matched_files: ['GOALS.md', 'work-ledger.yaml'],
            request_id: 'web-import-1234567890abcdef',
            provenance_sha256: 'a'.repeat(64),
            strategy_a: {
              strategy: 'A_active_clean_historical_baseline',
              active_works_count: 2,
              historical_baseline_count: 3,
              cancelled_works_count: 0,
              resolved_historical_dependencies: 2,
              goals_count: 1,
            },
            goals: [{ key: 'G-1', title: 'Launch checkout', status: 'active', success_criteria: [] }],
            works: [
              { key: 'W-1', title: 'Setup schema', personal_status: 'completed', acceptance: [], dependencies: [], goal_keys: ['G-1'] },
              { key: 'W-2', title: 'Build checkout page', personal_status: 'in_progress', acceptance: [], dependencies: ['W-1'], goal_keys: ['G-1'] },
              { key: 'W-3', title: 'Add receipt summary', personal_status: 'planned', acceptance: [], dependencies: ['W-2'], goal_keys: ['G-1'] },
            ],
            warnings: [],
          },
        });
      }
      if (url.includes('/api/team/projects/import/apply')) {
        return json({
          ok: true,
          project: { key: 'checkout-local', title: 'Checkout Local' },
          bootstrap: { active_works_count: 2, historical_baseline_count: 3, cancelled_works_count: 0 },
        });
      }
      if (url.includes('/api/team/projects')) return json({ ...DEMO_PROJECTS, can_create_project: true });
      return json({ ok: false, error: { code: 'Unsupported' } });
    }));

    const { router } = renderApp('/projects');
    await user.click(await screen.findByTestId('create-project-trigger'));
    await user.click(screen.getByTestId('create-mode-import'));

    // Check human-language guard before file selection in both zh-CN and en-US
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('create-project-modal')))).toEqual([]);
    await act(async () => { await i18n.changeLanguage('en-US'); });
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('create-project-modal')))).toEqual([]);
    await act(async () => { await i18n.changeLanguage('zh-CN'); });

    const ledgerFile = new File(['work_items: []\n'], 'work-ledger.yaml', { type: 'text/plain' });
    Object.defineProperty(ledgerFile, 'webkitRelativePath', { value: 'checkout-local/work-ledger.yaml' });
    const goalsFile = new File(['# G-1: Launch checkout\n'], 'GOALS.md', { type: 'text/plain' });
    Object.defineProperty(goalsFile, 'webkitRelativePath', { value: 'checkout-local/GOALS.md' });

    const folderInput = screen.getByTestId('import-folder-input') as HTMLInputElement;
    await user.upload(folderInput, [goalsFile, ledgerFile]);

    await screen.findByTestId('import-preview-card');
    expect(screen.getByTestId('preview-active-count').textContent).toBe('2');
    expect(screen.getByTestId('preview-archived-count').textContent).toBe('3');
    expect(screen.getByTestId('preview-goals-count').textContent).toBe('1');
    expect((screen.getByLabelText('项目名称') as HTMLInputElement).value).toBe('Checkout Local');
    expect((screen.getByLabelText('项目短标识') as HTMLInputElement).value).toBe('checkout-local');

    // Check human-language guard after preview renders in both zh-CN and en-US
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('create-project-modal')))).toEqual([]);
    await act(async () => { await i18n.changeLanguage('en-US'); });
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('create-project-modal')))).toEqual([]);
    await act(async () => { await i18n.changeLanguage('zh-CN'); });

    await user.click(screen.getByRole('button', { name: '创建并导入项目' }));

    await waitFor(() => {
      const applyCall = calls.find((c) => c.url === '/api/team/projects/import/apply');
      expect(applyCall).toBeDefined();
      const body = JSON.parse(applyCall?.body ?? '{}');
      expect(body.key).toBe('checkout-local');
      expect(body.title).toBe('Checkout Local');
      expect(body.works).toHaveLength(3);
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/projects/checkout-local');
    });
  });

  it('shows a clear error if selected files contain no recognizable project plan', async () => {
    const user = userEvent.setup();
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes('/api/team/shell')) return json({ ok: true, source: 'live', perspective: null });
      if (url.includes('/api/team/projects')) return json({ ...DEMO_PROJECTS, can_create_project: true });
      return json({ ok: false, error: { code: 'Unsupported' } });
    }));

    renderApp('/projects');
    await user.click(await screen.findByTestId('create-project-trigger'));
    await user.click(screen.getByTestId('create-mode-import'));

    const randomFile = new File(['console.log(1)'], 'index.ts', { type: 'text/plain' });
    Object.defineProperty(randomFile, 'webkitRelativePath', { value: 'random-dir/src/index.ts' });
    await user.upload(screen.getByTestId('import-folder-input') as HTMLInputElement, [randomFile]);

    expect(
      await screen.findByText('所选内容中未找到可识别的本地项目任务清单，请确认选择了正确的项目文件夹或任务文件'),
    ).toBeTruthy();
  });

  it('syncs a local personal project into an existing live project with status breakdown and zero forbidden jargon', async () => {
    const user = userEvent.setup();
    const calls: Array<{ url: string; body?: string }> = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, body: typeof init?.body === 'string' ? init.body : undefined });
      if (url.includes('/api/team/shell')) return json({ ok: true, source: 'live', perspective: null });
      if (url.includes('/api/team/projects/import/preview')) {
        return json({
          ok: true,
          preview: {
            suggested_key: 'checkout-local',
            suggested_title: 'Checkout Local',
            source_project_key: 'checkout-local',
            matched_files: ['GOALS.md', 'work-ledger.yaml'],
            request_id: 'web-import-abcdef1234567890',
            provenance_sha256: 'b'.repeat(64),
            strategy_a: {
              strategy: 'A_active_clean_historical_baseline',
              active_works_count: 3,
              historical_baseline_count: 2,
              cancelled_works_count: 0,
              resolved_historical_dependencies: 1,
              goals_count: 1,
              status_breakdown: {
                in_progress: 1,
                blocked: 1,
                planned: 1,
                ready: 0,
                draft: 0,
                archived: 2,
                cancelled: 0,
              },
            },
            goals: [{ key: 'G-1', title: 'Launch checkout', status: 'active', success_criteria: [] }],
            works: [
              { key: 'W-1', title: 'Setup schema', personal_status: 'completed', acceptance: [], dependencies: [], goal_keys: ['G-1'] },
              { key: 'W-2', title: 'Build checkout page', personal_status: 'in_progress', acceptance: [], dependencies: ['W-1'], goal_keys: ['G-1'] },
              { key: 'W-3', title: 'Waiting payment vendor', personal_status: 'blocked', acceptance: [], dependencies: ['W-2'], goal_keys: ['G-1'] },
              { key: 'W-4', title: 'Add receipt summary', personal_status: 'planned', acceptance: [], dependencies: ['W-3'], goal_keys: ['G-1'] },
            ],
            warnings: [],
          },
        });
      }
      if (url.includes('/api/team/projects/import/sync')) {
        return json({
          ok: true,
          project: { key: 'alpha', project_id: 'p-1' },
          sync: {
            added_works_count: 1,
            updated_works_count: 2,
            status_updated_count: 3,
            preserved_team_works_count: 1,
            skipped_live_team_works: [],
          },
        });
      }
      if (url.includes('/api/team/projects')) {
        return json({
          ...DEMO_PROJECTS,
          projects: [{ key: 'alpha', title: 'Alpha Team Project', role: 'owner' }],
          can_create_project: true,
        });
      }
      return json({ ok: false, error: { code: 'Unsupported' } });
    }));

    renderApp('/projects/alpha');
    const trigger = await screen.findByTestId('sync-personal-trigger');
    await user.click(trigger);

    const modal = await screen.findByTestId('sync-personal-modal');
    expect(findForbiddenVisibleText(defaultVisibleText(modal))).toEqual([]);
    await act(async () => { await i18n.changeLanguage('en-US'); });
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('sync-personal-modal')))).toEqual([]);
    await act(async () => { await i18n.changeLanguage('zh-CN'); });

    const ledgerFile = new File(['work_items: []\n'], 'work-ledger.yaml', { type: 'text/plain' });
    Object.defineProperty(ledgerFile, 'webkitRelativePath', { value: 'checkout-local/work-ledger.yaml' });
    await user.upload(screen.getByTestId('sync-folder-input') as HTMLInputElement, [ledgerFile]);

    await screen.findByTestId('sync-preview-card');
    const breakdown = screen.getByTestId('sync-status-breakdown').textContent ?? '';
    expect(breakdown).toContain('在做 1');
    expect(breakdown).toContain('在等 1');
    expect(breakdown).toContain('没开始 1');

    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('sync-personal-modal')))).toEqual([]);
    await act(async () => { await i18n.changeLanguage('en-US'); });
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('sync-personal-modal')))).toEqual([]);
    await act(async () => { await i18n.changeLanguage('zh-CN'); });

    await user.click(screen.getByRole('button', { name: '确认同步' }));

    await waitFor(() => {
      const syncCall = calls.find((c) => c.url === '/api/team/projects/import/sync');
      expect(syncCall).toBeDefined();
      const body = JSON.parse(syncCall?.body ?? '{}');
      expect(body.key).toBe('alpha');
      expect(body.request_id).toBe('web-sync-abcdef1234567890');
      expect(body.works).toHaveLength(4);
    });
  });

  it('requires typed double confirmation on the high-risk red delete button, uses zero forbidden jargon, and navigates to /projects', async () => {
    const user = userEvent.setup();
    const calls: Array<{ url: string; body?: string }> = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, body: typeof init?.body === 'string' ? init.body : undefined });
      if (url.includes('/api/team/shell')) return json({ ok: true, source: 'live', perspective: null });
      if (url.includes('/api/team/projects/delete')) {
        return json({
          ok: true,
          deleted: { deleted_key: 'alpha', project_id: 'p-1' },
        });
      }
      if (url.includes('/api/team/projects')) {
        return json({
          ...DEMO_PROJECTS,
          projects: [
            { key: 'alpha', title: 'Alpha Team Project', can_manage_project: true },
            { key: 'beta', title: 'Beta Team Project', can_manage_project: true },
          ],
          can_create_project: true,
        });
      }
      return json({ ok: false, error: { code: 'Unsupported' } });
    }));

    const { router } = renderApp('/projects/alpha');
    const trigger = await screen.findByTestId('delete-project-trigger');
    expect(trigger.className).toContain('ant-btn-dangerous');
    await user.click(trigger);

    const modal = await screen.findByTestId('delete-project-modal');
    expect(findForbiddenVisibleText(defaultVisibleText(modal))).toEqual([]);
    await act(async () => { await i18n.changeLanguage('en-US'); });
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('delete-project-modal')))).toEqual([]);
    await act(async () => { await i18n.changeLanguage('zh-CN'); });

    const submitBtn = screen.getByRole('button', { name: '确认永久删除' }) as HTMLButtonElement;
    expect(submitBtn.disabled).toBe(true);

    // Wrong key keeps submit button disabled
    await user.type(screen.getByTestId('delete-project-confirm-input'), 'wrong-key');
    expect(submitBtn.disabled).toBe(true);

    // Exact key unlocks red danger submit button
    await user.clear(screen.getByTestId('delete-project-confirm-input'));
    await user.type(screen.getByTestId('delete-project-confirm-input'), 'alpha');
    await user.type(screen.getByTestId('delete-project-reason-input'), '测试清理');
    expect(submitBtn.disabled).toBe(false);

    await user.click(submitBtn);

    await waitFor(() => {
      const delCall = calls.find((c) => c.url === '/api/team/projects/delete');
      expect(delCall).toBeDefined();
      expect(JSON.parse(delCall?.body ?? '{}')).toEqual({
        key: 'alpha',
        confirm_key: 'alpha',
        reason: '测试清理',
      });
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/projects');
    });
  });

  it('hides delete and sync admin buttons for non-admin live users', async () => {
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes('/api/team/shell')) return json({ ok: true, source: 'live', perspective: null });
      if (url.includes('/api/team/projects')) {
        return json({
          ...DEMO_PROJECTS,
          projects: [{ key: 'alpha', title: 'Alpha Team Project', role: 'member', can_manage_project: false }],
          can_create_project: false,
        });
      }
      return json({ ok: false, error: { code: 'Unsupported' } });
    }));

    renderApp('/projects/alpha');
    await screen.findByTestId('page-project');
    expect(screen.queryByTestId('delete-project-trigger')).toBeNull();
    expect(screen.queryByTestId('sync-personal-trigger')).toBeNull();
  });
});
