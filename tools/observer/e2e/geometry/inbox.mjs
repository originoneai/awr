import assert from 'node:assert/strict';
import { createEqual, settle } from './shared.mjs';

async function openDecision(page) {
  await page.waitForURL('**/workbench?scope=P-001');
  await page.getByTestId('workbench-top-priority').getByRole('link', { name: /空状态要不要显示引导文案/ }).press('Enter');
  await page.waitForURL('**/inbox?scope=P-001&item=Q-001&kind=decision');
  await page.getByTestId('inbox-focus').waitFor();
  await settle(page);
  assert.equal(await page.locator('.inbox-page > a').getAttribute('href'), '/workbench?scope=P-001');
  assert.equal(await page.getByTestId('inbox-task-link').getAttribute('href'), '/tasks/T-104?scope=P-001');
  const connection = new URL(await page.getByTestId('inbox-next').locator('a').getAttribute('href'), page.url());
  assert.equal(connection.pathname, '/agent-connect');
  assert.equal(connection.searchParams.get('scope'), 'P-001');
  const back = new URL(connection.searchParams.get('returnTo'), page.url());
  assert.equal(back.pathname, '/inbox');
  assert.deepEqual(Object.fromEntries(back.searchParams), { scope: 'P-001', detail: 'answer:Q-001:M-002' });
}

async function missingDecision(page) {
  await page.getByTestId('inbox-partial').waitFor();
  assert.match(await page.getByTestId('inbox-partial').innerText(), /暂时无法核实链接中的事项/);
  assert.equal(await page.getByTestId('inbox-focus').count(), 0, 'an unknown item must never open a different decision');
  assert.equal(await page.locator('.inbox-page > a').getAttribute('href'), '/workbench');
}

export async function inboxGeometry(page) {
  await page.getByTestId('inbox-focus').waitFor();
  return page.evaluate(() => {
    const read = (element) => {
      const style = getComputedStyle(element);
      return {
        height: element.getBoundingClientRect().height,
        paddingTop: style.paddingTop,
        paddingLeft: style.paddingLeft,
        rowGap: style.rowGap,
        columnGap: style.columnGap,
        columns: style.gridTemplateColumns.split(' ').length,
        borderRadius: style.borderTopLeftRadius,
        fontSize: style.fontSize,
        lineHeight: style.lineHeight,
        fontWeight: style.fontWeight,
      };
    };
    const focus = document.querySelector('.inbox-focus');
    return {
      page: read(document.querySelector('.inbox-page')),
      focus: read(focus),
      meta: read(focus.querySelector('.inbox-meta')),
      kind: focus.querySelector('.inbox-kind').innerText,
      tone: focus.querySelector('header').dataset.tone,
      title: read(focus.querySelector('h1')),
      groups: [...focus.children].map(read),
      headings: [...focus.querySelectorAll('h2')].map(read),
      basis: read(focus.querySelector('ul')),
      links: [...document.querySelectorAll('.inbox-link')].map(read),
      clipped: [...focus.querySelectorAll('h1, h2, p, li, a')]
        .some((element) => element.scrollWidth > element.clientWidth || element.scrollHeight > element.clientHeight),
      obsolete: document.querySelectorAll('.inbox-queue, .inbox-sayline, [data-testid="inbox-bell"], [data-testid="inbox-count"], .inbox-focus button').length,
      titleText: focus.querySelector('h1').innerText,
      labels: [...focus.querySelectorAll('h2')].map((heading) => heading.innerText),
      impact: focus.querySelector('[data-testid="inbox-impact"]').innerText,
      basisItems: [...focus.querySelectorAll('li')].map((item) => item.innerText),
    };
  });
}

export function checkInboxGeometry(metric, compact) {
  const failures = [];
  const equal = createEqual(failures);
  equal(metric.page.paddingTop, 16, 'detail page top padding');
  equal(metric.page.rowGap, 16, 'detail page gap');
  equal(metric.page.fontSize, 14, 'detail body font size');
  equal(metric.page.lineHeight, 20, 'detail body leading');
  equal(metric.focus.columns, 1, 'decision columns');
  equal(metric.focus.paddingTop, compact ? 16 : 24, 'decision vertical padding');
  equal(metric.focus.paddingLeft, compact ? 16 : 24, 'decision horizontal padding');
  equal(metric.focus.rowGap, compact ? 16 : 24, 'decision gap');
  equal(metric.focus.borderRadius, 16, 'decision radius');
  equal(metric.meta.columnGap, 8, 'metadata gap');
  equal(metric.meta.rowGap, 8, 'metadata line gap');
  equal(metric.title.fontSize, compact ? 20 : 24, 'question size');
  equal(metric.title.lineHeight, compact ? 28 : 33.6, 'question leading');
  equal(metric.title.fontWeight, 600, 'question weight');
  equal(metric.groups.length, 2, 'decision and evidence');
  equal(metric.groups[0].paddingLeft, compact ? 16 : 24, 'decision panel inset');
  equal(metric.groups[0].paddingTop, compact ? 16 : 20, 'decision panel spacing');
  if (metric.kind !== '等你答复这个问题' || metric.tone !== 'personal') failures.push('decision ownership unclear');
  for (const group of metric.groups) {
    equal(group.rowGap, 8, 'decision group gap');
    equal(group.columns, 1, 'decision group columns');
  }
  equal(metric.headings.length, 1, 'decision heading count');
  for (const heading of metric.headings) {
    equal(heading.fontSize, 16, 'decision heading size');
    equal(heading.lineHeight, 20, 'decision heading leading');
    equal(heading.fontWeight, 500, 'decision heading weight');
  }
  equal(metric.basis.paddingLeft, 16, 'basis list inset');
  equal(metric.links.length, 3, 'return, connection and work links');
  for (const link of metric.links) {
    equal(link.columnGap, 8, 'link icon gap');
    equal(link.height, compact ? 44 : 20, 'link height');
  }
  if (metric.clipped) failures.push('decision detail contains clipped text');
  if (metric.obsolete !== 0) failures.push('duplicate queue, copy prompt or action button in decision detail');
  if (metric.titleText !== '空状态要不要显示引导文案') failures.push('the selected question was replaced');
  if (metric.labels.join('|') !== '相关依据') failures.push('decision headings differ');
  if (metric.impact !== '影响 3 项工作，包括空状态检查、订单页面联调收尾和业务验收。') failures.push('decision impact differs');
  if (metric.basisItems.length !== 2 || metric.basisItems[0] !== '空状态检查'
    || !/^最近一次汇报 · \d+ 天前$/.test(metric.basisItems[1])) failures.push('decision basis differs');
  return failures;
}

export default {
  name: 'inbox',
  reportKey: 'inboxGeometry',
  matches: (route) => route.name === 'inbox',
  measure: inboxGeometry,
  check: checkInboxGeometry,
  routeActions: {
    inbox: openDecision,
    'inbox-missing': missingDecision,
  },
};
