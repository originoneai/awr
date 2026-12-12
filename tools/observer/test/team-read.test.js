'use strict';

/**
 * AWR-OBS-001 read adapter: one bounded, authorized, read-only entry for the
 * observation workspace. Every implemented Team query is exposed except the
 * deferred full ops audit and Agent-side route setup discovery; commands
 * are never forwarded. Selectors, sizes and the response envelope are checked
 * per op; the upstream service reauthorizes the caller's own cookie session.
 */
const test = require('node:test');
const assert = require('node:assert');
const fs = require('fs');
const path = require('path');
const http = require('http');
const { createTeamBridge, READ_OPS, READ_DEFERRED_OPS } = require('../server/team-bridge');

const FIXTURE_DIR = path.resolve(__dirname, 'fixtures');

function startMockUpstream(handler) {
  const server = http.createServer((req, res) => handler(req, res));
  const sockets = new Set();
  server.on('connection', (socket) => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
  });
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolve({
        base: `http://127.0.0.1:${port}`,
        close: () => new Promise((r) => {
          for (const socket of sockets) socket.destroy();
          server.close(r);
        }),
      });
    });
  });
}

function startLiveBridge(teamUrl) {
  const bridge = createTeamBridge({ teamUrl, teamFixtureDir: FIXTURE_DIR, port: 0 });
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    const handler = bridge.routes[`${req.method} ${url.pathname}`];
    if (!handler) {
      res.writeHead(404, { 'content-type': 'application/json' });
      res.end('{}');
      return;
    }
    let body = null;
    if (req.method === 'POST') {
      const chunks = [];
      for await (const c of req) chunks.push(c);
      const raw = Buffer.concat(chunks).toString('utf8');
      body = raw ? JSON.parse(raw) : {};
    }
    const json = await handler(url, body, req, res);
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify(json));
  });
  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolve({ base: `http://127.0.0.1:${port}`, close: () => new Promise((r) => server.close(r)) });
    });
  });
}

function req(base, method, path, { body, headers } = {}) {
  return new Promise((resolve, reject) => {
    const request = http.request(base + path, { method, headers: { 'content-type': 'application/json', ...headers } }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode, json: JSON.parse(Buffer.concat(chunks).toString('utf8')) }));
    });
    request.on('error', reject);
    if (body !== undefined) request.write(JSON.stringify(body));
    request.end();
  });
}

const ENVELOPE = {
  protocol_version: 1,
  scope_id: 'main',
  source_snapshot_id: 'snap-1',
  project_revision: '20',
  coordinator_epoch: 'epoch-1',
};

// One minimal valid selector set per registered read op. Explicitly deferred
// audit and Agent route setup queries are absent; no command op is present.
const VALID_QUERIES = {
  'capabilities': {},
  'workstreams.list': { limit: 10 },
  'work.list': { workstream_id: 'stream' },
  'planning.candidates': { workstream_id: 'stream', limit: 5, max_context_bytes: 65536 },
  'sources.inspect': { work_id: 'WORK', workstream_id: 'stream', limit: 5, max_context_bytes: 65536 },
  'documents.list': { work_id: 'WORK', workstream_id: 'stream', search: 'guide', limit: 5, max_context_bytes: 65536 },
  'document.history': { source_path: 'docs/GOALS.md', work_id: 'WORK', max_context_bytes: 65536 },
  'decisions.list': { work_id: 'WORK', workstream_id: 'stream', decision_id: 'question', decision_state: 'all', limit: 5, max_context_bytes: 65536 },
  'usage.summary': { work_id: 'WORK', workstream_id: 'stream', max_context_bytes: 65536 },
  'review.rounds': { work_id: 'WORK', workstream_id: 'stream', limit: 5, max_context_bytes: 65536 },
  'handoff.list': { work_id: 'WORK', workstream_id: 'stream', recipient_person_id: 'recipient', handoff_state: 'all', limit: 5, max_context_bytes: 65536 },
  'work.search': { search: 'observation', workstream_id: 'stream', limit: 25, cursor: 'opaque-cursor' },
  'work.next': { limit: 5 },
  'work.inbox': { limit: 20, max_context_bytes: 65536 },
  'task.assignees': { work_id: 'WORK', search: 'agent' },
  'work.prepare': { work_id: 'WORK', workstream_id: 'stream' },
  'work.admission': { work_id: 'WORK' },
  'work.snapshot': { work_id: 'WORK', workstream_id: 'stream', max_context_bytes: 262144 },
  'work.observe': { session_id: 'session-1' },
  'work.recovery': { work_id: 'WORK' },
  'events.list': { work_id: 'WORK', limit: 50 },
  'session.inspect': { session_id: 'session-1' },
  'command.inspect': { work_id: 'WORK', request_id: 'request-1' },
  'claim.inspect': { work_id: 'WORK', claim_id: 'claim-1' },
  'execution.inspect': { work_id: 'WORK', execution_id: 'execution-1' },
  'handoff.inspect': { work_id: 'WORK', handoff_id: 'handoff-1' },
  'evidence.inspect': { work_id: 'WORK', evidence_id: 'evidence-1' },
  'review.inspect': { work_id: 'WORK', review_round_id: 'round-1', max_context_bytes: 65536 },
  'completion.inspect': { work_id: 'WORK' },
  'delivery.inspect': { work_id: 'WORK' },
  'delivery.neutral.inspect': { work_id: 'WORK', workstream_id: 'stream' },
  'delivery.submission.describe': { work_id: 'WORK' },
  'delivery.neutral.outcome': { work_id: 'WORK', request_id: 'request-1' },
  'delivery.source.status': { work_id: 'WORK' },
  'delivery.integration.inspect': { work_id: 'WORK', request_id: 'request-1' },
  'source.content': { source_path: 'docs/GOALS.md', expected_sha256: 'a'.repeat(64), max_context_bytes: 65536 },
  'artifact.content': { work_id: 'WORK', export_id: 'export-1', expected_sha256: 'a'.repeat(64), max_context_bytes: 1048576 },
  'artifact.segment': { work_id: 'WORK', artifact_id: 'artifact-1', expected_sha256: 'b'.repeat(64), max_context_bytes: 4096, cursor: 'segment-cursor' },
  'delivery.exports': { work_id: 'WORK', limit: 20, cursor: 'opaque-cursor' },
  'planning.outcome': { request_id: 'request-1', workstream_id: 'stream' },
  'audit.requests': { work_id: 'WORK', member_actor_id: 'member-1', limit: 50, cursor: 'audit-cursor' },
  'audit.development': { category: 'execution', include_denies: true, limit: 50 },
  'audit.history': { work_id: 'WORK', member_actor_id: 'member-1', category: 'execution', include_denies: true, limit: 50 },
  'audit.export': { work_id: 'WORK', change_id: 'CHG-1', include_denies: true, limit: 50 },
  'audit.count': { work_id: 'WORK', member_actor_id: 'member-1', include_denies: true },
};

test('read adapter forwards every registered read op with its exact selectors, unchanged', async () => {
  const calls = [];
  const upstream = await startMockUpstream((request, response) => {
    const chunks = [];
    request.on('data', (c) => chunks.push(c));
    request.on('end', () => {
      const parsed = JSON.parse(Buffer.concat(chunks).toString('utf8'));
      calls.push({ path: request.url, query: parsed });
      // Single-object ops echo the requested identity, as the service does.
      const echo = parsed.work_id ? { work_id: parsed.work_id } : {};
      if (parsed.op === 'handoff.inspect') echo.handoff = { id: parsed.handoff_id, work_item_id: parsed.work_id };
      if (parsed.op === 'work.inbox') Object.assign(echo, {
        identity: { actor_id: 'member', client_id: 'client' }, state_basis: 'current_persistent_facts',
        deduplicate_by: 'item_key', refresh_from_first_page_on_change: true, execution_authorized: false,
      });
      if (parsed.op === 'review.inspect') {
        echo.review = { work_id: parsed.work_id, round_id: parsed.review_round_id };
      }
      if (parsed.op === 'delivery.inspect') echo.delivery = { work_id: parsed.work_id };
      if (parsed.op === 'evidence.inspect') echo.evidence = { work_id: parsed.work_id, evidence_id: parsed.evidence_id };
      if (parsed.op === 'execution.inspect') {
        echo.execution_id = parsed.execution_id;
        if (parsed.claim_id) echo.claim_id = parsed.claim_id;
      }
      if (parsed.op === 'claim.inspect') echo.claim_id = parsed.claim_id;
      if (parsed.op === 'artifact.segment') echo.artifact_id = parsed.artifact_id;
      if (parsed.op === 'delivery.integration.inspect') echo.integration_id = parsed.request_id;
      if (parsed.op === 'audit.history') {
        response.end(JSON.stringify({
          protocol: 'awr-ops-audit-v1',
          scope: 'project',
          records: [],
          denies: [],
          limit: parsed.limit ?? 50,
          chat_text_collected: false,
          tool_io_collected: false,
          token_billing_collected: false,
          non_repudiation: 'not_claimed_against_db_owner',
        }));
        return;
      }
      if (parsed.op === 'audit.export') {
        response.end(JSON.stringify({
          protocol: 'awr-ops-audit-v1',
          scope: 'project',
          records: [],
          denies: [],
          limit: parsed.limit ?? 50,
          export: true,
          scope_note: 'ops_audit_only_no_chat_tool_io_or_token_billing',
          chat_text_collected: false,
          tool_io_collected: false,
          token_billing_collected: false,
          non_repudiation: 'not_claimed_against_db_owner',
        }));
        return;
      }
      if (parsed.op === 'audit.count') {
        response.end(JSON.stringify({
          protocol: 'awr-ops-audit-v1',
          scope: 'project',
          records: 3,
          denies: 1,
          authorized: true,
          non_repudiation: 'not_claimed_against_db_owner',
        }));
        return;
      }
      if (parsed.op === 'sources.inspect') {
        response.end(JSON.stringify({ ...ENVELOPE, workstream_id: parsed.workstream_id, authority_version: '1', data: {
          work_id: parsed.work_id, items: [], total: 0, next_cursor: null, truncated: false, execution_authorized: false,
          collection: { complete: true, completeness: 'complete', required_total: 0, checked_at_unix_ms: 1793534400000,
            scope: 'work', verification_basis: 'active_source_snapshot', reasons: [], recovery_scope: 'page', recovery: [] },
          as_of: { at_unix_ms: 1793534400000, source_snapshot_id: ENVELOPE.source_snapshot_id, project_revision: ENVELOPE.project_revision },
        } }));
        return;
      }
      if (parsed.op === 'documents.list') {
        response.end(JSON.stringify({ ...ENVELOPE, workstream_id: parsed.workstream_id, authority_version: '1', data: {
          work_id: parsed.work_id, items: [], total: 0, next_cursor: null, truncated: false,
          read_only: true, execution_authorized: false, content_read_limit_bytes: 262144, scope: 'work',
          as_of: { at_unix_ms: 1793534400000, source_snapshot_id: ENVELOPE.source_snapshot_id,
            project_revision: ENVELOPE.project_revision },
        } }));
        return;
      }
      if (parsed.op === 'document.history') {
        response.end(JSON.stringify({ ...ENVELOPE,
          selection_basis: parsed.work_id ? 'work' : 'project',
          ...(parsed.work_id ? { workstream_id: 'stream', authority_version: '1' } : {}),
          data: {
            path: parsed.source_path, work_id: parsed.work_id ?? null,
            items: [{
              source_snapshot_id: ENVELOPE.source_snapshot_id,
              recorded_at_unix_ms: 1793534400000,
              digest_prefix: 'a'.repeat(12),
              submitted_by: null,
            }],
            total: 1, limit: 20, truncated: false, order: 'newest_first',
            source_kind: 'registered_source_snapshots', attribution_basis: 'snapshot_submitter',
            read_only: true, execution_authorized: false,
            as_of: { at_unix_ms: 1793534400000, source_snapshot_id: ENVELOPE.source_snapshot_id,
              project_revision: ENVELOPE.project_revision },
          } }));
        return;
      }
      if (parsed.op === 'decisions.list') {
        response.end(JSON.stringify({ ...ENVELOPE, workstream_id: parsed.workstream_id, authority_version: '1',
          selection_basis: parsed.work_id ? 'work' : parsed.workstream_id ? 'explicit' : 'project', data: {
          work_id: parsed.work_id ?? null, decision_id: parsed.decision_id ?? null, decision_state: parsed.decision_state ?? 'open',
          items: [], next_cursor: null, truncated: false, execution_authorized: false,
          as_of: { at_unix_ms: 1793534400000, source_snapshot_id: ENVELOPE.source_snapshot_id,
            project_revision: ENVELOPE.project_revision },
        } }));
        return;
      }
      if (parsed.op === 'usage.summary') {
        response.end(JSON.stringify({ ...ENVELOPE, selection_basis: parsed.work_id ? 'work' : 'project', data: {
          project_id: 'demo',
          scope: parsed.work_id ? 'work' : 'project',
          work_id: parsed.work_id ?? null,
          workstream_id: parsed.workstream_id ?? null,
          collection: {
            personal_ledger_collected: false, billing_collected: false, cost_status: 'not_collected',
            usage_scope: 'host_session', usage_provenance: 'caller_declared',
            duration_basis: 'recorded_session_events',
            is_historical_observation: true, is_not_estimated_remaining_time: true,
          },
          project: {
            session_count: 0, active_session_count: 0,
            duration: { status: 'not_collected', summed_ms: null, wall_clock_ms: null, sessions_with_duration: 0, sessions_without_duration: 0 },
            tokens: { status: 'not_collected', input_tokens: null, output_tokens: null, cached_input_tokens: null, sessions_with_usage: 0, sessions_without_usage: 0 },
            cost: { status: 'not_collected', amount_micros: null, currency: null },
          },
          by_task: [], by_member: [],
          member_scope: 'self', member_ordering: 'identifier_asc', personal_comparison_ranking: false,
          coverage: {
            status: 'not_collected', cost_status: 'not_collected', usage_status: 'not_collected',
            duration_status: 'not_collected', hidden_work_count: 0,
            groups: { registered: false, collected: [], missing: [] },
            members: { scope: 'self', collected: [], missing: [], hidden_member_count: 0 },
          },
          as_of: { at_unix_ms: 1793534400000, source_snapshot_id: ENVELOPE.source_snapshot_id,
            project_revision: ENVELOPE.project_revision },
          execution_authorized: false,
        } }));
        return;
      }
      if (parsed.op === 'review.rounds') {
        response.end(JSON.stringify({ ...ENVELOPE, workstream_id: parsed.workstream_id, authority_version: '1', data: {
          work_id: parsed.work_id, items: [], total: 0, next_cursor: null, truncated: false, execution_authorized: false,
          as_of: { at_unix_ms: 1793534400000, source_snapshot_id: ENVELOPE.source_snapshot_id,
            project_revision: ENVELOPE.project_revision, rounds_revision: 'a'.repeat(32) },
        } }));
        return;
      }
      if (parsed.op === 'handoff.list') {
        response.end(JSON.stringify({ ...ENVELOPE, workstream_id: parsed.workstream_id, authority_version: '1', data: {
          work_id: parsed.work_id, recipient_person_id: parsed.recipient_person_id, handoff_state: parsed.handoff_state,
          items: [], total: 0, next_cursor: null, truncated: false, execution_authorized: false,
          count_scope: 'authorized_matches', count_limited: true, hidden_count: null,
          as_of: { at_unix_ms: 1793534400000, source_snapshot_id: ENVELOPE.source_snapshot_id,
            project_revision: ENVELOPE.project_revision, handoffs_revision: 'a'.repeat(32) },
        } }));
        return;
      }
      response.end(JSON.stringify(parsed.op === 'capabilities'
        ? { protocol: 'awr-team-workstream', protocol_version: 1, queries: [], commands: [] }
        : parsed.op === 'workstreams.list'
          ? { items: [], next_cursor: null, total: 0 }
          : { ...ENVELOPE, data: { items: [], next_cursor: null, ...echo } }));
    });
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    for (const [op, selectors] of Object.entries(VALID_QUERIES)) {
      const query = { protocol_version: 1, op, ...selectors };
      const read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
      assert.equal(read.json.ok, true, `${op}: ${JSON.stringify(read.json)}`);
      assert.deepEqual(read.json.query, query);
      assert.deepEqual(calls.pop(), { path: '/v1/web/projects/demo/query', query });
    }
    assert.equal(calls.length, 0);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('read adapter accepts flat workstream pages unchanged through the full read route', async () => {
  const calls = [];
  let result;
  const upstream = await startMockUpstream((request, response) => {
    const chunks = [];
    request.on('data', (c) => chunks.push(c));
    request.on('end', () => {
      calls.push({ path: request.url, cookie: request.headers.cookie,
        query: JSON.parse(Buffer.concat(chunks).toString('utf8')) });
      response.end(JSON.stringify(result));
    });
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    for (const [query, page] of [
      [{ protocol_version: 1, op: 'workstreams.list', limit: 1 },
        { items: [{ id: 'stream-1', title: 'First stream' }], total: 2, next_cursor: 'page-2' }],
      [{ protocol_version: 1, op: 'workstreams.list', limit: 1, cursor: 'page-2' },
        { items: [{ id: 'stream-2', title: 'Second stream' }], total: 2, next_cursor: null }],
      [{ protocol_version: 1, op: 'workstreams.list' },
        { items: [], total: 0, next_cursor: null }],
      [{ protocol_version: 1, op: 'workstreams.list' },
        { items: Array.from({ length: 50 }, (_, i) => ({ id: `stream-${i}` })), total: 51, next_cursor: 'x'.repeat(4096) }],
    ]) {
      result = page;
      const read = await req(bridge.base, 'POST', '/api/team/read', {
        body: { project: 'demo/project', query }, headers: { cookie: 'awr_web_session=synthetic-session' },
      });
      assert.equal(read.status, 200);
      assert.equal(read.json.ok, true, JSON.stringify(read.json));
      assert.deepEqual(read.json.result, page);
      assert.deepEqual(read.json.query, query);
      assert.deepEqual(read.json.freshness.authoritative, { status: 'not_measured' });
      assert.deepEqual(read.json.freshness.report_received, { status: 'not_measured' });
      assert.equal(read.json.freshness.page_read.status, 'measured');
      assert.deepEqual(calls.pop(), { path: '/v1/web/projects/demo%2Fproject/query',
        cookie: 'awr_web_session=synthetic-session', query });
    }
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('read adapter refuses malformed flat workstream pages without exposing their contents', async () => {
  let result;
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify(result)));
  const bridge = await startLiveBridge(upstream.base);
  const page = { items: [{ id: 'stream-1' }], total: 1, next_cursor: null };
  const query = { protocol_version: 1, op: 'workstreams.list', limit: 1 };
  try {
    for (const candidate of [
      null, [], {}, { ...ENVELOPE, data: page },
      { ...page, items: null }, { ...page, items: {} },
      { ...page, items: [null] }, { ...page, items: [[]] }, { ...page, items: [{}] },
      { ...page, items: [{ id: '' }] }, { ...page, items: [{ id: 1 }] },
      { ...page, items: [{ id: 'x'.repeat(129) }] }, { ...page, items: [{ id: 'stream\n1' }] },
      { ...page, total: undefined }, { ...page, total: '1' }, { ...page, total: -1 },
      { ...page, total: 0 }, { ...page, total: 1.5 }, { ...page, total: Number.MAX_SAFE_INTEGER + 1 },
      { ...page, next_cursor: undefined }, { ...page, next_cursor: '' },
      { ...page, next_cursor: 42 }, { ...page, next_cursor: 'x'.repeat(4097) },
      { ...page, items: [{ id: 'stream-1' }, { id: 'stream-2' }], total: 2 },
      { ...page, execution_authorized: true },
    ]) {
      result = candidate;
      const read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
      assert.equal(read.status, 200);
      assert.equal(read.json.ok, false, JSON.stringify(candidate));
      assert.equal(read.json.error.code, 'BadGateway', JSON.stringify(candidate));
      assert.equal(read.json.result, undefined);
      assert.equal(read.json.freshness.authoritative.status, 'failed');
    }
    result = { items: Array.from({ length: 51 }, (_, i) => ({ id: `stream-${i}` })), total: 51, next_cursor: null };
    const unbounded = await req(bridge.base, 'POST', '/api/team/read', {
      body: { project: 'demo', query: { protocol_version: 1, op: 'workstreams.list' } },
    });
    assert.equal(unbounded.json.error.code, 'BadGateway');
    assert.equal(unbounded.json.result, undefined);
    result = { ...page, items: [{ id: 'stream-1', title: 'x'.repeat(2 * 1024 * 1024) }] };
    const oversized = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(oversized.json.error.code, 'ResponseTooLarge');
    assert.equal(oversized.json.result, undefined);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('flat workstream reads preserve upstream session, project and cursor denials', async () => {
  let behavior;
  const upstream = await startMockUpstream((_request, response) => {
    response.writeHead(behavior.status, { 'content-type': 'application/json' });
    response.end(JSON.stringify(behavior.body));
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    for (const [status, code] of [[401, 'Unauthenticated'], [401, 'SessionExpired'],
      [403, 'Forbidden'], [400, 'CursorExpired']]) {
      behavior = { status, body: { code, message: 'Read denied' } };
      const read = await req(bridge.base, 'POST', '/api/team/read', {
        body: { project: 'demo', query: { protocol_version: 1, op: 'workstreams.list', cursor: 'opaque' } },
      });
      assert.equal(read.json.ok, false);
      assert.equal(read.json.error.code, code);
      assert.equal(read.json.result, undefined);
    }
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('read adapter rejects commands, deferred queries and unknown ops without forwarding', async () => {
  let calls = 0;
  const upstream = await startMockUpstream((_request, response) => { calls++; response.end('{}'); });
  const bridge = await startLiveBridge(upstream.base);
  try {
    for (const op of ['claim.acquire', 'work.complete', 'delivery.adopt', 'session.start',
      ...READ_DEFERRED_OPS, 'work.drop', '']) {
      const read = await req(bridge.base, 'POST', '/api/team/read',
        { body: { project: 'demo', query: { protocol_version: 1, op } } });
      assert.equal(read.json.ok, false, op);
      assert.equal(read.json.error.code, 'Unsupported', op);
      assert.equal(read.json.result, undefined, op);
    }
    assert.equal(calls, 0);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('read adapter rejects forged identity fields, malformed selectors and oversize budgets before any upstream call', async () => {
  let calls = 0;
  const upstream = await startMockUpstream((_request, response) => { calls++; response.end('{}'); });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const cases = [
      { protocol_version: 2, op: 'capabilities' },
      { protocol_version: 1, op: 'capabilities', work_id: 'WORK' },
      { protocol_version: 1, op: 'workstreams.list', actor_id: 'administrator' },
      { protocol_version: 1, op: 'workstreams.list', project_id: 'another-project' },
      { protocol_version: 1, op: 'workstreams.list', workstream_id: 'stream' },
      { protocol_version: 1, op: 'work.next', work_id: 'WORK' },
      { protocol_version: 1, op: 'work.next', workstream_id: 'stream' },
      { protocol_version: 1, op: 'work.search' },
      { protocol_version: 1, op: 'work.search', search: '' },
      { protocol_version: 1, op: 'work.search', search: 'x'.repeat(513) },
      { protocol_version: 1, op: 'work.search', search: 'x', actor_id: 'administrator' },
      { protocol_version: 1, op: 'work.search', search: 'x', work_id: 'WORK' },
      { protocol_version: 1, op: 'work.search', search: 'x', limit: 0 },
      { protocol_version: 1, op: 'work.search', search: 'x', limit: 101 },
      { protocol_version: 1, op: 'work.search', search: 'x', limit: 1.5 },
      { protocol_version: 1, op: 'work.search', search: 'x', cursor: 'x'.repeat(4097) },
      { protocol_version: 1, op: 'work.snapshot', work_id: 'WORK', cursor: 'opaque' },
      { protocol_version: 1, op: 'work.snapshot', work_id: 'WORK', limit: 10 },
      { protocol_version: 1, op: 'work.snapshot', work_id: 'WORK', max_context_bytes: 262145 },
      { protocol_version: 1, op: 'work.snapshot' },
      { protocol_version: 1, op: 'review.inspect', work_id: 'WORK' },
      { protocol_version: 1, op: 'evidence.inspect', work_id: 'WORK' },
      { protocol_version: 1, op: 'planning.outcome' },
      { protocol_version: 1, op: 'planning.outcome', request_id: 'request-1', work_id: 'WORK' },
      { protocol_version: 1, op: 'delivery.exports', workstream_id: 'stream' },
      { protocol_version: 1, op: 'delivery.neutral.inspect', session_id: 'session-1' },
      { protocol_version: 1, op: 'artifact.content', work_id: 'WORK' },
      { protocol_version: 1, op: 'artifact.content', work_id: 'WORK', artifact_id: 'a', export_id: 'e' },
      { protocol_version: 1, op: 'artifact.content', work_id: 'WORK', export_id: 'e', max_context_bytes: 1048577 },
      { protocol_version: 1, op: 'artifact.segment', work_id: 'WORK', export_id: 'e' },
      { protocol_version: 1, op: 'artifact.segment', work_id: 'WORK', export_id: 'e', expected_sha256: 'zz' },
      { protocol_version: 1, op: 'artifact.segment', work_id: 'WORK', export_id: 'e', expected_sha256: 'a'.repeat(64), max_context_bytes: 4097 },
      { protocol_version: 1, op: 'artifact.segment', work_id: 'WORK', export_id: 'e', expected_sha256: 'a'.repeat(64), limit: 1 },
      { protocol_version: 1, op: 'source.content', source_path: '../secret' },
      { protocol_version: 1, op: 'source.content', source_path: '/absolute' },
      { protocol_version: 1, op: 'source.content', expected_sha256: 'a'.repeat(64) },
      { protocol_version: 1, op: 'audit.requests', workstream_id: 'stream' },
      { protocol_version: 1, op: 'audit.requests', session_id: 'session-1' },
      { protocol_version: 1, op: 'audit.requests', include_denies: 'yes' },
      { protocol_version: 1, op: 'session.inspect' },
      { protocol_version: 1, op: 'work.prepare', work_id: 'WORK', expected_sha256: 'a'.repeat(64) },
      { protocol_version: 1, op: 'capabilities', role: 'project_admin' },
    ];
    for (const query of cases) {
      const read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
      assert.equal(read.json.ok, false, JSON.stringify(query));
      assert.equal(read.json.error.code, 'InvalidInput', JSON.stringify(query));
      assert.equal(read.json.result, undefined, JSON.stringify(query));
      assert.ok(!JSON.stringify(read.json).includes('administrator'), 'never echo selector values');
    }
    assert.equal(calls, 0);
    // A missing or oversized project selector is likewise refused.
    for (const body of [{ query: { protocol_version: 1, op: 'capabilities' } },
      { project: 'x'.repeat(129), query: { protocol_version: 1, op: 'capabilities' } },
      { project: 'demo', query: { protocol_version: 1, op: 'capabilities' }, extra: true }]) {
      const read = await req(bridge.base, 'POST', '/api/team/read', { body });
      assert.equal(read.json.error.code, 'InvalidInput');
    }
    assert.equal(calls, 0);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('read adapter maps upstream denial, staleness, timeout and partial pages to explainable results', async () => {
  let behavior = { status: 401, body: { code: 'Unauthenticated', message: 'no web session' } };
  let stall = false;
  const upstream = await startMockUpstream((request, response) => {
    const chunks = [];
    request.on('data', (c) => chunks.push(c));
    request.on('end', () => {
      if (stall) return; // never answer: the bridge bound must fire
      response.writeHead(behavior.status, { 'content-type': 'application/json' });
      response.end(JSON.stringify(behavior.body));
    });
  });
  const bridge = await startLiveBridge(upstream.base);
  const query = { protocol_version: 1, op: 'work.search', search: 'observation' };
  try {
    let read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(read.json.error.code, 'Unauthenticated');
    behavior = { status: 403, body: { code: 'Forbidden', message: 'work outside the authorized scope' } };
    read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(read.json.error.code, 'Forbidden');
    behavior = { status: 400, body: { code: 'CursorExpired', message: 'cursor predates the current snapshot' } };
    read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query: { ...query, cursor: 'stale' } } });
    assert.equal(read.json.error.code, 'CursorExpired');
    behavior = { status: 200, body: { ...ENVELOPE, data: { items: [{ work_id: 'a' }], total: 7, next_cursor: 'more', facts_truncated: true } } };
    read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(read.json.ok, true);
    assert.equal(read.json.result.data.next_cursor, 'more');
    assert.equal(read.json.result.data.facts_truncated, true);
    stall = true;
    const started = Date.now();
    read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(read.json.error.code, 'ReadTimeout');
    assert.ok(Date.now() - started < 6500);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('read adapter refuses oversized or malformed upstream envelopes without exposing data', async () => {
  let result;
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify(result)));
  const bridge = await startLiveBridge(upstream.base);
  const query = { protocol_version: 1, op: 'work.next' };
  try {
    for (const candidate of [
      { ...ENVELOPE, protocol_version: 2 },
      { ...ENVELOPE, data: null },
      { ...ENVELOPE },
      { ...ENVELOPE, data: ['not-an-object'] },
      { ...ENVELOPE, data: { items: [], next_cursor: 'x'.repeat(4097) } },
    ]) {
      result = candidate;
      const read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
      assert.equal(read.json.error.code, 'BadGateway', JSON.stringify(candidate));
      assert.equal(read.json.result, undefined);
    }
    result = { ...ENVELOPE, data: { items: [], padded: 'x'.repeat(2 * 1024 * 1024) } };
    const read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(read.json.error.code, 'ResponseTooLarge');
    assert.equal(read.json.result, undefined);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('read adapter never fabricates demo reads', async () => {
  const bridge = createTeamBridge({ teamFixtureDir: FIXTURE_DIR, port: 0 });
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    const handler = bridge.routes[`${req.method} ${url.pathname}`];
    if (!handler) {
      res.writeHead(404, { 'content-type': 'application/json' });
      res.end('{}');
      return;
    }
    let body = null;
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const raw = Buffer.concat(chunks).toString('utf8');
    body = raw ? JSON.parse(raw) : {};
    const json = await handler(url, body, req, res);
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify(json));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  try {
    const read = await req(base, 'POST', '/api/team/read',
      { body: { project: 'demo', query: { protocol_version: 1, op: 'capabilities' } } });
    assert.equal(read.json.ok, false);
    assert.equal(read.json.error.code, 'Unsupported');
  } finally {
    await new Promise((r) => server.close(r));
  }
});

test('read adapter registry stays in sync with the service query list (drift guard)', () => {
  // The selector registry is a hand mirror of WorkstreamQuery. This guard turns
  // a new service query into a red test until the adapter decides whether to
  // expose or explicitly defer it.
  const source = fs.readFileSync(
    path.resolve(__dirname, '../../../crates/awr-team-pg/src/workstream_read.rs'), 'utf8');
  const match = source.match(/pub\(crate\) const QUERIES: &\[&str\] = &\[([\s\S]*?)\];/);
  assert.ok(match, 'QUERIES list not found in workstream_read.rs');
  const serviceOps = [...match[1].matchAll(/"([a-z_.]+)"/g)].map((m) => m[1]);
  assert.ok(serviceOps.length > 30, `expected the full service query list, got ${serviceOps.length}`);
  assert.deepEqual([...READ_DEFERRED_OPS].sort(),
    ['delivery.routes']);
  for (const op of serviceOps) {
    assert.ok(READ_OPS.has(op) || READ_DEFERRED_OPS.has(op),
      `service query ${op} is neither exposed by the read adapter nor explicitly deferred`);
  }
  for (const op of READ_OPS) {
    assert.ok(serviceOps.includes(op), `adapter op ${op} is not an implemented service query`);
  }
});

test('read adapter caps an artifact.segment page at its own bound', async () => {
  let padded = null;
  const upstream = await startMockUpstream((_request, response) => {
    response.end(JSON.stringify({ ...ENVELOPE, data: { text: padded, next_cursor: null, artifact_id: 'artifact-1' } }));
  });
  const bridge = await startLiveBridge(upstream.base);
  const query = { protocol_version: 1, op: 'artifact.segment', work_id: 'WORK',
    artifact_id: 'artifact-1', expected_sha256: 'a'.repeat(64) };
  try {
    padded = 'x'.repeat(60 * 1024);
    let read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(read.json.ok, true);
    padded = 'x'.repeat(70 * 1024);
    read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
    assert.equal(read.json.error.code, 'ResponseTooLarge');
    assert.equal(read.json.result, undefined);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('read adapter rejects path escapes and separators in source_path', async () => {
  let calls = 0;
  const upstream = await startMockUpstream((_request, response) => { calls++; response.end('{}'); });
  const bridge = await startLiveBridge(upstream.base);
  try {
    for (const source_path of ['docs\\secret', 'docs\\..\\secret', 'a:b', 'docs/\x07secret']) {
      const read = await req(bridge.base, 'POST', '/api/team/read',
        { body: { project: 'demo', query: { protocol_version: 1, op: 'source.content', source_path } } });
      assert.equal(read.json.error.code, 'InvalidInput', JSON.stringify(source_path));
    }
    assert.equal(calls, 0);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('read adapter exposes live lessons.list with strict work attribution and non-evaluation guard', async () => {
  let payload = null;
  const upstream = await startMockUpstream((_request, response) => {
    response.end(JSON.stringify(payload));
  });
  const bridge = await startLiveBridge(upstream.base);
  const validReply = () => ({
    ...ENVELOPE,
    selection_basis: 'work',
    workstream_id: 'WS-1',
    authority_version: '3',
    data: {
      work_id: 'WORK',
      items: [{
        lesson_id: 'lesson-1',
        work_id: 'WORK',
        author_person_id: 'person-1',
        source_session_id: 'session-1',
        stage: 'project',
        status: 'active',
        lesson_version: '2',
        content: {
          title: 'Bounded retries',
          original_words: 'Check the first receipt before retrying.',
          when_to_use: 'After an ambiguous write timeout.',
          not_applicable: 'Idempotent read requests.',
          observed_result: 'Avoided duplicate submissions.',
          scope: { path_prefixes: ['src/service'], task_tags: ['writes'] },
          dependencies: { documents: [], decision_ids: [] },
        },
        created_at_unix_ms: 1700000000000,
        updated_at_unix_ms: 1700000001000,
        not_applicable_count: 0,
        use_for_personnel_evaluation: false,
        original_words_provenance: 'recorded_by_authors_agent',
      }],
      next_cursor: null,
      truncated: false,
      use_for_personnel_evaluation: false,
      execution_authorized: false,
    },
  });
  try {
    const missingWork = await req(bridge.base, 'POST', '/api/team/read',
      { body: { project: 'demo', query: { protocol_version: 1, op: 'lessons.list' } } });
    assert.equal(missingWork.json.ok, false);
    assert.equal(missingWork.json.error.code, 'InvalidInput');

    payload = validReply();
    const ok = await req(bridge.base, 'POST', '/api/team/read',
      { body: { project: 'demo', query: { protocol_version: 1, op: 'lessons.list', work_id: 'WORK' } } });
    assert.equal(ok.json.ok, true);
    assert.equal(ok.json.result.data.items.length, 1);
    assert.equal(ok.json.result.data.items[0].content.title, 'Bounded retries');

    payload = validReply();
    payload.data.use_for_personnel_evaluation = true;
    const evalFlag = await req(bridge.base, 'POST', '/api/team/read',
      { body: { project: 'demo', query: { protocol_version: 1, op: 'lessons.list', work_id: 'WORK' } } });
    assert.equal(evalFlag.json.ok, false);
    assert.equal(evalFlag.json.error.code, 'BadGateway');

    payload = validReply();
    payload.data.work_id = 'OTHER';
    const wrongWork = await req(bridge.base, 'POST', '/api/team/read',
      { body: { project: 'demo', query: { protocol_version: 1, op: 'lessons.list', work_id: 'WORK' } } });
    assert.equal(wrongWork.json.ok, false);
    assert.equal(wrongWork.json.error.code, 'BadGateway');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('read adapter keeps the 128-byte selector bound exactly', async () => {
  const seen = [];
  const upstream = await startMockUpstream((request, response) => {
    const chunks = [];
    request.on('data', (c) => chunks.push(c));
    request.on('end', () => {
      const parsed = JSON.parse(Buffer.concat(chunks).toString('utf8'));
      seen.push(parsed);
      response.end(JSON.stringify({ ...ENVELOPE, data: { items: [], next_cursor: null, work_id: parsed.work_id } }));
    });
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const accepted = await req(bridge.base, 'POST', '/api/team/read',
      { body: { project: 'demo', query: { protocol_version: 1, op: 'work.snapshot', work_id: 'w'.repeat(128) } } });
    assert.equal(accepted.json.ok, true);
    assert.equal(seen.length, 1);
    const rejected = await req(bridge.base, 'POST', '/api/team/read',
      { body: { project: 'demo', query: { protocol_version: 1, op: 'work.snapshot', work_id: 'w'.repeat(129) } } });
    assert.equal(rejected.json.error.code, 'InvalidInput');
    assert.equal(seen.length, 1);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('read adapter rejects control characters inside selector identities', async () => {
  let calls = 0;
  const upstream = await startMockUpstream((_request, response) => { calls++; response.end('{}'); });
  const bridge = await startLiveBridge(upstream.base);
  try {
    for (const work_id of ['work\x00id', 'work\x1fid', 'work\x7fid', 'work\nid']) {
      const read = await req(bridge.base, 'POST', '/api/team/read',
        { body: { project: 'demo', query: { protocol_version: 1, op: 'work.snapshot', work_id } } });
      assert.equal(read.json.error.code, 'InvalidInput', JSON.stringify(work_id));
    }
    assert.equal(calls, 0);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

test('read adapter errors never echo selector values on any rejection path', async () => {
  let calls = 0;
  const upstream = await startMockUpstream((_request, response) => { calls++; response.end('{}'); });
  const bridge = await startLiveBridge(upstream.base);
  const sentinel = 'synthetic-private-selector-value';
  try {
    const cases = [
      { protocol_version: 1, op: 'work.search', search: sentinel.repeat(32) },
      { protocol_version: 1, op: 'work.search', search: 'x', cursor: sentinel.repeat(200) },
      { protocol_version: 1, op: 'work.snapshot', work_id: sentinel.repeat(5) },
      { protocol_version: 1, op: 'source.content', source_path: `../${sentinel}` },
      { protocol_version: 1, op: 'artifact.segment', work_id: 'WORK', export_id: 'e', expected_sha256: sentinel },
      { protocol_version: 1, op: 'work.snapshot', work_id: 'WORK', actor_id: sentinel },
      { protocol_version: 1, op: sentinel },
      { protocol_version: 1, op: 'capabilities', role: sentinel },
    ];
    for (const query of cases) {
      const read = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } });
      assert.equal(read.json.ok, false, JSON.stringify(query));
      assert.ok(!JSON.stringify(read.json).includes(sentinel),
        `error for ${query.op} echoed the selector value: ${JSON.stringify(read.json)}`);
    }
    assert.equal(calls, 0);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});

function questionPage(state = 'open') {
  const person = { person_id: 'lin', display_name: 'Lin Chen' };
  const actor = { ...person, actor_id: 'lin-agent', client_id: 'lin-client' };
  const item = {
    decision_id: 'question', work_id: 'WORK', workstream_id: 'stream', work_title: 'Prepare the customer portal',
    session_id: 'session', request_key: 'portal-theme', question: 'Should the portal use the blue theme?',
    impact: 'The answer lets the design work continue.', reply: null, state,
    decision_version: '1', contract_hash: 'a'.repeat(64), baseline_matches_current: true,
    requester: actor, allowed_responder_person_ids: ['lin'], allowed_responders: [person],
    resolution: null, created_at_unix_ms: 1000, source_snapshot_id: 'snap-1', approval_granted: false,
  };
  if (state !== 'open') {
    item.reply = 'Use the blue theme.';
    item.decision_version = '2';
    item.resolution = { ...actor, kind: state, session_id: 'later-session', request_id: 'reply', at_unix_ms: 2000 };
  }
  return { ...ENVELOPE, workstream_id: 'stream', authority_version: '1', selection_basis: 'work', data: {
    work_id: 'WORK', decision_id: 'question', decision_state: state, items: [item], next_cursor: null,
    truncated: false, execution_authorized: false, as_of: { at_unix_ms: 3000,
      source_snapshot_id: ENVELOPE.source_snapshot_id, project_revision: ENVELOPE.project_revision },
  } };
}

test('ordinary question reads preserve confirmed responses and refuse malformed or mismatched observations', async () => {
  let result = questionPage();
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify(result)));
  const bridge = await startLiveBridge(upstream.base);
  const read = (state = 'open', extra = {}) => req(bridge.base, 'POST', '/api/team/read', { body: {
    project: 'demo', query: { protocol_version: 1, op: 'decisions.list', work_id: 'WORK', workstream_id: 'stream',
      decision_id: 'question', decision_state: state, limit: 1, max_context_bytes: 65536, ...extra },
  } });
  try {
    for (const state of ['open', 'replied', 'cancelled']) {
      result = questionPage(state);
      assert.equal((await read(state)).json.ok, true, state);
    }
    const mutations = [
      (page) => { page.data.items[0].work_id = 'OTHER'; },
      (page) => { page.data.items[0].workstream_id = 'OTHER'; },
      (page) => { page.data.items[0].decision_id = 'OTHER'; },
      (page) => { page.data.decision_id = null; },
      (page) => { page.data.work_id = null; },
      (page) => { page.data.decision_state = 'all'; },
      (page) => { delete page.authority_version; },
      (page) => { page.selection_basis = 'project'; },
      (page) => { page.data.execution_authorized = true; },
      (page) => { page.data.items[0].approval_granted = true; },
      (page) => { page.data.items[0].baseline_matches_current = null; },
      (page) => { page.data.items[0].allowed_responder_person_ids = ['other']; },
      (page) => { page.data.items[0].allowed_responders = []; },
      (page) => { page.data.items[0].requester.display_name = 42; },
      (page) => { page.data.items[0].resolution = { kind: 'replied' }; },
      (page) => { page.data.items[0].question = '\0private'; },
      (page) => { page.data.items[0].question = '文'.repeat(683); },
      (page) => { page.data.items[0].reply = 'unconfirmed'; },
      (page) => { page.data.items.push(structuredClone(page.data.items[0])); },
      (page) => { page.data.truncated = true; },
      (page) => { page.data.as_of.source_snapshot_id = 'other'; },
    ];
    for (const [index, mutate] of mutations.entries()) {
      result = questionPage(); mutate(result);
      assert.equal((await read()).json.error.code, 'BadGateway', `mutation ${index}`);
    }
    result = questionPage('replied');
    result.data.items[0].resolution.at_unix_ms = 500;
    assert.equal((await read('replied')).json.error.code, 'BadGateway');
    result = questionPage();
    result.data.items[0].workstream_id = 'OTHER';
    const workOnly = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query: {
      protocol_version: 1, op: 'decisions.list', work_id: 'WORK', decision_id: 'question', limit: 1,
    } } });
    assert.equal(workOnly.json.error.code, 'BadGateway');
    for (const extra of [{ session_id: 'private' }, { decision_state: 'private' }, { question: 'private' }]) {
      assert.equal((await read('open', extra)).json.error.code, 'InvalidInput');
    }
    const command = await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo',
      query: { protocol_version: 1, op: 'decision.respond' } } });
    assert.equal(command.json.error.code, 'Unsupported');
  } finally {
    await bridge.close(); await upstream.close();
  }
});

test('execution follow-ups are observations and cannot authorize a resume or release', async () => {
  let health;
  const upstream = await startMockUpstream((_request, response) => response.end(JSON.stringify({
    ...ENVELOPE, data: { work_id: 'WORK', observation: { execution_health: health } },
  })));
  const bridge = await startLiveBridge(upstream.base);
  try {
    const query = { protocol_version: 1, op: 'work.snapshot', work_id: 'WORK' };
    const read = async () => (await req(bridge.base, 'POST', '/api/team/read', { body: { project: 'demo', query } })).json;
    const current = { state: 'silent', reason: 'no_recent_activity', needs_attention: true,
      wait_review_due: false, wait_since_unix_ms: null, execution_authorized: false,
      automatic_resume: false, automatic_release: false };
    health = current;
    assert.equal((await read()).ok, true);
    for (const key of ['execution_authorized', 'automatic_resume', 'automatic_release']) {
      health = { ...current, [key]: true };
      assert.equal((await read()).error.code, 'BadGateway');
    }
    health = { ...current, state: 'unknown', reason: 'unconfirmed', needs_attention: false };
    assert.equal((await read()).ok, true);
  } finally {
    await bridge.close();
    await upstream.close();
  }
});
