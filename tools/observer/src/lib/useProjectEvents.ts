import { useQueryClient } from '@tanstack/react-query';
import { useEffect } from 'react';
import { useRevocation } from './revocation';

const INVALIDATE_DEBOUNCE_MS = 250;
const MAX_UNREADY_ERRORS = 3;

/**
 * Subscribe to server-sent invalidation signals for the active Team project.
 *
 * Strictly silent when healthy and completely inactive outside live Team mode;
 * degrades gracefully to existing query polling if SSE is unavailable.
 */
export function useProjectEvents(projectKey: string | null, enabled: boolean) {
  const queryClient = useQueryClient();
  const { revoke } = useRevocation();

  useEffect(() => {
    if (!enabled || !projectKey || typeof EventSource === 'undefined') return undefined;

    let sawReady = false;
    let consecutiveErrors = 0;
    let invalidateTimer: ReturnType<typeof setTimeout> | null = null;
    const source = new EventSource(`/api/team/events?project=${encodeURIComponent(projectKey)}`);

    const scheduleInvalidate = () => {
      if (invalidateTimer !== null) clearTimeout(invalidateTimer);
      invalidateTimer = setTimeout(() => {
        invalidateTimer = null;
        void queryClient.invalidateQueries({ queryKey: ['team'] });
      }, INVALIDATE_DEBOUNCE_MS);
    };

    const onReady = () => {
      sawReady = true;
      consecutiveErrors = 0;
    };

    const onChange = () => {
      sawReady = true;
      consecutiveErrors = 0;
      scheduleInvalidate();
    };

    const onRevoked = () => {
      if (invalidateTimer !== null) {
        clearTimeout(invalidateTimer);
        invalidateTimer = null;
      }
      source.close();
      revoke();
    };

    source.addEventListener('ready', onReady);
    source.addEventListener('change', onChange);
    source.addEventListener('revoked', onRevoked);
    source.onerror = () => {
      consecutiveErrors += 1;
      if (!sawReady && consecutiveErrors >= MAX_UNREADY_ERRORS) {
        source.close();
      }
    };

    return () => {
      if (invalidateTimer !== null) clearTimeout(invalidateTimer);
      source.removeEventListener('ready', onReady);
      source.removeEventListener('change', onChange);
      source.removeEventListener('revoked', onRevoked);
      source.close();
    };
  }, [enabled, projectKey, queryClient, revoke]);
}
