import { safeReturnTo } from './auth-session';

/** Recovery can return only to the original pending item in this project. */
export function connectionLinks(project: string | null, raw: string | null) {
  const query = new URLSearchParams();
  if (project !== null) query.set('scope', project);
  let returnTo: string | null = null;
  const target = new URL(safeReturnTo(raw), 'https://local.invalid');
  const detail = target.searchParams.get('detail');
  if (project && target.pathname === '/inbox' && detail?.trim()
    && target.searchParams.size === 2 && target.searchParams.get('scope') === project && !target.hash) {
    returnTo = target.pathname + target.search;
    query.set('returnTo', returnTo);
  }
  const suffix = query.size ? '?' + query.toString() : '';
  return { account: '/account' + suffix, connect: '/agent-connect' + suffix, returnTo };
}

/** A local viewer cannot be opened by another member on a different device. */
export function shareableProjectLink(origin: string, project: string) {
  const page = new URL('/agent-connect', origin);
  const host = page.hostname.replace(/\.$/, '');
  if (page.protocol !== 'https:' || page.username || page.password
    || /(^|\.)localhost$|^127\.|^0\.0\.0\.0$|^\[::1?\]$/.test(host)) return null;
  page.searchParams.set('scope', project);
  return page.href;
}

/** Only expose an address for this project. Reject embedded secrets and remote cleartext. */
export function connectionAddress(raw: unknown, project: string): string | null {
  if (typeof raw !== 'string' || /[\s?#\\]/.test(raw)) return null;
  try {
    const url = new URL(raw);
    const local = ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname);
    if ((url.protocol !== 'https:' && !(local && url.protocol === 'http:')) || url.username || url.password
      || url.pathname !== '/v1/projects/' + encodeURIComponent(project) + '/mcp') return null;
    return url.href;
  } catch {
    return null;
  }
}
