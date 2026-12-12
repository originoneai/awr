import { act, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { defaultVisibleText, findForbiddenVisibleText } from '../lib/human-language-guard';
import { renderApp, stubFetch } from '../test-utils';

const PROJECTS_WITH_TAKEOVER = {
  ok: true,
  projects: [
    { key: 'P-001', title: '订单与结算', role: 'maintainer', groupName: '交易组', takeover: null },
    {
      key: 'P-004',
      title: '示例工具',
      role: 'maintainer',
      takeover: {
        resultId: 'TK-001',
        recordedAtUnixMs: 1793534370000,
        workstreams: 4,
        verifiedTasks: 0,
        questions: 4,
      },
    },
  ],
};

afterEach(async () => {
  vi.unstubAllGlobals();
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

describe('TakeoverPage', () => {
  it('renders takeover result detail for /takeover/:result without echoing raw IDs', async () => {
    stubFetch({ '/api/team/projects': PROJECTS_WITH_TAKEOVER });
    renderApp('/takeover/TK-001');
    const detail = await screen.findByTestId('takeover-result-detail');
    expect(detail.textContent).toContain('示例工具');
    expect(detail.textContent).toContain('已识别工作线');
    expect(detail.textContent).toContain('接管后还没有按验收核验过的任务');
    expect(detail.querySelector('a[href^="/inbox"]')?.getAttribute('href')).toBe('/inbox?scope=P-004');
    expect(detail.querySelector('a[href*="tab=plan"]')?.getAttribute('href')).toBe('/projects/P-004?tab=plan');
    expect(detail.textContent).not.toContain('TK-001');
    expect(detail.textContent).not.toContain('P-004');
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('page-takeover')))).toEqual([]);
  });

  it.each([0, null])('does not prompt for questions when the recorded count is %s', async (questions) => {
    const project = PROJECTS_WITH_TAKEOVER.projects[1];
    stubFetch({ '/api/team/projects': {
      ok: true,
      projects: [{ ...project, takeover: { ...project.takeover, questions } }],
    } });
    renderApp('/takeover/TK-001');
    const detail = await screen.findByTestId('takeover-result-detail');
    expect(detail.querySelector('a[href^="/inbox"]')).toBeNull();
    expect(detail.textContent).toContain(questions === null ? '待确认问题—' : '待确认问题0');
  });

  it('lists recently taken over and connected projects on /takeover in English and Chinese', async () => {
    stubFetch({ '/api/team/projects': PROJECTS_WITH_TAKEOVER });
    renderApp('/takeover');
    const recent = await screen.findByTestId('takeover-recent-list');
    expect(recent.textContent).toContain('示例工具');
    const connected = screen.getByTestId('takeover-connected-projects');
    expect(connected.textContent).toContain('订单与结算');
    expect(connected.textContent).not.toContain('P-001');
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('page-takeover')))).toEqual([]);

    await act(async () => { await i18n.changeLanguage('en-US'); });
    expect(screen.getByTestId('page-takeover').textContent).toContain('Takeover result');
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('page-takeover')))).toEqual([]);
  });

  it('shows a calm not-found notice without echoing unknown result IDs', async () => {
    stubFetch({ '/api/team/projects': PROJECTS_WITH_TAKEOVER });
    renderApp('/takeover/unknown-token-999');
    const notice = await screen.findByTestId('takeover-result-not-found');
    expect(notice.textContent).toContain('未找到对应的接管记录');
    expect(screen.getByTestId('page-takeover').textContent).not.toContain('unknown-token-999');
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('page-takeover')))).toEqual([]);
  });
});
