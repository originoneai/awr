import { afterEach, describe, expect, it, vi } from 'vitest';
import { workInboxQueryOptions } from './queries';

function page(cursor: string | null, ids: string[] = [], revision = '2', client = 'reader') {
  return {
    ok: true,
    result: {
      protocol_version: 1, scope_id: 'main', coordinator_epoch: 'epoch',
      source_snapshot_id: 'source', project_revision: revision,
      data: {
        identity: { actor_id: 'member', client_id: client },
        items: ids.map((id) => ({
          item_key: id, work_id: id, workstream_id: 'project-stream', contract_hash: 'contract',
        })),
        next_cursor: cursor, execution_authorized: false,
      },
    },
  };
}

function serve(...pages: ReturnType<typeof page>[]) {
  const queries: Record<string, unknown>[] = [];
  vi.stubGlobal('fetch', async (url: string, init: RequestInit) => {
    expect(url).toBe('/api/team/read');
    const payload = JSON.parse(String(init.body));
    expect(payload.project).toBe('portal');
    queries.push(payload.query);
    return Response.json(pages.shift());
  });
  return queries;
}

const read = (signal = new AbortController().signal) => workInboxQueryOptions('portal', true).queryFn({ signal });

describe('work inbox pages', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('follows empty pages through the last cursor and counts each semantic item once', async () => {
    const queries = serve(page('second'), page('third', ['one']), page('fourth'), page(null, ['one', 'two']));
    const reply = await read();
    expect(queries).toEqual([undefined, 'second', 'third', 'fourth'].map((cursor) => ({
      op: 'work.inbox', protocol_version: 1, ...(cursor ? { cursor } : {}),
    })));
    expect(reply.result.data.items.map((item) => item.item_key)).toEqual(['one', 'two']);
    expect(reply.result.data.next_cursor).toBeNull();
  });

  it.each([
    ['SourceChanged', page(null, ['two'], '3')],
    ['Unauthenticated', page(null, ['two'], '2', 'other-reader')],
    ['InvalidResponse', page('second')],
  ] as const)('discards the whole read on %s', async (code, next) => {
    const queries = serve(page('second', ['one']), next);
    await expect(read()).rejects.toMatchObject({ code });
    expect(queries).toHaveLength(2);
  });

  it('does not issue any read after cancellation', async () => {
    const queries = serve(page(null));
    await expect(read(AbortSignal.abort())).rejects.toMatchObject({ name: 'AbortError' });
    expect(queries).toHaveLength(0);
  });
});
