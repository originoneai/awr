import assert from 'node:assert/strict';
import { createEqual, settle } from './shared.mjs';

/* Prototype projects(): .head 24/16 desktop and 16/12 mobile; .lead 14/20 with a
   20px bottom margin; .block radius 16; .block-head 48px and 0 20;
   .t th 40px/12px; first/last cell inset 20px desktop and 16px mobile. */
export async function projectsGeometry(page, variant) {
  await page.locator('[data-testid="page-projects"], [data-testid="state-forbidden"]').first().waitFor();
  return page.evaluate((variant) => {
    const read = (selector) => {
      const element = document.querySelector(selector);
      if (!element) return null;
      const style = getComputedStyle(element);
      const rect = element.getBoundingClientRect();
      return {
        height: rect.height,
        paddingTop: style.paddingTop,
        paddingBottom: style.paddingBottom,
        paddingLeft: style.paddingLeft,
        marginBottom: style.marginBottom,
        borderRadius: style.borderRadius,
        fontSize: style.fontSize,
        lineHeight: style.lineHeight,
        fontWeight: style.fontWeight,
        fontVariantNumeric: style.fontVariantNumeric,
      };
    };
    return {
      variant,
      empty: Boolean(document.querySelector('[data-testid="projects-empty"]')),
      summaries: [...document.querySelectorAll('.projects-summary-text')].map((element) => element.innerText.trim()),
      search: Boolean(document.querySelector('.projects-search input')),
      forbidden: Boolean(document.querySelector('[data-testid="state-forbidden"]')),
      header: read('.obs-page-header'),
      lead: read('.projects-lead'),
      section: read('.projects-section'),
      sectionHead: read('.projects-section .ant-card-head'),
      sectionTitle: read('.projects-section .obs-section-title'),
      tableHead: read('.projects-table thead th'),
      firstTableHead: read('.projects-table thead th:first-child'),
      count: document.querySelector('.projects-section .obs-section-count')?.textContent ?? null,
      rows: document.querySelectorAll('.projects-table tbody tr.ant-table-row').length,
      headers: [...document.querySelectorAll('.projects-table thead th')].map((element) => element.textContent).filter(Boolean),
      freshness: Boolean(document.querySelector('.projects-footer [data-testid="freshness-badge"]')),
    };
  }, variant);
}

export function checkProjectsGeometry(metric, compact) {
  if (metric.variant === 'restricted') {
    return metric.forbidden && !metric.rows && !metric.tableHead && !metric.lead && !metric.search
      ? [] : ['restricted projects must show only the access notice'];
  }
  const failures = [];
  const equal = createEqual(failures);
  equal(metric.header?.paddingTop, compact ? 16 : 24, 'project header top padding');
  equal(metric.header?.paddingBottom, compact ? 12 : 16, 'project header bottom padding');
  equal(metric.section?.borderRadius, 16, 'project section radius');
  equal(metric.sectionHead?.height, 48, 'project section heading height');
  equal(metric.sectionHead?.paddingLeft, 20, 'project section heading horizontal padding');
  equal(metric.sectionTitle?.fontSize, 14, 'project section title font size');
  equal(metric.sectionTitle?.lineHeight, 20, 'project section title line height');
  const expectedRows = { full: 3, single: 1, empty: 0, canonical: 4 }[metric.variant];
  equal(metric.rows, expectedRows, 'visible project rows');
  equal(metric.count, metric.rows, 'project section count versus detail rows');
  if (metric.search !== (expectedRows > 1)) failures.push('project search visibility differs');
  if (metric.variant === 'empty') {
    if (!metric.empty || metric.lead || metric.tableHead || metric.headers.length || metric.freshness) {
      failures.push('empty project list must not imply a report, measurement or risk assessment');
    }
    return failures;
  }
  equal(metric.lead?.marginBottom, 20, 'project summary bottom margin');
  equal(metric.lead?.fontSize, 14, 'project summary font size');
  equal(metric.lead?.lineHeight, 20, 'project summary line height');
  equal(metric.lead?.fontWeight, 500, 'project summary font weight');
  equal(metric.tableHead?.height, 40, 'project table heading height');
  equal(metric.tableHead?.fontSize, 12, 'project table heading font size');
  equal(metric.firstTableHead?.paddingLeft, compact ? 16 : 20, 'project first table heading padding');
  const canonical = metric.variant === 'canonical';
  // Only the full and canonical lists have a project with complete progress counts.
  const expectedHeaders = canonical ? ['项目', '状态'] : ['项目'];
  if (!compact) {
    expectedHeaders.push('进展摘要');
    if (canonical || metric.variant === 'full') expectedHeaders.push('任务进度');
    expectedHeaders.push('上次报告');
  }
  if (!canonical && metric.summaries.join('|') !== ['共 14 件任务', '共 8 件任务', '共 7 件任务'].slice(0, expectedRows).join('|')) {
    failures.push('project summaries must report known task totals');
  }
  if (JSON.stringify(metric.headers) !== JSON.stringify(expectedHeaders)) {
    failures.push(`project table headings differ: ${JSON.stringify(metric.headers)}`);
  }
  if (!metric.freshness) failures.push('project freshness badge is missing');
  return failures;
}

// The third project has an older report but no current assessment. It must
// neither contribute to a zero-risk claim nor be labelled inactive.
export async function recordCanonicalProjects(page) {
  await settle(page);
  await page.getByTestId('projects-table').waitFor();
  // innerText flattens the DOM (links, fragments) into one string with incidental
  // whitespace; both sides are normalised the same way so the glyphs are compared.
  const flat = (text) => text.replace(/\s+/g, '');
  const lead = flat((await page.getByTestId('projects-lead').getByRole('link').allInnerTexts()).join('，'));
  assert.equal(lead, flat('4 个项目，至少 1 个有风险，1 个暂无本期报告，1 个刚接管'),
    'the lead distinguishes known risks from missing reports');
  const rows = page.locator('.projects-table tbody tr.ant-table-row');
  assert.equal(await rows.count(), 4, 'all four projects are visible');
  const statusTexts = [];
  for (let index = 0; index < 4; index += 1) {
    statusTexts.push((await rows.nth(index).locator('.obs-tag').allInnerTexts()).join(''));
  }
  assert.deepEqual(statusTexts, ['有风险', '正常', '', '刚接管'],
    'no invented status for an unassessed project');
  const sentences = [];
  const updatedTexts = [];
  for (let index = 0; index < 4; index += 1) {
    sentences.push((await rows.nth(index).locator('.projects-summary-text').innerText()).trim());
  }
  assert.deepEqual(sentences, [
    '接口第 3 版的复核拖了两天，页面联调在等',
    '试运行第二周，没有新问题',
    '共 7 件任务',
    '读到 4 条工作线，按验收核验过的是 0 项，有 4 个问题要回答',
  ], 'the project summaries use available facts');
  const wide = (page.viewportSize()?.width ?? 0) >= 1240;
  {
    for (let index = 0; index < 4; index += 1) {
      updatedTexts.push((await rows.nth(index).locator('.projects-update-time').innerText()).trim());
    }
    assert.deepEqual(updatedTexts, ['今天', '3 天前', '12 天前', '刚刚'],
      'the four report ages are preserved');
    // 报告超过一周 belongs to the third row alone.
    assert.equal(await page.locator('.projects-table .projects-update-note').count(), 1,
      'exactly one row is flagged 报告超过一周');
    assert.equal((await rows.nth(2).locator('.projects-update-note').innerText()).trim(), '报告超过一周');
  }
  const takeover = rows.nth(3).locator('.projects-project-name');
  assert.equal(await takeover.getAttribute('href'), '/takeover/TK-001');
  if (wide) {
    assert.equal((await rows.nth(3).locator('.projects-no-verified').innerText()).trim(),
      '接管后还没有按验收核验过的任务');
  } else {
    assert.match(await rows.nth(3).locator('.projects-project-cell').innerText(), /按验收核验过的是 0 项/);
  }
  const ownerMeta = [];
  for (let index = 0; index < 4; index += 1) {
    ownerMeta.push((await rows.nth(index).locator('.projects-project-meta').allInnerTexts()).join(''));
  }
  assert.deepEqual(ownerMeta, ['周宁 · 应用小组', '吴桐 · 平台小组', '郑岚 · 交付小组', ''],
    'only confirmed names and groups are listed');
  const search = page.getByRole('textbox', { name: '搜索项目、负责人或小组' });
  await search.fill('吴桐');
  await settle(page);
  assert.deepEqual(await rows.locator('.projects-project-name').allInnerTexts(), ['统一通知服务']);
  await rows.locator('.projects-project-name').press('Enter');
  await page.getByTestId('project-back').waitFor();
  await settle(page);
  assert.equal(await page.getByTestId('project-title').innerText(), '统一通知服务');
  await page.getByTestId('project-back').click();
  await search.waitFor();
  assert.equal(await search.inputValue(), '吴桐', 'returning from the project preserves the search');
  await search.fill('');
  await settle(page);
  return { lead, statusTexts, sentences, updatedTexts, ownerMeta };
}

export default {
  name: 'projects',
  reportKey: 'projectsGeometry',
  matches: (route) => route.name === 'projects' || route.name === 'projects-canonical',
  measure: projectsGeometry,
  check: checkProjectsGeometry,
  canonical: {
    reportKey: 'canonicalProjectsRecords',
    route: {
      name: 'projects-canonical',
      path: '/projects',
      run: async (page, recordCanonical) => {
        await settle(page);
        recordCanonical(await recordCanonicalProjects(page));
      },
    },
  },
};
