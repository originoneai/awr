import { describe, expect, it } from 'vitest';
import { readsAsName } from '../owner';
import { waitPartyLabel } from '../wait-party';

describe('declared wait party labels', () => {
  it.each(['Léa', 'Purchase desk', '区域协调员（Regional coordinator）', 'Returns (退货组)',
    '北区 (North)', 'Support（夜班）', 'n'.repeat(40) + '(' + 'w'.repeat(38) + ')',
  ])('keeps the supplied label %s intact', (label) => {
    expect(waitPartyLabel(label)).toBe(label);
  });

  it('keeps member identity checks separate from role labels', () => {
    expect(readsAsName('采购（Purchasing）')).toBe(false);
  });

  it.each([
    null, undefined, '', '（Operations）', 'Stock ()', 'Dock（ ）', 'Dock（Night)', 'Dock (Night）',
    'Dock (Night) (West)', 'Dock (Night (West))', 'Dock (Night) West', 'Dock\t(Night)',
    'x'.repeat(41) + '(North)', 'North（' + 'x'.repeat(41) + '）', 'n'.repeat(40) + '(' + 'w'.repeat(39) + ')',
    'actor-821 (Packing)', 'Packing（actor-821）', 'M-017', 'Desk (M-017)', 'Desk (m-017)', 'Desk (Member-123)', 'Desk (work.snapshot)',
    'CloseError（Night）', 'Desk (session_id)', 'Desk（' + 'b'.repeat(40) + '）', 'Desk (A1234)',
    'Bearer (North)', 'Desk (payload)', 'Dock (secret=hidden)', 'Dock (<span>)', 'Dock (East\u200b)',
  ])('withholds the entire incomplete or unsafe declaration %s', (label) => {
    expect(waitPartyLabel(label)).toBeNull();
  });
});
