'use strict';

const assert = require('node:assert/strict');
const { test } = require('node:test');
const { createDemoOrganization, DEMO_VARIANTS } = require('../server/demo-organization');
const { createTeamBridge } = require('../server/team-bridge');

function accessIn(variant) {
  const bridge = createTeamBridge({ demo: true, demoVariant: variant, demoTimestampShiftMs: 0 });
  return (project, payload = {}, operation = 'inspect') => {
    const route = bridge.routes['POST /api/team/access/' + operation];
    return route(null, { project, payload: { protocol_version: 1, ...payload } }, {}, {});
  };
}

test('canonical membership pages report the selected project, active grants and viewer only', async () => {
  const demo = createDemoOrganization({ variant: 'canonical' });
  const capabilities = demo.query('P-001', { op: 'capabilities' });
  assert.equal(capabilities.execution_authorized, false);
  assert.equal(capabilities.identity.can_manage_members, true);
  assert.equal(capabilities.identity.can_read_project_audit, true);
  assert.equal(capabilities.identity.role, 'project_admin');
  const inspect = accessIn('canonical');
  const first = await inspect('P-001', { limit: 2 });
  assert.equal(first.ok, true);
  assert.equal(first.data.demo, true);
  assert.equal(first.data.persisted, false);
  assert.equal(first.data.raw_secrets_in_response, false);
  assert.equal(first.data.actor_id, capabilities.identity.actor_id);
  assert.equal(first.data.items.length, 2);
  assert.ok(first.data.next_cursor);
  const last = await inspect('P-001', { limit: 2, cursor: first.data.next_cursor });
  assert.equal(last.data.next_cursor, null);
  const members = first.data.items.concat(last.data.items);
  assert.deepEqual(members.map((member) => member.display_name), ['周宁', '林悦', '陈宇', '许宁']);
  assert.deepEqual(members[1].business_roles, capabilities.identity.business_roles);
  assert.equal(members[1].clients[0].client_id, capabilities.identity.client_id);
  assert.deepEqual(first.data.workstreams.map((stream) => stream.title), ['前端', '后端', '验证']);
  for (const member of members) {
    assert.equal(member.clients_truncated, false);
    for (const client of member.clients) {
      assert.equal(client.actor_id, member.actor_id);
      for (const grant of client.grants) {
        assert.equal(grant.active, true);
        const stream = first.data.workstreams.find((item) => item.id === grant.workstream_id);
        assert.equal(grant.authority_version, stream.authority_version);
      }
    }
  }
  assert.deepEqual(members[2].clients[0].grants.map((grant) => grant.workstream_id), ['WS-002']);
  assert.ok(members[3].clients[0].grants.every((grant) => grant.read && !grant.write && !grant.manage));
  assert.equal((await inspect('P-001', { cursor: 'expired' })).error.code, 'CursorExpired');
});

test('canonical management is scoped to the granted project and current client', async () => {
  const demo = createDemoOrganization({ variant: 'canonical' });
  const access = accessIn('canonical');
  for (const project of ['P-002', 'P-003', 'P-004', 'unknown']) {
    if (demo.data.projects.some((item) => item.key === project)) {
      assert.equal(demo.query(project, { op: 'capabilities' }).identity.can_manage_members, false);
    }
    const denied = await access(project);
    assert.equal(denied.error.code, 'Forbidden');
    assert.equal(denied.data, undefined);
    assert.equal((await access(project, { plan: {} }, 'preview')).error.code, 'Forbidden');
    assert.equal((await access(project, { request_id: 'invite' }, 'outcome')).error.code, 'Forbidden');
  }
  demo.data.viewer.client_id = 'other-client';
  assert.equal(demo.query('P-001', { op: 'capabilities' }).identity.can_manage_members, false);
  assert.throws(() => demo.managedMembers('P-001', {}), { code: 'Forbidden' });
});

test('other demo modes do not inherit canonical member records or management access', async () => {
  for (const variant of DEMO_VARIANTS) {
    if (variant === 'canonical') continue;
    const demo = createDemoOrganization({ variant });
    const inspect = accessIn(variant);
    for (const project of demo.data.projects) {
      const capability = demo.upstream(project.key, { op: 'capabilities' });
      if (capability.status === 200) {
        assert.equal(capability.json.identity.can_manage_members, false, variant);
        if (variant === 'restricted') assert.equal(capability.json.identity.can_read_project_audit, false);
      } else assert.equal(capability.status, 403);
    }
    assert.throws(() => demo.managedMembers('P-001', {}), { code: 'Forbidden' });
    const legacy = await inspect('P-001');
    assert.deepEqual(legacy.data.items, [], variant);
    assert.equal(legacy.data.persisted, false);
  }
});
