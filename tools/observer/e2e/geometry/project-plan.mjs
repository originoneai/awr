import assert from 'node:assert/strict';
import { settle } from './shared.mjs';

export async function planDetail(page) {
  await page.waitForURL('**/tasks/T-101?scope=P-001');
  await page.getByTestId('task-delivery').waitFor();
  await settle(page);
  const goalReads = (await page.requests()).filter((request) =>
    new URL(request.url()).pathname === '/api/team/read' && request.postDataJSON()?.query?.op === 'goals.list');
  assert.equal(goalReads.length, 1, 'the old link redirects before the project view starts duplicate reads');
  assert.equal(await page.locator('main h1').innerText(), '订单查询接口');
  assert.match(await page.getByTestId('task-detail-owner').innerText(), /陈宇/);
  assert.equal(await page.getByTestId('delivery-step-review').innerText(), '模拟成员复核通过');
  assert.equal(await page.getByTestId('delivery-step-human').innerText(), '未记录');
  for (const key of ['business', 'external']) {
    assert.equal(await page.getByTestId('delivery-step-' + key).innerText(), '尚不能确认');
  }
  await page.locator('.obs-page-back').click();
  await page.waitForURL('**/projects/P-001?tab=plan');
  await page.getByTestId('work-plan-page').waitFor();
  await page.getByTestId('plan-status-T-101').waitFor();
  await settle(page);
  assert.deepEqual(await page.locator('.project-tabs [role="tab"]').allInnerTexts(), ['进展', '成果', '资料']);
  assert.equal(await page.locator('.project-tabs [aria-selected="true"]').innerText(), '进展');
}

export default {
  name: 'project-plan',
  routeActions: {
    'project-plan': planDetail,
  },
};
