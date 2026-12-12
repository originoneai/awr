import assert from 'node:assert/strict';
import { settle } from './shared.mjs';

async function projectOverview(page) {
  const questions = page.getByTestId('project-waiting-answer-item');
  await questions.first().waitFor();
  await settle(page);
  assert.equal(await questions.count(), 2);
  assert.match(await questions.first().innerText(), /空状态要不要显示引导文案[\s\S]*等我回答/);
  assert.equal(await questions.first().getAttribute('data-personal'), 'true');
  assert.match(await questions.last().innerText(), /等周宁回答/);
  assert.equal(await questions.last().getAttribute('data-personal'), null);
  const { y, height } = await questions.first().boundingBox();
  assert.ok(height >= 44 && y + height <= page.viewportSize().height, 'my decision is visible on the first screen');
  for (const id of ['project-map-link', 'project-plan-link', 'project-deps-link']) {
    assert.equal(await page.getByTestId(id).isVisible(), true);
  }
  const original = page.url();
  await questions.first().press('Enter');
  await page.getByTestId('inbox-focus').waitFor();
  assert.equal(await page.getByTestId('inbox-not-mine').count(), 0);
  assert.match(await page.getByTestId('inbox-focus').innerText(), /空状态要不要显示引导文案/);
  await page.locator('.inbox-page > a').press('Enter');
  await page.waitForURL(original);
  await questions.first().waitFor();
  await settle(page);
}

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
    'project-overview': projectOverview,
    'project-plan': planDetail,
  },
};
