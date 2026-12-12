import { useQueries, type QueryFunctionContext } from '@tanstack/react-query';
import pLimit from 'p-limit';
import { ApiError, apiPost } from '../../lib/api';
import { inboxProjectReadQueryOptions } from '../../lib/inbox-queries';
import { isObservationReadRevoked, readQueryDefaults, SHELL_POLL_INTERVAL_MS, workInboxQueryOptions } from '../../lib/queries';
import type { PlaneFreshness, TeamProject, TeamReadResponse, WorkInboxItem, WorkNextData, WorkNextItem } from '../../lib/types';

const readLimit = pLimit(4);
const PAGE_BUDGET = 20;

export interface WorkSuggestions {
  items: WorkNextItem[];
  events?: WorkInboxItem[];
  complete: boolean;
}

/** Navigation is advisory. Discard a torn read rather than mixing identities or revisions. */
export async function readWorkSuggestions(
  project: string, personId: string, revision: string, signal: AbortSignal, authority?: PlaneFreshness,
): Promise<WorkSuggestions> {
  const items: WorkNextItem[] = [];
  let reader: WorkNextData['identity'] | undefined;
  const cursors = new Set<string>();
  let cursor: string | undefined;
  for (let page = 0; page < PAGE_BUDGET; page++) {
    const response = await readLimit(() => {
      signal.throwIfAborted();
      return apiPost<TeamReadResponse<WorkNextData>>('/api/team/read', {
        project, query: { protocol_version: 1, op: 'work.next', limit: 50, ...(cursor ? { cursor } : {}) },
      }, signal);
    });
    signal.throwIfAborted();
    const data = response.result?.data;
    if (response.result?.protocol_version !== 1 || data?.execution_authorized !== false
      || data.identity?.person_id !== personId || response.result.project_revision !== revision
      || !Array.isArray(data.items) || data.items.length > 50 || !data.coverage) {
      return { items: [], complete: false };
    }
    reader ??= data.identity;
    if (reader.actor_id !== data.identity.actor_id || reader.client_id !== data.identity.client_id) {
      throw new ApiError('Unauthenticated', 'Work suggestions changed identity');
    }
    items.push(...data.items);
    if (data.next_cursor === null) {
      // The last page of a multi-page result is never a complete page by itself.
      const complete = (page > 0 || data.coverage.items_complete === true) && data.coverage.resume_complete === true;
      if (!authority?.source_snapshot_id || !authority.coordinator_epoch) return { items, complete };
      if (!reader.actor_id || !reader.client_id) return { items, complete: false };
      try {
        const inbox = workInboxQueryOptions(project, true);
        const { result } = await readLimit(() => inbox.queryFn({ signal }));
        if (result.data.identity.actor_id !== reader.actor_id || result.data.identity.client_id !== reader.client_id) {
          throw new ApiError('Unauthenticated', 'Inbox changed identity');
        }
        if (result.project_revision !== revision || result.coordinator_epoch !== authority.coordinator_epoch
          || result.source_snapshot_id !== authority.source_snapshot_id) return { items: [], complete: false };
        return { items, complete, events: result.data.items };
      } catch (error) {
        signal.throwIfAborted();
        if (error instanceof ApiError && ['Unauthenticated', 'SessionExpired', 'Forbidden'].includes(error.code)) throw error;
        return { items, complete: false };
      }
    }
    if (typeof data.next_cursor !== 'string' || !data.next_cursor || cursors.has(data.next_cursor)) break;
    cursor = data.next_cursor;
    cursors.add(cursor);
  }
  return { items, complete: false };
}

export function useTodayReads(projects: TeamProject[], revoked: boolean) {
  const reads = useQueries({
    queries: projects.map(({ key }) => {
      const options = inboxProjectReadQueryOptions(key, revoked);
      return {
        ...options,
        queryFn: (context: Parameters<typeof options.queryFn>[0]) => readLimit(() => options.queryFn(context)),
        gcTime: 0,
      };
    }),
  });
  const navigation = useQueries({
    queries: projects.map(({ key }, index) => {
      const read = reads[index]?.data;
      const person = read?.ok ? read.input.options.views?.me?.personId : null;
      const authority = read?.ok ? read.freshness?.authoritative : null;
      const revision = authority?.project_revision;
      return {
        ...readQueryDefaults,
        queryKey: ['team', 'workbench-next', key, person, revision, authority?.source_snapshot_id, authority?.coordinator_epoch] as const,
        enabled: !revoked && !!person && authority?.status === 'measured' && typeof revision === 'string' && !!revision,
        queryFn: async ({ signal, client }: QueryFunctionContext) => {
          if (revoked || isObservationReadRevoked(client)) throw new DOMException('Access revoked', 'AbortError');
          try {
            return await readWorkSuggestions(key, person!, revision as string, signal, authority ?? undefined);
          } catch (error) {
            // A per-project navigation denial invalidates its previous suggestions, not other projects.
            if (error instanceof ApiError && error.code === 'Forbidden') return { items: [], complete: false };
            throw error;
          }
        },
        gcTime: 0,
        refetchInterval: SHELL_POLL_INTERVAL_MS,
      };
    }),
  });
  return { reads, navigation };
}
