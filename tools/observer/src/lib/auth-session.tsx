import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from 'react';
import { apiGet } from './api';
import type { TeamAuthSessionResponse } from './types';

export type AuthGateStatus = 'checking' | 'unauthenticated' | 'authenticated' | 'unavailable' | 'bypass';
export type AuthGateMode = 'live' | 'demo' | 'unknown';

interface AuthSessionValue {
  status: AuthGateStatus;
  mode: AuthGateMode;
  retry: () => void;
  markAuthenticated: () => void;
  markUnauthenticated: () => void;
}

const AuthSessionContext = createContext<AuthSessionValue | null>(null);

/** Validate relative post-login destinations and prevent open redirects. */
export function safeReturnTo(raw: string | null | undefined): string {
  const candidate = (raw ?? '').trim();
  if (
    !candidate
    || !candidate.startsWith('/')
    || candidate.startsWith('//')
    || candidate.includes('\\')
    || candidate.length > 256
    || /[\x00-\x1f\x7f]/.test(candidate)
    || candidate === '/login'
    || candidate.startsWith('/login?')
  ) {
    return '/workbench';
  }
  return candidate;
}

/** Build the standalone /login URL preserving either sso_error or a deep-link return_to. */
export function buildLoginPath(pathname: string, search: string): string {
  const params = new URLSearchParams(search);
  const ssoError = params.get('sso_error');
  const next = new URLSearchParams();
  if (ssoError) {
    next.set('sso_error', ssoError);
  }
  const full = `${pathname}${search}`;
  const isDefaultEntry =
    pathname === '/'
    || (pathname === '/workbench' && !search)
    || pathname === '/login'
    || (pathname === '/account' && (search === '' || Boolean(ssoError)));
  if (!isDefaultEntry && !ssoError) {
    next.set('return_to', safeReturnTo(full));
  }
  const qs = next.toString();
  return qs ? `/login?${qs}` : '/login';
}

export function AuthSessionProvider({ children }: { children: ReactNode }) {
  const initialLiveHint =
    typeof window !== 'undefined' && window.__AWR_AUTH_MODE__ === 'live';
  const [status, setStatus] = useState<AuthGateStatus>(
    initialLiveHint ? 'checking' : 'bypass',
  );
  const [mode, setMode] = useState<AuthGateMode>(
    initialLiveHint ? 'live' : 'unknown',
  );

  const [attempt, setAttempt] = useState(0);
  const retry = useCallback(() => {
    setStatus('checking');
    setAttempt((previous) => previous + 1);
  }, []);

  useEffect(() => {
    let active = true;
    const controller = new AbortController();
    const unavailable = () => {
      if (!active) return;
      // Only a deployment without a live gate can support the legacy demo bridge.
      setMode(initialLiveHint ? 'live' : 'unknown');
      setStatus(initialLiveHint ? 'unavailable' : 'bypass');
    };
    async function inspect() {
      for (let read = 0; read < (initialLiveHint ? 2 : 1); read++) {
        if (!active) return;
        try {
          const res = await apiGet<TeamAuthSessionResponse>('/api/team/auth/session', controller.signal);
          if (!active) return;
          if (res?.ok === true && res.mode === 'live' && typeof res.authenticated === 'boolean') {
            setMode('live');
            setStatus(res.authenticated ? 'authenticated' : 'unauthenticated');
            return;
          }
          if (!initialLiveHint && res?.mode === 'demo') {
            setMode('demo');
            setStatus('bypass');
            return;
          }
        } catch {
          // A failed session read says nothing about credentials. Retry reads only.
        }
      }
      unavailable();
    }
    const timer = window.setTimeout(() => {
      controller.abort();
      unavailable();
      active = false;
    }, 15000);
    void inspect().finally(() => window.clearTimeout(timer));
    return () => {
      active = false;
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [initialLiveHint, attempt]);

  const markAuthenticated = useCallback(() => {
    setStatus((prev) => (prev === 'bypass' ? 'bypass' : 'authenticated'));
  }, []);

  const markUnauthenticated = useCallback(() => {
    setStatus((prev) => (prev === 'bypass' ? 'bypass' : 'unauthenticated'));
  }, []);

  const value = useMemo<AuthSessionValue>(
    () => ({ status, mode, retry, markAuthenticated, markUnauthenticated }),
    [status, mode, retry, markAuthenticated, markUnauthenticated],
  );

  return <AuthSessionContext.Provider value={value}>{children}</AuthSessionContext.Provider>;
}

export function useAuthSession(): AuthSessionValue {
  const value = useContext(AuthSessionContext);
  if (!value) {
    return {
      status: 'bypass',
      mode: 'unknown',
      retry: () => {},
      markAuthenticated: () => {},
      markUnauthenticated: () => {},
    };
  }
  return value;
}
