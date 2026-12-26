import { spawn, type ChildProcess } from 'node:child_process';
import { expect, test, type Locator } from '@playwright/test';

// Keep the shared shell measurements in both palettes. The two permanent links are
// independent of the selected project's administrative permissions.
const root = process.cwd();
let server: ChildProcess | undefined;
let baseUrl = '';
let canonicalServer: ChildProcess | undefined;
let canonicalBaseUrl = '';

const THEME = {
  light: {
    page: [243, 245, 249],
    hairline: 'rgba(17, 24, 39, 0.08)',
    hairlineStrong: 'rgba(17, 24, 39, 0.16)',
    muted: 'rgb(107, 116, 135)',
    secondary: 'rgb(75, 85, 101)',
    raised: 'rgb(236, 239, 244)',
    accent: 'rgb(29, 78, 216)',
  },
  dark: {
    page: [11, 13, 20],
    hairline: 'rgba(238, 240, 245, 0.08)',
    hairlineStrong: 'rgba(238, 240, 245, 0.16)',
    muted: 'rgb(122, 130, 150)',
    secondary: 'rgb(163, 169, 184)',
    raised: 'rgb(26, 30, 40)',
    accent: 'rgb(138, 176, 255)',
  },
} as const;

async function startDemo(variant: 'full' | 'canonical') {
  const child = spawn(process.execPath, ['server.js', '--demo', '--demo-variant', variant, '--port', '0'], {
    cwd: root,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let output = '';
  const url = await new Promise<string>((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error(`Observer did not start: ${output}`)), 10_000);
    child.stdout?.on('data', (chunk) => {
      output += String(chunk);
      const match = output.match(/URL\s+(http:\/\/127\.0\.0\.1:\d+)/);
      if (match) {
        clearTimeout(timeout);
        resolve(match[1]);
      }
    });
    child.stderr?.on('data', (chunk) => { output += String(chunk); });
    child.once('exit', (code) => {
      clearTimeout(timeout);
      reject(new Error(`Observer exited (${code}): ${output}`));
    });
  });
  return { server: child, url };
}

test.beforeAll(async () => {
  const full = await startDemo('full');
  server = full.server;
  baseUrl = full.url;
  // The canonical organization has enough data for a department view and its chains.
  const canonical = await startDemo('canonical');
  canonicalServer = canonical.server;
  canonicalBaseUrl = canonical.url;
});

test.afterAll(async () => {
  for (const child of [server, canonicalServer]) {
    if (!child || child.killed) continue;
    const stopped = new Promise((resolve) => child.once('exit', resolve));
    child.kill('SIGTERM');
    await stopped;
  }
});

test.beforeEach(async ({ page }, testInfo) => {
  const mode = testInfo.project.name === 'desktop-dark' ? 'dark' : 'light';
  await page.addInitScript((themeMode) => {
    window.localStorage.setItem('awr-observer-theme', themeMode);
    window.localStorage.setItem('i18nextLng', 'zh-CN');
  }, mode);
});

test('the desktop shell separates the two main links from authorized audit access', async ({ page }, testInfo) => {
  const mode = testInfo.project.name === 'desktop-dark' ? 'dark' : 'light';
  const palette = THEME[mode];
  await page.goto(`${baseUrl}/activity?scope=P-001&kind=development`);
  await expect(page.getByTestId('page-activity')).toBeVisible();
  await expect(page.getByTestId('avatar-menu-trigger')).toHaveAccessibleName('林悦：账户与语言');
  await page.evaluate(() => document.fonts.ready);

  const primary = page.getByRole('navigation', { name: '页面', exact: true });
  await expect(primary.getByRole('link')).toHaveText(['我的工作', '项目']);
  await expect(primary.getByRole('link', { name: '我的工作' })).toHaveAttribute('href', '/workbench');
  await expect(primary.getByRole('link', { name: '项目' })).toHaveAttribute('href', '/projects');
  const management = page.getByRole('navigation', { name: '管理', exact: true });
  await expect(management.getByRole('link')).toHaveText(['活动与审计']);
  await expect(management.getByRole('link')).toHaveAttribute('href', '/activity?scope=P-001');
  await expect(management.getByRole('link')).toHaveAttribute('aria-current', 'page');
  await expect(management.getByRole('menuitem')).toHaveCSS('color', palette.accent);
  await expect(page.getByRole('banner').getByRole('button')).toHaveCount(3);
  await expect(page.getByTestId('scope-switcher')).toHaveText('订单协作平台');
  await expect(page.getByRole('button', { name: '搜索' })).toHaveAttribute('aria-keyshortcuts', 'Meta+K Control+K');

  const metrics = await page.evaluate(() => {
    const box = (el: Element | null | undefined) => {
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.left * 100) / 100, y: Math.round(r.top * 100) / 100, w: Math.round(r.width * 100) / 100, h: Math.round(r.height * 100) / 100 };
    };
    const style = (el: Element | null | undefined) => (el ? getComputedStyle(el) : null);
    const q = (selector: string) => document.querySelector(selector);
    const search = q('.shell-header .shell-search');
    const searchIcon = search?.querySelector('span.ant-btn-icon svg') ?? search?.querySelector('svg');
    const searchChildren = search ? [...search.children].filter((n) => n.tagName !== 'STYLE') : [];
    const navItem = (group: number, item: number) => q(`.shell-sider nav:nth-of-type(${group}) li.ant-menu-item:nth-child(${item})`);
    return {
      sider: box(q('.shell-sider')),
      siderPadding: style(q('.shell-sider'))?.padding,
      brand: box(q('.shell-brand')),
      brandMarginBottom: style(q('.shell-brand'))?.marginBottom,
      wordmark: box(q('[data-testid="brand-wordmark"]')),
      wordmarkFont: (() => { const s = style(q('[data-testid="brand-wordmark"]')); return s && { size: s.fontSize, weight: s.fontWeight, lineHeight: s.lineHeight }; })(),
      nav1: box(q('.shell-sider nav:nth-of-type(1) ul.ant-menu')),
      nav1Item1: box(navItem(1, 1)),
      nav1Item1Icon: box(navItem(1, 1)?.querySelector('svg')),
      nav1Item1Label: box(navItem(1, 1)?.querySelector('.ant-menu-title-content a span')),
      nav1Item1LabelStyle: (() => { const s = style(navItem(1, 1)?.querySelector('.ant-menu-title-content a span')); return s && { lineHeight: s.lineHeight, textAlign: s.textAlign }; })(),
      projects: box(navItem(1, 2)),
      projectsIcon: box(navItem(1, 2)?.querySelector('svg')),
      projectsLabel: box(navItem(1, 2)?.querySelector('.ant-menu-title-content a span')),
      nav2: box(q('.shell-sider nav:nth-of-type(2) ul.ant-menu')),
      audit: box(navItem(2, 1)),
      auditIcon: box(navItem(2, 1)?.querySelector('svg')),
      auditLabel: box(navItem(2, 1)?.querySelector('.ant-menu-title-content a span')),
      navIconPaths: [1, 2].flatMap((group) => [...document.querySelectorAll(`.shell-sider nav:nth-of-type(${group}) li.ant-menu-item svg`)].map((svg) => [...svg.children].map((n) => n.tagName === 'circle' ? `circle:${n.getAttribute('cx')},${n.getAttribute('cy')},${n.getAttribute('r')}` : n.getAttribute('d')).join(' | '))),
      themeButton: box(q('.shell-theme button')),
      themeIcon: box(q('.shell-theme button svg')),
      themeLabel: box(q('.shell-theme-label')),
      themeStyle: (() => { const s = style(q('.shell-theme button')); return s && { gap: s.columnGap, padding: s.padding, border: s.borderTopWidth, lineHeight: s.lineHeight, whiteSpace: s.whiteSpace, textAlign: s.textAlign }; })(),
      demoNote: box(q('.shell-demo-note')),
      demoNoteStyle: (() => { const s = style(q('.shell-demo-note')); return s && { size: s.fontSize, lineHeight: s.lineHeight, color: s.color, margin: s.margin }; })(),
      tog: box(q('.shell-header .shell-data-source')),
      topbar: box(q('.shell-header')),
      topbarStyle: (() => { const s = style(q('.shell-header')); return s && { padding: s.padding, backgroundColor: s.backgroundColor, backdropFilter: s.backdropFilter, borderBottom: s.borderBottomColor }; })(),
      crumbBuildingIcon: box(q('.shell-header nav.ant-breadcrumb svg:first-of-type')),
      crumbSeparator: box(q('.shell-header nav.ant-breadcrumb li.ant-breadcrumb-separator svg')),
      crumbCurrent: box(q('.shell-header nav.ant-breadcrumb li:last-child .ant-breadcrumb-link span')),
      crumbCurrentLineHeight: style(q('.shell-header nav.ant-breadcrumb li:last-child .ant-breadcrumb-link span'))?.lineHeight,
      search: box(search),
      searchStyle: (() => { const s = style(search); return s && { padding: s.padding, borderTopColor: s.borderTopColor, boxShadow: s.boxShadow, color: s.color, fontSize: s.fontSize, textAlign: s.textAlign, whiteSpace: s.whiteSpace, marginLeft: s.marginLeft }; })(),
      searchIcon: box(searchIcon),
      searchLabel: box(searchChildren[1]),
      searchLabelStyle: (() => { const s = style(searchChildren[1]); return s && { fontSize: s.fontSize, lineHeight: s.lineHeight, color: s.color, whiteSpace: s.whiteSpace }; })(),
      searchShortcut: box(searchChildren[2]),
      searchShortcutStyle: (() => { const s = style(searchChildren[2]); return s && { height: s.height, color: s.color, borderColor: s.borderTopColor }; })(),
      account: box(q('[data-testid="avatar-menu-trigger"]')),
      avatar: box(q('[data-testid="current-member-avatar"]')),
      avatarStyle: (() => { const s = style(q('[data-testid="current-member-avatar"]')); return s && { backgroundColor: s.backgroundColor, color: s.color, borderRadius: s.borderTopLeftRadius }; })(),
      avatarString: (() => { const s = style(q('[data-testid="current-member-avatar"] .ant-avatar-string')); return s && { fontSize: s.fontSize, fontWeight: s.fontWeight, lineHeight: s.lineHeight, whiteSpace: s.whiteSpace, textAlign: s.textAlign }; })(),
      content: box(q('.shell-content')),
      contentStyle: (() => { const s = style(q('.shell-content')); return s && { padding: s.padding, maxWidth: s.maxWidth }; })(),
      pageTitle: box(q('.obs-page-title')),
      pageTitleStyle: (() => { const s = style(q('.obs-page-title')); return s && { fontSize: s.fontSize, lineHeight: s.lineHeight, fontWeight: s.fontWeight }; })(),
      mutedVar: getComputedStyle(document.documentElement).getPropertyValue('--craft-color-muted').trim(),
      htmlSmoothing: getComputedStyle(document.documentElement).getPropertyValue('-webkit-font-smoothing'),
      bodySmoothing: getComputedStyle(document.body).getPropertyValue('-webkit-font-smoothing'),
      bodyFont: (() => { const s = getComputedStyle(document.body); return { family: s.fontFamily, size: s.fontSize, lineHeight: s.lineHeight, weight: s.fontWeight }; })(),
      shortcutFamily: style(searchChildren[2])?.fontFamily,
    };
  });

  // --- Sidebar (prototype .app grid 232px; .side padding 16px 12px) ---
  expect(metrics.sider).toMatchObject({ x: 0, y: 0, w: 232, h: 900 });
  expect(metrics.siderPadding).toBe('16px 12px');

  // --- Brand row (prototype .brand: height 32, padding 0 12px, margin-bottom 20px) ---
  expect(metrics.brand).toMatchObject({ x: 12, y: 16, w: 207, h: 32 });
  expect(metrics.brandMarginBottom).toBe('20px');
  // The owner's 24px mark and 10px gap put the wordmark at x=58.
  expect(metrics.wordmark).toMatchObject({ x: 58, y: 22, h: 20 });
  expect(metrics.wordmarkFont).toEqual({ size: '17px', weight: '600', lineHeight: '20px' });

  // --- Navigation (prototype .nav: grid gap 2; buttons 36px tall, icon 16px, gap 10px) ---
  expect(metrics.nav1).toMatchObject({ x: 12, y: 68, w: 207, h: 74 });
  expect(metrics.nav1Item1).toMatchObject({ x: 12, y: 68, w: 207, h: 36 });
  expect(metrics.nav1Item1Icon).toMatchObject({ x: 24, y: 78, w: 16, h: 16 });
  expect(metrics.nav1Item1Label).toMatchObject({ x: 50, y: 76, h: 20 });
  expect(metrics.nav1Item1LabelStyle).toEqual({ lineHeight: '20px', textAlign: 'left' });
  expect(metrics.projects).toEqual({ x: 12, y: 106, w: 207, h: 36 });
  expect(metrics.projectsIcon).toEqual({ x: 24, y: 116, w: 16, h: 16 });
  expect(metrics.projectsLabel).toMatchObject({ x: 50, y: 114, h: 20 });
  // Only project audit is granted here. Its group follows the 24/16/8 label row.
  expect(metrics.nav2).toEqual({ x: 12, y: 190, w: 207, h: 36 });
  expect(metrics.audit).toEqual(metrics.nav2);
  expect(metrics.auditIcon).toEqual({ x: 24, y: 200, w: 16, h: 16 });
  expect(metrics.auditLabel).toMatchObject({ x: 50, y: 198, h: 20 });
  expect(metrics.navIconPaths).toEqual([
    'M3 10.5 12 3l9 7.5 | M5 9.5V20a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1V9.5',
    'M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z',
    'M22 12h-4l-3 9L9 3l-3 9H2',
  ]);

  // --- Theme button (prototype .side-foot button: full row, 36px, icon x 24, label x 50) ---
  // The prototype's own button sits at y 792 because its demo-only side note wraps three
  // lines; the product's one-line demo note (示例数据，全部是合成的) keeps the identical
  // bottom stack at 900 - 16 padding - 16 note - 8 note margin - 36 button.
  expect(metrics.themeButton).toMatchObject({ x: 12, w: 207, h: 36 });
  // The exact y carries a hair of subpixel rounding; the stack is pinned within half a pixel.
  expect(metrics.themeButton!.y).toBeGreaterThan(823.5);
  expect(metrics.themeButton!.y).toBeLessThan(824.5);
  expect(metrics.themeIcon).toMatchObject({ x: 24, w: 16, h: 16 });
  expect(metrics.themeLabel?.x).toBe(50);
  expect(metrics.themeStyle).toMatchObject({ gap: '10px', padding: '0px 12px', border: '0px', lineHeight: '20px', whiteSpace: 'normal', textAlign: 'left' });

  // --- Demo note (prototype .side-foot .side-note: weak 12px/16px at the sider's text inset) ---
  // The paragraph spans the sider's text column; one line of the product wording is 16px tall
  // (a wrap would double it), which is what keeps the theme row at y 824 above.
  expect(metrics.demoNote).toMatchObject({ x: 24, w: 183, h: 16 });
  expect(metrics.demoNote!.y).toBeGreaterThan(867.5);
  expect(metrics.demoNote!.y).toBeLessThan(868.5);
  expect(metrics.demoNoteStyle).toEqual({ size: '12px', lineHeight: '16px', color: palette.muted, margin: '8px 12px 0px' });

  // --- Data source control removed from header ---
  expect(metrics.tog).toBeNull();

  // --- Topbar (prototype .top: height 56, padding 0 32px, page tone at 88% + 8px blur) ---
  expect(metrics.topbar).toMatchObject({ x: 232, y: 0, w: 1208, h: 56 });
  expect(metrics.topbarStyle?.padding).toBe('0px 32px');
  expect(metrics.topbarStyle?.backdropFilter).toBe('blur(8px)');
  expect(metrics.topbarStyle?.borderBottom).toBe(palette.hairline);
  const topMatch = /color\(srgb ([\d.]+) ([\d.]+) ([\d.]+) \/ ([\d.]+)\)/.exec(metrics.topbarStyle?.backgroundColor ?? '');
  expect(topMatch, `topbar background: ${metrics.topbarStyle?.backgroundColor}`).not.toBeNull();
  expect(Number(topMatch![4])).toBeCloseTo(0.88, 2);
  for (const [index, channel] of palette.page.entries()) {
    expect(Number(topMatch![index + 1]) * 255).toBeCloseTo(channel, 0);
  }

  // --- Breadcrumb (prototype .crumb 13px/20px; building icon 16; chevron 14 via icon('chev', 14)) ---
  expect(metrics.crumbBuildingIcon).toMatchObject({ x: 264, w: 16, h: 16 });
  expect(metrics.crumbSeparator).toMatchObject({ w: 14, h: 14, y: 20.5 });
  expect(metrics.crumbCurrentLineHeight).toBe('20px');
  // The current-page and separator x depend on the scope wording width (data-driven).

  // --- Search (prototype button.search: 200x32, padding 0 8px 0 12px, gap 8, hairline, no shadow) ---
  expect(metrics.search).toMatchObject({ x: 1164, w: 200, h: 32, y: 11.5 });
  expect(metrics.searchStyle).toMatchObject({
    padding: '0px 8px 0px 12px',
    borderTopColor: palette.hairline,
    boxShadow: 'none',
    color: palette.muted,
    fontSize: '13px',
    textAlign: 'left',
    whiteSpace: 'normal',
  });
  expect(metrics.searchLabelStyle).toEqual({ fontSize: '13px', lineHeight: '20px', color: palette.muted, whiteSpace: 'normal' });
  expect(metrics.searchIcon).toMatchObject({ y: 19.5, w: 16, h: 16 });
  // 8px from icon right edge to label, and label to shortcut (prototype .search gap 8px).
  expect(metrics.searchLabel!.x - (metrics.searchIcon!.x + metrics.searchIcon!.w)).toBe(8);
  expect(metrics.searchShortcut!.x - (metrics.searchLabel!.x + metrics.searchLabel!.w)).toBeCloseTo(8, 1);
  expect(metrics.searchShortcutStyle).toMatchObject({ height: '20px', color: palette.muted, borderColor: palette.hairlineStrong });
  // Prototype --mono, verbatim (including Menlo) for the shortcut key cap. Chrome's
  // computed serialization drops the quotes around the unambiguous SFMono-Regular.
  expect(metrics.shortcutFamily).toBe('ui-monospace, SFMono-Regular, "Cascadia Mono", "Roboto Mono", Menlo, monospace');

  // --- Body type (prototype body: 400 14px/20px var(--font), antialiased) ---
  expect(metrics.htmlSmoothing).toBe('antialiased');
  expect(metrics.bodySmoothing).toBe('antialiased');
  // Chrome serializes the bare BlinkMacSystemFont as "system-ui" on macOS and keeps it verbatim on
  // Linux; the page and the prototype compute identically either way, so compare the prototype's own
  // declared stack after undoing that renaming.
  expect({ ...metrics.bodyFont, family: metrics.bodyFont.family.replace('"system-ui"', 'BlinkMacSystemFont') }).toEqual({
    family: '-apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Noto Sans SC", "Microsoft YaHei", sans-serif',
    size: '14px',
    lineHeight: '20px',
    weight: '400',
  });

  // Search and account are adjacent, with no duplicate access to pending decisions.
  expect(metrics.account).toEqual(metrics.avatar);
  expect(metrics.account!.x - metrics.search!.x - metrics.search!.w).toBe(16);

  // --- Avatar (prototype .av: 28px circle, raised fill, ink-2 12px/500 initial) ---
  expect(metrics.avatar).toMatchObject({ x: 1380, y: 13.5, w: 28, h: 28 });
  expect(metrics.avatarStyle).toMatchObject({ backgroundColor: palette.raised, color: palette.secondary, borderRadius: '50%' });
  expect(metrics.avatarString).toEqual({ fontSize: '12px', fontWeight: '500', lineHeight: '20px', whiteSpace: 'normal', textAlign: 'start' });

  // --- Content wrapper (prototype .wrap: padding 0 32px 64px, max-width 1480px) ---
  expect(metrics.content).toMatchObject({ x: 232, y: 56, w: 1208 });
  expect(metrics.contentStyle).toEqual({ padding: '0px 32px 64px', maxWidth: '1480px' });

  // --- Page title (prototype .head padding-top 24 + h1 22px/28px) ---
  expect(metrics.pageTitle).toMatchObject({ x: 264, y: 80, h: 28 });
  expect(metrics.pageTitleStyle).toEqual({ fontSize: '22px', lineHeight: '28px', fontWeight: '500' });

  // --- Weak ink token restored to the prototype --ink-3 ---
  expect(metrics.mutedVar).toBe(mode === 'light' ? '#6B7487' : '#7A8296');
});

test('the compact shell fits direct links, account and theme at 390x844', async ({ page }, testInfo) => {
  const mode = testInfo.project.name === 'desktop-dark' ? 'dark' : 'light';
  const palette = THEME[mode];
  const ink = mode === 'light' ? 'rgb(17, 24, 39)' : 'rgb(238, 240, 245)';
  const side = mode === 'light' ? 'rgb(255, 255, 255)' : 'rgb(7, 8, 13)';
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`${baseUrl}/activity?scope=P-001&kind=development`);
  await expect(page.getByTestId('page-activity')).toBeVisible();
  await expect(page.getByTestId('avatar-menu-trigger')).toHaveAccessibleName('林悦：账户与语言');
  await page.evaluate(() => document.fonts.ready);

  const metrics = await page.evaluate(() => {
    const q = (selector: string) => document.querySelector(selector);
    const box = (el: Element | null | undefined) => {
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.left * 100) / 100, y: Math.round(r.top * 100) / 100, w: Math.round(r.width * 100) / 100, h: Math.round(r.height * 100) / 100 };
    };
    const style = (el: Element | null | undefined) => (el ? getComputedStyle(el) : null);
    const navigation = q('[data-testid="mobile-navigation"]');
    const brand = q('.shell-brand-mobile');
    const mark = [...document.querySelectorAll('.shell-brand-mobile .shell-brand-mark')].find((el) => el.getBoundingClientRect().width > 0) ?? null;
    const wordmark = q('.shell-brand-wordmark');
    const links = q('.shell-mobile-links');
    const account = q('[data-testid="avatar-menu-trigger"]');
    const scope = q('[data-testid="scope-switcher"]');
    const theme = q('[data-testid="mobile-theme-toggle"]');
    const header = q('.shell-header');
    const content = q('.shell-content');
    const pageHeader = q('.obs-page-header');
    const title = q('.obs-page-title');
    return {
      navigation: box(navigation),
      navigationStyle: (() => { const s = style(navigation); return s && { padding: s.padding, lineHeight: s.lineHeight, background: s.backgroundColor, border: s.borderBottomColor, position: s.position }; })(),
      brand: box(brand),
      brandStyle: (() => { const s = style(brand); return s && { padding: s.padding, margin: s.margin, gap: s.columnGap, lineHeight: s.lineHeight }; })(),
      mark: box(mark),
      wordmark: box(wordmark),
      wordmarkStyle: (() => { const s = style(wordmark); return s && { size: s.fontSize, lineHeight: s.lineHeight, weight: s.fontWeight, color: s.color }; })(),
      links: box(links),
      linkBoxes: [...document.querySelectorAll('.shell-mobile-links a')].map(box),
      linkStyles: [...document.querySelectorAll('.shell-mobile-links a')].map((link) => {
        const s = getComputedStyle(link);
        return { padding: s.padding, size: s.fontSize, lineHeight: s.lineHeight, color: s.color, border: s.borderBottomWidth };
      }),
      account: box(account),
      avatar: box(q('[data-testid="current-member-avatar"]')),
      scope: box(scope),
      demoNote: box(q('.shell-demo-note')),
      theme: box(theme),
      themeStyle: (() => { const s = style(theme); return s && { padding: s.padding, gap: s.columnGap, borderWidth: s.borderTopWidth, lineHeight: s.lineHeight, whiteSpace: s.whiteSpace, textAlign: s.textAlign, color: s.color, background: s.backgroundColor }; })(),
      themeIcon: box(theme?.querySelector('svg')),
      themeIconColor: style(theme?.querySelector('svg'))?.color,
      header: box(header),
      headerStyle: (() => { const s = style(header); return s && { padding: s.padding, gap: s.columnGap, size: s.fontSize, lineHeight: s.lineHeight, color: s.color, textAlign: s.textAlign, position: s.position, border: s.borderBottomColor, background: s.backgroundColor, backdrop: s.backdropFilter }; })(),
      scopeStyle: (() => { const s = style(q('.shell-header .shell-scope')); return s && { size: s.fontSize, lineHeight: s.lineHeight, color: s.color, textAlign: s.textAlign }; })(),
      buildingIcon: box(q('.shell-header nav.ant-breadcrumb svg:first-of-type')),
      currentCrumb: box(q('.shell-header nav.ant-breadcrumb li:last-child .ant-breadcrumb-link span')),
      currentCrumbStyle: (() => { const s = style(q('.shell-header nav.ant-breadcrumb li:last-child .ant-breadcrumb-link span')); return s && { size: s.fontSize, lineHeight: s.lineHeight, weight: s.fontWeight, color: s.color }; })(),
      separator: box(q('.shell-header nav.ant-breadcrumb li.ant-breadcrumb-separator svg')),
      content: box(content),
      contentStyle: (() => { const s = style(content); return s && { padding: s.padding, maxWidth: s.maxWidth }; })(),
      pageHeader: box(pageHeader),
      pageHeaderPadding: style(pageHeader)?.padding,
      title: box(title),
    };
  });

  // One row of 44px targets, 12px padding on each side and a 1px separator.
  expect(metrics.navigation).toEqual({ x: 0, y: 0, w: 390, h: 69 });
  expect(metrics.navigationStyle).toEqual({ padding: '12px 16px', lineHeight: '20px', background: side, border: palette.hairline, position: 'static' });
  expect(metrics.brand).toEqual({ x: 16, y: 18, w: 22, h: 32 });
  expect(metrics.brandStyle).toEqual({ padding: '0px', margin: '0px', gap: '10px', lineHeight: '20px' });
  expect(metrics.mark).toEqual({ x: 16, y: 23, w: 22, h: 22 });
  expect(metrics.wordmark).toEqual({ x: 0, y: 0, w: 0, h: 0 });
  expect(metrics.wordmarkStyle).toEqual({ size: '17px', lineHeight: '20px', weight: '600', color: ink });

  expect(metrics.links).toEqual({ x: 46, y: 12, w: 224, h: 44 });
  expect(metrics.linkBoxes).toEqual([
    { x: 100, y: 12, w: 64, h: 44 },
    { x: 172, y: 12, w: 44, h: 44 },
  ]);
  expect(metrics.linkStyles).toEqual(Array(2).fill({
    padding: '0px 4px', size: '14px', lineHeight: '20px', color: palette.secondary, border: '2px',
  }));
  expect(metrics.account).toEqual({ x: 278, y: 12, w: 44, h: 44 });
  expect(metrics.avatar).toEqual({ x: 286, y: 20, w: 28, h: 28 });
  expect(metrics.theme).toEqual({ x: 330, y: 12, w: 44, h: 44 });
  expect(metrics.themeStyle).toEqual({ padding: '0px', gap: '10px', borderWidth: '0px', lineHeight: '20px', whiteSpace: 'normal', textAlign: 'left', color: palette.secondary, background: 'rgba(0, 0, 0, 0)' });
  expect(metrics.themeIcon).toEqual({ x: 344, y: 26, w: 16, h: 16 });
  expect(metrics.themeIconColor).toBe(palette.secondary);

  // Prototype mobile .top: static, 8px 16px, 8px gap, page 88% + 8px blur, hairline.
  // Its own color stays --ink for the zero-width border paint; .crumb owns the muted text color.
  expect(metrics.header).toMatchObject({ x: 0, y: 69, w: 390, h: 61 });
  expect(metrics.headerStyle).toMatchObject({ padding: '8px 16px', gap: '8px', size: '13px', lineHeight: '20px', color: ink, textAlign: 'start', position: 'static', border: palette.hairline, backdrop: 'blur(8px)' });
  const topMatch = /color\(srgb ([\d.]+) ([\d.]+) ([\d.]+) \/ ([\d.]+)\)/.exec(metrics.headerStyle?.background ?? '');
  expect(topMatch, `mobile topbar background: ${metrics.headerStyle?.background}`).not.toBeNull();
  expect(Number(topMatch![4])).toBeCloseTo(0.88, 2);
  for (const [index, channel] of palette.page.entries()) expect(Number(topMatch![index + 1]) * 255).toBeCloseTo(channel, 0);

  // Prototype .crumb: the first text owner is muted 13px/20px; building icon 16px,
  // separator 14px, and the current page uses ink at weight 500.
  expect(metrics.scopeStyle).toEqual({ size: '13px', lineHeight: '20px', color: palette.muted, textAlign: 'start' });
  expect(metrics.buildingIcon).toMatchObject({ x: 16, y: 91, w: 16, h: 16 });
  expect(metrics.currentCrumb).toMatchObject({ y: 89, h: 20 });
  expect(metrics.currentCrumbStyle).toEqual({ size: '13px', lineHeight: '20px', weight: '500', color: ink });
  expect(metrics.separator).toMatchObject({ y: 92, w: 14, h: 14 });
  expect(metrics.scope).toMatchObject({ x: 40, y: 77, h: 44 });
  expect(metrics.scope!.w).toBeGreaterThanOrEqual(44);
  expect(metrics.demoNote).toMatchObject({ y: 91, h: 16 });
  expect(metrics.demoNote!.x + metrics.demoNote!.w).toBeLessThanOrEqual(374);
  expect(metrics.content).toMatchObject({ x: 0, y: 130, w: 390 });
  expect(metrics.contentStyle).toEqual({ padding: '0px 16px 48px', maxWidth: '1480px' });
  // Prototype mobile .head: 16px 0 12px; title remains 22px/28px.
  expect(metrics.pageHeader).toMatchObject({ x: 16, w: 358, h: 56 });
  expect(metrics.pageHeaderPadding).toBe('16px 0px 12px');
  expect(metrics.title).toEqual({ x: 16, y: 146, w: 110, h: 28 });
});

test('links and account move between the top row and the sidebar at 860px', async ({ page }) => {
  await page.setViewportSize({ width: 859, height: 844 });
  await page.goto(`${baseUrl}/activity?scope=P-001`);
  await expect(page.getByTestId('page-activity')).toBeVisible();
  const nav = page.getByTestId('mobile-navigation');
  const header = page.getByRole('banner');
  const sidebar = page.locator('.shell-sider');
  const account = page.getByTestId('avatar-menu-trigger');
  for (const width of [859, 860]) {
    await page.setViewportSize({ width, height: 844 });
    await expect(nav.getByRole('link')).toHaveText(['我的工作', '项目']);
    await expect(nav.getByTestId('avatar-menu-trigger')).toBeVisible();
    await expect(account).toHaveCount(1);
    await expect(sidebar).toHaveCount(0);
    expect(await nav.boundingBox()).toEqual({ x: 0, y: 0, width, height: 69 });
    expect(await account.boundingBox()).toEqual({ x: width - 112, y: 12, width: 44, height: 44 });
    expect(await nav.getByTestId('mobile-theme-toggle').boundingBox())
      .toEqual({ x: width - 60, y: 12, width: 44, height: 44 });
    expect(await header.boundingBox()).toEqual({ x: 0, y: 69, width, height: 61 });
    await expect(page.getByRole('main')).toHaveCSS('padding', '0px 16px 48px');
  }

  await page.setViewportSize({ width: 861, height: 844 });
  await expect(sidebar).toBeVisible();
  await expect(nav).toHaveCount(0);
  await expect(page.getByTestId('mobile-theme-toggle')).toHaveCount(0);
  await expect(header.getByTestId('avatar-menu-trigger')).toBeVisible();
  await expect(account).toHaveCount(1);
  expect(await sidebar.boundingBox()).toEqual({ x: 0, y: 0, width: 232, height: 844 });
  expect(await header.boundingBox()).toEqual({ x: 232, y: 0, width: 629, height: 56 });
  await expect(page.getByRole('main')).toHaveCSS('padding', '0px 32px 64px');
  await expect(page.getByRole('navigation', { name: '管理' }).getByRole('link')).toHaveText('活动与审计');
});

test('the compact shell supports keyboard navigation in visual order', async ({ page }, testInfo) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`${baseUrl}/workbench?scope=P-001`);
  const nav = page.getByTestId('mobile-navigation');
  const home = nav.getByRole('link', { name: '我的工作' });
  const projects = nav.getByRole('link', { name: '项目' });
  const account = nav.getByTestId('avatar-menu-trigger');
  const theme = nav.getByTestId('mobile-theme-toggle');
  await expect(account).toHaveAccessibleName('林悦：账户与语言');
  await expect(home).toHaveAttribute('aria-current', 'page');
  await expect(nav.getByRole('combobox')).toHaveCount(0);
  for (const target of [home, projects, account, theme]) {
    await page.keyboard.press('Tab');
    await expect(target).toBeFocused();
    await expect(target).toHaveCSS('outline-style', 'solid');
    await expect(target).not.toHaveCSS('outline-width', '0px');
  }
  await page.keyboard.press('Space');
  const expected = testInfo.project.name === 'desktop-dark' ? 'light' : 'dark';
  await expect(page.locator('html')).toHaveAttribute('data-theme', expected);
  await expect(theme).toBeFocused();
  await page.keyboard.press('Shift+Tab');
  await expect(account).toBeFocused();
  await page.keyboard.press('Shift+Tab');
  await expect(projects).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(page).toHaveURL(`${baseUrl}/projects`);
  await expect(page.getByRole('heading', { level: 1, name: '项目' })).toBeVisible();
  await expect(nav.locator('[aria-current="page"]')).toHaveText('项目');
  await expect(projects).toHaveCSS('border-bottom-color', THEME[expected].accent);
});

test.describe('touch navigation', () => {
  test.use({ hasTouch: true, viewport: { width: 390, height: 844 } });

  test('both main links work directly and leave old project filters behind', async ({ page }) => {
    await page.goto(`${baseUrl}/activity?scope=P-001&category=review`);
    await expect(page.getByTestId('page-activity')).toBeVisible();
    const nav = page.getByTestId('mobile-navigation');
    await nav.getByRole('link', { name: '项目' }).tap();
    await expect(page).toHaveURL(`${baseUrl}/projects`);
    await expect(nav.locator('[aria-current="page"]')).toHaveText('项目');
    await nav.getByRole('link', { name: '我的工作' }).tap();
    await expect(page).toHaveURL(`${baseUrl}/workbench`);
    await expect(nav.locator('[aria-current="page"]')).toHaveText('我的工作');
    await expect(page.getByRole('heading', { name: '等我决定' })).toBeVisible();
    await expect(page.getByTestId('perspective-switcher')).toHaveCount(0);
    await nav.getByTestId('avatar-menu-trigger').tap();
    await expect(page.getByRole('menu').getByRole('link')).toHaveText(['账户与连接', '连接我的 Agent']);
    // Retrying a tap during the dropdown animation can scroll the navigation out of view.
    await expect(nav.locator('.ant-dropdown')).toHaveCSS('transform', 'none');
    await page.getByRole('menuitem', { name: 'English' }).tap();
    await expect(nav.getByRole('link')).toHaveText(['My work', 'Projects']);
    await expect(nav.getByRole('link', { name: 'My work' })).toHaveAttribute('aria-current', 'page');
    await expect(nav.getByRole('link', { name: 'Projects' })).toBeInViewport({ ratio: 1 });
    await expect(nav.getByTestId('mobile-theme-toggle')).toBeInViewport({ ratio: 1 });
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390);
  });

  test('the account menu keeps project access and provides full-size touch targets', async ({ page }) => {
    await page.goto(`${baseUrl}/workbench?scope=P-001`);
    const avatar = page.getByTestId('avatar-menu-trigger');
    await expect(avatar).toHaveAccessibleName('林悦：账户与语言');
    await avatar.tap();
    const accountMenu = page.getByRole('menu', { name: '账户' });
    await expect(accountMenu.getByRole('menuitem')).toHaveText(['账户与连接', '连接我的 Agent', '活动与审计', '中文', 'English']);
    async function checkTargets(menu: Locator) {
      for (const item of await menu.locator('[role="menuitem"], a[href]').all()) {
        await expect(item).toBeInViewport({ ratio: 1 });
        await expect.poll(async () => {
          const box = await item.boundingBox();
          return box ? Math.min(box.width, box.height) : 0;
        }, { message: await item.innerText() }).toBeGreaterThanOrEqual(44);
      }
    }
    await checkTargets(accountMenu);
    await accountMenu.getByRole('link', { name: '活动与审计' }).tap();
    await expect(page).toHaveURL(`${baseUrl}/activity?scope=P-001`);
    await expect(page.getByTestId('page-activity')).toBeVisible();
    await page.getByTestId('scope-switcher').tap();
    const scopeMenu = page.getByRole('menu').filter({ hasText: '统一通知服务' });
    await expect(scopeMenu.getByRole('menuitem')).toHaveText(['示例组织', '订单协作平台', '统一通知服务', '客户接入改造']);
    await checkTargets(scopeMenu);
    await scopeMenu.getByRole('menuitem', { name: '统一通知服务' }).tap();
    await expect(page).toHaveURL(`${baseUrl}/activity?scope=P-002`);
    await expect(page.getByTestId('page-activity').locator('.obs-page-header')).toContainText('统一通知服务');
  });
});

for (const width of [390, 1280]) {
  for (const destination of [
    { name: '账户与连接', page: 'account' },
    { name: '连接我的 Agent', page: 'agent-connect' },
  ]) {
    test(`the keyboard opens ${destination.page} in the current project at ${width}px`, async ({ page }) => {
      await page.setViewportSize({ width, height: 844 });
      await page.goto(`${baseUrl}/workbench?scope=P-001`);
      const account = page.getByTestId('avatar-menu-trigger');
      await expect(account).toHaveAccessibleName('林悦：账户与语言');
      await account.focus();
      await page.keyboard.press('Enter');
      const menu = page.getByRole('menu', { name: '账户' });
      await expect(menu).toBeVisible();
      await page.keyboard.press('Tab');
      const focused = menu.locator('[role="menuitem"]:focus-within');
      await expect(focused).toHaveText('账户与连接');
      if (destination.page === 'agent-connect') await page.keyboard.press('ArrowDown');
      await expect(focused).toHaveText(destination.name);
      await page.keyboard.press('Enter');
      await expect(page).toHaveURL(`${baseUrl}/${destination.page}?scope=P-001`);
      await expect(page.getByTestId(`page-${destination.page}`)).toBeVisible();
      await page.goBack();
      await expect(page).toHaveURL(`${baseUrl}/workbench?scope=P-001`);
    });
  }
}

test('switching the audit project by keyboard clears the previous project filters', async ({ page }) => {
  await page.goto(`${canonicalBaseUrl}/activity?scope=P-001&category=review`);
  const scope = page.getByTestId('scope-switcher');
  await expect(scope).toHaveText('订单协作平台');
  await scope.focus();
  await page.keyboard.press('Enter');
  const menu = page.getByRole('menu').filter({ hasText: '统一通知服务' });
  await expect(menu).toBeVisible();
  await page.keyboard.press('Tab');
  await expect(menu.getByRole('menuitem').first()).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await expect(menu.getByRole('menuitem', { name: '订单协作平台' })).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await expect(menu.getByRole('menuitem', { name: '统一通知服务' })).toBeFocused();
  await expect(scope).toHaveText('订单协作平台');
  await page.keyboard.press('Enter');
  await expect(page).toHaveURL(`${canonicalBaseUrl}/activity?scope=P-002`);
  await expect(scope).toHaveText('统一通知服务');
  await expect(page.getByTestId('page-activity').locator('.obs-page-header')).toContainText('统一通知服务');
});

test('my work puts each decision in one place and returns to the original list', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto(`${baseUrl}/workbench?scope=P-001`);
  const work = page.getByTestId('workbench-frame');
  await expect(work.getByRole('heading', { level: 2 })).toHaveText(['最优先处理', '等我决定', '可以继续', '还在等待']);
  const question = '空状态要不要显示引导文案';
  const open = work.getByRole('link', { name: new RegExp(question) });
  await expect(open).toHaveCount(1);
  await expect(page.getByRole('banner').getByRole('button')).toHaveCount(3);
  await expect(page.locator('.shell-sider a[href^="/inbox"]')).toHaveCount(0);
  expect(await page.getByRole('button', { name: '搜索' }).boundingBox())
    .toEqual({ x: 1004, y: 11.5, width: 200, height: 32 });
  expect(await page.getByTestId('avatar-menu-trigger').boundingBox())
    .toEqual({ x: 1220, y: 13.5, width: 28, height: 28 });
  await open.focus();
  await page.keyboard.press('Enter');
  await expect(page.getByTestId('inbox-focus').getByRole('heading', { level: 1 })).toHaveText(question);
  const back = page.getByRole('link', { name: '返回我的工作' });
  await expect(back).toHaveAttribute('href', '/workbench?scope=P-001');
  await back.press('Enter');
  await expect(page).toHaveURL(`${baseUrl}/workbench?scope=P-001`);
  await expect(open).toBeVisible();
});

for (const surface of [
  { name: 'perspective', path: '/workbench?perspective=me', label: '视角', roving: true },
  { name: 'activity category', path: '/activity?scope=P-001', label: '类别', roving: false },
  { name: 'department chain', path: '/workbench?perspective=dept', label: '链路', roving: false },
]) {
  test(`shared segmented control preserves ${surface.name} focus and activation`, async ({ page }) => {
    await page.goto(`${canonicalBaseUrl}${surface.path}`);
    const group = page.getByRole('group', { name: surface.label, exact: true });
    await expect(group).toHaveClass(/obs-segmented-control/);
    const buttons = group.getByRole('button');
    await expect.poll(() => buttons.count()).toBeGreaterThan(1);
    const count = await buttons.count();
    const selected = group.locator('[aria-pressed="true"]');
    await expect(selected).toHaveCount(1);
    const selectedText = await selected.innerText();
    await buttons.first().focus();
    await page.keyboard.press('End');
    await expect(buttons.last()).toBeFocused();
    await expect(selected).toHaveText(selectedText);

    // Keyboard focus is visible in both palettes, independent of text width/platform.
    const focus = await buttons.last().evaluate((button) => {
      const css = getComputedStyle(button);
      const probe = document.createElement('span');
      probe.style.color = 'var(--craft-color-accent)';
      button.append(probe);
      const accent = getComputedStyle(probe).color;
      probe.remove();
      return { visible: button.matches(':focus-visible'), width: css.outlineWidth, style: css.outlineStyle, color: css.outlineColor, accent };
    });
    expect(focus).toMatchObject({ visible: true, width: '2px', style: 'solid' });
    expect(focus.color).toBe(focus.accent);
    await page.keyboard.press('Tab');
    await expect(buttons.last()).not.toBeFocused();
    await page.keyboard.press('Shift+Tab');
    await expect(buttons.last()).toBeFocused();
    await page.keyboard.press('ArrowRight');
    await expect(buttons.first()).toBeFocused();
    await page.keyboard.press('ArrowLeft');
    await expect(buttons.last()).toBeFocused();
    await page.keyboard.press('Home');
    await expect(buttons.first()).toBeFocused();
    expect(await buttons.evaluateAll((items) => items.map((item) => item.tabIndex)))
      .toEqual(surface.roving ? [0, ...Array(count - 1).fill(-1)] : Array(count).fill(0));
    await page.keyboard.press('ArrowRight');
    await expect(buttons.nth(1)).toBeFocused();
    await page.keyboard.press('Space');
    await expect(buttons.nth(1)).toHaveAttribute('aria-pressed', 'true');
    await expect(buttons.first()).toHaveAttribute('aria-pressed', 'false');
    await page.keyboard.press('Home');
    await page.keyboard.press('Enter');
    await expect(buttons.first()).toHaveAttribute('aria-pressed', 'true');
  });
}
