// Browser fixture verification of product language and responsive layout, not business acceptance.
import assert from 'node:assert/strict';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { checkProductSurface, freshnessAt, mockObservation, runBrowserCheck } from './observation-browser-fixture.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const evidence = path.resolve(process.env.OBSERVER_EVIDENCE_DIR ?? path.join(root, '../../.local/observer-plan-check'));
const at = Date.now();
const digest = 'b'.repeat(64);
const internal = '01J00000000000000000000001', approverId = '01J00000000000000000000002';
const freshness = freshnessAt(at);
const overview = { ok: true, project: 'demo', works: [],
  workstreams: [{ id: 'development', title: 'Customer portal', external_key: 'portal' }],
  coverage: { scope: { status: 'succeeded', enumerated: 0, truncated: false, next_cursor: null, read_at_unix_ms: at },
    streams: [], works_enumerated: 0, works_total: 0, succeeded: 0, failed: 0, truncated: false }, freshness };
const planning = { items: [{ candidate_id: internal, candidate_digest: digest, draft_revision: 2,
  state: 'approved', author: { display_name: 'Maya' }, updated_at_unix_ms: at,
  baseline: { matches_current: true }, approval: { value: { actor_id: approverId, display_name: 'Kai', at_unix_ms: at, self_approved: false }, reason: null },
  publication: { value: null, reason: 'not_published' }, activation: { value: null, reason: 'not_applied' },
  current_diff: { counts: { added: 0, changed: 1, removed: 0, unchanged: 0 }, items: [{
    work_id: internal, title: 'Clarify customer sign-in requirements', kind: 'changed',
    fields: [{ field: 'scope_paths', before: { value: '/private/original' }, after: { value: '/private/implementation' } }],
  }] },
}], total: 1, next_cursor: null, as_of: { at_unix_ms: at } };
const sources = { items: [
  { source_position: 1, path: 'docs/GOALS.md', status: 'consistent', reason: null, expected_sha256: digest, current_sha256: digest },
  { source_position: 2, path: null, status: 'forbidden', reason: 'required_spec_forbidden', expected_sha256: null, current_sha256: null },
], total: 2, next_cursor: null, as_of: { at_unix_ms: at },
collection: { complete: false, required_total: 2, checked_at_unix_ms: at } };

await runBrowserCheck(root, evidence, async ({ page, language, width, baseUrl }) => {
  let hideApprover = false;
  await mockObservation(page, overview, {
    read(query) {
      assert.ok(['planning.candidates', 'sources.inspect'].includes(query.op), `Unexpected read: ${query.op}`);
      if (query.op === 'sources.inspect') return sources;
      const pageData = structuredClone(planning);
      if (hideApprover) pageData.items[0].approval.value.display_name = null;
      return pageData;
    },
  });
  await page.goto(`${baseUrl}/projects/demo?tab=plan`);
  await page.getByTestId('work-plan-diagnostics-toggle').click();
  const changes = page.getByTestId('plan-changes');
  const materials = page.getByTestId('plan-materials');
  await changes.getByText('Clarify customer sign-in requirements').waitFor();
  const approval = changes.getByText(language === 'zh-CN' ? /Kai 批准/ : /Approved by Kai/);
  await approval.waitFor();
  await changes.getByText(language === 'zh-CN' ? /Maya 提出/ : /Proposed by Maya/).waitFor();
  await materials.getByText(language === 'zh-CN' ? '部分资料需要处理' : 'Some documents need attention').waitFor();
  await materials.getByRole('button', { name: language === 'zh-CN' ? '刷新' : 'Refresh', exact: true }).click();
  await page.waitForFunction(() => !document.querySelector('.ant-spin-spinning'));
  const checkSurface = () => checkProductSurface(page, width, [internal, approverId, digest, 'scope_paths',
    'source_snapshot_id', 'required_spec_forbidden', '/private/original', '/private/implementation', '技术细节', 'Technical details']);
  const documentWidth = await checkSurface();
  const title = await page.getByTestId('project-title').evaluate((element) => {
    const style = getComputedStyle(element);
    const context = document.createElement('canvas').getContext('2d');
    context.font = `${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
    const naturalWidth = context.measureText(element.textContent).width;
    const bounds = element.getBoundingClientRect();
    return { width: bounds.width, height: bounds.height,
      minimumWidth: Math.min(naturalWidth, window.innerWidth - 96),
      lineHeight: parseFloat(style.lineHeight) || parseFloat(style.fontSize) * 1.5 };
  });
  assert.ok(title.width >= title.minimumWidth - 1, `Project name is squeezed at ${width}: ${JSON.stringify(title)}`);
  assert.ok(title.height <= title.lineHeight * 2, `Project name wraps excessively at ${width}: ${JSON.stringify(title)}`);
  assert.equal(await page.getByRole('button', { name: /Approve|Publish|Claim|批准|认领|发布/ }).count(), 0);
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.waitForFunction(() => window.scrollY === 0);
  const screenshot = path.join(evidence, `obs004-${language}-${width}.png`);
  await page.screenshot({ path: screenshot, fullPage: true });
  hideApprover = true;
  await changes.getByRole('button', { name: language === 'zh-CN' ? '刷新' : 'Refresh', exact: true }).click();
  await changes.getByText(language === 'zh-CN' ? /批准人姓名不可用/ : /Approver name unavailable/).waitFor();
  assert.equal(await approval.count(), 0);
  await checkSurface();
  return { document: documentWidth, title, screenshot, approver_and_missing_name_checked: true };
});
