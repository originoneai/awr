'use strict';

/**
 * Bridge contract tests for live five-fact completion projection forwarding
 * and boundary validation across:
 *   - GET /api/team/work
 *   - POST /api/team/read (`work.snapshot`, `work.observe`, `delivery.inspect`, `completion.inspect`)
 *
 * Uses the exact JSON schema serialized by `awr-server` (`FiveFactCompletionProjection`)
 * across Merged -> Released -> Rolled Back transitions and rejects tampered payloads.
 */
const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('http');
const path = require('path');
const { createTeamBridge } = require('../server/team-bridge');

const FIXTURE_DIR = path.resolve(__dirname, 'fixtures');
const WORK_ID = 'a';
const WORKSTREAM = '01000000000000000000000001';
const CONTRACT_HASH = 'a'.repeat(64);
const COMMIT = '1'.repeat(40);
const NOW = 1_795_089_600_000;

function makeLiveFiveFacts(stage) {
  const base = {
    work_id: WORK_ID,
    contract_hash: CONTRACT_HASH,
    required_completion_stages: [
      'implemented',
      'verified',
      'approved',
      'merged',
      'released_or_delivered',
    ],
    implemented: {
      status: 'satisfied',
      artifact_digest: 'a'.repeat(64),
      execution_id: 'exec-live-a',
      implementer_actor_id: 'agent',
    },
    verified: {
      status: stage === 'revoked' ? 'revoked' : 'satisfied',
      required_checks: ['ci.test', 'ci.export'],
      runs: stage === 'revoked' ? [] : [{
        check: 'evidence.report',
        run_id: 'ev-active-rerun',
        outcome: 'passed',
        input_digest: 'b'.repeat(64),
        source: 'trusted_executor',
      }],
      ...(stage === 'revoked' ? {
        missing_required_checks: ['ci.test', 'ci.export'],
        revoked_evidence_ids: ['ev-revoked-1'],
      } : {}),
    },
    approved: {
      status: 'satisfied',
      reviewer_actor_id: 'reviewer',
      independence_kind: 'team_independent',
      approval_basis: 'human_independent_review',
      round_id: 'rr-live-1',
      round_index: 1,
    },
    merged: {
      status: 'satisfied',
      target_commit: COMMIT,
      content_proof_kind: 'exact_revision',
      target_checks_verified: true,
      trust_level: 'adapter_observation',
      automatically_verified: true,
    },
    post_delivery_risk: {
      has_risk: false,
      revoked_export_ids: [],
      invalidated_review_round_ids: [],
      reasons: [],
    },
  };

  if (stage === 'merged' || stage === 'revoked') {
    return {
      ...base,
      released_or_delivered: {
        status: 'pending',
        current_effective_release_id: null,
        current_effective_version: null,
        target_environment: null,
        trust_level: null,
        automatically_verified: false,
        history: [],
      },
      goal_closable: false,
      missing_required_stages: stage === 'revoked'
        ? ['verified', 'released_or_delivered']
        : ['released_or_delivered'],
    };
  }

  const releaseRecord = {
    release_id: 'rel-prod-1',
    tenant_id: 'reader-tenant',
    project_id: 'reader-project',
    work_id: WORK_ID,
    completion_receipt_id: null,
    target_environment: 'production',
    recipient: 'prod-cluster',
    release_version: 'v2.1.0',
    artifact_digest: 'a'.repeat(64),
    delivery_receipt_ref: 'deploy://prod/v2.1.0',
    post_release_check_status: 'passed',
    trust_level: 'adapter_observation',
    automatically_verified: true,
    rollback_of_release_id: null,
    is_current_effective: stage === 'released',
    recorded_by_actor_id: 'agent',
    reason: 'production rollout verified',
    created_at_unix_ms: NOW,
  };

  if (stage === 'released') {
    return {
      ...base,
      released_or_delivered: {
        status: 'satisfied',
        current_effective_release_id: 'rel-prod-1',
        current_effective_version: 'v2.1.0',
        target_environment: 'production',
        trust_level: 'adapter_observation',
        automatically_verified: true,
        history: [releaseRecord],
      },
      goal_closable: true,
      missing_required_stages: [],
    };
  }

  const rollbackRecord = {
    release_id: 'rel-prod-rb-2',
    tenant_id: 'reader-tenant',
    project_id: 'reader-project',
    work_id: WORK_ID,
    completion_receipt_id: null,
    target_environment: 'production',
    recipient: 'prod-cluster',
    release_version: 'v2.0.9',
    artifact_digest: '9'.repeat(64),
    delivery_receipt_ref: 'deploy://prod/rollback-v2.0.9',
    post_release_check_status: 'passed',
    trust_level: 'adapter_observation',
    automatically_verified: true,
    rollback_of_release_id: 'rel-prod-1',
    is_current_effective: true,
    recorded_by_actor_id: 'agent',
    reason: 'latency regression on production canary',
    created_at_unix_ms: NOW + 60_000,
  };

  return {
    ...base,
    released_or_delivered: {
      status: 'rolled_back',
      current_effective_release_id: 'rel-prod-rb-2',
      current_effective_version: 'v2.0.9',
      target_environment: 'production',
      trust_level: 'adapter_observation',
      automatically_verified: true,
      history: [releaseRecord, rollbackRecord],
    },
    goal_closable: false,
    missing_required_stages: ['released_or_delivered'],
  };
}

function envelope(data) {
  return {
    protocol_version: 1,
    workstream_id: WORKSTREAM,
    authority_version: '1',
    scope_id: 'main',
    selection_basis: 'explicit_workstream',
    coordinator_epoch: 'epoch-a',
    project_status: 'active',
    source_snapshot_id: 'snap-1',
    project_revision: '12',
    data,
  };
}

function makeSnapshotReply(fiveFacts) {
  const runtime = {
    state: 'completed',
    work_version: '4',
    last_fence: '1',
    recovery_blocked: false,
    selected_completion_id: 'comp-1',
  };
  return envelope({
    work_id: WORK_ID,
    contract_hash: CONTRACT_HASH,
    definition_state: 'enabled',
    title: 'Live release task',
    visible_contract: { acceptance: ['verified and released cleanly'], goals: ['ship'], required_dependencies: [] },
    runtime,
    context_complete: true,
    completeness_reasons: [],
    next_step: null,
    execution_admission: 'not_evaluated',
    snapshot: {
      version: 1,
      consistency: 'repeatable_read',
      project_revision: '12',
      source_snapshot_id: 'snap-1',
      coordinator_epoch: 'epoch-a',
      queried_at_unix_ms: NOW,
    },
    observation: {
      work_id: WORK_ID,
      contract_hash: CONTRACT_HASH,
      observed_at_unix_ms: NOW,
      execution_authorized: false,
      runtime,
      five_facts: fiveFacts,
    },
  });
}

function makeObserveReply(fiveFacts) {
  return envelope({
    work_id: WORK_ID,
    contract_hash: CONTRACT_HASH,
    observed_at_unix_ms: NOW,
    execution_authorized: false,
    five_facts: fiveFacts,
  });
}

function makeDeliveryReply(fiveFacts) {
  return envelope({
    delivery: {
      work_id: WORK_ID,
      awr_acceptance: { complete: true, runtime_state: 'completed', selected_completion_id: 'comp-1' },
      five_facts: fiveFacts,
    },
  });
}

function makeCompletionReply(fiveFacts) {
  return envelope({
    runtime_state: 'completed',
    selected_completion_id: 'comp-1',
    completion: {
      receipt_id: 'comp-1',
      contract_hash: CONTRACT_HASH,
    },
    five_facts: fiveFacts,
  });
}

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

function get(base, urlPath) {
  return new Promise((resolve, reject) => {
    http.get(base + urlPath, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode, json: JSON.parse(Buffer.concat(chunks).toString('utf8')) }));
    }).on('error', reject);
  });
}

function post(base, urlPath, body) {
  return new Promise((resolve, reject) => {
    const req = http.request(base + urlPath, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
    }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode, json: JSON.parse(Buffer.concat(chunks).toString('utf8')) }));
    });
    req.on('error', reject);
    req.write(JSON.stringify(body));
    req.end();
  });
}

test('bridge forwards live five_facts verbatim across Merged -> Released -> Rolled Back and rejects forged fields', async () => {
  let currentFacts = makeLiveFiveFacts('merged');
  let topLevel = false;
  const upstream = await startMockUpstream((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const query = JSON.parse(Buffer.concat(chunks).toString('utf8'));
      res.setHeader('content-type', 'application/json');
      if (query.op === 'work.snapshot') {
        const reply = makeSnapshotReply(topLevel ? undefined : currentFacts);
        if (topLevel) reply.data.five_facts = currentFacts;
        res.end(JSON.stringify(reply));
      } else if (query.op === 'work.observe') {
        res.end(JSON.stringify(makeObserveReply(currentFacts)));
      } else if (query.op === 'delivery.inspect') {
        res.end(JSON.stringify(makeDeliveryReply(currentFacts)));
      } else if (query.op === 'completion.inspect') {
        res.end(JSON.stringify(makeCompletionReply(currentFacts)));
      } else {
        res.writeHead(400);
        res.end(JSON.stringify({ code: 'Unsupported', message: query.op }));
      }
    });
  });
  const bridge = await startLiveBridge(upstream.base);
  try {
    const workUrl = `/api/team/work?project=one&work=${WORK_ID}&workstream=${encodeURIComponent(WORKSTREAM)}`;
    for (const stage of ['merged', 'released', 'rolled_back', 'revoked']) {
      currentFacts = makeLiveFiveFacts(stage);
      if (stage === 'merged') {
        currentFacts.verified.runs[0].summary_only = true;
      }
      const workRes = await get(bridge.base, workUrl);
      assert.equal(workRes.json.ok, true, stage);
      assert.deepEqual(workRes.json.work.five_facts, currentFacts, `GET /api/team/work ${stage}`);

      const snapRes = await post(bridge.base, '/api/team/read', {
        project: 'one',
        query: { protocol_version: 1, op: 'work.snapshot', work_id: WORK_ID, workstream_id: WORKSTREAM, max_context_bytes: 262144 },
      });
      assert.equal(snapRes.json.ok, true, `work.snapshot ${stage}`);
      assert.deepEqual(snapRes.json.result.data.observation.five_facts, currentFacts);

      const obsRes = await post(bridge.base, '/api/team/read', {
        project: 'one',
        query: { protocol_version: 1, op: 'work.observe', work_id: WORK_ID, workstream_id: WORKSTREAM },
      });
      assert.equal(obsRes.json.ok, true, `work.observe ${stage}`);
      assert.deepEqual(obsRes.json.result.data.five_facts, currentFacts);

      const delRes = await post(bridge.base, '/api/team/read', {
        project: 'one',
        query: { protocol_version: 1, op: 'delivery.inspect', work_id: WORK_ID, workstream_id: WORKSTREAM },
      });
      assert.equal(delRes.json.ok, true, `delivery.inspect ${stage}`);
      assert.deepEqual(delRes.json.result.data.delivery.five_facts, currentFacts);

      const compRes = await post(bridge.base, '/api/team/read', {
        project: 'one',
        query: { protocol_version: 1, op: 'completion.inspect', work_id: WORK_ID, workstream_id: WORKSTREAM },
      });
      assert.equal(compRes.json.ok, true, `completion.inspect ${stage}`);
      assert.deepEqual(compRes.json.result.data.five_facts, currentFacts);
    }

    currentFacts = makeLiveFiveFacts('merged');
    currentFacts.required_completion_stages = ['implemented', 'verified', 'approved', 'merged'];
    currentFacts.missing_required_stages = ['approved'];
    currentFacts.released_or_delivered.status = 'not_applicable';
    currentFacts.simulated_review_completion = true;
    Object.assign(currentFacts.approved, {
      status: 'simulated_only',
      independence_kind: 'simulated_member_independent',
      approval_basis: 'simulated_member_independent_review',
    });
    const simulated = await get(bridge.base, workUrl);
    assert.deepEqual(simulated.json.work.five_facts, currentFacts);
    for (const override of [
      { goal_closable: true },
      { work_id: undefined },
      { contract_hash: undefined },
      { approved: { ...currentFacts.approved, round_id: undefined } },
      { missing_required_stages: ['approved', 'verified'] },
      { verified: { status: 'failed' } },
      { post_delivery_risk: { has_risk: true } },
      { merged: { status: 'pending' } },
      { approved: { ...currentFacts.approved, independence_kind: 'team_independent' } },
    ]) {
      const original = currentFacts;
      currentFacts = { ...original, ...override };
      assert.equal((await get(bridge.base, workUrl)).json.error?.code, 'BadGateway');
      currentFacts = original;
    }

    for (const corrupt of [
      (facts) => { facts.simulated_review_completion = 'true'; },
      (facts) => { facts.simulated_review_completion = true; },
      (facts) => { facts.verified.runs[0].summary_only = 'false'; },
      (facts) => { facts.verified.failed_checks = {}; },
      (facts) => { facts.verified.missing_required_checks = ['ci.export', null]; },
      (facts) => { facts.post_delivery_risk.invalidated_review_round_ids = 3; },
    ]) {
      currentFacts = makeLiveFiveFacts('merged');
      corrupt(currentFacts);
      const malformed = await get(bridge.base, workUrl);
      assert.equal(malformed.json.error.code, 'BadGateway');
      for (topLevel of [true, false]) {
        const malformedRead = await post(bridge.base, '/api/team/read', {
          project: 'one',
          query: { protocol_version: 1, op: 'work.snapshot', work_id: WORK_ID, workstream_id: WORKSTREAM, max_context_bytes: 262144 },
        });
        assert.equal(malformedRead.json.error.code, 'BadGateway');
      }
    }

    // Tampered: operator_recorded falsely claiming automatically_verified: true MUST be rejected with BadGateway.
    currentFacts = makeLiveFiveFacts('released');
    currentFacts.released_or_delivered.trust_level = 'operator_recorded';
    currentFacts.released_or_delivered.automatically_verified = true;
    const forgedWork = await get(bridge.base, workUrl);
    assert.equal(forgedWork.json.ok, false);
    assert.equal(forgedWork.json.error.code, 'BadGateway');
    const forgedDel = await post(bridge.base, '/api/team/read', {
      project: 'one',
      query: { protocol_version: 1, op: 'delivery.inspect', work_id: WORK_ID, workstream_id: WORKSTREAM },
    });
    assert.equal(forgedDel.json.ok, false);
    assert.equal(forgedDel.json.error.code, 'BadGateway');

    // Tampered: cross-work five_facts work_id mismatch MUST be rejected with BadGateway.
    currentFacts = makeLiveFiveFacts('released');
    currentFacts.work_id = 'other-work';
    const wrongWork = await post(bridge.base, '/api/team/read', {
      project: 'one',
      query: { protocol_version: 1, op: 'work.snapshot', work_id: WORK_ID, workstream_id: WORKSTREAM, max_context_bytes: 262144 },
    });
    assert.equal(wrongWork.json.ok, false);
    assert.equal(wrongWork.json.error.code, 'BadGateway');
  } finally {
    await bridge.close();
    await upstream.close();
  }
});
