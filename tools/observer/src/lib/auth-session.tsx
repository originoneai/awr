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

export type AuthGateStatus = 'checking' | 'unauthenticated' | 'authenticated' | 'bypass';
export type AuthGateMode = 'live' | 'demo' | 'unknown';

interface AuthSessionValue {
  status: AuthGateStatus;
  mode: AuthGateMode;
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
    || pathname === '/workbench'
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

  useEffect(() => {
    let active = true;
    apiGet<TeamAuthSessionResponse>('/api/team/auth/session')
      .then((res) => {
        if (!active) return;
        if (res?.mode === 'live' && typeof res.authenticated === 'boolean') {
          setMode('live');
          setStatus(res.authenticated ? 'authenticated' : 'unauthenticated');
          return;
        }
        if (res?.mode === 'demo') {
          setMode('demo');
          setStatus('bypass');
          return;
        }
        setMode('unknown');
        setStatus('bypass');
      })
      .catch(() => {
        if (!active) return;
        // Unit tests and older bridges without /api/team/auth/session fall back cleanly.
        setMode('unknown');
        setStatus('bypass');
      });
    return () => {
      active = false;
    };
  }, []);

  const markAuthenticated = useCallback(() => {
    setStatus((prev) => (prev === 'bypass' ? 'bypass' : 'authenticated'));
  }, []);

  const markUnauthenticated = useCallback(() => {
    setStatus((prev) => (prev === 'bypass' ? 'bypass' : 'unauthenticated'));
  }, []);

  const value = useMemo<AuthSessionValue>(
    () => ({ status, mode, markAuthenticated, markUnauthenticated }),
    [status, mode, markAuthenticated, markUnauthenticated],
  );

  return <AuthSessionContext.Provider value={value}>{children}</AuthSessionContext.Provider>;
}

export function useAuthSession(): AuthSessionValue {
  const value = useContext(AuthSessionContext);
  if (!value) {
    return {
      status: 'bypass',
      mode: 'unknown',
      markAuthenticated: () => {},
      markUnauthenticated: () => {},
    };
  }
  return value;
}
