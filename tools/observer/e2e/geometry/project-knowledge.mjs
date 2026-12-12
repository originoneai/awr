import assert from 'node:assert/strict';
import { settle } from './shared.mjs';

export async function documentDetail(page) {
  await page.getByTestId('project-document-library').waitFor();
  await page.getByRole('button', { name: /读取全文|Read full/ }).first().click();
  await page.getByTestId('library-document-text').waitFor();
  await settle(page);
  const panel = await page.locator('.project-resources').boundingBox();
  const content = await page.locator('.document-library').boundingBox();
  assert.ok(content.x - panel.x >= 16 && panel.x + panel.width - content.x - content.width >= 16,
    'both the document list and the text are inset from the frame');
}

export default {
  name: 'project-knowledge',
  routeActions: {
    'project-knowledge': documentDetail,
  },
};
