import assert from 'node:assert/strict';
import { settle } from './shared.mjs';

export async function workbenchGeometry(page) {
  return page.evaluate(() => {
    const title = getComputedStyle(document.querySelector('.obs-page-title'));
    const panel = getComputedStyle(document.querySelector('.obs-today-panel'));
    const rows = [...document.querySelectorAll('.obs-today-row')];
    return {
      titleSize: title.fontSize,
      titleLeading: title.lineHeight,
      scopedProject: Boolean(document.querySelector('.obs-today-scope .obs-today-project')),
      panelRadius: panel.borderTopLeftRadius,
      rows: rows.map((row) => {
        const style = getComputedStyle(row);
        const name = getComputedStyle(row.querySelector('h3'));
        return {
          columns: style.gridTemplateColumns.split(' ').length,
          gap: style.columnGap,
          padding: style.padding,
          nameSize: name.fontSize,
          links: [...row.querySelectorAll('a')].map((link) => link.getBoundingClientRect().height),
          clipped: [...row.querySelectorAll('h3, .obs-today-action, .obs-today-meta, .obs-today-gaps li')]
            .some((element) => element.scrollWidth > element.clientWidth || element.scrollHeight > element.clientHeight),
        };
      }),
      overflow: document.documentElement.scrollWidth > document.documentElement.clientWidth,
    };
  });
}

export function checkWorkbenchGeometry(geometry, viewportWidth) {
  assert.deepEqual([geometry.titleSize, geometry.titleLeading, geometry.panelRadius], ['22px', '28px', '16px']);
  assert.equal(geometry.overflow, false, 'workbench has no horizontal overflow');
  const compact = viewportWidth < 900;
  assert.ok(geometry.rows.length, 'today has visible work');
  for (const [index, row] of geometry.rows.entries()) {
    assert.deepEqual([row.columns, row.gap, row.padding, row.nameSize], [compact ? 1 : 2, compact ? '0px' : '24px', compact ? '8px 0px' : '20px 0px', index === 0 ? '22px' : '16px']);
    assert.equal(row.clipped, false, 'deliverables, owners and next actions fit their rows');
    assert.equal(row.links.length, geometry.scopedProject ? 1 : 2, 'one next step per item and one project link per scope');
    assert.ok(row.links.every((height) => height >= (compact ? 44 : 20)), 'visible project and detail links');
  }
}

export async function workbenchQueue(page) {
  await page.getByTestId('workbench-frame').waitFor();
  await settle(page);
  checkWorkbenchGeometry(await workbenchGeometry(page), page.viewportSize().width);
  assert.equal(await page.locator('.obs-kpi, .obs-todo-rail, .obs-workbench-instrument').count(), 0);
  assert.deepEqual(await page.locator('.obs-today-group .obs-section-title').allInnerTexts(),
    ['最优先处理', '等我决定', '可以继续', '还在等待']);
  const priority = page.getByTestId('workbench-top-priority');
  assert.equal(await priority.getAttribute('data-priority-reason'), 'urgent_decision');
  assert.equal(await priority.getByTestId('workbench-top-priority-reason').innerText(), '需立即决定');
  assert.deepEqual(await page.locator('.obs-today-row h3').allInnerTexts(), [
    '空状态要不要显示引导文案', '读多写少的查询接口先加缓存层', '导出按钮的权限判断', '订单页面联调', '导出功能',
  ], 'decisions come first, with one row for each deliverable');
  assert.match(await page.locator('.obs-today-continue').innerText(), /已指派给你，等你接手/);
  assert.match(await page.locator('.obs-today-waiting .obs-today-gaps').first().innerText(), /接口第 3 版.*由陈宇提供/);
  assert.deepEqual(await page.locator('.obs-today-action a').evaluateAll((links) => links.map((link) => link.getAttribute('href'))), [
    '/inbox?scope=P-001&item=Q-001&kind=decision',
    '/inbox?scope=P-001&item=A-002&kind=lesson-confirmation',
    '/inbox?scope=P-001&item=H-001&kind=handoff',
    '/tasks/T-103?scope=P-001',
    '/tasks/T-111?scope=P-001',
  ]);
  const home = page.url();
  await page.locator('.obs-today-continue .obs-today-action a').press('Enter');
  await page.getByTestId('inbox-focus').waitFor();
  assert.match(await page.getByTestId('inbox-focus').innerText(), /导出按钮的权限判断/);
  await page.locator('.inbox-page > a').press('Enter');
  await page.waitForURL(home);
  // Returning can show rows before the current work recommendations have arrived.
  await page.locator('[data-testid="workbench-frame"][data-state="data"]').waitFor();
  await settle(page);
  await page.locator('.obs-today-waiting .obs-today-action a').first().press('Enter');
  await page.getByTestId('page-task-detail').waitFor();
  await settle(page);
  assert.equal(await page.locator('main h1').innerText(), '订单页面联调');
  await page.locator('.obs-page-back').press('Enter');
  await page.waitForURL(home);
  await page.getByTestId('workbench-frame').waitFor();
  await settle(page);
}

export async function recordCanonicalWorkbench(page) {
  await settle(page);
  await page.getByTestId('workbench-frame').waitFor();
  assert.equal(await page.getByTestId('workbench-frame').getAttribute('data-state'), 'data');
  const switcherHeights = await page.locator('.shell-perspective-option').evaluateAll((options) =>
    options.map((option) => option.getBoundingClientRect().height));
  assert.deepEqual(switcherHeights, page.viewportSize().width < 900 ? [44, 44] : [28, 28]);
  const sectionCounts = await page.locator('.obs-today-group').evaluateAll((groups) =>
    groups.map((group) => group.querySelectorAll('.obs-today-row').length));
  assert.deepEqual(sectionCounts, [1, 1, 1, 2], 'top priority, remaining decision, continuation and waiting counts');
  assert.deepEqual(await page.locator('.obs-today-gaps li').evaluateAll((rows) => rows.map((row) => {
    const copy = row.cloneNode(true);
    copy.querySelector('.obs-today-age')?.remove();
    return copy.textContent;
  })), [
    '接口第 3 版：提交与错误反馈 · 通过复核的版本 · 由陈宇提供 · 完成后会提醒你',
    '确认导出字段 · 等甲方答复 · 对方回复后会提醒你',
  ]);
  const response = await page.request
    .get(new URL('/api/team/overview-model?project=P-001', page.url()).href);
  assert.equal(response.status(), 200);
  const model = await response.json();
  assert.equal(model.ok, true);
  for (const [plane, detail] of Object.entries(model.coverage)) {
    assert.deepEqual(detail, { status: 'complete', missing: [] }, `canonical ${plane} coverage`);
  }
  assert.deepEqual(model.input.options.views.me, { personId: 'M-002', projectId: 'P-001' });
  assert.equal(model.input.tasks.items.length, 14);
  assert.equal(model.input.approvals.items.length, 2);
  // Demo clock decoupling (the #709 review decision): read times and every freshness
  // measurement report the moment the server answered, so the badge reads measured on
  // any day the demo runs. The derivation clock stays on the whole-week fixture time
  // and keeps trailing the answer by at most half a week.
  assert.equal(model.freshness.authoritative.status, 'measured',
    `canonical authoritative status ${model.freshness.authoritative.status}`);
  assert.ok(typeof model.freshness.authoritative.age_ms === 'number'
    && model.freshness.authoritative.age_ms >= 0 && model.freshness.authoritative.age_ms < 60_000,
    `canonical authoritative age ${model.freshness.authoritative.age_ms} is not the answer moment's age`);
  assert.ok(Math.abs(model.input.options.nowUnixMs - model.read_at_unix_ms) <= 3.5 * 24 * 3600 * 1000,
    'the canonical "now" stays within half a week of the real read');
  // End-to-end default clock check: the fixture's "now" is a Thursday 12:00 UTC, and the
  // whole-week rounding keeps it there through the real server.js startup path.
  assert.equal(new Date(model.input.options.nowUnixMs).getUTCDay(), 4,
    'the demo clock keeps the fixture weekday');
  assert.equal(model.input.options.nowUnixMs % (24 * 3600 * 1000), (12 * 3600 * 1000),
    'the demo clock keeps the fixture time of day');
  return {
    route: '/workbench?scope=P-001&perspective=me',
    sectionCounts,
    modelReadAtUnixMs: model.read_at_unix_ms,
    modelNowUnixMs: model.input.options.nowUnixMs,
  };
}

export default {
  name: 'workbench',
  routeActions: {
    workbench: workbenchQueue,
    'workbench-denied': async (page) => {
      await page.getByTestId('state-forbidden').waitFor();
      assert.equal(await page.locator('.obs-today-row').count(), 0);
    },
    'workbench-stale': async (page) => {
      await page.getByTestId('workbench-ordering-unknown').waitFor();
      const copy = await page.getByTestId('workbench-frame').innerText();
      assert.match(copy, /暂时无法确认最新进展，请稍后重新读取/);
      assert.doesNotMatch(copy, /上次读取的内容|今天没有需要你处理的事/);
      assert.equal(await page.getByTestId('workbench-frame').getAttribute('data-state'), 'unknown');
    },
    'workbench-all': async (page) => {
      await page.getByTestId('workbench-frame').waitFor();
      await settle(page);
      assert.equal(await page.getByTestId('workbench-frame').getAttribute('data-state'), 'data');
      assert.equal(await page.locator('.obs-today .obs-page-actions a').count(), 0);
      await workbenchQueue(page);
    },
  },
  canonical: {
    reportKey: 'canonicalWorkbenchRecords',
    route: {
      name: 'workbench-canonical',
      path: '/workbench?scope=P-001&perspective=me',
      run: async (page, recordCanonical) => {
        await settle(page);
        recordCanonical(await recordCanonicalWorkbench(page));
        await workbenchQueue(page);
      },
    },
  },
};
