'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const { mapObservation, pullRequestReference, createGithubObserver } = require('../server/team-progress');

test('selected session, last participant, execution and reports preserve independent origins', () => {
  const origin = { actor_id: 'developer', client_id: 'dev-client', session_id: 'dev-session', model: null };
  const usage = { origin, input_tokens: 4000, stale: true };
  const progress = { origin: { actor_id: 'reviewer', client_id: 'review-client', session_id: 'review-session' } };
  const mapped = mapObservation({ session: { id: 'selected-session', actor_id: 'owner', client_id: 'owner-client' },
    last_participation: { actor_name: 'Reviewer', session_id: 'review-session' },
    execution: { state: 'succeeded', origin, receipt_details_available: false },
    usage, progress, collaboration: { source_synchronized: null, publication: { phase: 'confirmed' } } });
  assert.equal(mapped.last_participant, 'Reviewer');
  assert.equal(mapped.last_participation.session_id, 'review-session');
  assert.equal(mapped.session_id, 'selected-session');
  assert.deepEqual(mapped.execution.origin, origin);
  assert.deepEqual(mapped.usage, usage);
  assert.deepEqual(mapped.progress_report, progress);
  assert.equal(mapped.collaboration.source_synchronized, null);
  assert.equal(mapped.execution.report, null);
  assert.equal(mapObservation({ session: { actor_name: 'Selected owner' }, last_participation: null }).last_participant, null);
});

test('neutral delivery facts and authorized guidance survive without a repository provider', () => {
  const collaboration = { candidate: { digest: 'candidate-binding', selection_version: '4', current: false,
    required_checks: ['search'] }, verification: [], review: { state: 'approved', id: 'round' },
    integration: { state: 'unknown', id: 'request' }, publication: { phase: 'source_written' },
    facts_truncated: true, acceptance_inferred: false, source_synchronized: false };
  const guidance = { code: 'integration_unknown', when: 'Outcome unknown', because: ['Original request unsettled'],
    action: { op: 'delivery.integration.inspect', query: { protocol_version: 1, op: 'delivery.integration.inspect',
      work_id: 'WORK', workstream_id: 'stream', request_id: 'request' }, note: 'Inspect the original request' },
    recheck_on: 'New integration observation' };
  const mapped = mapObservation({ runtime: { state: 'in_progress' }, collaboration, guidance });
  assert.deepEqual(mapped.collaboration, collaboration);
  assert.deepEqual(mapped.guidance, guidance);
  assert.equal(mapped.pr_reference, null);
  assert.equal(mapped.status, 'in_progress');
  assert.equal(mapObservation({}).collaboration, null);
});

test('execution report, artifact, scoped settlement and recovery remain separate including legacy unknowns', () => {
  const mapped = mapObservation({ runtime: { state: 'in_progress' }, execution: {
    state: 'succeeded', terminal_reported: true, artifact_verified: false, effects_settled: true,
    settlement_basis: 'caller_asserted', settlement_scope: 'admitted_workspace_paths',
    recovery_blocked: true, recovery_cause: 'unattributed_or_other_execution', previous_epoch_review_required: true,
  } });
  assert.equal(mapped.status, 'in_progress');
  assert.equal(mapped.execution.terminal_reported, true);
  assert.equal(mapped.execution.artifact_verified, false);
  assert.equal(mapped.execution.effects_settled, true);
  assert.equal(mapped.execution.settlement_basis, 'caller_asserted');
  assert.equal(mapped.execution.settlement_scope, 'admitted_workspace_paths');
  assert.equal(mapped.execution.recovery_cause, 'unattributed_or_other_execution');
  assert.equal(mapped.execution.previous_epoch_review_required, true);
  assert.equal(mapped.attention, 'recovery_required');
  for (const value of [undefined, 'true', 1]) {
    const legacy = mapObservation({ execution: { state: 'succeeded', terminal_reported: value } }).execution;
    assert.equal(legacy.terminal_reported, null);
    assert.equal(legacy.artifact_verified, null);
    assert.equal(legacy.effects_settled, null);
  }
});

test('current viewer reconciliation authority preserves true, false and legacy unknown', () => {
  for (const [value, expected] of [[true, true], [false, false], [undefined, null], ['true', null]]) {
    const execution = { state: 'unknown' };
    if (value !== undefined) {
      execution.reconciliation_authority = value;
      execution.controlled_confirmation_available = value;
    }
    const mapped = mapObservation({ execution }).execution;
    assert.equal(mapped.reconciliation_authority, expected);
    assert.equal(mapped.controlled_confirmation_available, expected);
  }
});

test('reconciliation coverage exposes only the bounded configured-authority diagnosis', () => {
  for (const status of ['covered', 'insufficient', 'none']) {
    const coverage = mapObservation({ execution: { state: 'unknown', reconciliation_coverage: {
      status, basis: 'configured_authority', live_access_not_guaranteed: true,
      actor_id: 'private-actor', client_id: 'private-client', credential: 'secret-value',
    } } }).execution.reconciliation_coverage;
    assert.deepEqual(coverage, { status, basis: 'configured_authority', live_access_not_guaranteed: true });
    assert.ok(!JSON.stringify(coverage).includes('private-'));
    assert.ok(!JSON.stringify(coverage).includes('secret-value'));
  }
  assert.deepEqual(mapObservation({ execution: { state: 'unknown' } }).execution.reconciliation_coverage,
    { status: 'unsupported' });
  const noExecution = mapObservation({ runtime: { state: 'in_progress', recovery_blocked: true },
    reconciliation_coverage: { status: 'none', basis: 'configured_authority', live_access_not_guaranteed: true } });
  assert.equal(noExecution.execution, null);
  assert.equal(noExecution.attention, 'recovery_required');
  assert.equal(noExecution.reconciliation_coverage.status, 'none');
  for (const malformed of [null, [], { status: 'mystery', basis: 'configured_authority', live_access_not_guaranteed: true },
    { status: 'none', basis: 'credential_presence', live_access_not_guaranteed: true },
    { status: 'none', basis: 'configured_authority', live_access_not_guaranteed: false }]) {
    assert.deepEqual(mapObservation({ execution: { state: 'unknown', reconciliation_coverage: malformed },
      error: { code: 'Forbidden' } }).execution.reconciliation_coverage, { status: 'unknown' });
  }
});

test('elapsed claim stays separate from settled execution and current intake guidance', () => {
  for (const state of ['succeeded', 'failed', 'cancelled']) {
    const guidance = { code: 'task_intake', action: { op: 'claim.acquire', note: 'Acquire a fresh claim' } };
    const mapped = mapObservation({ runtime: { state: 'claimed', recovery_blocked: false },
      claim: { state: 'active', lease_live: false }, execution: { state, effects_settled: true, recovery_blocked: false },
      guidance });
    assert.equal(mapped.attention, 'lease_expired');
    assert.equal(mapped.execution.effects_settled, true);
    assert.equal(mapped.execution.recovery_blocked, false);
    assert.equal(mapped.next_step, guidance.action.note);
    assert.equal(mapped.status, 'claimed');
  }
});

test('background repository reads return immediately, retain cached observation time and bound concurrency', async () => {
  let release, clock = 1000, calls = 0, active = 0, maximum = 0;
  let gate = new Promise(resolve => { release = resolve; });
  const ref = n => ({ owner: 'example', repo: 'repo', number: n, url: `https://github.com/example/repo/pull/${n}` });
  const observe = createGithubObserver(async (url, options) => {
    calls++;
    assert.equal(options.headers.authorization, undefined);
    assert.equal(options.headers.cookie, undefined);
    if (url.includes('/pulls/')) { active++; maximum = Math.max(maximum, active); await gate; active--; }
    return { ok: true, json: async () => url.includes('/pulls/')
      ? { html_url: ref(Number(url.split('/').pop())).url, head: { sha: 'a'.repeat(40) }, state: 'open' }
      : url.includes('/check-runs?') ? { total_count: 0, check_runs: [] } : { total_count: 0, statuses: [] } };
  }, () => clock);
  for (let n = 1; n <= 4; n++) {
    const pending = observe.background(ref(n));
    assert.equal(pending.pending, true); assert.equal(pending.cached, false);
    assert.equal(pending.observed_at_ms, null); assert.equal(pending.ci, undefined);
  }
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(calls, 2);
  release(); await Promise.all([1, 2, 3, 4].map(n => observe(ref(n))));
  assert.equal(maximum, 2); assert.equal(calls, 12);
  const first = observe.background(ref(1));
  assert.equal(first.observed_at_ms, 1000); assert.equal(first.pending, false);
  clock = 1001000;
  gate = new Promise(resolve => { release = resolve; });
  const old = observe.background(ref(1));
  assert.equal(old.pending, true); assert.equal(old.cached, true); assert.equal(old.observed_at_ms, 1000);
  release(); await observe(ref(1));
  assert.equal(observe.background(ref(1)).observed_at_ms, clock);
});

test('background observation capacity cannot create an unbounded pending queue', async () => {
  let release, calls = 0;
  const gate = new Promise(resolve => { release = resolve; });
  const observe = createGithubObserver(async () => { calls++; await gate; return { ok: false, status: 500 }; });
  const ref = n => ({ owner: 'example', repo: 'repo', number: n, url: `https://github.com/example/repo/pull/${n}` });
  const retained = [];
  for (let n = 1; n <= 220; n++) {
    const result = observe.background(ref(n));
    if (n <= 200) retained.push(observe(ref(n)));
    else { assert.equal(result.reason, 'observation_capacity'); assert.equal(result.pending, false); }
  }
  await new Promise(resolve => setImmediate(resolve)); assert.equal(calls, 2);
  release(); await Promise.all(retained); assert.equal(calls, 200);
});

test('observation separates a claimant, responsible person, expired claim and unverified report', () => {
  const mapped = mapObservation({
    runtime: { state: 'claimed' }, session: { id: 's', actor_name: 'Member', client_id: 'client' },
    claim: { state: 'active', lease_live: false }, model: null, usage: null,
    checkpoint: { contract_matches_current: false, next_action: 'An old instruction' },
    execution: { state: 'running', receipt_details_available: false },
  });
  assert.equal(mapped.claimant, null);
  assert.equal(mapped.last_participant, 'Member');
  assert.equal(mapped.owner_person, null);
  assert.equal(mapped.agent, null);
  assert.equal(mapped.client_id, 'client');
  assert.equal(mapped.attention, 'lease_expired');
  assert.equal(mapped.next_step, null);
  assert.equal(mapped.execution.report, null);
  assert.equal(mapped.model, null);
  assert.equal(mapped.usage, null);
  assert.equal(mapObservation({ runtime: { state: 'completed' }, claim: { state: 'active', lease_live: false } }).attention, null);
});

test('client reports remain separate from assignment, live claim and current guidance', () => {
  const mapped = mapObservation({
    responsibility: { owner_name: 'Owner', executor_agent_id: 'assigned-executor' },
    session: { actor_name: 'Contributor' }, claim: { state: 'active', lease_live: true },
    client: { product: 'Example Agent', version: '1.0' }, model: { id: 'example-model', source: 'host_metadata' },
    progress: { summary: 'Tests running', stale: true },
    usage: { input_tokens: 0, output_tokens: null, scope: 'host_session' },
    checkpoint: { contract_matches_current: true, next_action: 'Register the same PR again' },
    guidance: { code: 'inspect_delivery', action: { note: 'Inspect the current delivery' } },
    execution: { receipt_details_available: false }, missing: { execution_receipt: 'permission_restricted' },
  });
  assert.equal(mapped.claimant, 'Contributor');
  assert.equal(mapped.owner_person, 'Owner');
  assert.equal(mapped.agent, 'Example Agent');
  assert.equal(mapped.delegated_agent, 'assigned-executor');
  assert.equal(mapped.model, 'example-model');
  assert.equal(mapped.progress_report.stale, true);
  assert.equal(mapped.usage.input_tokens, 0);
  assert.equal(mapped.usage.output_tokens, null);
  assert.equal(mapped.next_step, 'Inspect the current delivery');
  assert.equal(mapped.execution.receipt_missing, 'permission_restricted');
  assert.equal(mapObservation({ checkpoint: { contract_matches_current: true, next_action: 'Old step' } }).next_step, null);
});

test('only exact GitHub references in authorized current checkpoints or registered deliveries are used', () => {
  const checkpoint = { contract_matches_current: true, next_action: 'Review example/repo#12.', open_loops: [] };
  assert.deepEqual(pullRequestReference({ checkpoint }), {
    owner: 'example', repo: 'repo', number: 12, url: 'https://github.com/example/repo/pull/12',
    registration: 'checkpoint_mention', expected_head: null,
  });
  assert.equal(pullRequestReference({ checkpoint: { ...checkpoint, contract_matches_current: false } }), null);
  for (const text of ['https://github.com.evil.test/a/b/pull/1', 'http://127.0.0.1/pull/1', 'javascript:alert(1)', 'https://github.com/../../pull/1'])
    assert.equal(pullRequestReference({ checkpoint: { ...checkpoint, next_action: text } }), null);
});

test('GitHub observation checks the current SHA, combines checks and statuses, and caches concurrent reads', async () => {
  const ref = pullRequestReference({ checkpoint: { contract_matches_current: true, next_action: 'example/repo#12' } });
  let calls = 0;
  const observe = createGithubObserver(async (url, options) => {
    calls++;
    assert.equal(options.redirect, 'error');
    assert.equal(options.headers.authorization, undefined);
    const json = url.endsWith('/pulls/12') ? { html_url: ref.url, head: { sha: 'a'.repeat(40) }, state: 'open' }
      : url.includes('/check-runs?') ? { total_count: 1, check_runs: [{ status: 'completed', conclusion: 'success' }] }
        : { total_count: 1, statuses: [{ state: 'failure' }] };
    return { ok: true, json: async () => json };
  }, () => 1234);
  const [a, b] = await Promise.all([observe(ref), observe(ref)]);
  assert.equal(calls, 3);
  assert.deepEqual(a, b);
  assert.equal(a.ci, 'failed');
  assert.equal(a.head_sha, 'a'.repeat(40));
  assert.equal(a.observed_at_ms, 1234);
  assert.equal(a.source, 'github_public_api');
});

test('missing, truncated, pending and unavailable GitHub checks never become passed', async () => {
  const ref = { url: 'https://github.com/example/repo/pull/1', owner: 'example', repo: 'repo', number: 1 };
  for (const [checks, statuses, expected] of [
    [{ total_count: 0, check_runs: [] }, { total_count: 0, statuses: [] }, 'not_reported'],
    [{ total_count: 101, check_runs: [] }, { total_count: 0, statuses: [] }, 'incomplete'],
    [{ total_count: 1, check_runs: [{ status: 'in_progress' }] }, { total_count: 0, statuses: [] }, 'pending'],
    [{ total_count: 1, check_runs: [{ status: 'completed', conclusion: 'success' }] }, { total_count: 0, statuses: [] }, 'passed'],
  ]) {
    const observe = createGithubObserver(async url => ({ ok: true, json: async () => url.endsWith('/pulls/1')
      ? { html_url: ref.url, head: { sha: 'b'.repeat(40) }, state: 'open' }
      : url.includes('/check-runs?') ? checks : statuses }));
    assert.equal((await observe(ref)).ci, expected);
  }
  assert.equal((await createGithubObserver(async () => { throw new Error('unavailable'); })(ref)).unavailable, true);
});

test('GitHub cache avoids minute polling and shares rate-limit backoff across PRs', async () => {
  const ref = number => ({ url: `https://github.com/example/repo/pull/${number}`, owner: 'example', repo: 'repo', number });
  let clock = 1000, calls = 0, limited = false;
  const observe = createGithubObserver(async url => {
    calls++;
    if (limited) return { ok: false, status: 403, headers: new Map([
      ['x-ratelimit-remaining', '0'], ['x-ratelimit-reset', '3600'],
    ]) };
    return { ok: true, json: async () => url.includes('/pulls/')
      ? { html_url: ref(Number(url.split('/').pop())).url, head: { sha: 'a'.repeat(40) }, state: 'open' }
      : url.includes('/check-runs?') ? { total_count: 0, check_runs: [] } : { total_count: 0, statuses: [] } };
  }, () => clock);
  await observe(ref(1));
  clock += 60000; await observe(ref(1));
  assert.equal(calls, 3);
  clock += 300000; limited = true;
  assert.equal((await observe(ref(1))).unavailable, true);
  assert.equal(calls, 4);
  clock += 60000;
  assert.equal((await observe(ref(2))).unavailable, true);
  assert.equal(calls, 4);
  clock = 3602000; limited = false;
  assert.equal((await observe(ref(2))).ci, 'not_reported');
  assert.equal(calls, 7);
});

test('multiple public PRs retain observations within a sustainable shared request budget', async () => {
  let clock = 1000, calls = 0;
  const refs = Array.from({ length: 10 }, (_, i) => ({ number: i + 1, owner: 'example', repo: 'repo', url: `https://github.com/example/repo/pull/${i + 1}` }));
  const observe = createGithubObserver(async url => {
    calls++;
    return { ok: true, json: async () => url.includes('/pulls/')
      ? { html_url: refs[Number(url.split('/').pop()) - 1].url, head: { sha: 'c'.repeat(40) }, state: 'open' }
      : url.includes('/check-runs?') ? { total_count: 0, check_runs: [] } : { total_count: 0, statuses: [] } };
  }, () => clock);
  const first = await Promise.all(refs.map(observe));
  for (let minute = 1; minute < 40; minute++) {
    clock = 1000 + minute * 60000;
    assert.deepEqual(await Promise.all(refs.map(observe)), first);
  }
  assert.equal(calls, 30);
  clock += 60000; await Promise.all(refs.map(observe));
  assert.equal(calls, 60);
});

test('detail reports respect explicit claim boundaries without inventing a client capability', () => {
  const data = { progress: { summary: 'Earlier assignment' }, current_progress: null };
  assert.equal(mapObservation(data).progress_report, null);
  assert.equal(mapObservation(data).missing.progress, 'client_capability_unknown');
  assert.equal(mapObservation({ ...data, missing: { progress: 'permission_restricted' } }).missing.progress, 'permission_restricted');
  const current = { summary: 'Working on the revision', origin: { session_id: 'current' }, contract_matches_current: true };
  Object.assign(data, { session: { id: 'current', state: 'active' }, claim: { state: 'active', lease_live: true } });
  for (const bad of [{}, { ...current, origin: { session_id: 'previous' } }, { ...current, contract_matches_current: false }]) {
    assert.equal(mapObservation({ ...data, current_progress: bad }).progress_report, null);
  }
  assert.equal(mapObservation({ ...data, current_progress: current, claim: { state: 'expired' } }).progress_report, null);
  assert.deepEqual(mapObservation({ ...data, current_progress: current }).progress_report, current);
  assert.equal(data.progress.summary, 'Earlier assignment');
});

test('only a confirmed completion can replace claim progress with a matching work report', () => {
  const submitted = { summary: 'Submitted', origin: { session_id: 'author' }, contract_matches_current: true,
    reported_contract_hash: 'current', recorded_project_revision: '9' };
  const progress = { ...submitted, summary: 'Delivered', origin: { session_id: 'reviewer' }, recorded_project_revision: '10' };
  const runtime = { state: 'completed', selected_completion_id: 'chosen' };
  const data = { runtime, contract_hash: 'current', progress, current_progress: submitted,
    session: { id: 'author', state: 'active' }, claim: { state: 'active', lease_live: true } };
  assert.equal(mapObservation(data).progress_report, progress);
  for (const change of [
    { runtime: { state: 'claimed', selected_completion_id: 'chosen' } },
    { runtime: { state: 'completed', selected_completion_id: ' ' } },
    { runtime: { state: 'completed' } },
    { progress: { ...progress, contract_matches_current: false } },
    { progress: { ...progress, reported_contract_hash: 'old' } },
    { progress: { ...progress, recorded_project_revision: '8' } },
    { progress: null },
  ]) {
    assert.equal(mapObservation({ ...data, ...change }).progress_report, submitted);
  }
  const { current_progress, ...withoutClaimReport } = data;
  for (const sample of [withoutClaimReport, data, { ...data, current_progress: null }]) {
    const restricted = mapObservation({ ...sample, missing: { progress: 'permission_restricted' } });
    assert.equal(restricted.progress_report, null);
    assert.equal(restricted.missing.progress, 'permission_restricted');
  }
  assert.equal(mapObservation({ ...data, current_progress: null, runtime: { state: 'claimed' } }).progress_report, null);
  assert.equal(data.current_progress, submitted);
});
