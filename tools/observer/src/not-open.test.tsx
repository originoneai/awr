import { act, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import i18n from './i18n';
import { defaultVisibleText } from './lib/human-language-guard';
import { PlaceholderPage } from './pages/PlaceholderPage';
import { DEMO_PROJECTS, renderApp, stubFetch } from './test-utils';

afterEach(async () => {
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

describe('pages whose feature is not open yet', () => {
  it('PlaceholderPage says once that a feature is not open, and does not read as an empty read', async () => {
    render(<PlaceholderPage pageKey="knowledge" />);
    const notOpen = await screen.findByTestId('state-not-open');
    const page = notOpen.parentElement as HTMLElement;
    expect(defaultVisibleText(page)).toBe('知识与技能\n这里暂时没有内容\n该功能尚未开放');
    expect(screen.queryByTestId('state-empty')).toBeNull();
    expect(screen.queryByText(/未观察到相关记录|尚未完成读取/)).toBeNull();
  });

  it('PlaceholderPage says the same in English', async () => {
    await act(async () => { await i18n.changeLanguage('en-US'); });
    render(<PlaceholderPage pageKey="knowledge" />);
    const notOpen = await screen.findByTestId('state-not-open');
    expect(defaultVisibleText(notOpen.parentElement as HTMLElement)).toContain('This feature is not available yet');
  });

  it.each([
    ['/people/demo', 'page-person', '/people/demo'],
    ['/goals/demo', 'page-goal', '/goals/demo'],
    ['/documents/demo', 'page-document', '/documents/demo'],
  ])('%s now routes to its real detail page instead of the not-open placeholder', async (path, testId, destination) => {
    stubFetch({ '/api/team/projects': DEMO_PROJECTS });
    const { router } = renderApp(path);
    expect(await screen.findByTestId(testId)).toBeTruthy();
    expect(router.state.location.pathname).toBe(destination);
    expect(screen.queryByTestId('state-not-open')).toBeNull();
  });
});
