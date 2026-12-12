import type { QueryClient } from '@tanstack/react-query';
import { apiGet, isAuthError } from './api';
import { POLL_INTERVAL_MS, readQueryDefaults } from './queries';
import type { TeamActivityResponse } from './types';

export { capabilitiesQueryOptions } from './queries';

export type ActivityKind = 'development' | 'requests';

export interface ActivityFilters {
  workId?: string;
  actorId?: string;
  limit: number;
}

export function activityListQueryOptions(
  project: string,
  kind: ActivityKind,
  filters: ActivityFilters,
  revoked: boolean,
) {
  const queryKey = ['team', 'activity-list', project, kind, filters] as const;
  return {
    queryKey,
    meta: { failureScope: 'object' },
    initialPageParam: undefined as string | undefined,
    queryFn: async ({ pageParam, client, signal }: { pageParam?: string; client: QueryClient; signal: AbortSignal }) => {
      const params = new URLSearchParams({ project, kind, limit: String(filters.limit) });
      if (filters.workId) params.set('work_id', filters.workId);
      if (filters.actorId) params.set('member_actor_id', filters.actorId);
      if (pageParam) params.set('cursor', pageParam);
      try {
        return await apiGet<TeamActivityResponse>(`/api/team/activity?${params.toString()}`, signal);
      } catch (error) {
        if (!signal.aborted && isAuthError(error)) client.setQueryData(queryKey, null);
        throw error;
      }
    },
    getNextPageParam: (lastPage: TeamActivityResponse) => {
      const cursor = lastPage.data.next_cursor;
      return typeof cursor === 'string' && cursor.length > 0 ? cursor : undefined;
    },
    enabled: Boolean(project) && !revoked,
    ...readQueryDefaults,
    // Poll only while one page is loaded; loading older history stops all polling.
    refetchInterval: (query: { state: { data?: { pages: TeamActivityResponse[] }; error?: unknown } }) =>
      !isAuthError(query.state.error) && (query.state.data?.pages.length ?? 0) <= 1 ? POLL_INTERVAL_MS : false,
  };
}
