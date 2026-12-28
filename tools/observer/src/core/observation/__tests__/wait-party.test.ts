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
    '大和2组', '陈清、吴敏和发货主管', '和平仓、周和、夜班调度', '安娜，刘洋，采购组',
    '分拣组（Sorting）和物流组（Freight）', 'Nora, Simon and the loading team',
    '收发组（Shipping and Receiving）、库房', 'Logistics (运输和调度)',
    "Léa, Jean-Luc, and O'Brien", 'Shipping desk (发货组), Purchasing (采购组)',
    'Morning receiving team and Evening dispatch team', 'w'.repeat(40) + '、' + 'n'.repeat(39),
  ])('preserves the complete declared group label %s', (label) => {
    expect(waitPartyLabel(label, 'group')).toBe(label);
  });

  it.each(['吴晓、赵文', 'Amara, Eli and Kai', 'Morning receiving team and Evening dispatch team'])(
    'only admits the extra list syntax for declared groups (%s)', (label) => {
      expect(waitPartyLabel(label)).toBeNull();
      expect(waitPartyLabel(label, 'person')).toBeNull();
      expect(waitPartyLabel(label, 'external_party')).toBeNull();
      expect(readsAsName(label)).toBe(false);
    },
  );

  it.each([
    '、调度', '收货、', '配送、 、库管', 'Picking,,Packing', 'Receiving, and', 'Dock,\tPacking',
    '配货、库管和M-235', '出库和123', '收货、session_id、调度', 'Shipping, Review (work.snapshot)',
    'Shipping, actor7 and Sorting', 'Dock, Bearer and Office', 'Shipping, Dispatch (secret=hidden)',
    'Léa, 123 and Simon', 'Dock, <span>', 'Packing、调度\u200b员', 'Receiving, ' + 'n'.repeat(41),
    'w'.repeat(40) + '、' + 'n'.repeat(40),
  ])('withholds the whole group for a malformed or unsafe list (%s)', (label) => {
    expect(waitPartyLabel(label, 'group')).toBeNull();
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
