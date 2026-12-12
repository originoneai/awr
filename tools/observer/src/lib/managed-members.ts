import type { QueryClient } from '@tanstack/react-query';
import { apiPost, ApiError, isAuthError } from './api';
import { readQueryDefaults, SHELL_POLL_INTERVAL_MS } from './queries';

export interface ManagedWorkstream {
  id: string;
  external_key: string;
  title?: string;
  authority_version: string;
  write: boolean;
}

interface RecordedGrant {
  workstream_id: string;
  authority_version: string;
  active: boolean;
  read: boolean;
  write: boolean;
  manage: boolean;
}

interface MembershipRecord {
  actor_id: string;
  display_name: string;
  business_roles?: string[];
  clients_truncated: boolean;
  clients: Array<{ actor_id: string; grants: RecordedGrant[] }>;
}

export interface ManagedMember {
  actor_id: string;
  display_name: string;
  business_roles?: string[];
  grants: RecordedGrant[];
  incomplete: boolean;
}

interface MembersPageData {
  items: ManagedMember[];
  next_cursor: string | null;
  workstreams: ManagedWorkstream[];
  demo?: boolean;
  persisted?: boolean;
}

type InspectReply = Omit<MembersPageData, 'items'> & { items: MembershipRecord[] };

function invalid() {
  return new ApiError('InvalidResponse', 'Member records unavailable');
}

/** Cache only the fields used by administration. A grant records access to a workstream,
 * not permission to perform a particular business action. */
function projectMembers(data: InspectReply): MembersPageData {
  if (!Array.isArray(data?.items) || !Array.isArray(data.workstreams)
    || !(data.next_cursor === null || (typeof data.next_cursor === 'string' && data.next_cursor))) throw invalid();
  const workstreams = data.workstreams.map(({ id, external_key, title, authority_version, write }) => {
    if (!id || typeof id !== 'string' || typeof external_key !== 'string'
      || typeof authority_version !== 'string' || !/^[1-9]\d*$/.test(authority_version)
      || typeof write !== 'boolean') throw invalid();
    return { id, external_key, title: typeof title === 'string' ? title.trim() || undefined : undefined, authority_version, write };
  });
  const versions = new Map(workstreams.map(({ id, authority_version }) => [id, authority_version]));
  const items = data.items.map((member) => {
    const { actor_id, display_name, business_roles } = member;
    if (!actor_id || typeof actor_id !== 'string' || typeof display_name !== 'string') throw invalid();
    let incomplete = member.clients_truncated !== false || !Array.isArray(member.clients);
    const grants: RecordedGrant[] = [];
    for (const client of member.clients ?? []) {
      if (client.actor_id !== actor_id || !Array.isArray(client.grants)) {
        incomplete = true;
        continue;
      }
      for (const grant of client.grants) {
        if (grant.active === false) continue;
        const { workstream_id, authority_version, read, write, manage } = grant;
        if (grant.active !== true || !versions.has(workstream_id) || versions.get(workstream_id) !== authority_version
          || ![read, write, manage].every((value) => typeof value === 'boolean')) {
          incomplete = true;
          continue;
        }
        grants.push({ workstream_id, authority_version, active: true, read, write, manage });
      }
    }
    return { actor_id, display_name, business_roles: Array.isArray(business_roles)
      ? business_roles.filter((item) => typeof item === 'string') : undefined, grants, incomplete };
  });
  return { items, workstreams, next_cursor: data.next_cursor, demo: data.demo, persisted: data.persisted };
}

export function managedMembersQueryOptions(project: string, revoked: boolean) {
  const queryKey = ['team', 'managed-members', project] as const;
  return {
    queryKey,
    initialPageParam: null as string | null,
    queryFn: async ({ pageParam, signal, client }: { pageParam: string | null; signal: AbortSignal; client: QueryClient }) => {
      try {
        const reply = await apiPost<{ data: InspectReply }>('/api/team/access/inspect', {
          project, payload: { protocol_version: 1, limit: 50, ...(pageParam ? { cursor: pageParam } : {}) },
        }, signal);
        const data = projectMembers(reply.data);
        if (pageParam && pageParam === data.next_cursor) throw invalid();
        return data;
      } catch (error) {
        if (!signal.aborted && isAuthError(error)) client.setQueryData(queryKey, null);
        throw error;
      }
    },
    getNextPageParam: (page: MembersPageData) => page.next_cursor,
    enabled: Boolean(project) && !revoked,
    meta: { failureScope: 'object' },
    ...readQueryDefaults,
    staleTime: 15_000,
    gcTime: 0,
    refetchInterval: (query: { state: { error: unknown } }) =>
      isAuthError(query.state.error) ? false : SHELL_POLL_INTERVAL_MS,
  };
}
