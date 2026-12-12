// @vitest-environment-options {"url":"https://team.example/"}
import { createHash } from 'node:crypto';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { shareableProjectLink } from '../lib/connection-links';
import { findHumanLanguageViolations } from '../lib/human-language-guard';
import type { Invitation } from '../lib/member-invitation';
import { RevocationProvider } from '../lib/revocation';
import { mockViewport } from '../test-utils';
import { MemberInviteButton } from './MemberInviteButton';

const STREAMS = [
  { id: '01WS0000000000000000000001', external_key: 'backend', authority_version: '3', write: true },
  { id: '01WS0000000000000000000002', external_key: 'frontend', authority_version: '2', write: false },
];
const identity = { role: 'project_admin', actor_id: 'private_admin', client_id: 'private_device', can_manage_members: true };
const overview = { ok: true, project: 'alpha', identity, workstreams: STREAMS.map((item) => ({ ...item, title: item.external_key + ' team' })) };
const existing = { actor_id: 'existing_member', display_name: 'Dave Lin', clients: [], clients_truncated: false };

type Request = Invitation['request'];
interface Scenario {
  management?: boolean;
  denied?: boolean;
  demo?: boolean;
  previewMismatch?: boolean;
  previewExisting?: boolean;
  duplicateOnPage?: number;
  conflict?: 'refresh' | 'lost';
  outcome?: 'unknown' | 'committed' | 'mismatch';
  receiptMismatch?: boolean;
  empty?: boolean;
  repeatedTitle?: boolean;
}

function fixture(options: Scenario = {}) {
  const calls: Array<{ url: string; body: string; headers: Headers }> = [];
  const plans: Request['plan'][] = [];
  const applied: Request[] = [];
  const checked: string[] = [];
  let inspections = 0;
  const demo = options.demo === true;
  const failure = (code: string) => Response.json({ ok: false, error: { code, message: 'private_protocol_error' } });
  const result = (data: object) => Response.json({ ok: true, data: { ...data, demo } });
  const receipt = (request: Request) => ({
    request_id: request.request_id,
    plan_digest: request.expected_plan,
    before_digest: request.expected_state,
    project_id: 'private_project',
    admin_actor_id: identity.actor_id,
    admin_client_id: identity.client_id,
    subject_actor_id: request.plan.subject.id,
    subject_client_id: request.plan.subject_client_id,
    state_basis: demo ? 'demo_simulation_only' : 'at_commit',
  });
  vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const body = String(init?.body ?? '{}');
    const request = JSON.parse(body);
    calls.push({ url, body, headers: new Headers(init?.headers) });
    if (url === '/api/team/access/inspect') {
      inspections++;
      if (options.denied) return failure('Forbidden');
      const page = request.payload.cursor ? 2 : 1;
      const workstreams = options.empty ? [] : options.repeatedTitle
        ? STREAMS.map((stream) => ({ ...stream, title: 'Repeated scope' }))
        : options.conflict && inspections > 1
        ? options.conflict === 'lost' ? [STREAMS[1]] : [{ ...STREAMS[0], authority_version: '4' }, STREAMS[1]]
        : STREAMS;
      return result({ items: options.duplicateOnPage === page ? [existing] : [],
        next_cursor: options.duplicateOnPage === 2 && page === 1 ? 'another_page' : null, workstreams });
    }
    if (url === '/api/team/access/preview') {
      plans.push(request.plan);
      const desired = structuredClone(request.plan);
      if (desired.credential) delete desired.credential.secret_hash;
      if (options.previewMismatch) desired.independent_review = true;
      return result({
        applied: false, desired,
        current: { project_id: 'private_project', actor: options.previewExisting ? existing : null, membership: null, grants: [] },
        state_digest: String(inspections).repeat(64),
        plan_digest: 'b'.repeat(64),
      });
    }
    if (url === '/api/team/access/apply') {
      applied.push(request);
      if (options.conflict && applied.length === 1) return failure('PreconditionsChanged');
      if (options.outcome) return failure('BadGateway');
      const record = receipt(request);
      if (options.receiptMismatch) record.subject_client_id = 'different';
      return result({ receipt: record });
    }
    if (url === '/api/team/access/outcome') {
      checked.push(request.request_id);
      if (options.outcome === 'unknown' || !options.outcome) return result({ outcome: 'unknown' });
      const record = receipt(applied[0]);
      if (options.outcome === 'mismatch') record.plan_digest = 'a'.repeat(64);
      return result({ outcome: 'committed', receipt: record });
    }
    return failure('NoRoute');
  }));
  const user = userEvent.setup();
  const write = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue(undefined);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  client.setQueryData(['team', 'overview', 'alpha'], overview);
  const button = (current: typeof identity) => <QueryClientProvider client={client}>
    <RevocationProvider><MemberInviteButton projectKey="alpha" projectName="Store support" identity={current} /></RevocationProvider>
  </QueryClientProvider>;
  const mounted = render(button({ ...identity, can_manage_members: options.management !== false }));
  async function open() {
    await user.click(await screen.findByTestId('members-invite-btn'));
  }
  async function prepare(role = 'developer', name = '林晓') {
    await open();
    await user.type(await screen.findByLabelText(i18n.t('memberInvite.nameLabel')), name);
    await user.click(screen.getByTestId('members-invite-role-' + role));
    await user.click(screen.getByLabelText(/backend team/));
    await user.click(screen.getByTestId('members-invite-preview-btn'));
  }
  async function confirm() {
    await user.click(await screen.findByTestId('members-invite-confirm-btn'));
  }
  return { user, write, calls, plans, applied, checked, open, prepare, confirm, client, mounted, button };
}

afterEach(async () => {
  await act(() => i18n.changeLanguage('zh-CN'));
});

describe('inviting members with personal access', () => {
  it.each(['http://team.example', 'https://localhost', 'https://local.localhost.', 'https://127.0.0.2', 'https://[::1]'])(
    'withholds an insecure or local-only address %s', (origin) => {
      expect(shareableProjectLink(origin, 'alpha')).toBeNull();
    });

  it('directs a new member to their own team website when this viewer uses a bound identity', async () => {
    const f = fixture();
    f.client.setQueryData(['team', 'projects'], { browser_access: false });
    await f.prepare();
    await f.confirm();
    await screen.findByText(i18n.t('memberInvite.openTeamPage', { project: 'Store support' }));
    expect(screen.queryByTestId('members-invite-link')).toBeNull();
    expect(screen.getByTestId('members-invite-access')).toBeTruthy();
    expect(f.write).not.toHaveBeenCalled();
  });

  it('requires verified management access before showing the entry and does not inspect members on mount', async () => {
    const f = fixture({ management: false });
    f.mounted.rerender(f.button(identity));
    expect(screen.getByTestId('members-invite-btn')).toBeTruthy();
    f.mounted.rerender(f.button({ ...identity, can_manage_members: false }));
    expect(screen.queryByTestId('members-invite-btn')).toBeNull();
    expect(f.calls.some((call) => call.url.includes('/access/'))).toBe(false);
  });

  it.each(['zh-CN', 'en-US'])('issues scoped temporary access separately from a safe project link on mobile in %s', async (language) => {
    const viewport = mockViewport(390);
    await act(() => i18n.changeLanguage(language));
    try {
      const before = Date.now();
      const f = fixture();
      await f.prepare('developer', '林晓');
      const summary = await screen.findByTestId('members-invite-preview-summary');
      expect(summary.textContent).toContain('林晓');
      expect(summary.textContent).toContain('backend team');
      expect(summary.textContent).not.toContain('frontend team');
      expect(screen.getByRole('dialog').textContent).toContain('Store support');
      expect(f.applied).toHaveLength(0);
      expect(f.write).not.toHaveBeenCalled();
      expect(findHumanLanguageViolations(screen.getByRole('dialog'))).toEqual([]);
      await f.confirm();
      await f.user.click(await screen.findByTestId('members-invite-link'));
      expect(f.write).toHaveBeenCalledWith(window.location.origin + '/agent-connect?scope=alpha');
      await f.user.click(screen.getByTestId('members-invite-access'));
      const access = f.write.mock.calls[1][0];
      const request = f.applied[0];
      expect(request.project).toBe('alpha');
      expect(request.plan).toEqual(f.plans[0]);
      expect(request.expected_state).toBe('1'.repeat(64));
      expect(request.expected_plan).toBe('b'.repeat(64));
      expect(request.plan.credential_project_scoped).toBe(true);
      expect(request.plan.credential?.expires_at_unix_ms).toBeGreaterThan(before);
      expect(request.plan.credential?.expires_at_unix_ms).toBeLessThanOrEqual(Date.now() + 15 * 60_000);
      expect(request.plan.credential?.secret_hash).toBe('sha256:' + createHash('sha256').update('awr-team-credential-v1:' + access).digest('hex'));
      expect(request.plan.credential?.id).toBe(access.split('.')[1]);
      expect(request.plan.subject.id).toMatch(/^member-[a-f0-9]{32}$/);
      expect(request.plan.subject.id).not.toEqual(request.plan.subject_client_id);
      expect(request.plan.grants).toEqual([{
        workstream_id: STREAMS[0].id, authority_version: '3', read: true, write: true, manage: false, attest_execution: false, reconcile_execution: false,
      }]);
      for (const call of f.calls) {
        if (call.url.includes('/access/')) expect(call.headers.get('x-awr-observer')).toBe('1');
        expect(call.url + call.body + JSON.stringify([...call.headers.entries()])).not.toContain(access);
      }
      expect(findHumanLanguageViolations(screen.getByRole('dialog'))).toEqual([]);
      expect(document.body.innerHTML).not.toContain(access);
      expect(JSON.stringify(f.client.getQueriesData({}))).not.toContain(access);
      expect(document.body.textContent).not.toMatch(/awr team join|AWR_TEAM_TOKEN|private_project/);
      await f.user.click(screen.getByTestId('members-invite-done-btn'));
      expect(screen.queryByTestId('members-invite-access')).toBeNull();
      await f.open();
      expect((await screen.findByLabelText(i18n.t('memberInvite.nameLabel')) as HTMLInputElement).value).toBe('');
      expect(screen.queryByTestId('members-invite-access')).toBeNull();
    } finally {
      viewport.restore();
    }
  });

  it.each([
    ['supervisor', 'maintainer', true],
    ['observer', 'reader', false],
    ['reviewer', 'reviewer', false],
  ] as const)('keeps %s within the previewed grants without independent review', async (role, template, write) => {
    const f = fixture();
    await f.prepare(role);
    const summary = await screen.findByTestId('members-invite-preview-summary');
    expect(summary.textContent).toContain(i18n.t(`memberInvite.roles.${role}.summary`));
    expect(f.plans[0]).toMatchObject({ role: template, business_roles: [role], independent_review: false,
      grants: [expect.objectContaining({ write, manage: false })] });
    expect(f.plans[0].assignment_grant).toBe(role === 'supervisor' ? true : undefined);
    if (role === 'reviewer') expect(summary.textContent).toContain('不授予独立复核决定权');
  });

  it.each([1, 2])('uses the existing account path instead of inviting a matching name on page %i', async (duplicateOnPage) => {
    const f = fixture({ duplicateOnPage });
    await f.open();
    await f.user.type(await screen.findByLabelText('成员姓名'), 'dave lin');
    if (duplicateOnPage === 2) {
      await f.user.click(screen.getByLabelText(/backend team/));
      await f.user.click(screen.getByTestId('members-invite-preview-btn'));
    }
    await f.user.click(await screen.findByTestId('members-invite-link'));
    expect(f.write).toHaveBeenCalledWith(window.location.origin + '/agent-connect?scope=alpha');
    expect(f.plans).toHaveLength(0);
    expect(f.applied).toHaveLength(0);
    expect(screen.queryByTestId('members-invite-access')).toBeNull();
  });

  it.each([{ previewMismatch: true }, { previewExisting: true }])('rejects a changed or pre-existing subject in preview %o', async (options) => {
    const f = fixture(options);
    await f.prepare();
    await screen.findByTestId('members-invite-error');
    expect(screen.queryByTestId('members-invite-confirm-btn')).toBeNull();
    expect(f.applied).toEqual([]);
  });

  it('shows the permission failure without exposing service diagnostics', async () => {
    const f = fixture({ denied: true });
    await f.open();
    expect((await screen.findByTestId('members-invite-forbidden')).textContent).toContain('项目管理权限');
    expect(document.body.textContent).not.toContain('private_protocol_error');
    expect(screen.queryByTestId('members-invite-preview-btn')).toBeNull();
  });

  it('does not create an account without a usable workstream', async () => {
    const f = fixture({ empty: true });
    await f.open();
    const button = await screen.findByTestId('members-invite-preview-btn') as HTMLButtonElement;
    expect(button.disabled).toBe(true);
    expect(f.plans).toEqual([]);
  });

  it('withholds actions for indistinguishable scope names', async () => {
    const f = fixture({ repeatedTitle: true });
    await f.open();
    await screen.findByText(i18n.t('memberInvite.unclear'));
    expect(screen.getAllByRole('checkbox').every((box) => (box as HTMLInputElement).disabled)).toBe(true);
    expect((screen.getByTestId('members-invite-preview-btn') as HTMLButtonElement).disabled).toBe(true);
    expect(f.plans).toEqual([]);
  });

  it('requires a fresh preview and confirmation after the authority version changes', async () => {
    const f = fixture({ conflict: 'refresh' });
    await f.prepare();
    await f.confirm();
    await f.user.click(await screen.findByTestId('members-invite-repreview-btn'));
    await screen.findByTestId('members-invite-preview-summary');
    expect(f.plans.map((plan) => plan.grants[0].authority_version)).toEqual(['3', '4']);
    expect(f.applied).toHaveLength(1);
    await f.confirm();
    await screen.findByTestId('members-invite-access');
    expect(f.applied[1].expected_state).toBe('2'.repeat(64));
  });

  it('does not grant another scope when the selected workstream disappears', async () => {
    const f = fixture({ conflict: 'lost' });
    await f.prepare();
    await f.confirm();
    await f.user.click(await screen.findByTestId('members-invite-repreview-btn'));
    expect(await screen.findByText(i18n.t('memberInvite.scopeChanged'))).toBeTruthy();
    expect(f.plans).toHaveLength(1);
    expect(f.applied).toHaveLength(1);
    const remaining = screen.getByLabelText(/frontend team/) as HTMLInputElement;
    expect(remaining.checked).toBe(false);
    await f.user.click(remaining);
    await f.user.click(screen.getByTestId('members-invite-preview-btn'));
    await screen.findByTestId('members-invite-preview-summary');
    expect(f.plans[1].grants).toMatchObject([{ workstream_id: STREAMS[1].id, write: false }]);
    expect(f.applied).toHaveLength(1);
  });

  it('reconciles an uncertain write once, using the original request', async () => {
    const f = fixture({ outcome: 'committed' });
    await f.prepare();
    await f.confirm();
    await screen.findByTestId('members-invite-access');
    expect(f.applied).toHaveLength(1);
    expect(f.checked).toEqual([f.applied[0].request_id]);
  });

  it.each([{ outcome: 'unknown' }, { outcome: 'mismatch' }, { receiptMismatch: true }] as const)('withholds access when the original result is uncertain %o', async (options) => {
    const f = fixture(options);
    await f.prepare();
    await f.confirm();
    const check = await screen.findByTestId('members-invite-outcome-btn');
    await waitFor(() => expect(f.checked.length).toBe(1));
    await f.user.click(check);
    await waitFor(() => expect(f.checked.length).toBe(2));
    expect(f.applied).toHaveLength(1);
    expect(screen.queryByTestId('members-invite-confirm-btn')).toBeNull();
    expect(screen.queryByTestId('members-invite-access')).toBeNull();
  });

  it('removes delivery controls when the administrator changes', async () => {
    const f = fixture();
    await f.prepare();
    await f.confirm();
    await screen.findByTestId('members-invite-access');
    f.mounted.rerender(f.button({ ...identity, client_id: 'other_client' }));
    await waitFor(() => expect(screen.queryByTestId('members-invite-access')).toBeNull());
    expect(f.write).not.toHaveBeenCalled();
  });

  it('does not create credentials or instructions in a demonstration', async () => {
    const f = fixture({ demo: true });
    await f.prepare();
    await f.confirm();
    await screen.findByText(i18n.t('memberInvite.demoDone'));
    expect(f.applied[0].plan.credential).toBeNull();
    expect(screen.queryByTestId('members-invite-link')).toBeNull();
    expect(screen.queryByTestId('members-invite-access')).toBeNull();
    expect(f.write).not.toHaveBeenCalled();
  });
});
