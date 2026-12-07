/**
 * github-pr-snapshot-v1 recognition on the project map: identity, derived status,
 * filters, detail badge, and unchanged ledger keys.
 *
 * Run: node --test test/github-pr-map.test.js
 */

'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const h = require('./fixtures/project-map/helpers.js');
const githubPr = require('../public/project-map/github-pr.js');
const modelLib = require('../public/project-map/model.js');
const detail = require('../public/project-map/detail.js');
const demo = require('../public/project-map/demo.js');
const page = require('../public/project-map/page.js');
const interaction = require('../public/project-map/interact.js');
const miniDom = require('./fixtures/project-map/mini-dom.js');

test('parseGithubPrKey accepts adapter identities and rejects ledger keys', () => {
  assert.deepEqual(githubPr.parseGithubPrKey('example-org/widgets#517'), {
    owner: 'example-org', repo: 'widgets', number: 517,
    identity: 'example-org/widgets#517', repoKey: 'example-org/widgets',
  });
  assert.equal(githubPr.parseGithubPrKey('DEMO-A-001'), null);
  assert.equal(githubPr.parseGithubPrKey('widgets#517'), null);
  assert.equal(githubPr.parseGithubPrKey('example-org/widgets'), null);
});

test('deriveGithubPrStatus mirrors the adapter status table', () => {
  const cases = [
    [{ key: 'o/r#1', status: 'draft', next_action: githubPr.NEXT.draft }, 'draft'],
    [{ key: 'o/r#2', status: 'blocked', next_action: githubPr.NEXT.waiting_review, blocker: 'Waiting for review.' }, 'waiting_review'],
    [{ key: 'o/r#3', status: 'in_progress', next_action: githubPr.NEXT.changes_requested }, 'changes_requested'],
    [{ key: 'o/r#4', status: 'blocked', next_action: githubPr.NEXT.approved_waiting_merge, blocker: 'Approved; waiting for a maintainer to merge.' }, 'approved_waiting_merge'],
    [{ key: 'o/r#5', status: 'completed' }, 'merged'],
    [{ key: 'o/r#6', status: 'cancelled' }, 'cancelled'],
  ];
  for (const [node, expected] of cases) {
    assert.equal(githubPr.deriveGithubPrStatus(node), expected, expected);
  }
  assert.equal(githubPr.deriveGithubPrStatus({ key: 'DEMO-A-001', status: 'blocked' }), null);
  assert.equal(githubPr.deriveGithubPrStatus({ key: 'o/r#9', status: 'planned' }), null);
});

test('familyOf lanes github-pr keys by owner/repo', () => {
  assert.equal(modelLib.familyOf('example-org/widgets#101'), 'example-org/widgets');
  assert.equal(modelLib.familyOf('DEMO-A-001'), 'DEMO-A');
});

test('demo PR lane covers every derived filter and leaves ledger nodes without PR fields', () => {
  const t = h.tFor('en');
  const { snapshot, config } = demo.buildDemo(t);
  const model = modelLib.loadModel(snapshot, config);
  const byStatus = Object.fromEntries(githubPr.PR_STATUSES.map((s) => [s, null]));
  for (const n of model.nodes.values()) {
    if (n.prStatus) byStatus[n.prStatus] = n.id;
  }
  for (const status of githubPr.PR_STATUSES) {
    assert.ok(byStatus[status], `missing demo node for ${status}`);
    assert.match(byStatus[status], /^example-org\/widgets#/);
  }
  const ledger = model.nodes.get('DEMO-A-004');
  assert.equal(ledger.prIdentity, null);
  assert.equal(ledger.prStatus, null);
  assert.equal(model.nodes.get('example-org/widgets#102').lane, 'GITHUB');
});

test('details show the GitHub PR badge and summary rows', () => {
  const t = h.tFor('en');
  const { snapshot, config } = demo.buildDemo(t);
  const model = modelLib.loadModel(snapshot, config);
  const d = detail.detailData(model, 'example-org/widgets#104', t);
  assert.equal(d.prIdentity, 'example-org/widgets#104');
  assert.equal(d.prStatus, 'approved_waiting_merge');
  const html = detail.renderDetail(d, t, (g) => page.gapReason(t, g));
  assert.match(html, /data-pm-github-pr="example-org\/widgets#104"/);
  assert.match(html, /Approved · waiting to merge/);
});

test('PR status filter chips dim non-matching cards and leave non-PR fixtures without chips', () => {
  const t = h.tFor('en');
  const { snapshot, config } = demo.buildDemo(t);
  const rendered = page.renderProjectMap(snapshot, config, { t, lang: 'en', interactive: true });
  const { doc, container } = miniDom.createPage(rendered.body);
  const win = doc.createElement('window');
  win.matchMedia = () => ({ matches: false });
  const ctl = interaction.mount({
    container, snapshot, config, t, model: rendered.model, win,
  });
  // Today is the default live view; open overview so the PR cards are drawn.
  const overview = container.querySelector('#v-overview');
  overview.checked = true;
  miniDom.fire(overview, 'change');
  assert.ok(container.querySelector('[data-pm-pr-status-filter="waiting_review"]'));
  miniDom.fire(container.querySelector('[data-pm-pr-status-filter="waiting_review"]'), 'click');
  const waitingCard = container.querySelector('#s-overview .pm-card[data-key="example-org/widgets#102"]');
  const draftCard = container.querySelector('#s-overview .pm-card[data-key="example-org/widgets#101"]');
  const ledgerCard = container.querySelector('#s-overview .pm-card[data-key="DEMO-A-004"]');
  assert.equal(waitingCard.classList.contains('pm-dim'), false);
  assert.equal(draftCard.classList.contains('pm-dim'), true);
  assert.equal(ledgerCard.classList.contains('pm-dim'), true);
  ctl.destroy();

  const plain = h.renderFixture('single', 'en');
  const plainLive = page.renderProjectMap(plain.model.snapshot, h.readJson('config.json'), { t, lang: 'en', interactive: true });
  const plainPage = miniDom.createPage(plainLive.body);
  const plainWin = plainPage.doc.createElement('window');
  plainWin.matchMedia = () => ({ matches: false });
  const plainCtl = interaction.mount({
    container: plainPage.container,
    model: plain.model,
    t,
    win: plainWin,
  });
  assert.equal(plainPage.container.querySelector('[data-pm-pr-status-filter]'), null);
  plainCtl.destroy();
});
