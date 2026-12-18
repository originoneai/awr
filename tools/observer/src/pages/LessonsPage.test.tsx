import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { defaultVisibleText, findForbiddenVisibleText } from '../lib/human-language-guard';
import { DEMO_OVERVIEW, DEMO_PROJECTS, mockViewport, renderApp } from '../test-utils';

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

function lessonPage(title: string, workId?: string, next: string | null = null) {
  return { ok: true, result: { data: {
    work_id: workId, items: title ? [{
      lesson_id: workId ?? 'record', title, status: 'active', stage: 'project', work_id: workId,
      applicable_when: 'After a return request',
    }] : [], next_cursor: next, truncated: next !== null,
  } }, freshness: FRESHNESS };
}

function setupResources(respond: (project: string, workId?: string, cursor?: string) => unknown, works = 0) {
  const calls: { project: string; query: { op: string; search?: string } }[] = [];
  vi.stubGlobal('fetch', vi.fn(async (input, init) => {
    const url = String(input);
    if (url.includes('/api/team/shell')) return json({ ok: true, source: works ? 'live' : 'demo' });
    if (url.includes('/api/team/projects')) return json(DEMO_PROJECTS);
    if (url.includes('/api/team/overview')) return json({
      ...DEMO_OVERVIEW, project: new URL(url, 'https://example.test').searchParams.get('project'),
      works: Array.from({ length: works }, (_, index) => ({ key: String(index), title: 'Store policy' })),
    });
    if (url.includes('/api/team/read')) {
      const { project, query } = JSON.parse(String(init?.body));
      calls.push({ project, query });
      if (query.op === 'lessons.list') return json(await respond(project, query.work_id, query.cursor));
      if (query.op === 'documents.list' || query.op === 'goals.list') return json({
        ok: true, result: { data: { items: [], total: 0, next_cursor: null, truncated: false } },
      });
    }
    return json({ ok: false, error: { code: 'Unsupported', message: 'not available' } });
  }));
  return calls;
}

describe('Project resources', () => {
  it.each(['zh-CN', 'en-US'])('uses one search for documents and lesson applicability on a phone in %s', async (language) => {
    const viewport = mockViewport(390);
    try {
      await i18n.changeLanguage(language);
      const calls = setupResources(() => lessonPage('Confirm the deadline'));
      const { router } = renderApp('/projects/demo?tab=knowledge');
      const search = await screen.findByRole('searchbox', { name: i18n.t('projectResources.search') });
      await userEvent.type(search, 'Return{Enter}');
      await screen.findByText('Confirm the deadline');
      await screen.findByText(i18n.t('projectResources.noDocuments'));
      expect(calls.some(({ query }) => query.op === 'documents.list' && query.search === 'Return')).toBe(true);
      expect(router.state.location.search).not.toContain('Return');
      await act(async () => { await router.navigate('/projects/docs?tab=knowledge'); });
      expect(screen.queryByText('Confirm the deadline')).toBeNull();
      expect((await screen.findByRole<HTMLInputElement>('searchbox', { name: i18n.t('projectResources.search') })).value).toBe('');
      expect(calls.filter(({ project }) => project === 'docs').some(({ query }) => query.search || query.op === 'lessons.list')).toBe(false);
    } finally { viewport.restore(); }
  });

  it('retains a legacy lesson target while choosing among several projects', async () => {
    const calls = setupResources(() => lessonPage('Check applicable dates'));
    renderApp('/lessons?item=record');
    const project = await screen.findByRole('link', { name: 'Docs stream' });
    expect(calls.some(({ query }) => query.op === 'lessons.list')).toBe(false);
    await userEvent.click(project);
    await screen.findByTestId('lessons-selected-banner');
    expect(calls.filter(({ query }) => query.op === 'lessons.list').map(({ project }) => project)).toEqual(['docs']);
  });

  it('never substitutes another lesson for an unavailable bookmark', async () => {
    setupResources(() => lessonPage('Other content'));
    renderApp('/lessons?scope=demo&item=missing');
    await screen.findByText(i18n.t('projectResources.unavailable'));
    expect(screen.queryByText('Other content')).toBeNull();
  });

  it('continues past empty work lists and a lesson cursor without claiming a complete empty result', async () => {
    const calls = setupResources((_project, workId, cursor) => {
      if (workId === '0') return cursor ? lessonPage('Later page', workId) : lessonPage('', workId, 'more');
      return lessonPage(workId === '12' ? 'Another work' : '', workId);
    }, 13);
    renderApp('/projects/demo?tab=knowledge&knowledge=lessons');
    const next = await screen.findByRole('button', { name: i18n.t('projectResources.next') });
    await waitFor(() => expect(next.hasAttribute('disabled')).toBe(false));
    expect(calls.filter(({ query }) => query.op === 'lessons.list')).toHaveLength(12);
    expect(screen.queryByTestId('lessons-list-empty')).toBeNull();
    await userEvent.click(next);
    await screen.findByText('Later page');
    await screen.findByText('Another work');
    expect(calls.filter(({ query }) => query.op === 'lessons.list')).toHaveLength(14);
    expect(screen.queryByTestId('lessons-list-empty')).toBeNull();
  });

  it('discloses a partial failure, hides diagnostic text and recovers only failed reads', async () => {
    let failed = true;
    const calls = setupResources((_project, workId) => {
      if (workId === '1' && failed) return { ok: false, error: { code: 'InvalidInput', message: 'hidden failure' } };
      return lessonPage(workId === '1' ? 'Recovered result' : 'Known result', workId);
    }, 2);
    renderApp('/projects/demo?tab=knowledge&knowledge=lessons');
    await screen.findByText(i18n.t('projectResources.lessonsFailed'));
    expect(screen.getByText('Known result')).toBeTruthy();
    expect(document.body.textContent).not.toContain('hidden failure');
    expect(screen.queryByTestId('lessons-list-empty')).toBeNull();
    failed = false;
    await userEvent.click(screen.getByRole('button', { name: i18n.t('knowledge.retry') }));
    await screen.findByText('Recovered result');
    expect(calls.filter(({ query }) => query.op === 'lessons.list')).toHaveLength(3);
  });

  it('keeps withdrawn notices outside the list of readable lessons', async () => {
    setupResources(() => {
      const result = lessonPage('Check the due date');
      result.result.data.items.unshift({ ...result.result.data.items[0],
        lesson_id: 'prior', status: 'revoked', title: 'Private prior title' });
      return result;
    });
    renderApp('/projects/demo?tab=knowledge&knowledge=lessons');
    const list = await screen.findByTestId('lessons-page-list');
    expect(list.textContent).toContain('Check the due date');
    expect(list.contains(screen.getByText(i18n.t('plan.detail.lessonsWithdrawnTitle')))).toBe(false);
    expect(document.body.textContent).not.toContain('Private prior title');
  });

  it('does not reveal withdrawn details through search', async () => {
    setupResources(() => {
      const result = lessonPage('Private withdrawn heading');
      result.result.data.items[0].status = 'revoked';
      return result;
    });
    renderApp('/projects/demo?tab=knowledge&knowledge=lessons');
    await screen.findByText(i18n.t('plan.detail.lessonsWithdrawnTitle'));
    expect(screen.queryByText('Private withdrawn heading')).toBeNull();
    await userEvent.type(screen.getByRole('searchbox', { name: i18n.t('projectResources.search') }), 'withdrawn{Enter}');
    await screen.findByText(i18n.t('projectResources.noLessons'));
    expect(screen.queryByText(i18n.t('plan.detail.lessonsWithdrawnTitle'))).toBeNull();
  });

  it('clears withdrawn content after an object denial while keeping authorized results', async () => {
    let denied = false;
    const calls = setupResources((_project, workId) => {
      if (workId === '0' && denied) return { ok: false, error: { code: 'Forbidden', message: 'hidden diagnostic' } };
      return lessonPage(workId === '0' ? 'Private record' : 'Public record', workId);
    }, 2);
    const { queryClient } = renderApp('/lessons?scope=demo');
    await screen.findByText('Private record');
    denied = true;
    await act(async () => { await queryClient.refetchQueries({ queryKey: ['team', 'lessons.list', 'demo', '0'] }); });
    await screen.findByText(i18n.t('projectResources.denied'));
    expect(screen.queryByText('Private record')).toBeNull();
    expect(screen.getByText('Public record')).toBeTruthy();
    expect(document.body.textContent).not.toContain('hidden diagnostic');
    expect(queryClient.getQueriesData({ queryKey: ['team', 'lessons.list', 'demo', '0'] }).some(([, data]) => data)).toBe(false);
    expect(calls.filter(({ query }) => query.op === 'lessons.list')).toHaveLength(3);
  });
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

    renderApp('/lessons?scope=demo&item=L-002');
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

    renderApp('/lessons?scope=demo');
    expect(await screen.findByText('先核对上次结果再重试')).toBeTruthy();
    expect(requestedWorkIds).toEqual(['W-1']);
    expect(findForbiddenVisibleText(defaultVisibleText(screen.getByTestId('lessons-list-section')))).toEqual([]);
  });

  it.each(['zh-CN', 'en-US'] as const)(
    'surfaces recheck suspension badges, separated adoption/display/outcome metrics, and authorized withdrawal reasons in %s',
    async (language) => {
      await act(async () => { await i18n.changeLanguage(language); });
      setupResources(() => ({
        ok: true,
        result: {
          data: {
            items: [
              {
                lesson_id: 'L-METRIC',
                stage: 'project',
                status: 'active',
                title: 'Verify idempotency key before retrying payment writes',
                applicable_when: 'Write request times out',
                not_applicable_when: 'Read-only queries',
                recheck_required: true,
                recheck_reason: 'Retry middleware contract changed',
                adopted_count: 4,
                adjusted_count: 1,
                display_count: 18,
                not_applicable_count: 2,
                outcomes: { verified: 3, passed: 4, failed: 1 },
                source_title: 'Checkout retry cleanup',
              },
              {
                lesson_id: 'L-REVOKED',
                stage: 'project',
                status: 'revoked',
                title: 'Secret withdrawn body never shown',
                revocation_reason: 'Superseded by automated retry guard',
                affected_work_titles: ['Order payment flow', 'Refund worker'],
                affected_work_count: 2,
              },
            ],
            next_cursor: null,
            truncated: false,
          },
        },
        freshness: FRESHNESS,
      }));

      const { container } = renderApp('/projects/demo?tab=knowledge&knowledge=lessons');
      const list = await screen.findByTestId('lessons-page-list');
      expect(screen.getByTestId('lesson-recheck-badge').textContent).toContain(
        language === 'zh-CN' ? '已暂停 · 需重新核对' : 'Suspended · recheck required',
      );
      expect(screen.getByTestId('lesson-recheck-reason').textContent).toContain('Retry middleware contract changed');
      const metrics = screen.getByTestId('lesson-metrics');
      // Adoption, adjustment, display, and verification counts remain strictly separate.
      expect(metrics.textContent).toContain(language === 'zh-CN' ? '已采纳 4 次' : 'Adopted 4');
      expect(metrics.textContent).toContain(language === 'zh-CN' ? '调整后采纳 1 次' : 'Adjusted 1');
      expect(metrics.textContent).toContain(language === 'zh-CN' ? '展示 18 次' : 'Shown 18');
      expect(metrics.textContent).toContain(language === 'zh-CN' ? '核验通过 3 次' : 'Verified 3');
      expect(metrics.textContent).toContain(language === 'zh-CN' ? '未通过 1 次' : 'Failed 1');

      // Authorized withdrawal reason and affected work titles appear outside active list while body stays hidden.
      const withdrawnDetails = screen.getByTestId('lessons-withdrawn-details');
      expect(list.contains(withdrawnDetails)).toBe(false);
      expect(withdrawnDetails.textContent).toContain('Superseded by automated retry guard');
      expect(withdrawnDetails.textContent).toContain('Order payment flow');
      expect(withdrawnDetails.textContent).toContain('Refund worker');
      expect(container.textContent).not.toContain('Secret withdrawn body never shown');
      // Results cross-link is present on the Lessons tab.
      expect(screen.getByTestId('knowledge-lessons-results-link').getAttribute('href')).toBe('/projects/demo?tab=acceptance');
      expect(findForbiddenVisibleText(defaultVisibleText(container))).toEqual([]);
    },
  );
});
