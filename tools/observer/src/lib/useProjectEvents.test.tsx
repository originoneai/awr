import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, render } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RevocationProvider, useRevocation } from './revocation';
import { useProjectEvents } from './useProjectEvents';

class FakeEventSource {
  static instances: FakeEventSource[] = [];
  readonly url: string;
  closed = false;
  onerror: ((event: Event) => void) | null = null;
  private listeners = new Map<string, Set<EventListener>>();

  constructor(url: string) {
    this.url = url;
    FakeEventSource.instances.push(this);
  }

  addEventListener(type: string, listener: EventListener) {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(listener);
  }

  removeEventListener(type: string, listener: EventListener) {
    this.listeners.get(type)?.delete(listener);
  }

  emit(type: string, data = '{}') {
    const event = new MessageEvent(type, { data });
    for (const listener of this.listeners.get(type) ?? []) {
      listener(event);
    }
  }

  triggerError() {
    this.onerror?.(new Event('error'));
  }

  close() {
    this.closed = true;
  }
}

function Harness({ project, enabled }: { project: string | null; enabled: boolean }) {
  const { revoked } = useRevocation();
  useProjectEvents(project, enabled && !revoked);
  return <div data-testid="revoked-state">{revoked ? 'revoked' : 'live'}</div>;
}

describe('useProjectEvents', () => {
  beforeEach(() => {
    FakeEventSource.instances = [];
    vi.useFakeTimers();
    vi.stubGlobal('EventSource', FakeEventSource);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('stays inactive when disabled (demo mode)', () => {
    const queryClient = new QueryClient();
    render(
      <QueryClientProvider client={queryClient}>
        <RevocationProvider>
          <Harness project="demo" enabled={false} />
        </RevocationProvider>
      </QueryClientProvider>,
    );
    expect(FakeEventSource.instances).toHaveLength(0);
  });

  it('debounces change events into team query invalidation and handles revocation', () => {
    const queryClient = new QueryClient();
    const invalidateSpy = vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue();
    const { getByTestId } = render(
      <QueryClientProvider client={queryClient}>
        <RevocationProvider>
          <Harness project="P-001" enabled />
        </RevocationProvider>
      </QueryClientProvider>,
    );

    expect(FakeEventSource.instances).toHaveLength(1);
    const es = FakeEventSource.instances[0];
    expect(es.url).toBe('/api/team/events?project=P-001');

    act(() => {
      es.emit('ready', '{"project":"P-001"}');
      es.emit('change', '{"project":"P-001","op":"claim.acquire"}');
      es.emit('change', '{"project":"P-001","op":"review.decide"}');
    });
    expect(invalidateSpy).not.toHaveBeenCalled();

    act(() => {
      vi.advanceTimersByTime(260);
    });
    expect(invalidateSpy).toHaveBeenCalledTimes(1);
    expect(invalidateSpy).toHaveBeenCalledWith({
      queryKey: ['team'],
      predicate: expect.any(Function),
    });
    const callArg = invalidateSpy.mock.calls[0]?.[0] as {
      predicate?: (query: { queryKey: unknown[] }) => boolean;
    };
    expect(callArg.predicate?.({ queryKey: ['team', 'overview-model', 'P-001'] })).toBe(true);
    expect(callArg.predicate?.({ queryKey: ['team', 'overview-model', 'OTHER'] })).toBe(false);
    expect(callArg.predicate?.({ queryKey: ['team', 'shell'] })).toBe(false);

    act(() => {
      es.emit('revoked', '{"reason":"session_revoked"}');
    });
    expect(es.closed).toBe(true);
    expect(getByTestId('revoked-state').textContent).toBe('revoked');
  });

  it('closes cleanly after repeated startup errors without disrupting polling', () => {
    const queryClient = new QueryClient();
    render(
      <QueryClientProvider client={queryClient}>
        <RevocationProvider>
          <Harness project="P-001" enabled />
        </RevocationProvider>
      </QueryClientProvider>,
    );

    const es = FakeEventSource.instances[0];
    act(() => {
      es.triggerError();
      es.triggerError();
      expect(es.closed).toBe(false);
      es.triggerError();
    });
    expect(es.closed).toBe(true);
  });
});
