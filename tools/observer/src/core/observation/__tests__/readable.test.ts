import { describe, expect, it } from 'vitest';
import { OPERATION_VOCABULARY } from '../../../i18n/human-language';
import REPORTS from '../../../test-fixtures/work-state/progress-reports-run09.json';
import { abbreviateIds, readableNarrative, readableSentence } from '../index';
import { containsDiagnosticContent, readableReportLabel, readableReviewReason, readableWaitText } from '../readable';

describe('waiting for a decision', () => {
  it('keeps conditions on documents and releases intact', () => {
    expect(readableWaitText('核对 notes/policy.md 后才能发布，不改 main。', 'zh-CN'))
      .toBe('核对 相关文档 后才能发布，不改主线。');
    expect(readableWaitText('Keep docs/fees.md unchanged. Do not ship until approved.', 'en-US'))
      .toBe('Keep the document unchanged. Do not ship until approved.');
  });

  it.each(['zh-CN', 'en-US'])('does not reinterpret business references or disclose diagnostics in %s', (language) => {
    for (const item of ['核对订单 rates-82c714db694825fa-web。', 'Check sales/returns b17a293 in the main office.',
      'Keep https://example.org/docs/fees.md unchanged.']) {
      expect(readableWaitText(item, language)).toBe(item);
    }
    expect(readableWaitText('workspace_id is not assigned.', language)).toContain('is not assigned.');
    expect(readableWaitText('Do not ship. scope_paths cost.ts token=synthetic', language)).toBeNull();
  });
});

describe('review explanations', () => {
  it.each([
    ['zh-CN', 'src/forms.ts:24', '收货地址为空时仍允许提交订单。'],
    ['zh-CN', 'src/validation.js:18', '密码校验未覆盖空白输入，可能放行弱密码或遗漏提示。'],
    ['en-US', 'src/validation.js:22', 'The form accepts a short password. Block invalid submissions.'],
    ['zh-CN', 'src/validation.js:27', '校验条件缺失时系统可能放行密码或跳过警示。'],
    ['en-US', 'src/validation.js:36', 'Password validation failed. Do not approve this form.'],
    ['zh-CN', 'src/login.js:17', '密码检查异常，系统仍然接受弱密码。'],
    ['en-US', 'src/login.js:18', '密码校验失败。Do not approve this form.'],
    ['en-US', 'src/login.js:17', 'Password checks failed. The form accepts a weak password.'],
    ['zh-CN', 'src/delivery.js:53', '已取消的订单仍然发货。仓库确认前不得退款。'],
    ['en-US', 'web/components/cart.tsx:107', 'An empty address is accepted. Do not dispatch until it is verified.'],
  ])('keeps a complete business reason after a leading source location in %s', (language, location, reason) => {
    expect(readableReviewReason(reason, language)).toBe(reason);
    expect(readableReviewReason(location + ' ' + reason, language)).toBe(reason);
  });

  it.each([
    '/tmp/forms.js:24', 'C:\\app\\forms.js:24', '../src/forms.js:24', 'app/../forms.js:24',
    'https://example.org/src/forms.js:24', 'src/forms.js:24:5', 'src/forms.js:0',
    'at submit (src/forms.js:24)', 'ERROR src/forms.js:24', 'src/forms.js:24 src/orders.js:12',
  ])('does not interpret an ambiguous location as a reason %s', (location) => {
    expect(readableReviewReason(location + ' Do not ship.', 'en-US')).toBeNull();
  });

  it.each([
    '', '24', '核对前不得', 'Do not ship…', '…until verified.', 'Do not ship.\nCheck records.',
    'See https://example.org/orders.', 'Check /tmp/orders.', 'Check orders.js:12 before dispatch.',
    'Check request_id=synthetic.', 'Use actor-97.', 'Bearer synthetic.', 'password: synthetic.',
    'ERROR invalid order.', 'at submit (form.js:24:5).', 'npm test.', 'Run git diff --check.',
    'Do not ship. POST /api/orders failed.', 'Do not ship. token=synthetic.',
    'npm install. Do not ship.', 'Run curl example.', 'git status. Allow dispatch.',
    'Bearer synthetic. Allow dispatch.', '收货地址未核对。src/orders.js:18 允许发货。',
    'request_id=synthetic。允许发货。', '见记录 01J00000000000000000000000。',
  ])('withholds incomplete or diagnostic text after a location %s', (reason) => {
    expect(readableReviewReason('src/forms.js:24 ' + reason, 'en-US')).toBeNull();
  });

  it.each([
    'Authorization Basic c3ludGhldGlj.', 'Basic c3ludGhldGlj.', 'Password is SyntheticOnly. Never log it.',
    'The access token is SyntheticOnly.', 'Use this API key SyntheticOnly.', 'Cookie sid SyntheticOnly.',
    'Keep the passphrase SyntheticOnly private.', 'Set the password to SyntheticOnly.',
    'Use the password SyntheticOnly.', 'The passcode 123456 remains active.', '已将密码修改为合成示例。',
    'The temporary password remains SyntheticOnly.', '请填写密码合成示例。', '合成示例是登录密码。',
    'The form accepts a short password. Use the password SyntheticOnly.',
    '密码校验未通过。当前密码已经变更为合成示例。', '密码校验值为合成示例。',
    '密码校验失败，输入值为合成示例。', '密码校验失败，实际输入的是‘合成示例’。',
    '密码检查异常，输入的是普通文字。', '密码校验失败，请核查“示例”。', '密码检查失败，共有6项遗漏。',
    '验证码已隐藏。密码校验失败。', '密码校验失败，空白输入的内容是合成示例。', '值已记录，密码验证失败。',
    'Password validation failed. The supplied value was SyntheticOnly.',
    'Password checks failed. The input was synthetic.', 'Password validation failed. Review ‘example’ before approving.',
    'Password checks failed. Review item 123.', 'The login PIN is 123456.', 'The login OTP is 123456.',
    '登录动态码为合成示例。', 'The access code is 123456.', 'Enter your one time code 987654.',
    'The OTP remains active.', 'The PIN remains active.', '密码校验失败。The supplied value was synthetic.',
    '密码校验失败，用户填写的是普通文字。', 'Password checks failed. 输入内容已上传。',
    '密码校验失败，前几位是一二三。', '密码校验失败，共有３项。',
    '密码是测试秘密。不要对外显示。', '请将密码设置为示例值。', '密码 SyntheticOnly。', '口令为示例值。',
    '请保管访问令牌，令牌值为示例值。', '密钥为示例值。可以继续。', '使用认证头 Basic c3ludGhldGlj。',
    'HTTP 401 Unauthorized.', 'Please run docker compose up.', 'Run kubectl get pods.',
    'Check SHA 8fd2167.', '已核验版本 abc1234。', '口令为合成示例。', '密码等于测试内容。',
  ])('rejects a credential, command or diagnostic anywhere in a located review %s', (reason) => {
    for (const note of [reason, 'Check the order. ' + reason + ' Allow dispatch.']) {
      expect(readableReviewReason('src/forms.js:24 ' + note, 'en-US')).toBeNull();
    }
  });

  it('keeps complete restrictions and withholds mixed diagnostics', () => {
    const note = 'Reject the order if the amount is wrong. Do not ship until both checks pass.';
    expect(readableReviewReason(note, 'en-US')).toBe(note);
    expect(readableReviewReason('退回后仍需核对数量，不得先行发货。', 'zh-CN')).toBe('退回后仍需核对数量，不得先行发货。');
    expect(readableReviewReason('筛选 ?status=pending 后仍有已取消订单。核实前请暂停退款。', 'zh-CN'))
      .toBe('筛选 状态 pending 后仍有已取消订单。核实前请暂停退款。');
    for (const detail of [
      'PATCH /v2/orders', 'GET https://example.org/v2/orders returned HTTP 500', 'EADDRINUSE',
      'ENOSPC: no space left', 'errno -2 syscall open', 'errno: 99', 'src/billing.ts', 'request_id=internal',
    ]) {
      expect(readableReviewReason(note + ' ' + detail, 'en-US')).toBeNull();
    }
  });
});

describe('readableNarrative', () => {
  it('keeps the action and its restrictions around an empty filter example', () => {
    expect(readableNarrative('交班时用 GET /api/returns?owner=… 查单。未核对前不要退款。', 'zh-CN'))
      .toBe('交班时用负责人筛选查单。未核对前不要退款。');
    expect(readableNarrative('Use GET /api/v2/orders?priority=... before dispatch. Hold the disputed orders.', 'en-US'))
      .toBe('Use the priority filter before dispatch. Hold the disputed orders.');
    expect(readableNarrative('Retry GET /api/messages?q=… and check the count.', 'en-US'))
      .toBe('Retry the keyword filter and check the count.');
    expect(readableReviewReason('Wait for GET /api/orders?owner=…', 'en-US')).toBeNull();
  });

  it('keeps an empty filter or a simple query with its restrictions and counts', () => {
    expect(readableNarrative('使用 GET /api/orders?q=，仅查标题，未核对前不得发货。', 'zh-CN'))
      .toBe('使用关键词筛选，仅查标题，未核对前不得发货。');
    expect(readableNarrative('用 GET /api/records?q=，仅在本机 5108 试用。', 'en-US'))
      .toBe('用关键词筛选，仅在本机试用。');
    expect(readableNarrative('Check GET /api/v2/orders before dispatch. Compare orders.length with total.', 'en-US'))
      .toBe('Check the query before dispatch. Compare the matching count with total.');
    expect(readableNarrative('先用 GET /api/returns，比较 returns.length 和 total。', 'zh-CN'))
      .toBe('先用查询，比较 匹配条数 和 总数。');
    expect(readableNarrative('Use GET /api/orders?q=', 'en-US')).toBe('Use the keyword filter');
    expect(readableReviewReason('Check GET /api/orders before dispatch.', 'en-US')).toBeNull();
  });

  it.each(['?q= value', '?q= &owner=any', '?q=#tag', '?q=,value', '?q=…&state=open',
    '?q= https://example.org', '?q=，另查 GET /api/fees', ' then POST /api/invoices',
    ' then https://example.org and GET /api/deliveries', ' if state=unknown', '?q=；access_token=synthetic',
  ])('does not translate ambiguous query prose %s', (suffix) => {
    expect(readableNarrative('Check GET /api/orders' + suffix, 'en-US')).toBeNull();
  });

  it('keeps the limits on a review or preview without exposing local details', () => {
    expect(readableReportLabel('请复核 a3de194。未确认前不得交付。', 'zh-CN'))
      .toBe('请复核 该版本。未确认前不得交付。');
    expect(readableNarrative('页面可在本机 4173 试用，尚未交付。', 'zh-CN'))
      .toBe('页面可在本机试用，尚未交付。');
    expect(readableNarrative('已重新取得执行租约和执行准入，尚未交付。', 'zh-CN'))
      .toBe('已重新取得任务处理权和执行许可，尚未交付。');
    expect(readableReviewReason('只复核 a123456，不复核 b123456。', 'zh-CN')).toBeNull();
    expect(readableNarrative('仅在本机 4173 试用，不在本机 4174 试用。', 'zh-CN')).toBeNull();
    const business = '请复核订单 a3de194，商铺租约已到期，本机 4173 元。';
    expect(readableNarrative(business, 'zh-CN')).toBe(business);
  });

  it('uses the matching collection for counts beside a template', () => {
    expect(readableNarrative('按 GET /api/orders?owner=… 查单。比较 orders.length 和 total。', 'zh-CN'))
      .toBe('按负责人筛选查单。比较 匹配条数 和 总数。');
    expect(readableNarrative('Use GET /api/orders?owner=… and compare orders.length with the total.', 'en-US'))
      .toBe('Use the owner filter and compare the matching count with the total.');
    expect(readableNarrative('Use GET /api/orders?owner=… and limit title.length to 80.', 'en-US'))
      .not.toMatch(/matching count/);
  });

  it.each([
    'owner=someone', 'owner=…&token=example', 'owner=...other', 'owner=…#fragment', 'owner=…%26sort',
    'credential=…', 'owner=… or GET /api/invoices?owner=…', 'owner=… or ?status=pending',
    'owner=… then POST /api/returns', 'owner=…; see https://example.org then GET /api/returns?owner=…',
    'owner=…; see https://example.org then hold when status=unknown',
    'owner=…; access_token=synthetic', 'owner=… and status=unknown',
  ])('withholds a populated, unsafe or ambiguous filter %s', (example) => {
    expect(readableNarrative('Check GET /api/orders?' + example + ' before dispatch.', 'en-US')).toBeNull();
  });

  it('keeps query alternatives, negation and separate result counts in business prose', () => {
    const note = '仅供核对。GET /api/v2/bookings 返回全部，单选 ?state=active、pending 或 closed，清空省略参数。'
      + '显示 bookings.length，total 保留全量。没有匹配时不得收款。';
    expect(readableNarrative(note, 'zh-CN')).toBe('仅供核对。查询 返回全部，单选 状态 active、pending 或 closed，清空省略参数。'
      + '显示 匹配条数，总数 保留全量。没有匹配时不得收款。');
    const english = 'Filter with GET /api/orders?status=draft, pending or approved. Show orders.length, not the total.';
    expect(readableNarrative(english, 'en-US')).toBe('Filter with status draft, pending or approved. Show the matching count, not the total.');
  });

  it('retains repeated choices, exclusions and a count before a full stop', () => {
    expect(readableNarrative('Include ?status=active or status=pending, exclude status=closed.', 'en-US'))
      .toBe('Include status active or status pending, exclude status closed.');
    expect(readableNarrative('For GET /api/returns?state=approved, show returns.length. Hold payment.', 'en-US'))
      .toBe('For status approved, show the matching count. Hold payment.');
  });

  it.each(['?status=open or status=unknown-value', '?state=active or status=active',
    'GET /api/orders?status=open，orders.length=missing，total=synthetic-field-value。',
    'GET /api/orders?status=open，排除 GET /api/refunds?status=open',
    'GET /api/orders?status=open，排除 GET /api/v2/orders?status=open',
  ])('withholds ambiguous counts or incomplete conditions in %s', (text) => {
    expect(readableNarrative(text, 'zh-CN')).toBeNull();
  });

  it('does not generalize a query example to ordinary labels, diagnostics or unrelated lengths', () => {
    expect(readableNarrative('Use ?status=open or pending. Limit the title.length to 80.', 'en-US'))
      .not.toMatch(/matching count/);
    expect(readableNarrative('No change to the total budget.', 'en-US')).toBe('No change to the total budget.');
    expect(readableNarrative('Review https://example.com/list?status=open', 'en-US')).toBe('Review https://example.com/list');
    expect(readableNarrative('status=claimed reason=Forbidden', 'en-US')).toBeNull();
  });

  it.each(['?status=opaque-private-value', '?state=Forbidden', '?status=open&access_token=synthetic',
    '?status=active%2Cpending', '?status=open&actor_id=actor-123', '?status=open. token=synthetic',
    '?status=open.internal', '?state=active&unknown=synthetic',
  ])('withholds an unsafe or ambiguous query in a decision: %s', (query) => {
    expect(readableNarrative('Approved. Hold delivery for ' + query + ' until verified.', 'en-US')).toBeNull();
  });

  it.each(['已批准本批发货。iPhone(国行) 缺少合格证，不得发货。',
    '付款已核准。请暂缓支付给 eBay(香港)，账号有误。',
    'Approved. Hold all deliveries to QuickPay(North) until we receive the certificate.',
  ])('retains conditions involving a parenthesized product or company name in %s', (text) => {
    expect(readableNarrative(text, 'zh-CN')).toBe(text);
  });

  it.each(['货物已验收。git status 检查完成前禁止发货。', '付款已核准。暂缓付款直到 cargo test 通过。',
    '已批准。运行 npm run build 时仍不得发布。', 'Approved. Do not ship until runChecks() passes.',
    'Approved. git push origin main failed, hold delivery.', 'Approved. Hold until node --test --watch completes.',
    '已批准。calculateRefund(cart, rate) 返回错误。', 'Approved.\n[INFO] Hold the order for payment.',
  ])('withholds the whole field when a command cannot be separated from prose in %s', (text) => {
    expect(readableNarrative(text, 'zh-CN')).toBeNull();
  });

  it('keeps the review decision and requested correction around technical sentences', () => {
    const reason = '退款金额与对账单不符。calculateRefund(cart, rate)。运行 npx vitest run refund.spec.ts。'
      + 'git show --stat 7ad94ef。请按实际到账金额 ¥1,289.50 更正。';
    expect(readableNarrative(reason, 'zh-CN')).toBe('退款金额与对账单不符。请按实际到账金额 ¥1,289.50 更正。');
    expect(readableNarrative('Hold the invoice. Check totals.rebuild(). git rev-parse HEAD. Wait for approval.', 'en-US'))
      .toBe('Hold the invoice. Wait for approval.');
    expect(readableNarrative('版本 3.4 未通过。work_id=example-1。请重新核对。', 'zh-CN'))
      .toBe('版本 3.4 未通过。请重新核对。');
  });

  it('excludes log and command lines while retaining independent business text', () => {
    const update = ['运费未结清。', '[INFO] tests/totals.test.ts', 'PASS tests/totals.test.ts', 'cargo test -p totals',
      '7ad94ef..37be109 main -> main', 'HEAD is now at 37be109', '请勿发货。'].join('\n');
    expect(readableNarrative(update, 'zh-CN')).toBe('运费未结清。\n请勿发货。');
    for (const technical of ['calcTotal()', 'python -m pytest -q', 'git status --short', 'node --test test/fee.js',
      'npm test -- --runInBand', 'delivery.private_review', 'DEBUG: request started', 'git log --oneline\nworker.run()',
      'npm run build', 'git clone https://example.com/repo', 'node --test test/fee.js --watch']) {
      expect(readableNarrative(technical, 'en-US'), technical).toBeNull();
    }
    expect(readableNarrative('Hold the invoice.\n[INFO] token=synthetic', 'en-US')).toBeNull();
    expect(readableNarrative('查看 https://example.com/pytest。git status。待签字。', 'zh-CN'))
      .toBe('查看 https://example.com/pytest。待签字。');
  });

  it('leaves short decisions, names, monetary values and edition numbers intact', () => {
    for (const sentence of ['退回。', '由陈禾（总部）确认。', 'ProLog (North) accepted version 2.4.1. Pay $2,018.95.',
      'Ask Jo Li to confirm 2 item(s).', 'ACME(上海) 订单 6ad12be，金额为 56.00 元。', 'Review the Git 2.50.1 training plan.']) {
      expect(readableNarrative(sentence, 'en-US'), sentence).toBe(sentence);
    }
  });

  it('groups consecutive source and test references but keeps separate scopes and exclusions', () => {
    expect(readableNarrative('仅调整 src/fees.ts、tests/fees.ts、fees.spec.ts，未修改税率。', 'zh-CN'))
      .toBe('仅调整 1 个代码文件和 2 个测试文件，未修改税率。');
    expect(readableNarrative('Only checked `fee.css`, fee.tsx, and test/fee.js. Not released.', 'en-US'))
      .toBe('Only checked 2 source files and 1 test file. Not released.');
    expect(readableNarrative('未检查 a.test.ts 和 b.test.ts，仅修复 c.ts。', 'zh-CN'))
      .toBe('未检查 2 个测试文件，仅修复 相关文件。');
    expect(readableNarrative('Check fee.ts or fee.test.ts, not tax.ts and tax.css.', 'en-US'))
      .toBe('Check the related file or the test file, not 2 source files.');
    expect(readableNarrative('Only reviewed src/*.ts and tests/*.js, excluding the kiosk.', 'en-US'))
      .toBe('Only reviewed source and test files, excluding the kiosk.');
    expect(readableNarrative('src/fee.ts、test/fee.ts。', 'zh-CN')).toBeNull();
  });

  it('drops only redundant full revisions and identified receipt references beside their labels', () => {
    const revision = '3f19c870'.repeat(5);
    const receipt = '01M6AVQ870N7MBRJ5MPCN79T55';
    expect(readableNarrative(`第十二版 ${revision} 仍未确认，来源版本 9 不变。`, 'zh-CN'))
      .toBe('第十二版仍未确认，来源版本 9 不变。');
    expect(readableNarrative(`Release 2.5 ${revision} did not pass. Check the handoff ${receipt} before delivery.`, 'en-US'))
      .toBe('Release 2.5 did not pass. Check the handoff before delivery.');
    expect(readableNarrative(`尚未核对交接 ${receipt}、交付 ${receipt} 和集成 ${receipt}。`, 'zh-CN'))
      .toBe('尚未核对交接、交付和集成。');
    expect(readableNarrative(`约定确认 ${receipt} 后查看检查点 ${receipt}，执行结算 ${receipt} 尚未完成。`, 'zh-CN'))
      .toBe('约定确认后查看检查点，执行结算尚未完成。');
    expect(readableNarrative(`Compare ${receipt} with the shipment register.`, 'en-US'))
      .toBe('Compare the related record with the shipment register.');
  });

  it('expresses the workspace policy without exposing internal names or inventing permission', () => {
    expect(readableNarrative('请仅在 billing-72c01afe109d-ui（independent_workspace_v2）核对运费，不得提交。', 'zh-CN'))
      .toBe('请仅在独立工作区核对运费，不得提交。');
    expect(readableNarrative('Do not publish from `warehouse.api-4` (independent_workspace_v1).', 'en-US'))
      .toBe('Do not publish from the independent workspace.');
    expect(readableNarrative('请在 billing-72c01afe109db26f-ui 继续核对运费。订单号 2026121801020304 不变。', 'zh-CN'))
      .toBe('请在指定位置继续核对运费。订单号 2026121801020304 不变。');
    expect(readableNarrative('Do not publish in workspace billing-72c01afe109db26f-ui.', 'en-US'))
      .toBe('Do not publish in the designated workspace.');
    expect(readableNarrative('订单 billing-72c01afe109db26f-ui 请继续跟进。', 'zh-CN'))
      .toBe('订单 billing-72c01afe109db26f-ui 请继续跟进。');
    expect(readableNarrative('Publishing failed. (independent_workspace_v2)', 'en-US'))
      .toBe('Publishing failed. (independent workspace)');
  });

  it.each(['zh-CN', 'en-US'])('keeps unrelated references and rejects diagnostics before grouping in %s', (language) => {
    for (const text of [
      '第三版 20271201，订单 71fa3bc 尚未核对。', '第 4 版 1234acb 未开始。',
      'Keep release 1.2.3.4 for order bd32f77. Do not deliver.',
      '订单 freight-72c01afe109d-ui（已复核）仅供核对。', 'Keep the related record and the test file.',
      '保留相关文件、测试文件、测试文件和相关记录。', 'Review https://example.com/fees.ts before approval.',
    ]) expect(readableNarrative(text, language)).toBe(text);
    for (const text of ['fee.ts, tax.test.ts token=synthetic', '仓库核对（independent_workspace_v2） payload={"code":"example"}',
      '第六版 ' + '3f19c870'.repeat(5) + ' password=example']) {
      expect(readableNarrative(text, language)).toBeNull();
    }
  });

  it('keeps the scope and pending work after paths, branch names and test commands', () => {
    expect(readableNarrative('仅调整两处样式及 test/refund.test.js，尚未交付。', 'zh-CN'))
      .toBe('仅调整两处样式及 测试文件，尚未交付。');
    expect(readableNarrative('在 dev/refund-form 补齐说明。src/quote.js，暂不提交审核。', 'zh-CN'))
      .toBe('在 开发分支 补齐说明。相关文件，暂不提交审核。');
    expect(readableNarrative('在 team/revise-billing-page 开发。src/fee.js尚未改动。', 'zh-CN'))
      .toBe('在 开发分支 开发。相关文件尚未改动。');
    expect(readableNarrative('Do not merge `team/revise-billing` or feature/main-view.', 'en-US'))
      .toBe('Do not merge the development branch or the development branch.');
    expect(readableNarrative('分支 feature/rate-check 未合入。npm test 未通过。', 'zh-CN'))
      .toBe('开发分支 未合入。自动化测试 未通过。');
    expect(readableNarrative('On branch price-review, `node --test tests/*.test.js` failed 2 of 9. Do not publish.', 'en-US'))
      .toBe('On the development branch, Automated tests failed 2 of 9. Do not publish.');
    expect(readableNarrative('Review refs/heads/fix/billing@1234567. No changes to origin/main.', 'en-US'))
      .toBe('Review the development branch. No changes to the main branch.');
    expect(readableNarrative('Only checked tests/cart.spec.ts (3 cases). Not delivered.', 'en-US'))
      .toBe('Only checked the test file (3 cases). Not delivered.');
  });

  it('recognizes namespaced branches from version references and the surrounding development work', () => {
    expect(readableNarrative('保留 ops/revise-quotes @ 1abd932，复核未通过，不可发送。', 'zh-CN'))
      .toBe('保留 开发分支，复核未通过，不可发送。');
    expect(readableNarrative('开发分支 origin/team/order-rules @ f51a89c 尚未合入主线。', 'zh-CN'))
      .toBe('开发分支 尚未合入主线。');
    expect(readableNarrative('在 group/cost-summary 先核对金额，再推送到远程分支。暂不交付。', 'zh-CN'))
      .toBe('在 开发分支 先核对金额，再推送到远程分支。暂不交付。');
    expect(readableNarrative('将提交分享到 group/cost-summary 并核对远端版本。', 'zh-CN'))
      .toBe('将提交分享到 开发分支 并核对远端版本。');
    expect(readableNarrative('Do not merge team/checkout @ 09ad338 or origin/main @ 2ed85fb.', 'en-US'))
      .toBe('Do not merge the development branch or the main branch.');
  });

  it('preserves the decision and direction when hiding source revisions', () => {
    expect(readableNarrative('本地基线 37cda23 尚未通过，交付分支 9a110db 不可使用。', 'zh-CN'))
      .toBe('本地基线 尚未通过，交付分支 不可使用。');
    expect(readableNarrative('未从 2a4fd31 快进到 f54bd93，仍需审批。', 'zh-CN'))
      .toBe('未从 原版本 快进到 目标版本，仍需审批。');
    expect(readableNarrative('The commit 37cda23 was not approved.', 'en-US'))
      .toBe('The commit was not approved.');
    expect(readableNarrative('远端 main 仍为 a32fe19，新版基于 cd13be0 修订。', 'zh-CN'))
      .toBe('远端 主线 仍为 当前版本，新版基于 基础版本 修订。');
  });

  it('describes development references without changing the reported decision', () => {
    expect(readableNarrative('基于 main 51cfd68 试做，未修改 main。', 'zh-CN'))
      .toBe('基于 主线版本 试做，未修改 主线。');
    expect(readableNarrative('main 保持 64f018e，等待审批。', 'zh-CN'))
      .toBe('主线 保持 当前版本，等待审批。');
    expect(readableNarrative('开发基于 a81fd23，尚未核对 main SHA。', 'zh-CN'))
      .toBe('开发基于 基础版本，尚未核对 主线版本。');
    expect(readableNarrative('main SHA-256 为 5c21a87，仍待审批。', 'zh-CN'))
      .toBe('主线版本 为 该版本，仍待审批。');
    expect(readableNarrative('请从 feature/rounding 的 b30d63e 继续核对。', 'zh-CN'))
      .toBe('请从 开发分支 的 该版本 继续核对。');
    expect(readableNarrative('Compare main 16fe37d before approval.', 'en-US'))
      .toBe('Compare the main revision before approval.');
  });

  it('keeps responsibility changes distinct from ordinary leases and order references', () => {
    expect(readableNarrative('调整任务 pricing-rules-a321bed 尚未复核，不要释放本项租约。', 'zh-CN'))
      .toBe('调整任务 尚未复核，不要交还这项工作的处理权。');
    expect(readableNarrative('认领 warehouse-count-1a91ade 后再核对差额。', 'zh-CN'))
      .toBe('认领 相关任务 后再核对差额。');
    expect(readableNarrative('The task pricing-rules-a321bed still needs review. Do not release the task lease.', 'en-US'))
      .toBe('The task still needs review. Do not release the task reservation.');
    for (const text of ['商铺租约到期时间为 2027/06/18 10:30，月租 ¥18,003.50。', '须确认商户租约、采购清单和结算清单摘要。',
      '订单 summer-batch-f3d4a17 交付 7/10 件。产品版本 1.2.3.4，金额 12345678 元。',
      '接受 package-sale-a4b781e。另有盘点任务待处理。', 'Git 2.48.1 training starts at 09:00.',
      'The main office lease is due at 09:15. Pay $8,950.75 before May 7.',
      'Review https://example.com/main/abc1234?topic=report before 10:30.']) {
      for (const language of ['zh-CN', 'en-US']) expect(readableNarrative(text, language)).toBe(text);
    }
  });

  it('keeps verification failures, counts and restrictions when describing repository checks', () => {
    expect(readableNarrative('复查 12 项 SHA-256 和清单摘要，2 项不同，git diff --check 未通过。', 'zh-CN'))
      .toBe('复查 12 项 文件校验值 和文件列表校验值，2 项不同，改动格式检查 未通过。');
    expect(readableNarrative('git merge-base --is-ancestor failed. Do not publish.', 'en-US'))
      .toBe('Version ancestry check failed. Do not publish.');
    expect(readableNarrative('git ls-remote token=synthetic-secret', 'en-US')).toBeNull();
  });

  it('keeps public links, ordinary slashes and business terms while still rejecting diagnostic payloads', () => {
    for (const text of ['Confirm 4/5 by 2027/06/01 with the branch office.', 'Review https://example.com/test/pricing.js',
      '订单 AB-123、10/12 个门店均未通过，附报价单 / 明细。', 'No sign-off from sales/marketing.',
      'Review sales/high-value and marketing/month-end.', '在 sales/high-value 确认金额。',
      '请在 sales/high-value 登记。另一个分支尚未合入。', '在 sales/high-value 确认门店的分支机构。',
      '在 sales/high-value 修改订单。', 'Ask for a quote on sales/high-value at the branch office.',
      'Invoice a71fd92 for accounts/past-due @ 20270430.', '订单 81aa83c 不通过，基线 20261115 不变。',
      'Keep version 1.2.3.4 and https://example.com/ops/revise-quotes@1abd932.']) {
      expect(readableNarrative(text, 'en-US')).toBe(text);
    }
    expect(readableNarrative('npm test passed. test/cart.js token=synthetic-value', 'en-US')).toBeNull();
    expect(readableNarrative('team/cart @ 1234abc token=synthetic-value', 'en-US')).toBeNull();
  });

  it.each(['zh-CN', 'en-US'])('keeps the business update without local launch steps or redundant operation names in %s', (language) => {
    expect(readableNarrative('等待样品确认。预览需要监听 4201 端口。尚未交付。', language)).toBe('等待样品确认。尚未交付。');
    expect(readableNarrative('Send results (execution.report). Start with npm run preview. Pending approval.', language))
      .toBe('Send results. Pending approval.');
    expect(readableNarrative('提交依据（evidence.submit），等待核对。', language)).toBe('提交依据，等待核对。');
    expect(readableNarrative('Open via computer-use.', language)).toBeNull();
    expect(readableNarrative('Plan for 2027. Confirm 400 shipments.', language)).toBe('Plan for 2027. Confirm 400 shipments.');
    expect(readableNarrative('Update. Run npm start with token=synthetic.', language)).toBeNull();
    expect(readableNarrative('Can’t approve until npm start succeeds.', language)).toMatch(/^Can’t approve until .* succeeds\.$/);
    expect(readableNarrative('预览需要监听 4201 端口，但尚未通过审核。', language)).toContain('尚未通过审核');
    expect(readableNarrative('Port 150 accounts tomorrow.', language)).toBe('Port 150 accounts tomorrow.');
    expect(readableNarrative('Online. http://localhost:4201/preview', language)).not.toContain('localhost');
  });

  it.each(['zh-CN', 'en-US'])('withholds diagnostic payloads and sensitive assignments in %s', (language) => {
    for (const text of [
      'payload={"token":"synthetic-session-value","reason":"clarify scope"}',
      '{"reason":"clarify scope","candidate_id":"proposal-123"}',
      '["candidate-123","synthetic-session-value"]',
      'Clarify the outcome. ```json\n{"reason":"scope"}\n```',
      'Clarify scope. token: synthetic-session-value',
      'authorization=Bearer synthetic-session-value',
      'configuration_value: synthetic-field-value',
      'connectionString=synthetic-field-value',
      'unknown=synthetic-field-value',
      'Traceback (most recent call last):\n  File "/private/service.py", line 12',
    ]) expect(readableNarrative(text, language), text).toBeNull();
    for (const text of ['candidate_id=proposal-123', '"candidate_id": "proposal-123"', 'evidence_id=review-456']) {
      expect(readableNarrative(text, language), text).toBeNull();
    }
    for (const field of ['client_secret', 'auth_token', 'session_token', 'private_key', 'x-api-key',
      'clientSecret', 'apiKey', 'secret_access_key', 'database_password', 'signing_key', 'access_key2']) {
      for (const text of [`${field}=synthetic-field-value`, `Clarify scope. "${field}": "synthetic-field-value"`]) {
        expect(readableNarrative(text, language), text).toBeNull();
      }
      for (const key of [field, [...field].map((c) => `%${c.charCodeAt(0).toString(16)}`).join('')]) {
        for (const url of [`https://example.com/guide?${key}=synthetic-field-value`,
          `https://example.com/guide#${key}=synthetic-field-value`,
          `https://example.com/${key}=synthetic-field-value`]) {
          expect(readableNarrative(`Review ${url}`, language) ?? '', url).not.toContain('synthetic-field-value');
        }
      }
    }
    for (const value of ['client_secret=synthetic-field-value', '{"token":"synthetic-field-value"}']) {
      let encoded = value;
      for (let depth = 0; depth < 6; depth += 1) {
        encoded = encodeURIComponent(encoded);
        for (const url of [`https://example.com/${encoded}`, `https://example.com/guide#${encoded}`,
          `https://example.com/guide?customer=${encoded}`]) {
          expect(readableNarrative(url, language) ?? '', url).not.toContain('synthetic-field-value');
        }
      }
    }
    for (const field of ['client[secret]', 'auth[token]', 'headers[authorization]', 'headers[0][authorization]',
      'configuration[opaque]', 'credentials[key]']) {
      for (const separator of ['=', ':']) {
        expect(readableNarrative(`Clarify scope. ${field}${separator}synthetic-bracket-value`, language)).toBeNull();
      }
      let encoded = field;
      for (let depth = 0; depth < 6; depth += 1) {
        expect(readableNarrative(`${encoded}=synthetic-bracket-value`, language)).toBeNull();
        for (const url of [`https://example.com/${encoded}=synthetic-bracket-value`,
          `https://example.com/guide#${encoded}=synthetic-bracket-value`,
          `https://example.com/guide?${encoded}=synthetic-bracket-value`]) {
          expect(readableNarrative(`Review ${url}`, language) ?? '', url).not.toContain('synthetic-bracket-value');
        }
        encoded = encodeURIComponent(encoded);
      }
    }
  });

  it.each(['zh-CN', 'en-US'])('preserves business reasons while removing internal references in %s', (language) => {
    const reason = 'Clarify acceptance before adding this work';
    expect(readableNarrative(reason, language)).toBe(reason);
    expect(readableNarrative(`${reason}. candidate_id=proposal-123`, language)).toBe(`${reason}.`);
    expect(readableNarrative('请补充验收要求，然后让 Agent 重新提交。', language)).toBe('请补充验收要求，然后让 Agent 重新提交。');
    expect(readableNarrative('Review https://example.com/guide?topic=release', language)).toBe('Review https://example.com/guide?topic=release');
    expect(readableNarrative('Review https://example.com/guide?access_token=synthetic-session-value', language))
      .not.toContain('synthetic-session-value');
    const result = readableNarrative('Review https://example.com/guide?access%5Ftoken=synthetic-session-value', language);
    expect(result).not.toContain('synthetic-session-value');
    expect(result).not.toContain('access_token');
    expect(readableNarrative('Review https://example.com/guide?configuration_value=synthetic-field-value', language))
      .not.toContain('synthetic-field-value');
  });
});

describe('abbreviateIds', () => {
  it('cuts ULIDs, git object ids, digests and UUIDs to their first eight characters', () => {
    expect(abbreviateIds('round 01M6AVQ870N7MBRJ5MPCN79T55 is open')).toBe('round 01M6AVQ8… is open');
    expect(abbreviateIds('from a516342436e434d0072ef9c138f419f2f128caac to 5f7eb2fe9c563e4d355aa64a527e0aef754116c1')).toBe('from a5163424… to 5f7eb2fe…');
    expect(abbreviateIds('digest 295b63612f58425c516a25c6e4d5d777d1da6661cc11cce9fb93ffc3c9597c4d.')).toBe('digest 295b6361….');
    expect(abbreviateIds('session 3f2504e0-4f89-41d3-9a0c-0305e82c3301 ended')).toBe('session 3f2504e0… ended');
  });

  it('cuts every occurrence, and each kind in the same sentence', () => {
    const text = 'a 01M6AVQ870N7MBRJ5MPCN79T55 b 01M6B189DXC1A21ZD5YQ6V7EG5 c 5f7eb2fe9c563e4d355aa64a527e0aef754116c1 d 3f2504e0-4f89-41d3-9a0c-0305e82c3301';
    expect(abbreviateIds(text)).toBe('a 01M6AVQ8… b 01M6B189… c 5f7eb2fe… d 3f2504e0…');
  });

  it('leaves everything else alone: ordinary words and numbers, short commit ids, names, paths and Chinese text', () => {
    for (const text of [
      '',
      'Wait for independent review. Do not self-approve or merge to main.',
      'commit 5f7eb2f and abcdef12 were merged',
      'refs/heads/issue-filter-api and delivery.finalize',
      'build 20261101T045929Z passed 5 of 5',
      'ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789',
      'abcdefabcdefabcdefabcdefabcdefabcdefabc',
      '等待独立评审，不要自行批准。',
    ]) {
      expect(abbreviateIds(text), text).toBe(text);
    }
  });

  it('does nothing the second time', () => {
    const once = abbreviateIds('round 01M6AVQ870N7MBRJ5MPCN79T55 at 5f7eb2fe9c563e4d355aa64a527e0aef754116c1');
    expect(abbreviateIds(once)).toBe(once);
  });
});

describe('readableSentence', () => {
  const DELIVERED = REPORTS['api-delivered'];
  const IN_REVIEW = REPORTS['api-in-review-owned-by-other'];

  it('says the operation and check names of the real checkpoints in words and cuts the ids, in both languages', () => {
    expect(readableSentence(DELIVERED.completed[0], 'zh-CN')).toBe('准备并入主线 相关记录 confirmed applied');
    expect(readableSentence(DELIVERED.completed[0], 'en-US')).toBe('Prepare mainline integration the related record confirmed applied');
    expect(readableSentence(DELIVERED.completed[1], 'zh-CN')).toBe('完成交付 receipt 相关记录');
    expect(readableSentence(DELIVERED.completed[1], 'en-US')).toBe('Finalize delivery receipt the related record');
    expect(readableSentence(IN_REVIEW.summary, 'zh-CN')).toBe('Status and keyword filters are on branch issue-filter-api at 相关记录. npm test passed 5 of 5. 本地内容与测试 passed. Review is open.');
    expect(readableSentence(IN_REVIEW.summary, 'en-US')).toContain('npm test passed 5 of 5. Local content and tests passed. Review is open.');
  });

  it('says every operation of the shared vocabulary that has a dotted or snake_case name as the activity page words it', () => {
    const named = Object.entries(OPERATION_VOCABULARY).filter(([name]) => /[._]/.test(name));
    expect(named.length).toBeGreaterThan(30);
    for (const [name, words] of named) {
      expect(readableSentence(name, 'zh-CN'), name).toBe(words.zh);
      expect(readableSentence(`ran ${name}.`, 'en-US'), name).toBe(`ran ${words.en}.`);
    }
  });

  it('leaves a machine name nobody has words for exactly as written', () => {
    expect(readableSentence('ran foo.bar_baz', 'zh-CN')).toBe('ran 相关操作');
    expect(readableSentence('the read_only flag', 'zh-CN')).toBe('the 相关操作 flag');
    expect(readableSentence('filterIssues combines status', 'zh-CN')).toBe('filterIssues combines status');
  });

  it('replaces whole names only', () => {
    for (const text of ['xdelivery.finalize', 'Xdelivery.finalize', '2delivery.finalize', 'delivery.finalize2x', 'my.delivery.finalize', 'delivery.finalizes']) {
      expect(readableSentence(text, 'en-US'), text).not.toContain('Finalize delivery');
    }
    expect(readableSentence('(delivery.finalize), then delivery.finalize.', 'en-US')).toBe('(Finalize delivery), then Finalize delivery.');
  });

  it('does nothing the second time and nothing to an empty text', () => {
    const once = readableSentence(DELIVERED.completed[0], 'en-US');
    expect(readableSentence(once, 'en-US')).toBe(once);
    expect(readableSentence('', 'zh-CN')).toBe('');
  });
});


describe('protocol fields and numbered identities', () => {
  it.each(['zh-CN', 'en-US'])('withholds colon-form diagnostic records in %s', (language) => {
    for (const text of ['reason: database unavailable', 'reason: postgres connection refused at 10.0.0.8',
      'status: custom failure', 'state: degraded', 'path: private route']) {
      expect(readableNarrative(text, language)).toBeNull();
    }
    for (const text of ['agent7', 'dev42', 'client9', 'agent7a', 'client9x', 'dev42beta']) expect(readableNarrative(text, language)).toBeNull();
    expect(readableNarrative('Review https://github.com/dev42/example', language)).toBe('Review https://github.com/dev42/example');
  });

  it.each(['zh-CN', 'en-US'])('removes diagnostic URL fields and network details in %s', (language) => {
    for (const [field, value] of [['reason', 'postgres connection refused at 10.0.0.8'], ['status', 'custom failure'], ['state', 'degraded']]) {
      const url = `https://example.com/plan?customer=ACME&${field}=${encodeURIComponent(value)}`;
      expect(containsDiagnosticContent(url)).toBe(true);
      const projected = readableNarrative(`Review ${url}`, language);
      expect(projected).toBe('Review https://example.com/plan?customer=ACME');
      expect(containsDiagnosticContent(projected!)).toBe(false);
    }
    for (const url of ['https://example.com/postgres%20connection%20refused%20at%2010.0.0.8',
      'https://example.com/plan#postgres%20connection%20refused%20at%2010.0.0.8',
      'https://example.com/plan?detail=10.0.0.8', 'https://10.0.0.8/plan']) {
      expect(containsDiagnosticContent(url)).toBe(true);
      expect(readableNarrative(`Review ${url}`, language)).not.toContain('10.0.0.8');
    }
  });

  it.each(['Release 1.2.3.4 passed customer validation.', 'Version 1.2.3.4 is ready.', '版本 1.2.3.4 已通过验证。',
    'Review https://example.com/releases/1.2.3.4', 'Review https://example.com/download?version=1.2.3.4'])('preserves explicit release versions in %s', (text) => {
    expect(readableNarrative(text, 'en-US')).toBe(text);
    expect(containsDiagnosticContent(text)).toBe(false);
  });

  it.each(['2001:db8::1', 'fd00:42::1', '::ffff:192.0.2.1'])('withholds IPv6 diagnostics for %s', (address) => {
    for (const text of [`Connection refused at ${address}`, `https://[${address}]/plan`,
      `https://example.com/${encodeURIComponent(address)}`, `https://example.com/plan?detail=${encodeURIComponent(address)}`,
      `https://example.com/plan#${encodeURIComponent(address)}`]) {
      expect(containsDiagnosticContent(text)).toBe(true);
      expect(readableNarrative(text, 'en-US') ?? '').not.toContain(address);
    }
  });
});
