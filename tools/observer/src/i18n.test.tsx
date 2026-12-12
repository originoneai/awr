import { screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import i18n from './i18n';
import { DEMO_PROJECTS, DEMO_WORK_NEXT, renderApp, stubFetch } from './test-utils';

afterEach(async () => {
  await i18n.changeLanguage('zh-CN');
});

describe('i18n', () => {
  it('defaults to zh-CN nav labels', () => {
    stubFetch({ '/api/team/projects': DEMO_PROJECTS, '/api/team/read': DEMO_WORK_NEXT });
    renderApp('/workbench');
    expect(screen.getByRole('menuitem', { name: /我的工作/ })).toBeTruthy();
  });

  it('switches rendered nav labels with the language', async () => {
    stubFetch({ '/api/team/projects': DEMO_PROJECTS, '/api/team/read': DEMO_WORK_NEXT });
    renderApp('/workbench');
    await i18n.changeLanguage('en-US');
    await waitFor(() =>
      expect(screen.getByRole('menuitem', { name: /My work/ })).toBeTruthy(),
    );
    expect(document.documentElement.lang).toBe('en-US');
    expect(screen.getByRole('menuitem', { name: /Projects/ })).toBeTruthy();
    expect(screen.queryByRole('menuitem', { name: /我的工作/ })).toBeNull();
  });

  it('keeps previous links to lessons readable without duplicating navigation', async () => {
    stubFetch({ '/api/team/projects': DEMO_PROJECTS, '/api/team/read': DEMO_WORK_NEXT });
    const { router } = renderApp('/lessons');
    await i18n.changeLanguage('en-US');
    expect(screen.queryByRole('menuitem', { name: 'Lessons' })).toBeNull();
    await screen.findByTestId('page-lessons');
    expect(router.state.location.pathname).toBe('/lessons');
    expect(screen.getByText('Lessons', { selector: '[aria-current="page"]' })).toBeTruthy();
    expect(i18n.language).toBe('en-US');
  }, 15_000);
});
