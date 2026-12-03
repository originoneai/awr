'use strict';

const { test } = require('node:test');
const assert = require('node:assert/strict');
const { createPage, fire } = require('./fixtures/project-map/mini-dom.js');
const { tFor } = require('./fixtures/project-map/helpers.js');
const editor = require('../public/project-map/status-editor.js');

function open(overrides, save, snapshotRevision = 12) {
  const { container } = createPage('<section class="pm-d-sec"></section>');
  const work = { external_key: 'NOTES', status: 'planned', freshness: 'fresh', active_claims: [],
    source_ref: { source_fingerprint: 'source-fingerprint' }, ordinary_work_policy: { work_items: ['NOTES'] }, ...overrides };
  editor.mount(container, 'NOTES', { work, project_revision: 12, acceptance: ['Review <the notes>'] }, snapshotRevision, tFor('en'), save);
  return container;
}

test('the form binds the displayed source revision, acceptance and reason to an explicit save', async () => {
  const saved = [];
  const panel = open({}, async (request) => { saved.push(request); });
  const status = panel.querySelector('select');
  status.value = 'completed';
  fire(status, 'change');
  assert.equal(panel.querySelector('[data-criteria]').hidden, false);
  assert.match(panel.querySelector('[data-criteria]').textContent, /Review <the notes>/);
  const form = panel.querySelector('form');
  const reason = form.querySelector('textarea');
  reason.value = '  ';
  fire(form, 'submit');
  assert.equal(saved.length, 0);
  reason.value = 'The notes cover each topic';
  fire(form, 'submit');
  fire(form, 'submit');
  assert.equal(saved.length, 1);
  assert.equal(saved[0].work, 'NOTES');
  assert.equal(saved[0].status, 'completed');
  assert.equal(saved[0].reason, reason.value);
  assert.equal(saved[0].expected_revision, 12);
  assert.equal(saved[0].source_fingerprint, 'source-fingerprint');
  await Promise.resolve();
  assert.match(form.querySelector('[role="status"]').textContent, /Saved the status of NOTES/);
});

test('a failed save keeps the form and reuses the receipt key for an unchanged retry', async () => {
  const saved = [];
  const form = open({}, async (request) => {
    saved.push(request);
    throw new Error('Revision conflict');
  }).querySelector('form');
  form.querySelector('select').value = 'cancelled';
  form.querySelector('textarea').value = 'Out of scope';
  fire(form, 'submit');
  await Promise.resolve();
  assert.match(form.querySelector('[role="status"]').textContent, /Revision conflict/);
  assert.equal(form.querySelector('button').disabled, false);
  fire(form, 'submit');
  assert.deepEqual(saved[0], saved[1]);
});

test('available actions follow the scoped completion policy and current task state', () => {
  assert.equal(open({}, undefined, 11).querySelector('form'), null);
  for (const overrides of [{ ordinary_work_policy: null }, { ordinary_work_policy: { work_items: ['OTHER'] } }, { status: 'blocked' }]) {
    const panel = open(overrides);
    assert.ok(panel.querySelector('option[value="cancelled"]'));
    assert.equal(panel.querySelector('option[value="completed"]'), null);
  }
  for (const overrides of [{ archived: true }, { status: 'completed' }, { status: 'cancelled' }, { status: 'draft' },
    { freshness: 'stale' }, { external_key: 'OTHER' }, { active_claims: [{ id: 'a' }] }]) {
    assert.equal(open(overrides).querySelector('form'), null);
  }
});
