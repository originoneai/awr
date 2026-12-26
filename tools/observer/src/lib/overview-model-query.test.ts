import { afterEach, describe, expect, it, vi } from 'vitest';
import { createAppQueryClient, overviewModelQueryOptions, POLL_INTERVAL_MS, revokeObservationReads } from './queries';
import type { TeamOverviewModelResponse } from './types';
import { deriveWorkPlan } from '../components/projects/work-plan-model';

function model(revision: string, readAt: number): TeamOverviewModelResponse {
  const empty = { coverage: 'complete', items: [] } as const;
  return {
    ok: true,
    project: 'portal',
    read_at_unix_ms: readAt,
    input: {
      tasks: { coverage: 'complete', items: [{ id: `task-${revision}`, title: `Revision ${revision}` }] },
      dependencies: empty,
      decisions: empty,
      reviewRounds: empty,
      handoffs: empty,
      members: empty,
      activity: empty,
      approvals: { coverage: 'unread', reason: 'not-read' },
      options: { nowUnixMs: readAt, stalledAfterDays: 3 },
    },
    coverage: Object.fromEntries(['tasks', 'dependencies', 'decisions', 'reviewRounds', 'handoffs', 'approvals', 'members', 'activity']
      .map((part) => [part, { status: 'complete', missing: [] }])) as unknown as TeamOverviewModelResponse['coverage'],
    freshness: {
      report_received: { status: 'not_measured' },
      authoritative: { status: 'measured', project_revision: revision,
        source_snapshot_id: 'synthetic-source', coordinator_epoch: 'synthetic-epoch' },
      page_read: { status: 'measured', at_unix_ms: readAt },
    },
  };
}

function response(value: TeamOverviewModelResponse) {
  return new Response(JSON.stringify(value), { status: 200, headers: { 'content-type': 'application/json' } });
}

function restrictedModel(readAt: number) {
  const value = model('42', readAt);
  value.input.tasks = { coverage: 'complete', items: [
    { id: 'available', started: false, externalWait: null, acceptanceCount: 1 },
    { id: 'unconfirmed', started: true, externalWait: null, report: null, agentActive: true },
  ] };
  value.freshness.authoritative = { status: 'not_measured' };
  for (const part of ['activity', 'members'] as const) {
    value.input[part] = { coverage: 'unread', reason: 'permission-restricted' };
    value.coverage[part] = { status: 'unread', reason: 'permission-restricted', missing: [] };
  }
  return value;
}

afterEach(() => vi.unstubAllGlobals());

describe('overview-model query ordering and revocation', () => {
  it('keeps the newer authoritative model when the older browser reply lands last', async () => {
    const releases: Array<(value: Response) => void> = [];
    const fetchMock = vi.fn((_input: RequestInfo | URL) => new Promise<Response>((resolve) => releases.push(resolve)));
    vi.stubGlobal('fetch', fetchMock);
    const client = createAppQueryClient({ retry: false });
    const options = overviewModelQueryOptions('portal');
    const context = { signal: new AbortController().signal, client } as never;
    const older = options.queryFn!(context);
    const newer = options.queryFn!(context);
    expect(options.refetchInterval).toBe(POLL_INTERVAL_MS);
    expect(String(fetchMock.mock.calls[0]?.[0])).toBe('/api/team/overview-model?project=portal');

    releases[1]?.(response(model('42', 4200)));
    releases[0]?.(response(model('41', 4100)));
    const [oldResult, newResult] = await Promise.all([older, newer]);
    expect(newResult.freshness.authoritative.project_revision).toBe('42');
    expect(oldResult.freshness.authoritative.project_revision).toBe('42');
    expect(oldResult.read_at_unix_ms).toBe(4200);
    expect(oldResult.input.tasks.items?.[0]?.id).toBe('task-42');
  });

  it('keeps authorized task states on repeated restricted reads and resumes ordering on a complete read', async () => {
    const replies = [restrictedModel(4100), restrictedModel(4200), model('43', 4300)];
    vi.stubGlobal('fetch', vi.fn(async () => response(replies.shift()!)));
    const client = createAppQueryClient({ retry: false });
    const options = overviewModelQueryOptions('portal');
    const context = { signal: new AbortController().signal, client } as never;
    await options.queryFn(context);
    const repeated = await options.queryFn(context);
    expect(repeated.ordering).toBeUndefined();
    expect(repeated.read_at_unix_ms).toBe(4200);
    expect(repeated.freshness.authoritative.status).toBe('not_measured');
    const plan = deriveWorkPlan({ projectKey: 'portal', model: repeated });
    expect(plan.allTasks.map((task) => task.status)).toEqual(['ready', 'unknown']);
    expect(plan.filters.all.count).toBe(2);
    expect(plan.coverage.modelRestrictedParts).toEqual(expect.arrayContaining(['activity', 'members']));
    expect((await options.queryFn(context)).freshness.authoritative.project_revision).toBe('43');
  });

  it('drops restricted directory and activity data even when an older request finishes later', async () => {
    const visible = model('42', 4200);
    visible.input.members = { coverage: 'complete', items: [{ personId: 'owner', displayName: 'Team member' }] };
    visible.input.activity = { coverage: 'complete', items: [{ id: 'event', atUnixMs: 4100 }] };
    let release!: (value: Response) => void;
    vi.stubGlobal('fetch', vi.fn()
      .mockResolvedValueOnce(response(visible))
      .mockImplementationOnce(() => new Promise<Response>((resolve) => { release = resolve; }))
      .mockResolvedValueOnce(response(restrictedModel(4300)))
      .mockResolvedValueOnce(response(model('41', 4400))));
    const client = createAppQueryClient({ retry: false });
    const options = overviewModelQueryOptions('portal');
    const context = { signal: new AbortController().signal, client } as never;
    await options.queryFn(context);
    const pending = options.queryFn(context);
    const restricted = await options.queryFn(context);
    expect(restricted.input.members.coverage).toBe('unread');
    expect(restricted.input.activity.coverage).toBe('unread');
    release(response(visible));
    expect(await pending).toEqual(restricted);
    expect(await options.queryFn(context)).toEqual(restricted);
  });

  it('still reports a genuine source or coordinator change as incomparable', async () => {
    const incoming = model('43', 4300);
    incoming.freshness.authoritative.coordinator_epoch = 'new-epoch';
    vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(response(model('42', 4200))).mockResolvedValueOnce(response(incoming)));
    const options = overviewModelQueryOptions('portal');
    const context = { signal: new AbortController().signal, client: createAppQueryClient() } as never;
    await options.queryFn(context);
    const conflict = await options.queryFn(context);
    expect(conflict.ordering).toBe('incomparable');
    expect(conflict.freshness.authoritative.project_revision).toBe('42');
  });

  it('preserves a real conflict without leaking the directory through an overlapping read', async () => {
    const visible = model('42', 4200);
    const denied = restrictedModel(4300);
    denied.freshness.authoritative = { ...visible.freshness.authoritative, coordinator_epoch: 'different' };
    let release!: (value: Response) => void;
    vi.stubGlobal('fetch', vi.fn()
      .mockResolvedValueOnce(response(visible))
      .mockResolvedValueOnce(response(denied))
      .mockImplementationOnce(() => new Promise<Response>((resolve) => { release = resolve; })));
    const options = overviewModelQueryOptions('portal');
    const context = { signal: new AbortController().signal, client: createAppQueryClient() } as never;
    await options.queryFn(context);
    const pending = options.queryFn(context);
    const overlapping = options.queryFn(context);
    const conflict = await pending;
    expect(conflict.ordering).toBe('incomparable');
    expect(conflict.input.members.coverage).toBe('unread');
    release(response(visible));
    expect(await overlapping).toEqual(conflict);
  });

  it('drops an in-flight model and stops reads after observation revocation', async () => {
    let release!: (value: Response) => void;
    const fetchMock = vi.fn(() => new Promise<Response>((resolve) => { release = resolve; }));
    vi.stubGlobal('fetch', fetchMock);
    const client = createAppQueryClient({ retry: false });
    const options = overviewModelQueryOptions('portal');
    const context = { signal: new AbortController().signal, client } as never;
    const pending = options.queryFn!(context);
    revokeObservationReads(client);
    release(response(model('42', 4200)));
    await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
    await expect(options.queryFn!(context)).rejects.toMatchObject({ name: 'AbortError' });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(overviewModelQueryOptions('portal', true).enabled).toBe(false);
  });
});
