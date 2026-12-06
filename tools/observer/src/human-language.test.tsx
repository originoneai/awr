import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import './i18n';
import { humanText } from './i18n/human-language';
import { defaultVisibleText, findForbiddenVisibleText } from './lib/human-language-guard';
import { DEMO_PROJECTS, renderApp, stubFetch } from './test-utils';

afterEach(() => vi.unstubAllGlobals());

describe('human-language visible-text guard', () => {
  it.each([
    ['work_snapshot', 'snake_case'],
    ['work.snapshot', 'operation_name'],
    ['a'.repeat(40), 'long_hex'],
    ['ActivityReadError', 'error_class'],
    ['合同', 'engineering_copy'],
    ['claim', 'engineering_word'],
    ['切片', 'engineering_copy'],
    ['未测量', 'engineering_copy'],
  ])('rejects %s as %s', (text, rule) => {
    expect(findForbiddenVisibleText(text).map((violation) => violation.id)).toContain(rule);
  });

  it('accepts business language and the human freshness vocabulary', () => {
    expect(findForbiddenVisibleText('任务正在推进，最近活动在 3 分钟前；内容未被改动')).toEqual([]);
    expect(humanText('notMeasured', 'zh-CN')).toBe('尚未读取');
    expect(humanText('notMeasured', 'en-US')).toBe('Not read yet');
  });

  it('detects diagnostic information inside both closed and open disclosures', async () => {
    const digest = 'a'.repeat(40);
    render(<details data-testid="technical-details"><summary>Details</summary><span>{digest}</span></details>);
    expect(findForbiddenVisibleText(defaultVisibleText(document.body)).map((entry) => entry.id)).toContain('long_hex');
    await userEvent.setup().click(screen.getByText('Details'));
    expect(findForbiddenVisibleText(defaultVisibleText(document.body)).map((entry) => entry.id)).toContain('long_hex');
  });

  it.each([
    ['/people/demo', 'page-person'],
    ['/goals/demo', 'page-goal'],
    ['/documents/demo', 'page-document'],
  ])('uses human language on the real %s detail page', async (path, testId) => {
    stubFetch({ '/api/team/projects': DEMO_PROJECTS });
    renderApp(path);
    expect(await screen.findByTestId(testId)).toBeTruthy();
    expect(screen.queryByTestId('state-not-open')).toBeNull();
    expect(findForbiddenVisibleText(defaultVisibleText(document.body))).toEqual([]);
  });

  it('uses human language on the real /takeover page', async () => {
    stubFetch({ '/api/team/projects': DEMO_PROJECTS });
    renderApp('/takeover');
    expect(await screen.findByTestId('page-takeover')).toBeTruthy();
    expect(screen.queryByTestId('state-not-open')).toBeNull();
    expect(findForbiddenVisibleText(defaultVisibleText(document.body))).toEqual([]);
  });
});
