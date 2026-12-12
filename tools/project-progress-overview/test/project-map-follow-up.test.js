'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const h = require('./fixtures/project-map/helpers.js');
const dom = require('./fixtures/project-map/mini-dom.js');
const page = require('../public/project-map/page.js');
const interact = require('../public/project-map/interact.js');
const detail = require('../public/project-map/detail.js');
const snapshotLib = require('../public/project-map/snapshot.js');

function fixture(records, edges = []) {
  const source = h.readJson('empty.json');
  const item = h.readJson('states.json').nodes[0];
  source.nodes = Object.entries(records).map(([key, entry]) => ({
    ...item, key, id: key, title: key, status: 'planned', milestone: null, ...entry,
  })).sort((a, b) => snapshotLib.compare(a.key, b.key));
  source.edges = edges.map(([dependent, prerequisite, required = true]) => ({ dependent, prerequisite, required }));
  source.basis.work_graph = { node_count: source.nodes.length, edge_count: source.edges.length };
  return snapshotLib.seal(source, '2026-02-10T00:00:00Z');
}

const ago = (days) => Date.parse('2026-02-10T00:00:00Z') - days * 86400000;

test('only explicit history leaves current maps, with required cancellations retained and complete rows still inspectable', () => {
  const snapshot = fixture({
    'ARCHIVE-1': { status: 'blocked', workstream_state: 'archived', milestone: 'Obsolete' },
    'ARCHIVE-2': { status: 'unknown', retired_source: true },
    'ARCHIVE-3': { status: 'cancelled' },
    'ARCHIVE-4': { status: 'completed', archived: true },
    'LIVE-1': { status: 'unknown', last_event_at: ago(365) },
    'LIVE-2': { status: 'cancelled' },
    'LIVE-3': { status: 'planned' },
    'LIVE-4': { status: 'planned' },
    'LIVE-5': { status: 'in_progress', workstream_state: 'paused', last_event_at: ago(90) },
  }, [['LIVE-1', 'ARCHIVE-3', false], ['LIVE-3', 'LIVE-2'], ['LIVE-4', 'ARCHIVE-4']]);
  for (const lang of ['en', 'zh-CN']) {
    const t = h.tFor(lang);
    const result = page.renderProjectMap(snapshot, undefined, { t, lang, interactive: true });
    const { model } = result;
    assert.equal(model.nodes.get('LIVE-1').vis, 'unknown');
    assert.equal(model.meta.stuck.has('LIVE-1'), false);
    assert.equal(model.meta.stuck.has('LIVE-3'), true);
    assert.equal(model.nodes.get('LIVE-4').vis, 'waiting');
    assert.equal(model.nodes.get('LIVE-4').followUp, 'dependency');
    assert.equal(model.nodes.get('LIVE-5').vis, 'waiting');
    assert.equal(model.nodes.get('LIVE-5').followUp, null);
    for (const { svg } of result.views) assert.doesNotMatch(svg, /data-key="ARCHIVE-|Obsolete/);
    assert.match(result.views[0].svg, /data-key="LIVE-2"/);
    const { container } = dom.createPage(result.body);
    const app = interact.mount({ container, snapshot, t, model });
    app.draw('overview');
    assert.equal(container.querySelector('.pm-card[data-key="ARCHIVE-1"]'), null);
    assert.equal(container.querySelectorAll('tr[data-key]').length, snapshot.nodes.length);
    const history = container.querySelector('tr[data-key="ARCHIVE-1"]');
    assert.ok(history.textContent.includes(t('map.lifecycle.archived_line')));
    dom.fire(history, 'click');
    assert.equal(app.state.drawer, 'ARCHIVE-1');
    assert.equal(container.querySelector('[data-pm-action="reveal"]').hidden, true);
    assert.ok(container.querySelector('.pm-drawer-body').textContent.includes(t('map.lifecycle.archived_line')));
    app.destroy();
    snapshotLib.validate(snapshot);
  }
});

test('only required, complete and unarchived prerequisites prompt a blocker recheck', () => {
  const snapshot = fixture({
    A: { status: 'completed' }, B: { status: 'blocked' }, C: { status: 'cancelled' }, D: { status: 'planned' },
  }, [['B', 'A'], ['B', 'C', false], ['D', 'C', false]]);
  const { model } = page.renderProjectMap(snapshot, undefined, { t: h.tFor('en') });
  assert.equal(model.nodes.get('B').followUp, 'recheck');
  assert.equal(model.nodes.get('B').vis, 'blocked');
  assert.equal(model.nodes.get('D').vis, 'ready');
  assert.equal(model.meta.stuck.size, 0);
});

test('an entirely retired project keeps its history without an empty lane or a current blocker count', () => {
  const snapshot = fixture({ OLD: { status: 'blocked', archived: true } });
  const t = h.tFor('en');
  const result = page.renderProjectMap(snapshot, undefined, { t });
  assert.ok(result.views[0].svg.includes(t('map.lifecycle.history_only')));
  assert.equal(result.stats[3][0], 0);
  assert.match(result.table, /OLD/);
  assert.doesNotMatch(result.body, /NaN|undefined/);
});

test('Today checks the full snapshot, distinguishes claim and activity evidence, and avoids scheduled pauses and version drift', async () => {
  const claim = { agent_id: 'Editor <A>', acquired_at: ago(20), expires_at: ago(-1) };
  const snapshot = fixture({
    A: { status: 'claimed', claims: [claim], last_event_at: ago(7) },
    B: { status: 'in_progress', last_event_at: ago(9) },
    C: { status: 'blocked', last_event_at: ago(18) },
    D: { status: 'blocked', last_event_at: null },
    E: { status: 'in_progress', last_event_at: ago(60), waits: [{ kind: 'user_wait' }] },
    F: { status: 'claimed', claims: [{ ...claim, acquired_at: ago(1) }], last_event_at: ago(8) },
    G: { status: 'in_progress', last_event_at: ago(29) },
    H: { status: 'blocked', last_event_at: ago(-30) },
    I: { status: 'blocked', last_event_at: ago(6.9) },
  });
  const data = { project_id: snapshot.project.id, project_revision: snapshot.project.revision,
    interrupted_sessions: { resumable_later: [{ work_key: 'G' }] } };
  for (const lang of ['en', 'zh-CN']) {
    const t = h.tFor(lang);
    const result = page.renderProjectMap(snapshot, undefined, { t, lang, interactive: true });
    const { model } = result;
    const { container } = dom.createPage(result.body);
    const app = interact.mount({ container, snapshot, t, model, status: async () => ({ ok: true, data }) });
    await app.statusWait;
    assert.equal(container.querySelector('.pm-toolbar').hidden, true);
    const panel = container.querySelector('[data-pm-follow-up]');
    assert.deepEqual(panel.querySelectorAll('button').map((button) => button.getAttribute('data-pm-queue-key')), ['C', 'B', 'A']);
    for (const reason of ['claimed', 'blocked', 'unclaimed']) assert.ok(panel.textContent.includes(t(`map.follow_up.${reason}`)));
    assert.ok(panel.textContent.includes(t('map.follow_up.idle', { days: 18 })));
    assert.match(panel.innerHTML, /Editor &lt;A&gt;/);
    dom.fire(panel.querySelector('button'), 'click');
    assert.equal(app.state.drawer, 'C');
    app.setView('overview');
    assert.equal(container.querySelector('.pm-toolbar').hidden, false);
    const drift = detail.renderActionBoard({ data: { ...data, project_revision: -1 } }, t, model);
    assert.doesNotMatch(drift, /data-pm-follow-up/);
    assert.ok(drift.includes(t('map.follow_up.refresh')));
    app.destroy();
  }
});

test('a recent unfinished session points to a handoff instead of repeating a stale instruction', () => {
  for (const lang of ['en', 'zh-CN']) {
    const t = h.tFor(lang);
    const html = detail.renderActionBoard({ data: { ready_count: 1, ready: [
      { key: 'GUIDE', title: 'Guide', handoff_available: true, next_action: 'raw host detail' },
    ] } }, t);
    assert.ok(html.includes(t('map.follow_up.handoff')));
    assert.doesNotMatch(html, /raw host detail/);
  }
});
