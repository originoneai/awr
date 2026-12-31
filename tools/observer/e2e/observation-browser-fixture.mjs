// Read-only shell shared by the synthetic project and task browser checks.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdir } from 'node:fs/promises';
import { chromium } from '@playwright/test';

const revision = { project_revision: '14', coordinator_epoch: 'first', source_snapshot_id: '01J0000000000000000000000F' };

export function freshnessAt(at) {
  return { page_read: { status: 'measured', at_unix_ms: at },
    authoritative: { status: 'measured', at_unix_ms: at, ...revision }, report_received: { status: 'not_measured' } };
}

function overviewModel(overview, { executionHealth, ...slices } = {}) {
  const { project, works, freshness } = overview;
  const nowUnixMs = freshness.page_read.at_unix_ms;
  const tasks = works.map(work => ({
    id: work.key, title: work.title, projectId: project, workstreamId: work.workstream_id,
    contractHash: work.contract_hash, runtimeState: work.status, started: true, executionHealth,
  }));
  const parts = { tasks, dependencies: [], decisions: [], reviewRounds: [], handoffs: [], approvals: [],
    members: [], activity: [], ...slices };
  const input = Object.fromEntries(Object.entries(parts).map(([key, items]) => [key, { coverage: 'complete', items }]));
  input.options = { nowUnixMs, stalledAfterDays: 1, views: { me: { projectId: project, personId: null } } };
  const coverage = Object.fromEntries(Object.keys(parts).map(key => [key, { status: 'complete', missing: [] }]));
  return { ok: true, project, read_at_unix_ms: nowUnixMs, input, coverage, freshness };
}

export async function mockObservation(page, overview, { read, activity, slices }) {
  const { project, freshness } = overview;
  const empty = { items: [], next_cursor: null, truncated: false, as_of: { at_unix_ms: freshness.page_read.at_unix_ms } };
  const response = data => ({ ok: true, result: { protocol_version: 1, ...revision, data }, freshness });
  function reply(route) {
    const request = route.request(), url = new URL(request.url());
    const endpoint = url.pathname.slice('/api/team/'.length);
    assert.equal(request.method(), endpoint === 'read' ? 'POST' : 'GET');
    let payload;
    if (endpoint === 'auth/session') payload = { ok: true, mode: 'demo', authenticated: true };
    else if (endpoint === 'projects') {
      payload = { ok: true, projects: [{ key: project, title: 'Customer portal', role: 'project_admin' }] };
    } else if (endpoint === 'shell') {
      payload = { ok: true, source: 'demo', perspective: null, organizationName: null, displayTimeZone: null };
    } else if (endpoint === 'read') {
      const body = request.postDataJSON();
      assert.equal(body.project, project);
      const query = body.query;
      if (query.op === 'capabilities') {
        payload = { ok: true, result: { identity: { can_manage_members: false, can_read_project_audit: false } } };
      } else if (query.op === 'goals.list') payload = response(empty);
      else {
        const result = read(query);
        payload = result.ok === false ? result : response(result);
      }
    } else {
      assert.equal(url.searchParams.get('project'), project, endpoint);
      if (endpoint === 'overview') payload = overview;
      else if (endpoint === 'overview-model') payload = overviewModel(overview, slices);
      else if (endpoint === 'updates') payload = response({ ...empty, project_id: project, execution_authorized: false });
      else if (endpoint === 'activity' && activity) payload = activity(url);
      else throw new Error(`Unexpected route: ${url.pathname}`);
    }
    return payload;
  }
  await page.route('**/api/team/**', async route => {
    try {
      await route.fulfill({ json: reply(route) });
    } catch (error) {
      // Route callback rejections must not escape the demo server's cleanup.
      await page.close({ reason: error.message });
    }
  });
}

export async function runBrowserCheck(root, evidence, check) {
  await mkdir(evidence, { recursive: true });
  const server = spawn(process.execPath, ['server.js', '--demo', '--port', '0'], { cwd: root, stdio: ['ignore', 'pipe', 'inherit'] });
  const stopped = once(server, 'exit');
  let browser;
  try {
    const baseUrl = await new Promise((resolve, reject) => {
      let output = '';
      const timeout = setTimeout(() => reject(new Error('Observer did not start')), 10000);
      server.stdout.on('data', chunk => {
        output += chunk;
        const match = output.match(/URL\s+(http:\/\/127\.0\.0\.1:\d+)/);
        if (match) { clearTimeout(timeout); resolve(match[1]); }
      });
      stopped.then(([code]) => { clearTimeout(timeout); reject(new Error(`Observer exited: ${code}`)); }, reject);
    });
    browser = await chromium.launch({ headless: true, channel: 'chrome' });
    const results = [];
    for (const language of ['zh-CN', 'en-US']) {
      for (const width of [1365, 390]) {
        const context = await browser.newContext({ viewport: { width, height: 900 } });
        await context.addInitScript(value => localStorage.setItem('i18nextLng', value), language);
        const page = await context.newPage();
        const errors = [];
        page.on('pageerror', error => errors.push(error.message));
        const result = await check({ page, language, width, baseUrl });
        assert.ok(!page.isClosed(), 'Unexpected request closed the fixture page');
        assert.deepEqual(errors, []);
        results.push({ language, viewport: width, ...result });
        await context.close();
      }
    }
    console.log(JSON.stringify({ basis: 'synthetic browser fixtures', results }));
  } finally {
    if (server.exitCode === null && server.signalCode === null) server.kill('SIGTERM');
    await Promise.all([stopped, browser?.close()]);
  }
}

export async function checkProductSurface(page, width, hidden) {
  const { documentWidth, text } = await page.evaluate(() => ({
    documentWidth: document.documentElement.scrollWidth,
    text: document.body.innerText + Array.from(document.querySelectorAll('[aria-label],[title]'))
      .map(element => `${element.getAttribute('aria-label') ?? ''} ${element.getAttribute('title') ?? ''}`).join(' '),
  }));
  assert.ok(documentWidth <= width, `Horizontal overflow at ${width} to ${documentWidth}`);
  for (const raw of hidden) assert.ok(!text.includes(raw), `Visible internal value ${raw}`);
  return documentWidth;
}
