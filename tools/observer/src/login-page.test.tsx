import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from './i18n';
import { findHumanLanguageViolations } from './lib/human-language-guard';
import { DEMO_OVERVIEW, DEMO_PROJECTS, renderApp } from './test-utils';

function liveAuthFetch({
  initialAuthenticated = false,
  providers = [],
  loginShouldFail = false,
  loginErrorCode = 'Unauthenticated',
}: {
  initialAuthenticated?: boolean;
  providers?: Array<{ id: string; kind: 'oidc' | 'github'; display_name: string; start_path: string }>;
  loginShouldFail?: boolean;
  loginErrorCode?: string;
}) {
  window.__AWR_AUTH_MODE__ = 'live';
  let authenticated = initialAuthenticated;
  const calls: Array<{ url: string; method: string }> = [];

  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? 'GET';
      calls.push({ url, method });

      if (url.includes('/api/team/auth/session')) {
        return new Response(
          JSON.stringify({ ok: true, mode: 'live', authenticated }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      }
      if (url.includes('/api/team/auth/providers')) {
        return new Response(
          JSON.stringify({ ok: true, providers }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      }
      if (url.includes('/api/team/login') && method === 'POST') {
        if (loginShouldFail) {
          return new Response(
            JSON.stringify({ ok: false, error: { code: loginErrorCode, message: 'login rejected' } }),
            { status: 200, headers: { 'content-type': 'application/json' } },
          );
        }
        authenticated = true;
        return new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }
      if (url.includes('/api/team/logout') && method === 'POST') {
        authenticated = false;
        return new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }
      if (url.includes('/api/team/shell')) {
        return new Response(
          JSON.stringify({ ok: true, source: 'live', perspective: null, organizationName: null, displayTimeZone: null }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      }
      if (!authenticated) {
        return new Response(
          JSON.stringify({ ok: false, error: { code: 'Unauthenticated', message: 'no web session' } }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      }
      if (url.includes('/api/team/projects')) {
        return new Response(JSON.stringify(DEMO_PROJECTS), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }
      if (url.includes('/api/team/overview')) {
        return new Response(JSON.stringify(DEMO_OVERVIEW), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }
      return new Response(JSON.stringify({ ok: true }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      });
    }),
  );

  return { calls };
}

afterEach(async () => {
  delete window.__AWR_AUTH_MODE__;
  await i18n.changeLanguage('zh-CN');
  vi.unstubAllGlobals();
});

describe('Dedicated standalone /login page and live auth gate', () => {
  it('keeps a failed live session check out of private pages and retries the original link', async () => {
    window.__AWR_AUTH_MODE__ = 'live';
    let reads = 0;
    const fetch = vi.fn(async (input: RequestInfo | URL) => {
      if (String(input) === '/api/team/auth/providers') return Response.json({ ok: true, providers: [] });
      reads++;
      if (reads < 3) throw new Error('offline');
      return Response.json({ ok: true, mode: 'live', authenticated: false });
    });
    vi.stubGlobal('fetch', fetch);
    const user = userEvent.setup();
    const { router } = renderApp('/workbench?scope=demo');
    const retry = await screen.findByRole('button', { name: '重新连接' });
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(screen.getByText('请在这里重新连接。如果登录已过期，登录后会回到原页面。')).toBeTruthy();
    expect(screen.queryByTestId('awr-brand')).toBeNull();
    await user.click(retry);
    await waitFor(() => expect(router.state.location.pathname).toBe('/login'));
    await screen.findByTestId('page-login');
    await waitFor(() => expect(fetch.mock.calls.map(([url]) => String(url))).toEqual([
      '/api/team/auth/session', '/api/team/auth/session', '/api/team/auth/session', '/api/team/auth/providers',
    ]));
    expect(new URLSearchParams(router.state.location.search).get('return_to')).toBe('/workbench?scope=demo');
  });

  it('redirects unauthenticated live visitors straight to standalone /login without AppShell or forbidden walls', async () => {
    const { calls } = liveAuthFetch({
      initialAuthenticated: false,
      providers: [
        { id: 'github', kind: 'github', display_name: 'GitHub', start_path: '/api/team/auth/sso/start?provider=github' },
      ],
    });
    const { router } = renderApp('/projects?scope=awr');

    expect(await screen.findByTestId('page-login')).toBeTruthy();
    expect(router.state.location.pathname).toBe('/login');
    expect(router.state.location.search).toBe('?return_to=%2Fprojects%3Fscope%3Dawr');

    // No empty AppShell sidebar, search bar, or forbidden panels are rendered.
    expect(screen.queryByTestId('awr-brand')).toBeNull();
    expect(screen.queryByTestId('state-forbidden')).toBeNull();
    expect(calls.some((c) => c.url.includes('/api/team/projects'))).toBe(false);

    // Prominent GitHub SSO button carries return_to cleanly.
    const githubLink = await screen.findByRole('link', { name: '使用 GitHub 登录' });
    expect(githubLink.getAttribute('href')).toBe(
      '/api/team/auth/sso/start?provider=github&return_to=%2Fprojects%3Fscope%3Dawr',
    );
    expect(findHumanLanguageViolations(document.body)).toEqual([]);
  });

  it('forwards /account?sso_error=... directly to standalone /login with localized error banner', async () => {
    liveAuthFetch({ initialAuthenticated: false, providers: [] });
    const { router } = renderApp('/account?sso_error=unmapped_account');

    expect(await screen.findByTestId('page-login')).toBeTruthy();
    expect(router.state.location.pathname).toBe('/login');
    expect(router.state.location.search).toBe('?sso_error=unmapped_account');
    expect(screen.getByTestId('login-sso-error').textContent).toContain('该账号尚未关联到团队成员');
    expect(findHumanLanguageViolations(document.body)).toEqual([]);
  });

  it('validates empty passphrase, toggles visibility, signs in, and returns to the requested route', async () => {
    liveAuthFetch({ initialAuthenticated: false, providers: [] });
    const user = userEvent.setup();
    const { router } = renderApp('/projects');

    expect(await screen.findByTestId('page-login')).toBeTruthy();
    const input = screen.getByLabelText('访问口令') as HTMLInputElement;
    expect(input.getAttribute('autocomplete')).toBe('current-password');
    expect(input.type).toBe('password');

    // Submitting empty passphrase shows accessible inline error without disabling submit.
    await user.click(screen.getByTestId('login-submit-button'));
    expect(await screen.findByTestId('login-form-error')).toBeTruthy();
    expect(document.activeElement).toBe(input);

    // Visibility toggle flips input type and aria-pressed.
    const toggle = screen.getByRole('button', { name: '显示访问口令' });
    expect(toggle.getAttribute('aria-pressed')).toBe('false');
    await user.click(toggle);
    expect(input.type).toBe('text');
    expect(screen.getByRole('button', { name: '隐藏访问口令' }).getAttribute('aria-pressed')).toBe('true');

    // Entering valid passphrase navigates directly back to /projects inside AppShell.
    await user.type(input, 'valid-team-token');
    await user.click(screen.getByTestId('login-submit-button'));

    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/projects');
      expect(screen.getByTestId('page-projects')).toBeTruthy();
    });
  });

  it('redirects live sign-out on /account back to standalone /login', async () => {
    liveAuthFetch({ initialAuthenticated: true, providers: [] });
    const user = userEvent.setup();
    const { router } = renderApp('/account?scope=demo');

    await screen.findByTestId('scope-switcher');
    await user.click(screen.getByRole('button', { name: '退出当前浏览器' }));

    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/login');
      expect(screen.getByTestId('page-login')).toBeTruthy();
    });
    expect(screen.queryByTestId('state-forbidden')).toBeNull();
  });

  it('keeps both zh-CN and en-US copy completely free of human-language violations', async () => {
    liveAuthFetch({
      initialAuthenticated: false,
      providers: [
        { id: 'github', kind: 'github', display_name: 'GitHub', start_path: '/api/team/auth/sso/start?provider=github' },
      ],
    });
    renderApp('/login');
    await screen.findByRole('link', { name: '使用 GitHub 登录' });
    expect(findHumanLanguageViolations(document.body)).toEqual([]);

    await act(async () => {
      await i18n.changeLanguage('en-US');
    });
    expect(await screen.findByRole('link', { name: 'Sign in with GitHub' })).toBeTruthy();
    expect(findHumanLanguageViolations(document.body)).toEqual([]);
  });

  it('distinguishes project-not-ready errors from invalid passphrases cleanly', async () => {
    liveAuthFetch({
      initialAuthenticated: false,
      providers: [],
      loginShouldFail: true,
      loginErrorCode: 'Unsupported',
    });
    const user = userEvent.setup();
    renderApp('/login');

    const input = await screen.findByLabelText('访问口令');
    await user.type(input, 'valid-team-token');
    await user.click(screen.getByTestId('login-submit-button'));

    const errNode = await screen.findByTestId('login-form-error');
    expect(errNode.textContent).toContain('尚未完成初始化');
    expect(errNode.textContent).not.toContain('访问口令无效');
    expect(findHumanLanguageViolations(document.body)).toEqual([]);
  });
});
