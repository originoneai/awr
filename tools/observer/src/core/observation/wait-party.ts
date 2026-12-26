import { FORBIDDEN_VISIBLE_PATTERNS } from '../../i18n/human-language';
import { readsAsName } from './owner';
import { readableNarrative } from './readable';

/** A declared wait can name a role or team in two languages. It establishes no member identity. */
export function waitPartyLabel(value: string | null | undefined): string | null {
  if (typeof value !== 'string' || value.length > 80 || /\b[a-z]+-\d+\b/i.test(value)
    || FORBIDDEN_VISIBLE_PATTERNS.some(({ pattern }) => pattern.test(value))) return null;
  if (readsAsName(value)) return value;

  // Keep the whole label or none of it. A safe prefix cannot vouch for a hidden qualifier.
  const pair = /^([^()（）]+?) *(?:\(([^()（）]+)\)|（([^()（）]+)）)$/u.exec(value);
  if (!pair || !readsAsName(pair[1]) || !readsAsName(pair[2] ?? pair[3])) return null;
  return readableNarrative(value, 'en-US') === value ? value : null;
}
