import { expect, test, type Page } from '@playwright/test';

const scopedPath = '/workbench?scope=P-001&perspective=me';

async function open(page: Page, dark: boolean) {
  await page.addInitScript(({ theme }) => {
    window.localStorage.setItem('awr-observer-theme', theme);
    window.localStorage.setItem('i18nextLng', 'zh-CN');
  }, { theme: dark ? 'dark' : 'light' });
  await page.goto(scopedPath);
  await expect(page.getByTestId('workbench-frame')).toHaveAttribute('data-state', 'data');
  await page.evaluate(async () => { await document.fonts.ready; });
}

async function styles(page: Page, selector: string, properties: string[]) {
  return page.evaluate(({ selector, properties }) => {
    const element = document.querySelector(selector);
    if (!element) throw new Error(`Missing ${selector}`);
    const computed = getComputedStyle(element);
    return Object.fromEntries(properties.map((property) => [property, computed.getPropertyValue(property)]));
  }, { selector, properties });
}

async function resolvedColor(page: Page, value: string) {
  return page.evaluate((color) => {
    const probe = document.createElement('span');
    probe.style.color = color;
    (document.querySelector('.obs-today') ?? document.body).append(probe);
    const resolved = getComputedStyle(probe).color;
    probe.remove();
    return resolved;
  }, value);
}

test.beforeEach(async ({ page }, testInfo) => {
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await open(page, testInfo.project.name === 'desktop-dark');
});

test('the scoped work list uses readable heading, group, row and link styles in both themes', async ({ page }) => {
  const phone = page.viewportSize()!.width < 900;
  await expect(page.locator('.obs-today h1')).toHaveText('我的工作');
  await expect(page.locator('.obs-page-subtitle')).toContainText('林悦 · 今天，');
  expect(await styles(page, '.obs-page-title', ['font-size', 'line-height', 'font-weight']))
    .toEqual({ 'font-size': '22px', 'line-height': '28px', 'font-weight': '500' });
  expect(await styles(page, '.obs-page-subtitle', ['font-size', 'color']))
    .toEqual({ 'font-size': '13px', color: await resolvedColor(page, 'var(--craft-color-muted)') });
  expect(await styles(page, '.obs-page-header', ['padding-top', 'padding-bottom']))
    .toEqual({ 'padding-top': phone ? '16px' : '24px', 'padding-bottom': '0px' });
  expect(await styles(page, '.obs-today', ['display', 'row-gap', 'overflow-wrap']))
    .toEqual({ display: 'grid', 'row-gap': '20px', 'overflow-wrap': 'anywhere' });
  const group = await styles(page, '.obs-today-panel', [
    'background-color', 'color', 'border-top-left-radius', 'border-top-width', 'border-top-color',
  ]);
  expect(group).toEqual({
    'background-color': await resolvedColor(page, 'var(--craft-color-surface)'),
    color: await resolvedColor(page, 'var(--craft-color-ink)'),
    'border-top-left-radius': '16px', 'border-top-width': '1px',
    'border-top-color': await resolvedColor(page, 'var(--craft-color-hairline)'),
  });
  expect(await styles(page, '.obs-today-decide', ['background-color', 'padding-top']))
    .toEqual({ 'background-color': await resolvedColor(page, 'var(--craft-color-accent-soft)'), 'padding-top': '20px' });
  for (const [kind, token] of [['decide', 'accent'], ['continue', 'secondary'], ['waiting', 'warning']]) {
    const heading = '.obs-today-' + kind + ' h2';
    expect(await styles(page, heading, ['display', 'font-size', 'font-weight', 'white-space', 'column-gap']))
      .toEqual({ display: 'flex', 'font-size': '16px', 'font-weight': '500', 'white-space': 'normal', 'column-gap': '8px' });
    expect(await styles(page, heading + ' svg', ['color', 'width', 'height']))
      .toEqual({ color: await resolvedColor(page, 'var(--craft-color-' + token + ')'), width: '18px', height: '18px' });
  }
  expect(await styles(page, '.obs-today-row', ['display', 'column-gap', 'padding', 'align-items', 'border-top-width']))
    .toEqual({ display: 'grid', 'column-gap': phone ? '0px' : '24px', padding: phone ? '8px 0px' : '20px 0px', 'align-items': 'center', 'border-top-width': '0px' });
  expect(await styles(page, '.obs-today-row + .obs-today-row', ['border-top-width', 'border-top-color']))
    .toEqual({ 'border-top-width': '1px', 'border-top-color': await resolvedColor(page, 'var(--craft-color-hairline)') });
  expect(await styles(page, '.obs-today-work h3', ['font-size', 'font-weight', 'line-height', 'margin']))
    .toEqual({ 'font-size': '22px', 'font-weight': '500', 'line-height': '28px', margin: '0px' });
  expect(await styles(page, '.obs-today-meta', ['font-size', 'font-variant-numeric', 'color', 'flex-wrap']))
    .toEqual({ 'font-size': '13px', 'font-variant-numeric': 'tabular-nums',
      color: await resolvedColor(page, 'var(--craft-color-secondary)'), 'flex-wrap': 'wrap' });
  expect(await styles(page, '.obs-today-action a', ['min-height', 'color', 'display', 'cursor']))
    .toEqual({ 'min-height': phone ? '44px' : '0px', color: await resolvedColor(page, 'var(--craft-color-ink)'), display: 'flex', cursor: 'pointer' });
  expect(await styles(page, '.obs-today-prompt', ['flex-wrap', 'align-items', 'column-gap']))
    .toEqual({ 'flex-wrap': 'wrap', 'align-items': 'center', 'column-gap': '16px' });
  expect(await styles(page, '.obs-today-gaps', ['list-style-type', 'display', 'row-gap']))
    .toEqual({ 'list-style-type': 'none', display: 'grid', 'row-gap': '4px' });
});

test('the work and the question stack at narrow widths and never clip or scroll sideways', async ({ page }) => {
  for (const width of [1280, 900, 899, 390, 320]) {
    await page.setViewportSize({ width, height: 800 });
    const rows = await page.locator('.obs-today-row').evaluateAll((list) => list.map((row) => {
      const [work, details] = [...row.children].map((child) => child.getBoundingClientRect());
      return {
        columns: getComputedStyle(row).gridTemplateColumns.split(' ').length,
        stacked: work.bottom <= details.top + 1,
        fits: row.scrollWidth <= row.clientWidth + 1 && details.right <= innerWidth + 1 && work.left >= 0,
        targets: [...row.querySelectorAll('a')].map((link) => link.getBoundingClientRect().height),
      };
    }));
    expect(rows).toHaveLength(5);
    for (const row of rows) {
      expect(row.columns).toBe(width < 900 ? 1 : 2);
      expect(row.stacked).toBe(width < 900);
      expect(row.fits).toBe(true);
      if (width < 900) expect(Math.min(...row.targets)).toBeGreaterThanOrEqual(44);
    }
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
  }
});

test('the keyboard opens the exact question and returns to the scoped list with its original destinations', async ({ page }) => {
  const frame = page.getByTestId('workbench-frame');
  await expect(frame.locator('h2')).toHaveText(['最优先处理', '等我决定', '可以继续', '还在等待']);
  await expect(frame.locator('h3')).toHaveText(['空状态要不要显示引导文案', '读多写少的查询接口先加缓存层', '导出按钮的权限判断', '订单页面联调', '导出功能']);
  await expect(frame.locator('table, .obs-kpis, .obs-todo-rail, textarea')).toHaveCount(0);
  await expect(frame.locator('.obs-today-scope a[href="/projects/P-001"]')).toHaveCount(1);
  await expect(frame.getByRole('link', { name: '所有项目' })).toHaveAttribute('href', '/workbench');
  const priority = frame.getByTestId('workbench-top-priority');
  await expect(priority.getByTestId('workbench-top-priority-reason')).toHaveText('需立即决定');
  const decision = priority.locator('.obs-today-action a');
  await expect(decision).toHaveAccessibleName(/空状态检查.*空状态要不要显示引导文案/);
  await expect(decision).toHaveAttribute('href', '/inbox?scope=P-001&item=Q-001&kind=decision');
  await decision.focus();
  await page.keyboard.press('Shift+Tab');
  await page.keyboard.press('Tab');
  await expect(decision).toBeFocused();
  await expect(decision).toHaveCSS('outline-style', 'solid');
  await decision.press('Enter');
  await expect(page.getByTestId('inbox-focus').locator('h1')).toHaveText('空状态要不要显示引导文案');
  await expect(page.getByTestId('inbox-next')).toBeVisible();
  await expect(page.getByTestId('inbox-impact')).toContainText('影响 3 项工作');
  await expect(page.getByTestId('inbox-task-link')).toHaveAttribute('href', /T-104.*scope=P-001/);
  const back = page.getByTestId('page-inbox').locator('a.inbox-link').first();
  await expect(back).toHaveAttribute('href', scopedPath);
  await back.click();
  await expect(page).toHaveURL(scopedPath);
  await expect(frame).toHaveAttribute('data-state', 'data');
  const assigned = frame.locator('.obs-today-continue .obs-today-action a');
  await expect(assigned).toHaveAttribute('href', '/inbox?scope=P-001&item=H-001&kind=handoff');
  await expect(assigned).toHaveAccessibleName(/导出按钮的权限判断.*接手/);
  const dependency = frame.locator('.obs-today-waiting .obs-today-row').filter({ hasText: '订单页面联调' });
  await expect(dependency.locator('.obs-today-gaps li')).toContainText('接口第 3 版：提交与错误反馈 · 由陈宇提供');
  await expect(dependency.locator('.obs-today-action a')).toHaveAttribute('href', '/tasks/T-103?scope=P-001');
  await expect(frame.locator('.obs-today-waiting')).toContainText('确认导出字段 · 等甲方答复');
  expect(await frame.innerText()).not.toMatch(/\b(?:undefined|null|NaN|protocol_version|workstream_id|contract_hash)\b/);
});

test('only complete reads can announce that the selected project has no work for me', async ({ page }) => {
  await page.goto('/workbench?scope=P-002');
  const frame = page.getByTestId('workbench-frame');
  await expect(frame).toHaveAttribute('data-state', 'empty');
  await expect(frame.getByTestId('obs-empty-state')).toContainText('今天没有需要你处理的事');
  await expect(frame.locator('.obs-today-group')).toHaveCount(0);
  await page.route('**/api/team/overview-model?project=P-002', (route) => route.fulfill({
    status: 403, json: { ok: false, error: { code: 'Forbidden' } },
  }));
  await page.goto('/workbench');
  await expect(frame.getByTestId('workbench-partial')).toContainText('部分项目已无法查看');
  await expect(frame).toHaveAttribute('data-state', 'partial');
  await expect(frame.getByTestId('workbench-top-priority').locator('h3')).toHaveText('空状态要不要显示引导文案');
  await expect(frame.locator('.obs-today-decide h3')).toHaveText(['读多写少的查询接口先加缓存层']);
  await expect(frame.getByTestId('obs-empty-state')).toHaveCount(0);
});

test('subtitle uses the viewer name and the display-clock day in the browser-local zone', async ({ page }) => {
  // The header's "today" is the display clock's day: the reply's derivation clock (input.options.nowUnixMs)
  // walked forward with real time, read in the browser's zone (this demo variant pins none), not the real
  // read moment. The day is read before and after the subtitle so a midnight in New York cannot flake it.
  const days = async () => page.evaluate(async () => {
    const response = await fetch('/api/team/overview-model?project=P-001');
    const body = await response.json() as { read_at_unix_ms: number; input: { options: { nowUnixMs: number } } };
    const date = new Date(Date.now() + (body.input.options.nowUnixMs - body.read_at_unix_ms));
    return `${date.getMonth() + 1} 月 ${date.getDate()} 日`;
  });
  const before = await days();
  const subtitle = await page.locator('.obs-page-subtitle').innerText();
  const after = await days();
  expect([`林悦 · 今天，${before}`, `林悦 · 今天，${after}`]).toContain(subtitle);
});
