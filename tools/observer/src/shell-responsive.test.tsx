import { readFileSync } from 'node:fs';
import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import i18n from './i18n';
import { DEMO_OVERVIEW, DEMO_PROJECTS, mockViewport, renderApp, stubFetch } from './test-utils';

const shellStyles = document.createElement('style');
// jsdom never evaluates width media queries, so this sheet copy unwraps the compact
// breakpoint: every test below renders at or under 860px, where the block genuinely applies.
shellStyles.textContent = readFileSync('src/global.css', 'utf8')
  .replace(/@media \(max-width: 860px\)/g, '@media all');
document.head.append(shellStyles);

let narrowViewport: ReturnType<typeof mockViewport> | null = null;

function setupNarrow(path = '/workbench', width = 375) {
  stubFetch({ '/api/team/projects': DEMO_PROJECTS, '/api/team/overview': DEMO_OVERVIEW });
  narrowViewport = mockViewport(width);
  return renderApp(path);
}

afterEach(async () => {
  await i18n.changeLanguage('zh-CN');
  narrowViewport?.restore();
  narrowViewport = null;
});

describe('responsive navigation at 860px', () => {
  it('keeps both destinations visible without opening a selector or drawer', async () => {
    setupNarrow();
    const nav = await screen.findByTestId('mobile-navigation');
    expect(Array.from(nav.querySelectorAll('a')).map((a) => a.textContent)).toEqual(['我的工作', '项目']);
    expect(document.querySelector('.ant-layout-sider')).toBeNull();
    expect(document.querySelector('.ant-layout-sider-zero-width-trigger')).toBeNull();
    expect(document.querySelector('.ant-drawer')).toBeNull();
    const theme = screen.getByTestId('mobile-theme-toggle');
    const themeStyle = getComputedStyle(theme);
    expect(themeStyle.width).toBe('max(44px, var(--craft-shell-mobile-theme-button-size))');
    expect(themeStyle.height).toBe('max(44px, var(--craft-shell-mobile-theme-button-size))');
    expect(theme.style.width).toBe('');
    expect(theme.style.height).toBe('');
    expect(screen.getByTestId('avatar-menu-trigger')).toBeTruthy();
    const mobileBrand = screen.getByTestId('mobile-navigation').querySelector('.shell-brand-mobile');
    expect(mobileBrand?.querySelector('[data-testid="brand-mark-color"]')?.getAttribute('src'))
      .toBe('/awr-logo-color-72.png');
    expect(mobileBrand?.querySelector('[data-testid="brand-mark-white"]')?.getAttribute('src'))
      .toBe('/awr-logo-white-72.png');
  });

  it('opens all projects in one tap, without carrying a previous task filter', async () => {
    const user = userEvent.setup();
    const { router } = setupNarrow('/workbench?scope=demo');
    const nav = await screen.findByTestId('mobile-navigation');
    await user.click(nav.querySelector('a[href="/projects"]')!);
    expect(router.state.location.pathname).toBe('/projects');
    expect(router.state.location.search).toBe('');
    expect(nav.querySelector('[aria-current="page"]')?.textContent).toBe('项目');
  });

  it('maps the earlier lesson link to projects', async () => {
    setupNarrow('/lessons');
    const nav = await screen.findByTestId('mobile-navigation');
    expect(nav.querySelector('[aria-current="page"]')?.textContent).toBe('项目');
  });

  it('keeps the desktop shell at 861px', async () => {
    stubFetch({ '/api/team/projects': DEMO_PROJECTS, '/api/team/overview': DEMO_OVERVIEW });
    narrowViewport = mockViewport(861);
    renderApp('/workbench');
    await screen.findByTestId('awr-brand');
    expect(screen.queryByTestId('mobile-navigation')).toBeNull();
    expect(document.querySelector('.ant-layout-sider')).not.toBeNull();
  });

  it('uses the compact links at exactly 860px', async () => {
    setupNarrow('/workbench', 860);
    expect(await screen.findByTestId('mobile-navigation')).toBeTruthy();
    expect(document.querySelector('.ant-layout-sider')).toBeNull();
  });

  it('switches between the compact links and sider on resize without creating a drawer', async () => {
    setupNarrow('/workbench', 860);
    await screen.findByTestId('mobile-navigation');
    const viewport = narrowViewport;
    expect(viewport).not.toBeNull();

    await act(async () => viewport?.setWidth(861));
    await waitFor(() => {
      expect(document.querySelector('.ant-layout-sider')).not.toBeNull();
      expect(screen.queryByTestId('mobile-navigation')).toBeNull();
    });
    await act(async () => viewport?.setWidth(860));
    await screen.findByTestId('mobile-navigation');
    expect(document.querySelector('.ant-drawer')).toBeNull();
  });

  it('opens real account and Agent connection destinations from the mobile avatar menu', async () => {
    const user = userEvent.setup();
    const { router } = setupNarrow('/workbench?scope=demo');
    await user.click(await screen.findByTestId('avatar-menu-trigger'));
    const account = await screen.findByRole('link', { name: '账户与连接' });
    expect(account.getAttribute('href')).toBe('/account?scope=demo');
    expect(screen.getAllByRole('link', { name: '连接我的 Agent' })
      .some((link) => link.getAttribute('href') === '/agent-connect?scope=demo')).toBe(true);
    await user.click(account);
    await waitFor(() => expect(router.state.location.pathname).toBe('/account'));
    expect(router.state.location.search).toBe('?scope=demo');
  });

  it('changes language from the mobile avatar menu', async () => {
    const user = userEvent.setup();
    setupNarrow();
    await user.click(await screen.findByTestId('avatar-menu-trigger'));
    await user.click(await screen.findByText('English'));
    await waitFor(() => expect(i18n.language).toBe('en-US'));
    expect(await screen.findByRole('link', { name: 'My work' })).toBeTruthy();
  });

  it('wraps the top bar and removes fixed-width shell content on narrow screens', async () => {
    setupNarrow();
    await screen.findByTestId('mobile-navigation');
    const header = document.querySelector<HTMLElement>('.shell-header');
    const content = document.querySelector<HTMLElement>('.shell-content');
    const mobile = screen.getByTestId('mobile-navigation');
    const headerStyle = header ? getComputedStyle(header) : null;
    const contentStyle = content ? getComputedStyle(content) : null;
    const mobileStyle = getComputedStyle(mobile);
    expect(headerStyle?.flexWrap).toBe('wrap');
    expect(headerStyle?.height).toBe('auto');
    expect(headerStyle?.minHeight).toBe('0px');
    // jsdom cannot re-serialize var()-bearing shorthands, so the compact numbers are
    // asserted as the literals the prototype's own media block declares (8/16/8/48).
    expect(headerStyle?.padding).toBe('8px 16px');
    expect(headerStyle?.gap).toBe('8px');
    expect(header?.style.padding).toBe('');
    expect(header?.style.gap).toBe('');
    expect(contentStyle?.padding).toBe('0px 16px 48px');
    expect(content?.style.padding).toBe('');
    expect(mobileStyle.minWidth).toBe('0px');
    expect(mobileStyle.padding).toBe('12px 16px');
    expect(mobile.style.padding).toBe('');
    expect(getComputedStyle(document.documentElement).overflowX).not.toBe('scroll');
  });
});
