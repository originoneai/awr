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
});
