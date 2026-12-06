import { createHash } from 'node:crypto';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { findHumanLanguageViolations } from '../lib/human-language-guard';
import { RevocationProvider } from '../lib/revocation';
import { MemberInviteButton } from './MemberInviteButton';

const STATE_DIGEST_1 = '1'.repeat(64);
const PLAN_DIGEST_1 = '2'.repeat(64);
const STATE_DIGEST_2 = '3'.repeat(64);
const PLAN_DIGEST_2 = '4'.repeat(64);

const LIVE_OVERVIEW = {
  ok: true,
  project: 'alpha',
  mcp_url: 'https://team.example/v1/projects/alpha/mcp',
  works: [],
  workstreams: [
    { id: '01WS0000000000000000000001', external_key: 'backend', title: 'Backend stream' },
    { id: '01WS0000000000000000000002', external_key: 'frontend', title: 'Frontend stream' },
  ],
  coverage: {
    scope: { status: 'succeeded' },
    streams: [],
    works_enumerated: 0,
    works_total: 0,
    succeeded: 0,
    failed: 0,
    truncated: false,
  },
  freshness: {
    report_received: { status: 'not_measured' },
    authoritative: { status: 'not_measured' },
    page_read: { status: 'measured', at_unix_ms: 1761840000000 },
  },
};

function renderInviteButton(projectKey: string | null = 'alpha') {
  const queryClient = new QueryClient({
    defaultOptions: {
      queries: { retry: false },
    },
  });
  return render(
    <QueryClientProvider client={queryClient}>
      <RevocationProvider>
        <MemberInviteButton projectKey={projectKey} />
      </RevocationProvider>
    </QueryClientProvider>,
  );
}

function assertDialogHumanLanguageClean(dialog: HTMLElement) {
  const clone = dialog.cloneNode(true) as HTMLElement;
  clone.querySelectorAll('[data-invite-command]').forEach((node) => node.remove());
  expect(findHumanLanguageViolations(clone)).toEqual([]);
  const text = clone.textContent ?? '';
  expect(text).not.toContain('PostgreSQL');
  expect(text).not.toContain('access.manage_project');
  expect(text).not.toContain('state_digest');
  expect(text).not.toContain('plan_digest');
  expect(text).not.toContain('Actor ID');
  expect(text).not.toContain('Client ID');
}

afterEach(async () => {
  await act(async () => {
    await i18n.changeLanguage('zh-CN');
  });
});

describe('MemberInviteButton', () => {
  it('never calls /api/team/access/* automatically on mount', async () => {
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, init });
      if (url.startsWith('/api/team/overview')) {
        return Response.json(LIVE_OVERVIEW);
      }
      return Response.json({ ok: true });
    }));

    renderInviteButton('alpha');
    await waitFor(() => {
      expect(calls.some((c) => c.url.startsWith('/api/team/overview'))).toBe(true);
    });
    expect(calls.some((c) => c.url.includes('/api/team/access'))).toBe(false);
  });

  it('completes the live 2-step preview-and-apply flow cleanly with zero protocol leaks and clears secrets on close', async () => {
    const calls: Array<{ url: string; method?: string; headers?: Record<string, string>; rawBody?: string }> = [];

    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const rawBody = typeof init?.body === 'string' ? init.body : undefined;
      calls.push({
        url,
        method: init?.method,
        headers: init?.headers as Record<string, string> | undefined,
        rawBody,
      });

      if (url.startsWith('/api/team/overview')) {
        return Response.json(LIVE_OVERVIEW);
      }
      if (url === '/api/team/access/inspect') {
        return Response.json({
          ok: true,
          data: {
            items: [],
            next_cursor: null,
            workstreams: [
              { id: '01WS0000000000000000000001', external_key: 'backend', authority_version: '3', write: true },
              { id: '01WS0000000000000000000002', external_key: 'frontend', authority_version: '2', write: true },
            ],
            actor_id: 'admin',
            raw_secrets_in_response: false,
          },
        });
      }
      if (url === '/api/team/access/preview') {
        const body = JSON.parse(rawBody || '{}');
        return Response.json({
          ok: true,
          data: {
            applied: false,
            state_digest: STATE_DIGEST_1,
            plan_digest: PLAN_DIGEST_1,
            current: { actor: null, membership: null, grants: [], credentials: [] },
            desired: {
              ...body.plan,
              credential: { id: body.plan.credential.id, expires_at_unix_ms: null },
            },
            raw_secrets_in_response: false,
          },
        });
      }
      if (url === '/api/team/access/apply') {
        const body = JSON.parse(rawBody || '{}');
        return Response.json({
          ok: true,
          data: {
            replayed: false,
            receipt: {
              request_id: body.request_id,
              project_revision: '42',
              subject_actor_id: body.plan.subject.id,
              subject_client_id: body.plan.subject_client_id,
            },
            raw_secrets_in_response: false,
          },
        });
      }
      return Response.json({ ok: false, error: { code: 'NoRoute' } });
    }));

    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue(undefined);
    renderInviteButton('alpha');

    await user.click(screen.getByTestId('members-invite-btn'));

    // Wait for inspect to populate workstreams.
    await screen.findByText('Backend stream');
    expect(screen.getByText('Frontend stream')).toBeTruthy();

    const dialog = document.querySelector('dialog.member-invite-dialog') as HTMLElement;
    assertDialogHumanLanguageClean(dialog);

    // Uncheck frontend so only backend is granted.
    await user.click(screen.getByLabelText(/Frontend stream/));

    // Configure member details with human-first name + optional advanced identifier.
    await user.type(screen.getByLabelText(/成员姓名/), 'Dave Lin');
    await user.click(screen.getByTestId('members-invite-advanced-toggle'));
    await user.type(screen.getByLabelText(/成员账号标识/), 'dave');
    await user.click(screen.getByTestId('members-invite-role-developer'));

    // Step 1 -> Step 2 (preview).
    await user.click(screen.getByTestId('members-invite-preview-btn'));
    const summary = await screen.findByTestId('members-invite-preview-summary');
    assertDialogHumanLanguageClean(dialog);
    expect(summary.textContent).toContain('Dave Lin');
    expect(summary.textContent).toContain('开发');
    expect(summary.textContent).toContain('Backend stream');
    expect(summary.textContent).not.toContain('11111111');
    expect(summary.textContent).not.toContain('22222222');
    expect(summary.textContent).not.toContain('inv_dave_');

    // Step 2 -> Step 3 (apply).
    await user.click(screen.getByTestId('members-invite-confirm-btn'));
    const commandNode = await screen.findByTestId('members-invite-command');
    expect(screen.getByTestId('members-invite-onetime-warning')).toBeTruthy();
    assertDialogHumanLanguageClean(dialog);
    expect(dialog.textContent).not.toContain('项目版本');

    const commandText = commandNode.textContent || '';
    const match = /^AWR_TEAM_TOKEN=(awr1\.([A-Za-z0-9_-]+)\.([0-9a-f]{64})) awr team join "([^"]+)"$/.exec(commandText);
    expect(match, `unexpected command format: ${commandText}`).not.toBeNull();
    const realBearer = match![1];
    const credId = match![2];
    const secretHex = match![3];
    const joinUrl = new URL(match![4]);

    expect(joinUrl.origin + joinUrl.pathname).toBe('https://team.example/v1/projects/alpha/mcp');
    expect(joinUrl.searchParams.get('actor_id')).toBe('dave');
    expect(joinUrl.searchParams.get('client_id')).toBe('dave-cli');
    expect(joinUrl.searchParams.get('workstream_id')).toBe('01WS0000000000000000000001');

    // Verify SHA-256 hash sent to preview and apply matches awr-team-credential-v1:<bearer> exactly.
    const expectedHash = `sha256:${createHash('sha256').update(`awr-team-credential-v1:${realBearer}`).digest('hex')}`;
    const previewCall = calls.find((c) => c.url === '/api/team/access/preview');
    const applyCall = calls.find((c) => c.url === '/api/team/access/apply');
    expect(previewCall).toBeDefined();
    expect(applyCall).toBeDefined();
    expect(previewCall?.headers?.['x-awr-observer']).toBe('1');
    expect(applyCall?.headers?.['x-awr-observer']).toBe('1');

    const previewPayload = JSON.parse(previewCall!.rawBody!);
    const applyPayload = JSON.parse(applyCall!.rawBody!);
    expect(previewPayload.plan.credential.id).toBe(credId);
    expect(previewPayload.plan.credential.secret_hash).toBe(expectedHash);
    expect(previewPayload.plan.credential_project_scoped).toBe(true);
    expect(previewPayload.plan.grants).toEqual([
      {
        workstream_id: '01WS0000000000000000000001',
        authority_version: '3',
        read: true,
        write: true,
        manage: false,
        attest_execution: false,
        reconcile_execution: false,
      },
    ]);
    expect(applyPayload.expected_state).toBe(STATE_DIGEST_1);
    expect(applyPayload.expected_plan).toBe(PLAN_DIGEST_1);
    expect(applyPayload.request_id).toMatch(/^inv_req_[0-9a-f]{24}$/);
    expect(applyPayload.plan).toEqual(previewPayload.plan);

    // CRITICAL SECURITY CHECK: plaintext bearer and secret hex must NEVER appear in any HTTP call.
    for (const call of calls) {
      expect(call.rawBody ?? '').not.toContain(realBearer);
      expect(call.rawBody ?? '').not.toContain(secretHex);
      expect(JSON.stringify(call.headers ?? {})).not.toContain(realBearer);
      expect(JSON.stringify(call.headers ?? {})).not.toContain(secretHex);
    }

    // One-click copy writes the exact command.
    await user.click(screen.getByTestId('members-invite-copy-btn'));
    expect(writeText).toHaveBeenCalledWith(commandText);
    expect(screen.getByTestId('members-invite-copy-btn').textContent).toContain('已复制');

    // Closing the dialog wipes plaintext token from state and DOM.
    await user.click(screen.getByTestId('members-invite-done-btn'));
    expect(screen.queryByTestId('members-invite-command')).toBeNull();
    expect(document.body.textContent ?? '').not.toContain(realBearer);

    // Reopening starts clean on Step 1 without any leaked command or token.
    await user.click(screen.getByTestId('members-invite-btn'));
    await screen.findByLabelText(/成员姓名/);
    expect(screen.queryByTestId('members-invite-command')).toBeNull();
    expect(document.body.textContent ?? '').not.toContain(realBearer);
  });

  it('derives valid actor_id for CJK names automatically without opening advanced options', async () => {
    const previewPlans: Array<Record<string, unknown>> = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.startsWith('/api/team/overview')) return Response.json(LIVE_OVERVIEW);
      if (url === '/api/team/access/inspect') {
        return Response.json({
          ok: true,
          data: {
            workstreams: [
              { id: '01WS0000000000000000000001', external_key: 'backend', authority_version: '1', write: true },
            ],
          },
        });
      }
      if (url === '/api/team/access/preview') {
        const body = JSON.parse(String(init?.body || '{}'));
        previewPlans.push(body.plan);
        return Response.json({
          ok: true,
          data: {
            applied: false,
            state_digest: STATE_DIGEST_1,
            plan_digest: PLAN_DIGEST_1,
            current: { actor: null, membership: null, grants: [] },
            desired: body.plan,
          },
        });
      }
      return Response.json({ ok: true });
    }));

    const user = userEvent.setup();
    renderInviteButton('alpha');
    await user.click(screen.getByTestId('members-invite-btn'));
    await screen.findByText(/Backend stream/);

    await user.type(screen.getByLabelText(/成员姓名/), '张伟');
    await user.click(screen.getByTestId('members-invite-preview-btn'));
    await screen.findByTestId('members-invite-preview-summary');

    expect(previewPlans[0]).toMatchObject({
      subject: {
        id: expect.stringMatching(/^member-[0-9a-f]{6}$/),
        display_name: '张伟',
      },
      subject_client_id: expect.stringMatching(/^member-[0-9a-f]{6}-cli$/),
    });
  });

  it('maps supervisor, observer, and reviewer roles to server-valid AdminAccessPlan fields', async () => {
    const previewPlans: Array<Record<string, unknown>> = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.startsWith('/api/team/overview')) return Response.json(LIVE_OVERVIEW);
      if (url === '/api/team/access/inspect') {
        return Response.json({
          ok: true,
          data: {
            workstreams: [
              { id: '01WS0000000000000000000001', external_key: 'backend', authority_version: '1', write: true },
            ],
          },
        });
      }
      if (url === '/api/team/access/preview') {
        const body = JSON.parse(String(init?.body || '{}'));
        previewPlans.push(body.plan);
        return Response.json({
          ok: true,
          data: {
            applied: false,
            state_digest: STATE_DIGEST_1,
            plan_digest: PLAN_DIGEST_1,
            current: { actor: null, membership: null, grants: [] },
            desired: body.plan,
          },
        });
      }
      return Response.json({ ok: true });
    }));

    const user = userEvent.setup();
    renderInviteButton('alpha');

    for (const [name, role] of [
      ['sup1', 'supervisor'],
      ['obs1', 'observer'],
      ['rev1', 'reviewer'],
    ] as const) {
      await user.click(screen.getByTestId('members-invite-btn'));
      await screen.findByText(/Backend stream/);
      await user.type(screen.getByLabelText(/成员姓名/), name);
      await user.click(screen.getByTestId(`members-invite-role-${role}`));
      await user.click(screen.getByTestId('members-invite-preview-btn'));
      await screen.findByTestId('members-invite-preview-summary');
      await user.click(screen.getByTestId('members-invite-close-btn'));
    }

    expect(previewPlans[0]).toMatchObject({
      role: 'maintainer',
      business_roles: ['supervisor'],
      assignment_grant: true,
      independent_review: false,
      grants: [expect.objectContaining({ read: true, write: true, manage: false })],
    });
    expect(previewPlans[1]).toMatchObject({
      role: 'reader',
      business_roles: ['observer'],
      independent_review: false,
      grants: [expect.objectContaining({ read: true, write: false, manage: false })],
    });
    expect(previewPlans[2]).toMatchObject({
      role: 'reviewer',
      business_roles: ['reviewer'],
      independent_review: false,
      grants: [expect.objectContaining({ read: true, write: true, manage: false })],
    });
  });

  it('clearly informs non-admin members in plain human language when Forbidden is returned', async () => {
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.startsWith('/api/team/overview')) return Response.json(LIVE_OVERVIEW);
      if (url === '/api/team/access/inspect') {
        return Response.json({ ok: false, error: { code: 'Forbidden', message: 'access denied' } });
      }
      return Response.json({ ok: true });
    }));

    const user = userEvent.setup();
    renderInviteButton('alpha');
    await user.click(screen.getByTestId('members-invite-btn'));

    const banner = await screen.findByTestId('members-invite-forbidden');
    expect(banner.textContent).toContain('项目管理员');
    expect(banner.textContent).not.toContain('access.manage_project');
    assertDialogHumanLanguageClean(document.querySelector('dialog.member-invite-dialog') as HTMLElement);
    expect(screen.queryByTestId('members-invite-preview-btn')).toBeNull();
  });

  it('offers re-preview on state/revision conflict and recovers cleanly', async () => {
    let inspectCount = 0;
    let previewCount = 0;
    let applyCount = 0;
    const previewVersions: string[] = [];
    const appliedExpectedStates: string[] = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.startsWith('/api/team/overview')) return Response.json(LIVE_OVERVIEW);
      if (url === '/api/team/access/inspect') {
        inspectCount += 1;
        return Response.json({
          ok: true,
          data: {
            workstreams: [
              { id: '01WS0000000000000000000001', external_key: 'backend', authority_version: String(inspectCount), write: true },
            ],
          },
        });
      }
      if (url === '/api/team/access/preview') {
        previewCount += 1;
        const body = JSON.parse(String(init?.body || '{}'));
        previewVersions.push(body.plan.grants[0].authority_version);
        return Response.json({
          ok: true,
          data: {
            applied: false,
            state_digest: previewCount === 1 ? STATE_DIGEST_1 : STATE_DIGEST_2,
            plan_digest: previewCount === 1 ? PLAN_DIGEST_1 : PLAN_DIGEST_2,
            current: { actor: null, membership: null, grants: [] },
            desired: body.plan,
          },
        });
      }
      if (url === '/api/team/access/apply') {
        applyCount += 1;
        const body = JSON.parse(String(init?.body || '{}'));
        appliedExpectedStates.push(body.expected_state);
        if (applyCount === 1) {
          return Response.json({ ok: false, error: { code: 'StateMismatch', message: 'state changed' } });
        }
        return Response.json({
          ok: true,
          data: {
            replayed: false,
            receipt: { request_id: body.request_id, project_revision: '43' },
          },
        });
      }
      return Response.json({ ok: true });
    }));

    const user = userEvent.setup();
    renderInviteButton('alpha');
    await user.click(screen.getByTestId('members-invite-btn'));
    await screen.findByText(/Backend stream/);
    await user.type(screen.getByLabelText(/成员姓名/), 'eve');
    await user.click(screen.getByTestId('members-invite-preview-btn'));
    await screen.findByTestId('members-invite-preview-summary');

    await user.click(screen.getByTestId('members-invite-confirm-btn'));
    expect(await screen.findByTestId('members-invite-conflict')).toBeTruthy();

    await user.click(screen.getByTestId('members-invite-repreview-btn'));
    await waitFor(() => {
      expect(previewVersions).toEqual(['1', '2']);
    });

    await user.click(screen.getByTestId('members-invite-confirm-btn'));
    const command = await screen.findByTestId('members-invite-command');
    expect(command.textContent).toMatch(/^AWR_TEAM_TOKEN=awr1\./);
    expect(appliedExpectedStates).toEqual([STATE_DIGEST_1, STATE_DIGEST_2]);
  });

  it('recovers an uncertain apply via /api/team/access/outcome', async () => {
    let appliedRequestId = '';
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.startsWith('/api/team/overview')) return Response.json(LIVE_OVERVIEW);
      if (url === '/api/team/access/inspect') {
        return Response.json({
          ok: true,
          data: {
            workstreams: [
              { id: '01WS0000000000000000000001', external_key: 'backend', authority_version: '1', write: true },
            ],
          },
        });
      }
      if (url === '/api/team/access/preview') {
        const body = JSON.parse(String(init?.body || '{}'));
        return Response.json({
          ok: true,
          data: {
            applied: false,
            state_digest: STATE_DIGEST_1,
            plan_digest: PLAN_DIGEST_1,
            current: { actor: null, membership: null, grants: [] },
            desired: body.plan,
          },
        });
      }
      if (url === '/api/team/access/apply') {
        appliedRequestId = JSON.parse(String(init?.body || '{}')).request_id;
        return Response.json({ ok: false, error: { code: 'BadGateway', message: 'proxy timeout' } });
      }
      if (url === '/api/team/access/outcome') {
        const body = JSON.parse(String(init?.body || '{}'));
        expect(body.request_id).toBe(appliedRequestId);
        return Response.json({
          ok: true,
          data: {
            outcome: 'committed',
            receipt: { request_id: body.request_id, project_revision: '44' },
          },
        });
      }
      return Response.json({ ok: true });
    }));

    const user = userEvent.setup();
    renderInviteButton('alpha');
    await user.click(screen.getByTestId('members-invite-btn'));
    await screen.findByText(/Backend stream/);
    await user.type(screen.getByLabelText(/成员姓名/), 'frank');
    await user.click(screen.getByTestId('members-invite-preview-btn'));
    await screen.findByTestId('members-invite-preview-summary');

    await user.click(screen.getByTestId('members-invite-confirm-btn'));
    const outcomeBtn = await screen.findByTestId('members-invite-outcome-btn');
    await user.click(outcomeBtn);

    const command = await screen.findByTestId('members-invite-command');
    expect(command.textContent).toMatch(/^AWR_TEAM_TOKEN=awr1\./);
  });

  it('shows an honest demo simulation banner in both zh-CN and en-US with zero human-language violations', async () => {
    const requests: string[] = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (typeof init?.body === 'string') requests.push(init.body);
      if (url.startsWith('/api/team/overview')) {
        return Response.json({ ...LIVE_OVERVIEW, mcp_url: undefined });
      }
      if (url === '/api/team/access/inspect') {
        return Response.json({
          ok: true,
          demo: true,
          persisted: false,
          data: {
            demo: true,
            persisted: false,
            workstreams: [
              { id: '01DEMO00000000000000000001', external_key: 'main', title: 'Main workstream', authority_version: '1', write: true },
            ],
          },
        });
      }
      if (url === '/api/team/access/preview') {
        const body = JSON.parse(String(init?.body || '{}'));
        return Response.json({
          ok: true,
          demo: true,
          persisted: false,
          data: {
            applied: false,
            demo: true,
            persisted: false,
            state_digest: STATE_DIGEST_1,
            plan_digest: PLAN_DIGEST_1,
            current: { actor: null, membership: null, grants: [] },
            desired: body.plan,
          },
        });
      }
      if (url === '/api/team/access/apply') {
        return Response.json({
          ok: true,
          demo: true,
          persisted: false,
          data: {
            replayed: false,
            demo: true,
            persisted: false,
            receipt: { state_basis: 'demo_simulation_only' },
          },
        });
      }
      return Response.json({ ok: true });
    }));

    const user = userEvent.setup();
    await act(async () => {
      await i18n.changeLanguage('en-US');
    });
    renderInviteButton('demo');
    await user.click(screen.getByTestId('members-invite-btn'));

    const demoBanner = await screen.findByTestId('members-invite-demo-banner');
    expect(demoBanner.textContent).toContain('Demo mode');
    expect(demoBanner.textContent).not.toContain('PostgreSQL');
    const dialog = document.querySelector('dialog.member-invite-dialog') as HTMLElement;
    assertDialogHumanLanguageClean(dialog);

    await user.type(screen.getByLabelText(/Member name/), 'Guest User');
    await user.click(screen.getByTestId('members-invite-preview-btn'));
    await screen.findByTestId('members-invite-preview-summary');
    assertDialogHumanLanguageClean(dialog);

    await user.click(screen.getByTestId('members-invite-confirm-btn'));
    const command = await screen.findByTestId('members-invite-command');
    assertDialogHumanLanguageClean(dialog);
    expect(command.textContent).toContain('AWR_TEAM_TOKEN=<DEMO_ONLY_NOT_ISSUED>');
    expect(command.textContent).not.toContain('awr1.');
    expect(screen.queryByTestId('members-invite-onetime-warning')).toBeNull();
    expect(screen.getByTestId('members-invite-demo-banner')).toBeTruthy();

    for (const raw of requests) {
      expect(raw).not.toMatch(/awr1\.[A-Za-z0-9_-]+\.[0-9a-f]{64}/);
    }
  });
});
