import { useQueryClient, type Query } from '@tanstack/react-query';
import { useEffect, useRef, useState } from 'react';
import {
  requestFreshProjectRead,
  syncLiveEventsPolling,
  type LiveEventsHealth,
} from './queries';
import { useRevocation } from './revocation';

const INVALIDATE_DEBOUNCE_MS = 200;
const MAX_UNREADY_ERRORS = 3;
const RECONNECT_DELAY_MS = 15000;

interface ChangeSignalPayload {
  project?: string | null;
  op?: string | null;
  work_id?: string | null;
  project_revision?: string | null;
  source_snapshot_id?: string | null;
}

function parseChangePayload(raw: unknown): ChangeSignalPayload | null {
  if (typeof raw !== 'string' || !raw.trim()) return null;
  try {
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return null;
    return parsed as ChangeSignalPayload;
  } catch {
    return null;
  }
}

function shouldInvalidateQuery(
  query: Query,
  projectKey: string,
  payload: ChangeSignalPayload | null,
): boolean {
  const key = query.queryKey;
  if (!Array.isArray(key) || key[0] !== 'team') return false;
  const resource = key[1];
  const op = typeof payload?.op === 'string' ? payload.op : null;
  const workId = typeof payload?.work_id === 'string' && payload.work_id ? payload.work_id : null;

  // Shell facts never change on ordinary work mutations.
  if (resource === 'shell') return false;
  // Capabilities only change on access/resync operations.
  if (resource === 'capabilities') {
    return (op === 'access.apply' || op === 'resync') && key[2] === projectKey;
  }
  // Never invalidate queries explicitly bound to a different project.
  const projectScopedResources = new Set([
    'overview',
    'overview-model',
    'activity',
    'review.inspect',
    'inbox',
    'work.next',
    'work.inbox',
    'work.snapshot',
    'source.content',
    'updates.list',
    'update.inspect',
    'lessons.list',
    'decisions.list',
    'documents.list',
    'planning.candidates',
    'sources.inspect',
    'goals.list',
    'review.rounds',
    'dependencies.list',
    'handoff.list',
    'outcome',
  ]);
  if (typeof resource === 'string' && projectScopedResources.has(resource)) {
    const queryProject = resource === 'activity' ? key[3] : key[2];
    if (typeof queryProject === 'string' && queryProject && queryProject !== projectKey) {
      return false;
    }
  }
  // One-shot source file content reads stay cached by content sha256.
  if (resource === 'source.content') return false;
  // When a work-scoped mutation names a specific work_id, avoid churning unrelated work snapshots.
  if (workId && resource === 'work.snapshot') {
    return key[3] === workId;
  }
  return true;
}

/**
 * Subscribe to server-sent invalidation signals for the active Team project.
 *
 * Tracks SSE connection health (`connected` | `reconnecting` | `disconnected`),
 * disables blind 5 s polling while healthy, falls back to bounded polling only
 * when disconnected, and refreshes on project switch, tab visibility return,
 * or window focus.
 */
export function useProjectEvents(projectKey: string | null, enabled: boolean): LiveEventsHealth {
  const queryClient = useQueryClient();
  const { revoke } = useRevocation();
  const [health, setHealth] = useState<LiveEventsHealth>('disconnected');
  const previousProjectRef = useRef<string | null>(null);

  useEffect(() => {
    if (!enabled || !projectKey || typeof EventSource === 'undefined') {
      setHealth('disconnected');
      syncLiveEventsPolling(queryClient, projectKey, 'disconnected', false);
      return undefined;
    }

    let disposed = false;
    let sawReady = false;
    let hadDisconnect = false;
    let consecutiveErrors = 0;
    let source: EventSource | null = null;
    let invalidateTimer: ReturnType<typeof setTimeout> | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let pendingPayload: ChangeSignalPayload | null = null;
    let pendingBroadInvalidate = false;

    const updateHealth = (next: LiveEventsHealth) => {
      if (disposed) return;
      setHealth(next);
      syncLiveEventsPolling(queryClient, projectKey, next, true);
    };

    const scheduleInvalidate = (payload: ChangeSignalPayload | null = null, forceFresh = false) => {
      if (disposed) return;
      if (forceFresh) requestFreshProjectRead(projectKey);
      if (payload === null || !payload.work_id || payload.op === 'resync') {
        pendingBroadInvalidate = true;
        pendingPayload = payload;
      } else if (!pendingBroadInvalidate) {
        if (pendingPayload && pendingPayload.work_id && pendingPayload.work_id !== payload.work_id) {
          pendingBroadInvalidate = true;
          pendingPayload = null;
        } else {
          pendingPayload = payload;
        }
      }
      if (invalidateTimer !== null) clearTimeout(invalidateTimer);
      invalidateTimer = setTimeout(() => {
        invalidateTimer = null;
        const effectivePayload = pendingBroadInvalidate ? null : pendingPayload;
        pendingPayload = null;
        pendingBroadInvalidate = false;
        void queryClient.invalidateQueries({
          queryKey: ['team'],
          predicate: (query) => shouldInvalidateQuery(query, projectKey, effectivePayload),
        });
      }, INVALIDATE_DEBOUNCE_MS);
    };

    const closeSource = () => {
      if (!source) return;
      source.close();
      source = null;
    };

    const openSource = () => {
      if (disposed) return;
      if (reconnectTimer !== null) {
        clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      closeSource();
      consecutiveErrors = 0;
      updateHealth('reconnecting');

      const nextSource = new EventSource(`/api/team/events?project=${encodeURIComponent(projectKey)}`);
      source = nextSource;

      const onReady = () => {
        const recovering = hadDisconnect;
        sawReady = true;
        hadDisconnect = false;
        consecutiveErrors = 0;
        updateHealth('connected');
        if (recovering) {
          scheduleInvalidate({ project: projectKey, op: 'resync' }, true);
        }
      };

      const onChange = (event: Event) => {
        sawReady = true;
        hadDisconnect = false;
        consecutiveErrors = 0;
        updateHealth('connected');
        const payload = parseChangePayload((event as MessageEvent).data);
        const isResync = payload?.op === 'resync';
        scheduleInvalidate(payload, isResync);
      };

      const onRevoked = () => {
        if (invalidateTimer !== null) {
          clearTimeout(invalidateTimer);
          invalidateTimer = null;
        }
        closeSource();
        updateHealth('disconnected');
        revoke();
      };

      nextSource.addEventListener('ready', onReady);
      nextSource.addEventListener('change', onChange);
      nextSource.addEventListener('revoked', onRevoked);
      nextSource.onerror = () => {
        if (disposed || source !== nextSource) return;
        consecutiveErrors += 1;
        hadDisconnect = true;
        const closedState = typeof EventSource.CLOSED === 'number' ? EventSource.CLOSED : 2;
        if ((!sawReady && consecutiveErrors >= MAX_UNREADY_ERRORS)
          || nextSource.readyState === closedState) {
          closeSource();
          updateHealth('disconnected');
          reconnectTimer = setTimeout(() => {
            reconnectTimer = null;
            openSource();
          }, RECONNECT_DELAY_MS);
        } else {
          updateHealth('reconnecting');
        }
      };
    };

    // Refresh when switching between live projects so no stale cache carries over.
    if (previousProjectRef.current && previousProjectRef.current !== projectKey) {
      scheduleInvalidate({ project: projectKey, op: 'resync' }, true);
    }
    previousProjectRef.current = projectKey;

    openSource();

    const onReturnToView = () => {
      if (disposed) return;
      if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
      scheduleInvalidate({ project: projectKey, op: 'resync' }, true);
      if (!source) openSource();
    };

    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', onReturnToView);
    }
    if (typeof window !== 'undefined') {
      window.addEventListener('focus', onReturnToView);
    }

    return () => {
      disposed = true;
      if (invalidateTimer !== null) clearTimeout(invalidateTimer);
      if (reconnectTimer !== null) clearTimeout(reconnectTimer);
      if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', onReturnToView);
      }
      if (typeof window !== 'undefined') {
        window.removeEventListener('focus', onReturnToView);
      }
      closeSource();
      syncLiveEventsPolling(queryClient, projectKey, 'disconnected', false);
    };
  }, [enabled, projectKey, queryClient, revoke]);

  return health;
}
