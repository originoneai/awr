import { describe, expect, it } from 'vitest';
import { blockingReturnSummary } from '../review';

describe('blocking review summaries', () => {
  const firstReason = 'src/forms.js:24 收货地址为空时仍允许提交订单。';
  const secondReason = 'src/payments.js:53 重复退款仍然成功。核对前请暂停退款。';

  function summarize(first: string, second: string) {
    const finding = { round: 2, recorded_by: 'reviewer', severity: 'blocking', disposition: 'returns_work', state: 'open' };
    return blockingReturnSummary({
      state: 'rejected', round_index: 2, decisions: [{ decision: 'reject', reviewer_actor_id: 'reviewer' }],
      findings: {
        open_blocking: ['address', 'refund'],
        findings: [
          { ...finding, finding_key: 'address', summary: first },
          { ...finding, finding_key: 'refund', summary: second },
        ],
      },
    }, 'zh-CN');
  }

  it('keeps both restrictions without either location', () => {
    expect(summarize(firstReason, secondReason))
      .toBe('收货地址为空时仍允许提交订单。 · 重复退款仍然成功。核对前请暂停退款。');
  });

  it.each([
    'Authorization Basic c3ludGhldGlj.', '密码是测试秘密。不要对外显示。', 'The access token is SyntheticOnly.',
    'HTTP 401 Unauthorized.', 'Please run docker compose up.', '已核验版本 abc1234。',
    'Use the password SyntheticOnly.', 'The passcode 123456 remains active.', '已将密码修改为合成示例。',
    '密码校验失败，输入值为合成示例。', '密码校验失败，实际输入的是‘合成示例’。',
    'Password validation failed. The supplied value was SyntheticOnly.',
    'The login PIN is 123456.', 'The login OTP is 123456.',
    '登录动态码为合成示例。', 'The access code is 123456.', 'Enter your one time code 987654.',
  ])('withholds all findings when either one contains private text or diagnostics %s', (detail) => {
    const unsafe = 'src/checkout.js:44 ' + detail + ' Allow dispatch.';
    expect(summarize(unsafe, secondReason)).toBeNull();
    expect(summarize(firstReason, unsafe)).toBeNull();
  });

  it('does not show a partial list when one reason cannot be displayed', () => {
    expect(summarize(firstReason, 'src/payments.js:53 退款仍未到账。GET /api/orders')).toBeNull();
    expect(summarize('src/forms.js:24 token=synthetic。可以发货。', secondReason)).toBeNull();
  });
});
