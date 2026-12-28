import { FORBIDDEN_VISIBLE_PATTERNS } from '../../i18n/human-language';
import type { StructuredWaitItem } from '../../lib/types';
import { readsAsName } from './owner';
import { readableNarrative } from './readable';

// Keep conjunctions inside a parenthesized translation with that label.
const GROUP_SEPARATOR = /(?: *[、，,] *(?:and +)?| *\band\b *|(?<=[^ 、，,]) *和 *(?!\d+\p{Script=Han})(?=[^ 、，,]))(?![^()（）]*[)）])/iu;

/** A declared wait can name a role or team in two languages. It establishes no member identity. */
export function waitPartyLabel(
  value: string | null | undefined,
  kind?: StructuredWaitItem['waiting_on']['kind'],
): string | null {
  if (typeof value !== 'string' || value.length > 80 || /\b[a-z]+-\d+\b/i.test(value)
    || FORBIDDEN_VISIBLE_PATTERNS.some(({ pattern }) => pattern.test(value))) return null;
  if (kind === 'group') {
    // Validate each part as a single declaration. Preserve the original text, including
    // conjunctions that may also be part of a name, without inferring any membership.
    const parts = value.split(GROUP_SEPARATOR);
    if (parts.length > 1) {
      return readableNarrative(value, 'en-US') === value && parts.every((part) => waitPartyLabel(part) !== null)
        ? value : null;
    }
  }
  if (readsAsName(value)) return value;

  // Keep the whole label or none of it. A safe prefix cannot vouch for a hidden qualifier.
  const pair = /^([^()（）]+?) *(?:\(([^()（）]+)\)|（([^()（）]+)）)$/u.exec(value);
  if (!pair || !readsAsName(pair[1]) || !readsAsName(pair[2] ?? pair[3])) return null;
  return readableNarrative(value, 'en-US') === value ? value : null;
}
