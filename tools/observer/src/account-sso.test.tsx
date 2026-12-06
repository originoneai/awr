import { act, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { defaultVisibleText, findForbiddenVisibleText } from './lib/human-language-guard';
import i18n from './i18n';
import { DEMO_OVERVIEW, DEMO_PROJECTS, renderApp } from './test-utils';

function stubSsoFetch({
  source,
  providers = [],
  unauthenticated = false,
}: {
  source: 'live' | 'demo';
  providers?: Array<{ id: string; kind: 'oidc' | 'github'; display_name: string; start_path: string }>;
  unauthenticated?: boolean;
}) {
  const calls: string[] = [];
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      calls.push(url);
      if (url.includes('/api/team/shell')) {
        return new Response(
          JSON.stringify({ ok: true, source, perspective: null, organizationName: null, displayTimeZone: null }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      }
      if (url.includes('/api/team/auth/providers')) {
        return new Response(JSON.stringify({ ok: true, providers }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }
      if (unauthenticated) {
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
  await i18n.changeLanguage('zh-CN');
});

describe('AccountPage human SSO entry', () => {
  it('renders provider buttons inside the existing 2-card layout in live mode with human wording', async () => {
    stubSsoFetch({
      source: 'live',
      providers: [
        { id: 'github', kind: 'github', display_name: 'GitHub', start_path: '/api/team/auth/sso/start?provider=github' },
        { id: 'okta', kind: 'oidc', display_name: 'Okta', start_path: '/api/team/auth/sso/start?provider=okta' },
      ],
    });
    renderApp('/account?scope=demo');

    const githubLink = await screen.findByRole('link', { name: '使用 GitHub 登录' });
    const oktaLink = await screen.findByRole('link', { name: '使用 Okta 登录' });
    expect(githubLink.getAttribute('href')).toBe(
      '/api/team/auth/sso/start?provider=github&return_to=%2Fworkbench%3Fscope%3Ddemo',
    );
    expect(oktaLink.getAttribute('href')).toBe(
      '/api/team/auth/sso/start?provider=okta&return_to=%2Fworkbench%3Fscope%3Ddemo',
    );
    expect(screen.getByText('或使用访问口令登录')).toBeTruthy();

    // Preserves the restrained 2-card layout and human-only wording.
    expect(document.querySelectorAll('[data-testid="page-account"] .ant-card').length).toBe(2);
    expect(findForbiddenVisibleText(defaultVisibleText(document.body))).toEqual([]);
    expect(document.body.textContent).not.toContain('OAuth');
    expect(document.body.textContent).not.toContain('OIDC');
    expect(document.body.textContent).not.toContain('client_id');
  });

  it('stays silent when no providers are configured (demo mode)', async () => {
    stubSsoFetch({ source: 'demo', providers: [] });
    renderApp('/account?scope=demo');
    await screen.findByRole('button', { name: '登录' });
    expect(screen.queryByTestId('account-sso-providers')).toBeNull();
  });

  it('still renders SSO provider buttons when unauthenticated (session revoked on 401)', async () => {
    stubSsoFetch({
      source: 'live',
      unauthenticated: true,
      providers: [
        { id: 'github', kind: 'github', display_name: 'GitHub', start_path: '/api/team/auth/sso/start?provider=github' },
      ],
    });
    renderApp('/account?sso_error=unmapped_account');
    const githubLink = await screen.findByRole('link', { name: '使用 GitHub 登录' });
    expect(githubLink.getAttribute('href')).toBe(
      '/api/team/auth/sso/start?provider=github&return_to=%2Fworkbench',
    );
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    expect(screen.getByTestId('account-sso-error').textContent).toContain('该账号尚未关联到团队成员');
  });

  it('shows localized human-readable error alerts for sso_error query params in zh-CN and en-US', async () => {
    stubSsoFetch({
      source: 'live',
      providers: [
        { id: 'github', kind: 'github', display_name: 'GitHub', start_path: '/api/team/auth/sso/start?provider=github' },
      ],
    });
    renderApp('/account?sso_error=unmapped_account');
    const alertZh = await screen.findByTestId('account-sso-error');
    expect(alertZh.textContent).toContain('该账号尚未关联到团队成员，请联系管理员');
    expect(alertZh.textContent).not.toContain('unmapped_account');
    expect(findForbiddenVisibleText(defaultVisibleText(document.body))).toEqual([]);

    await act(async () => {
      await i18n.changeLanguage('en-US');
    });
    await waitFor(() => {
      expect(screen.getByTestId('account-sso-error').textContent).toContain(
        'This account is not linked to a team member yet',
      );
    });
    expect(await screen.findByRole('link', { name: 'Sign in with GitHub' })).toBeTruthy();
    expect(findForbiddenVisibleText(defaultVisibleText(document.body))).toEqual([]);
  });
});
