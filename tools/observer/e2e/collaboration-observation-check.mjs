// Synthetic browser regression for product-only responsibility and dependency views.
import assert from 'node:assert/strict';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { checkProductSurface, freshnessAt, mockObservation, runBrowserCheck } from './observation-browser-fixture.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const evidence = path.resolve(process.env.OBSERVER_EVIDENCE_DIR ?? path.join(root, '../../.local/observer-collaboration-check'));
const id = suffix => `01J${'0'.repeat(22)}${suffix}`;
const work = id('1'), provider = id('2'), stream = id('3');
const digest = 'b'.repeat(64), at = Date.now();
const version = { receipt_id: id('4'), contract_hash: digest, source_snapshot_id: id('5') };
const freshness = freshnessAt(at);
const snapshot = { work_id: work, context_complete: true, contract_hash: digest, required_specs: [],
  visible_contract: { acceptance: ['Retain the latest customer filters'], goals: ['Deliver the customer portal'] },
  observation: { runtime: { state: 'claimed' }, observed_at_unix_ms: at,
    responsibility: { owner: id('6'), owner_name: 'Lin Chen', pending: { person_id: id('7') }, pending_name: 'Shen Lan',
      current_executor: { person_id: id('8'), agent_id: id('9') }, executor_person_name: 'Zhou Ning', executor_agent_name: 'Delivery assistant' },
    claim: { id: id('A'), lease_live: true },
    progress: { phase: 'implementing', summary: 'The customer list keeps the latest selected filters',
      origin: { actor_name: 'Review assistant' }, reported_at_unix_ms: at, stale: false },
  } };
const overview = { ok: true, project: 'demo', works: [{ key: work, workstream_id: stream,
  title: 'Build the customer portal', status: 'claimed', owner_person: null, agent: null,
  next_step: null, detail_loaded: false, contract_hash: digest }],
  workstreams: [{ id: stream, title: 'Customer portal' }],
  coverage: { scope: { status: 'succeeded', enumerated: 1, truncated: false, next_cursor: null, read_at_unix_ms: at },
    streams: [], works_enumerated: 1, works_total: 1, succeeded: 1, failed: 0, truncated: false }, freshness };
const handoff = { handoff_id: id('B'), kind: 'execution', effective_status: 'expired', pending: false, expired: true,
  from_display_name: 'Lin Chen', to_display_name: 'Shen Lan', updated_at_unix_ms: at, expires_at_unix_ms: at - 1000 };

await runBrowserCheck(root, evidence, async ({ page, language, width, baseUrl }) => {
  const reads = [];
  let changed = false, denied = false, missingReport = null;
  await mockObservation(page, overview, {
    read(query) {
      reads.push(query);
      let data;
      if (query.op === 'work.snapshot') {
        assert.equal(query.work_id, work);
        data = missingReport ? { ...snapshot, observation: { ...snapshot.observation,
          progress: null, missing: { progress: missingReport } } } : snapshot;
      } else if (query.op === 'handoff.list') data = { items: [handoff], total: 1, next_cursor: null, as_of: { at_unix_ms: at } };
      else if (query.op === 'dependencies.list') {
        const current = changed ? { ...version, receipt_id: id('C') } : version;
        data = { items: [{ work_id: work, work_title: 'Build the customer portal', provider_work_id: provider,
          provider_title: 'Deliver the customer API', dependency_position: 1, version_policy: 'current_contract',
          review_assurance: { cross_workstream: { review_assurance: 'team_independent', version_policy: 'current_contract' } },
          required_version: current, available_version: current, adopted_version: current, consumed_version: version,
          adoption_valid: true, validity: changed ? 'upstream_changed' : 'valid', reason: changed ? 'execution_inputs_changed' : null,
          missing: {} }], total: 1, next_cursor: null, as_of: { at_unix_ms: at } };
      } else throw new Error(`Unexpected read ${query.op}`);
      return denied && query.op === 'dependencies.list'
        ? { ok: false, error: { code: 'Forbidden', message: 'private-upstream-diagnostic' } }
        : data;
    },
  });
  async function checkSurface() {
    assert.equal(await page.locator('details,[data-testid="technical-details"]').count(), 0);
    return checkProductSurface(page, width, [work, provider, stream, digest, version.receipt_id, id('C'),
      id('6'), id('7'), id('8'), id('9'), id('A'), id('B'), 'not_reported_by_client',
      'contract_hash', 'current_contract', 'lease_live', 'private-upstream-diagnostic', 'permission_restricted']);
  }

  await page.goto(`${baseUrl}/projects/demo?tab=deps`);
  await page.getByTestId('project-deps-view-details').click();
  const detail = page.getByTestId('dependency-detail');
  await detail.getByText(language === 'zh-CN' ? '与已采用成果一致' : 'Matches the adopted result', { exact: true }).waitFor();
  const dependencyShot = path.join(evidence, `obs005-dependencies-${language}-${width}.png`);
  await checkSurface();
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.waitForFunction(() => window.scrollY === 0);
  await page.screenshot({ path: dependencyShot, fullPage: true, animations: 'disabled' });
  // Observe the normal poll on this open page so stale details cannot survive a denial.
  changed = true;
  await detail.getByText(language === 'zh-CN' ? '与当前采用的成果不同' : 'Differs from the currently adopted result', { exact: true }).waitFor();
  await checkSurface();
  denied = true;
  await page.getByTestId('state-forbidden').waitFor();
  assert.equal(await detail.count(), 0);
  await page.getByTestId('project-title').waitFor();
  await checkSurface();

  denied = false;
  await page.goto(`${baseUrl}/projects/demo?tab=plan&work=${work}`);
  const collaboration = page.getByTestId('plan-detail').getByRole('tab', {
    name: language === 'zh-CN' ? '协作与依赖' : 'Collaboration', exact: true,
  });
  await collaboration.click();
  const people = page.getByTestId('work-responsibility');
  for (const name of ['Lin Chen', 'Shen Lan', 'Zhou Ning', 'Delivery assistant', 'Review assistant']) {
    await people.getByText(name, { exact: true }).waitFor();
  }
  await people.getByText(language === 'zh-CN' ? '执行交接 · 已过期' : 'Execution handoff · Expired', { exact: true }).waitFor();
  const responsibilityShot = path.join(evidence, `obs005-responsibility-${language}-${width}.png`);
  const documentWidth = await checkSurface();
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.waitForFunction(() => window.scrollY === 0);
  await page.screenshot({ path: responsibilityShot, fullPage: true, animations: 'disabled' });
  const unavailable = language === 'zh-CN' ? '暂无可显示的进度汇报' : 'No progress report to display';
  const absent = language === 'zh-CN' ? '还没有进度汇报' : 'No progress reported yet';
  for (const [reason, expected, wrong] of [
    ['permission_restricted', unavailable, absent],
    ['not_reported_by_client', absent, unavailable],
  ]) {
    missingReport = reason;
    await page.reload();
    await collaboration.click();
    await people.getByText(expected, { exact: true }).waitFor();
    assert.equal(await people.getByText(wrong, { exact: true }).count(), 0);
    assert.equal(await people.getByText('Review assistant').count(), 0);
    await checkSurface();
  }
  assert.ok(reads.every(query => ['dependencies.list', 'work.snapshot', 'handoff.list'].includes(query.op)));
  return { document_width: documentWidth, dependency_screenshot: dependencyShot,
    responsibility_screenshot: responsibilityShot, version_change_observed: true, denial_stays_local: true, report_visibility_checked: true, read_count: reads.length };
});
