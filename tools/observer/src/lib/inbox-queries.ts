import { useQueries, useQuery, type UseQueryResult } from '@tanstack/react-query';
import { useMemo } from 'react';
import { ApiError, apiGet, isAuthError } from './api';
import {
  aggregateInboxFreshness,
  buildInboxModel,
  isUsableInboxModel,
  type InboxModel,
  type InboxProjectRef,
} from './inbox-model';
import { POLL_INTERVAL_MS, isObservationReadRevoked, projectsQueryOptions, readQueryDefaults } from './queries';
import { useRevocation } from './revocation';
import type { TeamOverviewModelResponse } from './types';

/**
 * Today's work and its links use the same composed project read. Keep project denials
 * local and clear the session only on an authentication failure.
 */
export type InboxProjectRead =
  | TeamOverviewModelResponse
  | { ok: false; error: { code: string } };

export function inboxProjectReadQueryOptions(project: string, revoked = false) {
  return {
    queryKey: ['team', 'overview-model-inbox', project] as const,
    queryFn: async ({ signal, client }: {
      signal: AbortSignal;
      client: Parameters<typeof isObservationReadRevoked>[0];
    }): Promise<InboxProjectRead> => {
      if (revoked || isObservationReadRevoked(client)) throw new DOMException('Observation access revoked', 'AbortError');
      signal.throwIfAborted();
      try {
        const model = await apiGet<TeamOverviewModelResponse>(
          `/api/team/overview-model?project=${encodeURIComponent(project)}`,
        );
        signal.throwIfAborted();
        // The derivation is strict about its input; a reply that does not carry the
        // whole composed plane is a failed read for this project, never an app error.
        if (model.ordering === 'incomparable') return { ok: false, error: { code: 'OrderingIncomparable' } };
        if (!isUsableInboxModel(model) || model.project !== project
          || (model.input.options.views?.me?.projectId != null && model.input.options.views.me.projectId !== project)) {
          return { ok: false, error: { code: 'InvalidResponse' } };
        }
        return model;
      } catch (error) {
        // Session-level failures revoke observation access globally. A single project's
        // Forbidden stays local: its pending items are unknown, the other projects stay.
        if (error instanceof ApiError && (error.code === 'Unauthenticated' || error.code === 'SessionExpired')) throw error;
        if (error instanceof DOMException && error.name === 'AbortError') throw error;
        return { ok: false, error: { code: error instanceof ApiError ? error.code : 'NetworkError' } };
      }
    },
    enabled: Boolean(project) && !revoked,
    ...readQueryDefaults,
    refetchInterval: POLL_INTERVAL_MS,
  };
}

export interface InboxRead {
  model: InboxModel;
  /** True while the first composition has not settled yet. */
  loading: boolean;
  /** True when reads ran and none of them succeeded. */
  allFailed: boolean;
  /** True when observation access was revoked or denied at session level. */
  forbidden: boolean;
  /** True when the project list itself failed. */
  projectsError: boolean;
  freshness: ReturnType<typeof aggregateInboxFreshness>;
  reads: UseQueryResult<InboxProjectRead>[];
  projectUnavailable: boolean;
}

// Draft visibility does not establish who may approve a plan. Only use the
// composed approval records with explicit recipients, even on a partial read.
export function useInboxModel(scope: string | null = null): InboxRead {
  const { revoked } = useRevocation();
  const projects = useQuery(projectsQueryOptions(revoked));
  const projectRefs = useMemo<InboxProjectRef[]>(() => (projects.data?.projects ?? [])
    .filter((project) => scope == null || project.key === scope)
    .map((project) => ({
      key: project.key,
      title: typeof project.title === 'string' && project.title.trim() !== '' ? project.title : null,
    })), [projects.data, scope]);
  const reads = useQueries({
    queries: projectRefs.map(({ key }) => inboxProjectReadQueryOptions(key, revoked || projects.isError)),
  });
  const models = reads.flatMap((read) => read.data?.ok && !read.isError ? [read.data] : []);
  const failedReads = reads.filter((read) => read.isError || read.data?.ok === false).length;
  const allFailed = reads.length > 0 && reads.length === failedReads;
  const deniedEverywhere = allFailed && reads.every((read) => read.data?.ok === false && read.data.error.code === 'Forbidden');
  const authDenied = projects.isError && isAuthError(projects.error)
    || reads.some((read) => read.isError && isAuthError(read.error));
  return {
    model: buildInboxModel({ models, projects: projectRefs, failedReads }),
    loading: !projects.isError && (projects.isPending || reads.some((read) => read.isPending || !read.isFetchedAfterMount)),
    allFailed,
    forbidden: revoked || authDenied || deniedEverywhere,
    projectUnavailable: scope != null && projectRefs.length === 0,
    projectsError: projects.isError,
    freshness: aggregateInboxFreshness(models),
    reads,
  };
}
