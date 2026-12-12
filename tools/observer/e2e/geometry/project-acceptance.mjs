import assert from 'node:assert/strict';
import { settle } from './shared.mjs';

export async function acceptanceDetail(page) {
  await page.getByTestId('acceptance-evidence-chain').waitFor();
  await settle(page);
  assert.equal(await page.getByTestId('acceptance-table').count(), 0, 'the list must not follow the selected result');
  assert.equal(await page.getByTestId('acceptance-detail-back').isVisible(), true);
  assert.equal(await page.getByTestId('delivery-step-review').innerText(), '模拟成员复核通过');
  for (const key of ['business', 'external']) {
    assert.equal(await page.getByTestId('delivery-step-' + key).innerText(), '尚不能确认');
  }
  await page.getByTestId('acceptance-review-round-t-101-2').waitFor();
  await page.getByRole('button', { name: /第 1 次复核|Review 1/ }).click();
  await page.getByTestId('acceptance-review-round-t-101-1').waitFor();
  await page.getByRole('button', { name: /返回最近一次复核|Return to latest review/ }).click();
  await page.getByTestId('acceptance-review-round-t-101-2').waitFor();
  await page.locator('[data-testid^="artifact-expand-"]').first().click();
  await page.locator('[data-testid^="artifact-read-content-"]').first().waitFor();
  await page.locator('[data-testid^="artifact-digest-"]').first().waitFor();
  await settle(page);
}

export default {
  name: 'project-acceptance',
  routeActions: {
    'project-acceptance': acceptanceDetail,
  },
};
