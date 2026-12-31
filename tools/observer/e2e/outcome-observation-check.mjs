// Synthetic browser regression for review navigation, current acceptance and product language.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { checkProductSurface, freshnessAt, mockObservation, runBrowserCheck } from './observation-browser-fixture.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const evidence = path.resolve(process.env.OBSERVER_EVIDENCE_DIR ?? path.join(root, '../../.local/observer-outcome-check'));
const id = (suffix) => `01J${'0'.repeat(22)}${suffix}`;
const work = id('1'), latest = id('2'), earlier = id('3'), evidenceId = id('4');
const execution = id('5'), claim = id('6'), artifact = id('7'), completion = id('8');
const contract = 'b'.repeat(64);
const reviewer = id('C'), actor = id('D');
const runtime = { state: 'completed', selected_completion_id: completion };
const executionHealth = { state: 'completed', reason: 'recorded_completion', needs_attention: false,
  wait_review_due: false, wait_since_unix_ms: null };
const at = Date.now();
const report = 'Customer filters remain selected when an earlier request finishes last. The updated behavior passed review.';
const digest = createHash('sha256').update(report).digest('hex');
const freshness = freshnessAt(at);
const snapshot = {
  work_id: work, contract_hash: contract, runtime, required_specs: [],
  visible_contract: { acceptance: ['Keep the latest customer filter selection', 'Preserve the selected result during overlapping requests'] },
  observation: { work_id: work, workstream_id: 'development', contract_hash: contract, runtime,
    execution_health: executionHealth,
    collaboration: { delivery_required: false, candidate: null,
      review: { id: latest, state: 'approved' }, integration: null,
      source_state: { observation: 'observed', source_synchronized: true },
      verification: [{ check: 'Race condition handling', outcome: 'passed' }], facts_truncated: false } },
};
const reviews = Object.fromEntries([earlier, latest].map(round => [round, {
  work_id: work, round_id: round, round_index: round === latest ? 2 : 1,
  state: round === latest ? 'approved' : 'rejected', contract_hash: round === latest ? contract : 'a'.repeat(64),
  evidence_id: round === latest ? evidenceId : id('9'), execution_id: round === latest ? execution : id('A'),
  evidence_provenance: { author_self_report: true, review_contract_matches_current: round === latest,
    execution_consistency: { independent_verification: false } },
  submission: { delivery_required: false, candidate_current: false, artifacts: [] },
  decisions: [{ decision: round === latest ? 'approve' : 'reject', human_approval: false,
    reviewer_actor_id: actor, reviewer_person_id: reviewer, reviewer_role: 'agent_reviewer',
    decision_id: round === latest ? id('E') : id('G'), reviewer_display_name: 'Dana Wu',
    independence_kind: 'agent_review', approval_basis: 'agent_review', decided_at_unix_ms: at,
    reason: round === latest ? `The selected result stays visible after delivery.finalize ${work}.`
      : 'An older response replaced the current selection. Keep the latest selected result.' }],
  findings: { findings: [] },
}]));
const overview = { ok: true, project: 'demo', works: [{ key: work, title: 'Preserve selected customer filters',
  status: 'completed', workstream_id: 'development', owner_person: null, agent: null, next_step: null,
  detail_loaded: false, contract_hash: contract }], workstreams: [{ id: 'development', title: 'Customer portal' }],
  coverage: { scope: { status: 'succeeded', enumerated: 1, truncated: false, next_cursor: null, read_at_unix_ms: at },
    streams: [], works_enumerated: 1, works_total: 1, succeeded: 1, failed: 0, truncated: false }, freshness };

await runBrowserCheck(root, evidence, async ({ page, language, width, baseUrl }) => {
  const reads = [];
  let historyFailure = null;
  let missingBinding = false;
  // A directory label cannot override the name disclosed on this decision.
  const members = [{ personId: reviewer, displayName: 'Old directory name' }];
  let missingReviewer = false;
  const rounds = Object.values(reviews).map(review => ({
    id: review.round_id, taskId: work, roundIndex: review.round_index, state: review.state,
    current: review.round_id === latest, reviewerActorId: actor, reviewerPersonId: reviewer,
    reviewerRole: 'agent_reviewer', decidedAtUnixMs: at,
  }));
  await mockObservation(page, overview, {
    slices: { members, reviewRounds: rounds, executionHealth },
    activity(url) {
      assert.equal(url.searchParams.get('work_id'), work);
      return { ok: true, data: { scope: 'self', next_cursor: null, items: [{ id: 'private-event',
        action: 'session.checkpoint', actor_id: id('B'), work_id: work, created_at_unix_ms: at,
        result: 'unknown' }], chat_text_collected: false, tool_io_collected: false } };
    },
    read(query) {
      reads.push(query);
      let data;
      if (query.op === 'work.snapshot') data = snapshot;
      else if (query.op === 'review.inspect') {
        assert.equal(query.work_id, work);
        assert.ok(Object.hasOwn(reviews, query.review_round_id));
        const review = structuredClone(reviews[query.review_round_id]);
        if (missingReviewer) delete review.decisions[0].reviewer_display_name;
        data = { review };
      } else if (query.op === 'review.rounds') {
        data = { work_id: work, items: [earlier, latest].map((round, index) => ({
          round_id: round, round_index: index + 1, round_position: index + 1, readable: true,
          state: round === latest ? 'approved' : 'rejected', contract_matches_current: round === latest,
          reviewer_role: 'agent_reviewer', decided_at_unix_ms: at, reviewer_actor_id: actor,
          reviewer_person_id: reviewer, current_candidate: round === latest,
          reason_first_line: reviews[round].decisions[0].reason,
        })), total: 2, next_cursor: null, as_of: { at_unix_ms: at } };
      } else if (query.op === 'completion.inspect') data = { selected_completion_id: completion, runtime_state: 'completed',
        completion: { receipt_id: completion, contract_hash: contract, evidence_id: evidenceId, execution_id: execution,
          approved_by: { review_round_id: latest, independence_kind: 'agent_review' } } };
      else if (query.op === 'delivery.inspect') data = { delivery: { work_id: work, awr_acceptance: { complete: true, runtime_state: 'completed', selected_completion_id: completion } } };
      else if (query.op === 'evidence.inspect') data = { evidence: { evidence_id: query.evidence_id,
        artifact_id: artifact, artifact_digest: digest } };
      else if (query.op === 'execution.inspect') data = { execution_id: query.execution_id, claim_id: claim };
      else if (query.op === 'claim.inspect') data = { claim_id: claim };
      else if (query.op === 'delivery.source.status') data = { source_synchronized: true, cursor_current: true, projection_current: true };
      else if (query.op === 'lessons.list') data = { work_id: work, items: [], next_cursor: null, truncated: false };
      else if (query.op === 'artifact.content') {
        assert.equal(query.work_id, work);
        assert.equal(query.artifact_id, artifact);
        assert.equal(query.expected_sha256, digest);
        data = { artifact_id: artifact, work_id: work, text: report, sha256: digest, byte_length: Buffer.byteLength(report) };
      } else if (['delivery.neutral.inspect', 'delivery.submission.describe', 'delivery.exports'].includes(query.op)) data = { work_id: work, items: [] };
      else throw new Error(`Unexpected read ${query.op}`);
      if (query.op === 'completion.inspect' && missingBinding) delete data.completion.contract_hash;
      return query.op === 'review.rounds' && historyFailure
        ? { ok: false, error: { code: historyFailure, message: 'private-upstream-diagnostic' } }
        : data;
    },
  });
  await page.goto(`${baseUrl}/projects/demo?tab=acceptance&work=${work}`);
  const checkSurface = () => checkProductSurface(page, width, [work, latest, earlier, contract, digest,
    execution, claim, completion, reviewer, actor, artifact, evidenceId, id('E'), id('G'), 'delivery.finalize', 'session.checkpoint',
    'ReadTimeout', 'private-upstream-diagnostic']);
  const chain = page.getByTestId('acceptance-evidence-chain');
  const completeText = language === 'zh-CN' ? '已按约定结项' : 'Closed under the agreed criteria';
  await chain.getByText(completeText, { exact: true }).waitFor();
  await page.getByTestId('outcome-review-history').getByRole('button', { name: language === 'zh-CN' ? '第 1 次复核' : 'Review 1', exact: true }).click();
  await page.getByTestId(`acceptance-review-${earlier}`).getByText(reviews[earlier].decisions[0].reason, { exact: true }).waitFor();
  await checkSurface();
  await chain.getByText(completeText, { exact: true }).waitFor();
  assert.equal(await page.getByTestId('acceptance-completion-conflict').count(), 0);
  const historyShot = path.join(evidence, `obs006-history-${language}-${width}.png`);
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.waitForFunction(() => window.scrollY === 0);
  await page.screenshot({ path: historyShot, fullPage: true });
  await page.getByRole('button', { name: language === 'zh-CN' ? '返回最近一次复核' : 'Return to latest review', exact: true }).click();
  assert.equal(reads.filter(query => query.op === 'artifact.content').length, 0);
  await page.getByTestId(`acceptance-review-${latest}`).getByTestId('completion-independence').waitFor();
  await page.getByTestId(`artifact-expand-${artifact}`).click();
  await page.getByTestId(`artifact-read-content-${artifact}`).getByText(report, { exact: true }).waitFor();
  await page.getByTestId(`artifact-digest-${artifact}`).getByText(language === 'zh-CN' ? '内容已核对' : 'Content checked', { exact: true }).waitFor();
  await checkSurface();
  // The open page polls for changes. The retry button appears only after a failed read.
  historyFailure = 'ReadTimeout';
  await page.getByText(language === 'zh-CN' ? '复核历程暂时读取不到' : 'Review history cannot be loaded right now', { exact: true }).waitFor();
  await chain.getByText(completeText, { exact: true }).waitFor();
  const documentWidth = await checkSurface();
  const screenshot = path.join(evidence, `obs006-${language}-${width}.png`);
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.waitForFunction(() => window.scrollY === 0);
  await page.screenshot({ path: screenshot, fullPage: true });
  historyFailure = 'Forbidden';
  await page.getByRole('button', { name: language === 'zh-CN' ? '刷新复核历程' : 'Refresh review history', exact: true }).click();
  await page.getByTestId('state-forbidden').waitFor();
  await chain.getByText(completeText, { exact: true }).waitFor();
  assert.equal(await page.getByTestId('outcome-review-history').count(), 0);
  await checkSurface();
  historyFailure = null;
  missingBinding = true;
  await page.reload();
  await page.getByTestId('delivery-step-acceptance').getByText(language === 'zh-CN' ? '结果未知' : 'Outcome unknown', { exact: true }).waitFor();
  assert.equal(await page.getByTestId('completion-independence').count(), 0);
  await checkSurface();

  missingBinding = false;
  await page.getByTestId('acceptance-detail-task-link').click();
  const records = page.getByRole('tab', { name: language === 'zh-CN' ? '评审与记录' : 'Reviews', exact: true });
  await records.click();
  const decision = page.getByTestId('review-decision');
  await decision.getByText(language === 'zh-CN' ? '复核人 Dana Wu' : 'Reviewed by Dana Wu', { exact: true }).waitFor();
  await decision.getByText(language === 'zh-CN' ? '复核说明暂不可见' : 'Review explanation unavailable', { exact: true }).waitFor();
  await checkSurface();
  const reviewerShot = path.join(evidence, `obs006-reviewer-${language}-${width}.png`);
  await page.screenshot({ path: reviewerShot, fullPage: true, animations: 'disabled' });
  assert.ok(!(await decision.innerText()).includes('Old directory name'));
  missingReviewer = true;
  await page.reload();
  await records.click();
  await decision.getByText(language === 'zh-CN' ? '复核人姓名暂不可见' : 'Reviewer name unavailable', { exact: true }).waitFor();
  assert.doesNotMatch(await decision.innerText(), /Dana Wu|Old directory name/);
  await checkSurface();
  return { document: documentWidth, history_screenshot: historyShot, screenshot,
    reviewer_screenshot: reviewerShot, reviewer_from_decision: true, missing_reviewer_withheld: true,
    missing_completion_unknown: true, history_forbidden_is_local: true, reads: reads.length };
});
