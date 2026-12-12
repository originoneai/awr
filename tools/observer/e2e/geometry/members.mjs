import assert from 'node:assert/strict';
import { createEqual, settle } from './shared.mjs';

export async function membersGeometry(page) {
  await page.getByTestId('member-table').waitFor();
  await page.getByTestId('managed-members').waitFor();
  return page.evaluate(() => {
    const read = (selector) => {
      const element = document.querySelector(selector);
      if (!element) return null;
      const style = getComputedStyle(element);
      const rect = element.getBoundingClientRect();
      return {
        width: rect.width,
        height: rect.height,
        paddingTop: style.paddingTop,
        paddingBottom: style.paddingBottom,
        paddingLeft: style.paddingLeft,
        paddingRight: style.paddingRight,
        marginBottom: style.marginBottom,
        gap: style.gap,
        borderRadius: style.borderRadius,
        fontSize: style.fontSize,
        lineHeight: style.lineHeight,
        fontWeight: style.fontWeight,
      };
    };
    return {
      header: read('.obs-page-header'),
      lead: read('.members-lead'),
      accessRows: document.querySelectorAll('.managed-members tr.ant-table-row').length,
      controls: [...document.querySelectorAll('.members-page button, .members-page a')].filter((el) => el.offsetWidth > 0)
        .map((el) => el.getBoundingClientRect().height),
      cards: [...document.querySelectorAll('.members-section tr.ant-table-row')].map((row) => {
        const style = getComputedStyle(row);
        return {
          columns: style.gridTemplateColumns.split(' ').length,
          padding: style.paddingLeft,
          gap: style.gap,
          clipped: [...row.cells].some((cell) => cell.scrollWidth > cell.clientWidth || cell.scrollHeight > cell.clientHeight),
        };
      }),
      section: read('.members-section'),
      sectionHead: read('.members-section .ant-card-head'),
      sectionTitle: read('.members-section .obs-section-title'),
      tableHead: read('.members-table thead th'),
      firstTableHead: read('.members-table thead th:first-child'),
      avatar: read('.members-table tbody .members-avatar'),
      who: read('.members-table tbody .members-who'),
      chip: read('.members-table tbody .members-chip'),
      navigation: read('.members-table tbody .obs-table-arrow-column'),
      note: read('.members-pnote'),
      borderCollapse: getComputedStyle(document.querySelector('.members-table table')).borderCollapse,
      fixedArrows: document.querySelectorAll('.members-table .ant-table-cell-fix-end').length,
      count: document.querySelector('[data-testid="members-section-count"]')?.textContent ?? null,
      rows: document.querySelectorAll('.members-table tbody tr.ant-table-row').length,
      headers: [...document.querySelectorAll('.members-table thead th')].map((element) => element.textContent).filter(Boolean),
    };
  });
}

export function checkMembersGeometry(metric, compact) {
  const failures = [];
  const equal = createEqual(failures);
  equal(metric.header?.paddingTop, compact ? 16 : 24, 'members header top padding');
  equal(metric.header?.paddingBottom, compact ? 12 : 16, 'members header bottom padding');
  equal(metric.lead?.paddingTop, 8, 'members lead top padding');
  equal(metric.lead?.paddingLeft, 20, 'members lead left padding');
  equal(metric.lead?.gap, 8, 'members lead gap');
  equal(metric.lead?.fontSize, 14, 'members lead size');
  equal(metric.accessRows, 4, 'authorized members in the selected project');
  if (compact) {
    equal(metric.cards.length, metric.rows + metric.accessRows, 'mobile member cards');
    for (const card of metric.cards) {
      equal(card.columns, 1, 'member card columns');
      equal(card.padding, 20, 'member card padding');
      equal(card.gap, 8, 'member card gap');
      if (card.clipped) failures.push('member card text is clipped');
    }
    if (!metric.controls.length || metric.controls.some((height) => height < 44)) failures.push('member control below 44px');
  }
  equal(metric.section?.borderRadius, 16, 'members section radius');
  equal(metric.sectionHead?.height, compact ? 61 : 48, 'members section heading height');
  equal(metric.sectionHead?.paddingLeft, 20, 'members section heading padding');
  equal(metric.sectionTitle?.fontSize, 16, 'members section title size');
  equal(metric.sectionTitle?.lineHeight, 20, 'members section title line height');
  // The collapsed table shares half its 1px border with the first mobile card.
  equal(metric.tableHead?.height, compact ? 44.5 : 40, 'members table heading height');
  equal(metric.tableHead?.fontSize, 12, 'members table heading font size');
  equal(metric.firstTableHead?.paddingLeft, compact ? 16 : 20, 'members first table heading padding');
  equal(metric.avatar?.width, 28, 'members avatar width');
  equal(metric.avatar?.height, 28, 'members avatar height');
  equal(metric.who?.gap, 10, 'members avatar/name gap');
  if (!compact) {
    equal(metric.chip?.height, 22, 'members Agent chip height');
    equal(metric.chip?.fontSize, 12, 'members Agent chip font size');
    equal(metric.chip?.paddingLeft, 8, 'members Agent chip padding');
    equal(metric.chip?.gap, 6, 'members Agent chip gap');
    equal(metric.chip?.borderRadius, 6, 'members Agent chip radius');
  }
  equal(metric.navigation?.width, compact ? 0 : 36, 'members navigation column width');
  equal(metric.note?.paddingTop, 12, 'members note vertical padding');
  equal(metric.note?.paddingLeft, 20, 'members note horizontal padding');
  equal(metric.note?.fontSize, 14, 'members note font size');
  equal(metric.note?.lineHeight, 20, 'members note line height');
  equal(metric.count, metric.rows, 'members section count versus visible rows');
  const expectedHeaders = compact
    ? ['成员', '小组 · 职责', '现在在做', '等本人处理的']
    : ['成员', '小组 · 职责', '现在在做', '参与工作的助手', '等本人处理的'];
  if (JSON.stringify(metric.headers) !== JSON.stringify(expectedHeaders)) failures.push(`members table headings differ: ${JSON.stringify(metric.headers)}`);
  if (metric.borderCollapse !== 'collapse') failures.push(`members table border model: ${metric.borderCollapse}`);
  if (metric.fixedArrows !== 0) failures.push(`members navigation must scroll with the prototype table, fixed cells: ${metric.fixedArrows}`);
  return failures;
}

async function deniedMembers(page) {
  await page.getByTestId('state-forbidden').waitFor();
  assert.equal(await page.locator('.members-page, .members-table, .managed-members, nav a[href^="/members"]').count(), 0);
  assert.doesNotMatch(await page.locator('main').innerText(), /周宁|林悦|陈宇|许宁|吴桐|赵衡|郑岚|何川/);
}

export async function recordCanonicalMembers(page) {
  await settle(page);
  await page.getByTestId('member-table').waitFor();
  await page.getByTestId('managed-members').waitFor();
  const rows = page.locator('.members-table tbody tr.ant-table-row');
  const access = page.locator('.managed-members tbody tr.ant-table-row');
  const names = await rows.locator('.members-name').allInnerTexts();
  const groups = await rows.locator('.members-group-cell > :first-child').allInnerTexts();
  const duties = await rows.locator('.members-group-cell > :last-child').allInnerTexts();
  assert.deepEqual(groups, ['应用小组', '应用小组', '应用小组', '平台小组']);
  const pending = await rows.locator('[data-testid^="member-pending-"]').allInnerTexts();
  assert.deepEqual(names, ['周宁', '林悦', '陈宇', '许宁'], 'only project members are visible');
  assert.deepEqual(await access.locator('.members-name').allInnerTexts(), names);
  assert.match(await access.nth(1).innerText(), /开发 \/ 管理员[\s\S]+前端 · 查看 \/ 修改 \/ 管理/);
  assert.match(await access.nth(2).innerText(), /后端 · 查看 \/ 修改/);
  assert.doesNotMatch(await access.nth(2).innerText(), /前端|管理/);
  assert.match(await access.nth(3).innerText(), /复核[\s\S]+验证 · 查看/);
  assert.doesNotMatch(await access.nth(3).innerText(), /修改|管理/);
  assert.deepEqual(duties, ['小组负责人', '开发', '开发', '复核']);
  assert.deepEqual(pending, ['1 件', '1 件', '没有', '3 件']);
  assert.equal((await rows.nth(3).locator('[data-testid^="member-doing-"]').innerText()).trim(),
    '复核“接口第 3 版”等 3 件');
  assert.equal(await page.getByTestId('members-section-count').innerText(), '4');
  assert.equal(await page.getByTestId('members-summary-groups').innerText(), '2 个小组');
  assert.equal(await page.locator('.obs-page-subtitle').innerText(), '订单协作平台');
  await rows.nth(3).locator('[data-testid^="member-pending-"]').press('Enter');
  await page.getByTestId('members-detail').waitFor();
  assert.equal(await page.getByTestId('members-detail-row').count(), 3);
  await page.goBack();
  await settle(page);
  return { names, duties, pending };
}

export default {
  name: 'members',
  reportKey: 'membersGeometry',
  matches: (route) => route.name === 'members-canonical',
  routeActions: {
    members: deniedMembers,
    'members-chooser': async (page) => {
      await page.getByText('当前没有可查看的项目', { exact: true }).waitFor();
      assert.equal(await page.locator('.members-page, [data-testid="scope-switcher"]').count(), 0);
    },
  },
  measure: membersGeometry,
  check: checkMembersGeometry,
  canonical: {
    reportKey: 'canonicalMembersRecords',
    route: {
      name: 'members-canonical',
      path: '/members?scope=P-001',
      run: async (page, recordCanonical) => {
        await settle(page);
        recordCanonical(await recordCanonicalMembers(page));
        const original = page.url();
        for (const scope of ['P-002', 'P-003']) {
          await page.goto(new URL('/members?scope=' + scope, original).href);
          await deniedMembers(page);
        }
        await page.goto(original);
        await page.getByTestId('member-table').waitFor();
        await settle(page);
      },
    },
  },
};
