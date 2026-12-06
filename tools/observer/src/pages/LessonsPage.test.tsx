import { act, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { defaultVisibleText, findForbiddenVisibleText } from '../lib/human-language-guard';
import { DEMO_OVERVIEW, DEMO_PROJECTS, renderApp } from '../test-utils';

const FRESHNESS = {
  report_received: { status: 'not_measured' },
  authoritative: { status: 'measured', at_unix_ms: 1793534400000 },
  page_read: { status: 'measured', at_unix_ms: 1793534400000 },
};

function json(payload: unknown) {
  return new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  });
}

afterEach(async () => {
  vi.unstubAllGlobals();
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

describe('LessonsPage', () => {
  it('renders project lessons in demo mode and supports ?item= deep link filtering', async () => {
    const user = userEvent.setup();
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes('/api/team/shell')) {
        return json({ ok: true, source: 'demo', perspective: null });
      }
      if (url.includes('/api/team/projects')) return json(DEMO_PROJECTS);
      if (url.includes('/api/team/overview')) return json(DEMO_OVERVIEW);
      if (url.includes('/api/team/read')) {
        const query = JSON.parse(String(init?.body)).query;
        if (query.op === 'lessons.list') {
          return json({
            ok: true,
            result: {
              protocol_version: 1,
              data: {
                items: [
                  {
                    lesson_id: 'L-001',
                    stage: 'candidate',
                    state: 'active',
                    title: '读多写少的查询接口先加缓存层',
                    applicable_when: '查询多、写入少',
                    result: '改之后 168 毫秒',
                    author: { person_id: 'M-002', display_name: '林悦' },
                  },
                  {
                    lesson_id: 'L-002',
                    stage: 'group',
                    state: 'active',
                    title: '联调前核对接口版本',
                    applicable_when: '上下游交接时',
                    result: '减少返工',
                    recheck_required: true,
                    recheck_reason: '依赖约定已变更，使用前需重新检查。',
                  },
                ],
                next_cursor: null,
                truncated: false,
                use_for_personnel_evaluation: false,
                execution_authorized: false,
              },
            },
            freshness: FRESHNESS,
          });
        }
        return json({ ok: false, error: { code: 'Unsupported', message: 'not mocked' } });
      }
      return json({ ok: false, error: { code: 'NoRoute', message: url } });
    }));

    renderApp('/lessons?item=L-002');
    const section = await screen.findByTestId('lessons-list-section');
    expect(await screen.findByTestId('lessons-selected-banner')).toBeTruthy();
    expect(section.textContent).toContain('联调前核对接口版本');
    expect(section.textContent).not.toContain('读多写少的查询接口先加缓存层');
    expect(findForbiddenVisibleText(defaultVisibleText(section))).toEqual([]);

    await user.click(screen.getByRole('button', { name: '查看全部经验' }));
    expect(await screen.findByText('读多写少的查询接口先加缓存层')).toBeTruthy();
    expect(screen.queryByTestId('page-knowledge')).toBeNull();
    const knowledgeLink = screen.getByRole('link', { name: '查看项目资料' });
    expect(knowledgeLink.getAttribute('href')).toBe('/projects/demo?tab=knowledge');
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('page-lessons')))).toEqual([]);

    await act(async () => { await i18n.changeLanguage('en-US'); });
    expect(screen.getByRole('link', { name: 'View project knowledge' }).getAttribute('href')).toBe('/projects/demo?tab=knowledge');
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('page-lessons')))).toEqual([]);
  });

  it('aggregates per-work lessons.list in live mode', async () => {
    const requestedWorkIds: string[] = [];
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes('/api/team/shell')) {
        return json({ ok: true, source: 'live', perspective: null });
      }
      if (url.includes('/api/team/projects')) return json(DEMO_PROJECTS);
      if (url.includes('/api/team/overview')) {
        return json({
          ...DEMO_OVERVIEW,
          works: [
            { key: 'W-1', title: 'Task One', status: 'in_progress', owner_person: null, agent: null, next_step: null, detail_loaded: false, workstream_id: 'WS-1', contract_hash: 'c1' },
          ],
        });
      }
      if (url.includes('/api/team/read')) {
        const query = JSON.parse(String(init?.body)).query;
        if (query.op === 'lessons.list') {
          requestedWorkIds.push(query.work_id);
          return json({
            ok: true,
            result: {
              protocol_version: 1,
              data: {
                work_id: query.work_id,
                items: [{
                  lesson_id: 'live-1',
                  work_id: query.work_id,
                  stage: 'project',
                  status: 'active',
                  content: {
                    title: '先核对上次结果再重试',
                    original_words: '不要盲目重试写入请求。',
                    when_to_use: '提交后响应超时',
                    not_applicable: '幂等只读请求',
                    observed_result: '避免了重复提交',
                  },
                  use_for_personnel_evaluation: false,
                }],
                next_cursor: null,
                truncated: false,
                use_for_personnel_evaluation: false,
                execution_authorized: false,
              },
            },
            freshness: FRESHNESS,
          });
        }
        return json({ ok: false, error: { code: 'Unsupported', message: 'not mocked' } });
      }
      return json({ ok: false, error: { code: 'NoRoute', message: url } });
    }));

    renderApp('/lessons');
    expect(await screen.findByText('先核对上次结果再重试')).toBeTruthy();
    expect(requestedWorkIds).toEqual(['W-1']);
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('lessons-list-section')))).toEqual([]);
  });
});
