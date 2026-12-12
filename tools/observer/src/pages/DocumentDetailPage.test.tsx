import { createHash, webcrypto } from 'node:crypto';
import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe, toHaveNoViolations } from 'jest-axe';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { findHumanLanguageViolations } from '../lib/human-language-guard';
import { revokeObservationReads } from '../lib/queries';
import type { ProjectDocument } from '../lib/types';
import { DEMO_PROJECTS, mockViewport, renderApp } from '../test-utils';
import { documentDetailPath } from './DocumentDetailPage';

expect.extend(toHaveNoViolations);

const NOW_MS = 1795417648960;
const DOC_TEXT = '# 订单协作平台目标\n\n订单从查询到提交在一个页面完成。\n\n- 查询订单不离开当前页\n- 提交失败保留表单内容';
const DOC_SHA = createHash('sha256').update(DOC_TEXT, 'utf8').digest('hex');
const DOC_BYTES = Buffer.byteLength(DOC_TEXT, 'utf8');

function json(payload: unknown, status = 200) {
  return new Response(JSON.stringify(payload), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

const FRESHNESS = {
  report_received: { status: 'not_measured' },
  authoritative: { status: 'measured', at_unix_ms: NOW_MS },
  page_read: { status: 'measured', at_unix_ms: NOW_MS },
};

function makeDoc(overrides: Partial<ProjectDocument> = {}): ProjectDocument {
  return {
    document_position: 1,
    path: 'docs/alpha.md',
    name: '订单协作平台的目标',
    summary: '目标与成功标准',
    summary_kind: 'source_excerpt',
    sha256: DOC_SHA,
    byte_length: DOC_BYTES,
    source_kind: 'registered_source',
    readable: true,
    status: 'available',
    reason: null,
    ...overrides,
  };
}

function makeDocumentsList(items: ProjectDocument[] = [makeDoc()], truncated = false) {
  return {
    ok: true,
    result: {
      protocol_version: 1,
      data: {
        work_id: null,
        items,
        total: items.length,
        next_cursor: truncated ? 'cursor-2' : null,
        truncated,
        read_only: true,
        execution_authorized: false,
        scope: 'authorized_workstreams',
        content_read_limit_bytes: 262144,
        as_of: {
          at_unix_ms: NOW_MS,
          project_revision: '5',
          source_snapshot_id: '01M83KPBQDF72XYXVVPW3A13XF',
        },
      },
    },
    freshness: FRESHNESS,
  };
}

const LIVE_HISTORY_RESPONSE = {
  ok: true,
  result: {
    protocol_version: 1,
    project_revision: '5',
    project_status: 'active',
    scope_id: 'main',
    selection_basis: 'project',
    source_snapshot_id: '01M83KPBQDF72XYXVVPW3A13XF',
    data: {
      path: 'docs/alpha.md',
      work_id: null,
      items: [
        {
          source_snapshot_id: '01M83KPBQDF72XYXVVPW3A13XF',
          recorded_at_unix_ms: 1795417648896,
          digest_prefix: '74e74c1518fb',
          submitted_by: null,
        },
        {
          source_snapshot_id: '01M83KPBMM3Y20H5BTHR5VP7P1',
          recorded_at_unix_ms: 1795417648821,
          digest_prefix: '9f86c5231c06',
          submitted_by: {
            person_id: 'agent',
            display_name: 'Lin Yue',
          },
        },
      ],
      total: 2,
      limit: 20,
      truncated: false,
      order: 'newest_first',
      source_kind: 'registered_source_snapshots',
      attribution_basis: 'snapshot_submitter',
      read_only: true,
      execution_authorized: false,
      as_of: {
        at_unix_ms: NOW_MS,
        project_revision: '5',
        source_snapshot_id: '01M83KPBQDF72XYXVVPW3A13XF',
      },
    },
  },
  freshness: FRESHNESS,
};

interface DocumentMockOptions {
  resourcePage?: (query: Record<string, unknown>) => Response | undefined;
  documentsList?: Response | (() => Response);
  documentHistory?: Response | (() => Response);
  sourceContent?: Response | (() => Response);
  projects?: Response | (() => Response);
}

function resolveMock(opt: Response | (() => Response) | undefined, fallback: () => Response): Response {
  if (!opt) return fallback();
  return typeof opt === 'function' ? opt() : opt;
}

function setupDocumentMock(options: DocumentMockOptions = {}) {
  vi.stubGlobal('crypto', webcrypto);
  const calls: Array<{ op?: string; query?: Record<string, unknown> }> = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes('/api/team/shell')) return json({ ok: true, source: 'demo', perspective: null });
    if (url.includes('/api/team/projects')) {
      return resolveMock(options.projects, () => json(DEMO_PROJECTS));
    }
    if (url.includes('/api/team/read')) {
      const parsed = init?.body ? (JSON.parse(String(init.body)) as { query?: Record<string, unknown> }) : {};
      const query = parsed.query ?? {};
      calls.push({ op: typeof query.op === 'string' ? query.op : undefined, query });
      const resource = options.resourcePage?.(query);
      if (resource) return resource;
      if (query.op === 'documents.list') {
        return resolveMock(options.documentsList, () => json(makeDocumentsList()));
      }
      if (query.op === 'document.history') {
        return resolveMock(options.documentHistory, () => json(LIVE_HISTORY_RESPONSE));
      }
      if (query.op === 'source.content') {
        return resolveMock(options.sourceContent, () => json({
          ok: true,
          result: {
            protocol_version: 1,
            data: {
              path: 'docs/alpha.md',
              sha256: DOC_SHA,
              byte_length: DOC_BYTES,
              text: DOC_TEXT,
            },
          },
          freshness: FRESHNESS,
        }));
      }
    }
    return json({ ok: false, error: { code: 'NoRoute', message: 'Not stubbed' } });
  });
  vi.stubGlobal('fetch', fetchMock);
  return { fetchMock, calls };
}

afterEach(async () => {
  vi.unstubAllGlobals();
  await act(async () => {
    await i18n.changeLanguage('zh-CN');
  });
});

describe('DocumentDetailPage', () => {
  it('renders single-column document reader, quiet verified stamp, on-demand read-only history drawer, and back link with zero axe/language violations', async () => {
    setupDocumentMock();
    const user = userEvent.setup();
    const { container, router } = renderApp('/documents/docs%2Falpha.md?scope=demo');

    const page = await screen.findByTestId('page-document');
    await waitFor(() => expect(page.textContent).toContain('订单协作平台的目标'));
    const seal = await screen.findByTestId('document-integrity-verified');
    expect(seal.getAttribute('aria-label')).toBe('内容未被改动');
    const viewer = await screen.findByTestId('document-content-viewer');
    expect(viewer.textContent).toContain('查询订单不离开当前页');
    const byline = screen.getByTestId('document-byline');
    expect(byline.textContent).not.toMatch(/docs|alpha/);
    expect(viewer.closest('article')?.contains(byline)).toBe(true);

    // Zero right-hand metadata dump, zero "(只读)" theater, zero manual refresh, zero healthy footer.
    expect(page.textContent).not.toContain('资料信息与完整性');
    expect(page.textContent).not.toContain('已登记项目资料');
    expect(page.textContent).not.toContain('资料正文（只读）');
    expect(screen.queryByRole('button', { name: '刷新' })).toBeNull();
    expect(screen.queryByTestId('document-coverage-footer')).toBeNull();

    // Open on-demand history drawer and confirm read-only timeline without fake clickable buttons or ULID/sha256 leaks.
    const historyBtn = await screen.findByTestId('document-history-toggle');
    expect(historyBtn.textContent).toContain('历史记录 (2)');
    await user.click(historyBtn);
    const secondEntry = await screen.findByTestId('document-history-entry-1');
    expect(secondEntry.tagName).toBe('SPAN');
    expect(document.body.textContent).toContain('提交人：Lin Yue');

    expect(document.body.textContent).not.toContain(DOC_SHA);
    expect(document.body.textContent).not.toContain('01M83KPBQDF72XYXVVPW3A13XF');
    expect(page.textContent).not.toContain('docs/alpha.md');
    expect(findHumanLanguageViolations(page)).toEqual([]);

    const axeResults = await axe(container, { rules: { 'color-contrast': { enabled: false } } });
    expect(axeResults).toHaveNoViolations();

    await user.keyboard('{Escape}');
    await user.click(screen.getByRole('button', { name: /返回项目资料/ }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/projects/demo');
      expect(router.state.location.search).toBe('?tab=knowledge');
    });
  });

  it('builds extension-free document URLs and resolves /documents/by-path?path=... cleanly on direct load', async () => {
    expect(documentDetailPath('P-001', { path: 'docs/P-001/DOC-001.md', document_position: 1 }))
      .toBe('/documents/DOC-001?scope=P-001&path=docs%2FP-001%2FDOC-001.md');
    expect(documentDetailPath('demo', { path: 'docs/v1.2.spec.md', document_position: 3 }))
      .toBe('/documents/3?scope=demo&path=docs%2Fv1.2.spec.md');
    expect(documentDetailPath('demo', { path: 'docs/v1.2.spec.md' }))
      .toBe('/documents/by-path?scope=demo&path=docs%2Fv1.2.spec.md');

    setupDocumentMock();
    renderApp('/documents/by-path?scope=demo&path=docs%2Falpha.md');
    const page = await screen.findByTestId('page-document');
    await waitFor(() => expect(page.textContent).toContain('订单协作平台的目标'));
    expect(await screen.findByTestId('document-content-viewer')).toBeTruthy();
  });

  it('links cleanly from ProjectDocumentLibrary to DocumentDetailPage with an extension-free pathname', async () => {
    setupDocumentMock({
      documentsList: () => json(makeDocumentsList([makeDoc({ path: 'docs/P-001/DOC-001.md', document_position: 1 })])),
    });
    const user = userEvent.setup();
    const { router } = renderApp('/projects/demo?tab=knowledge');
    const openLink = await screen.findByTestId('library-open-document-detail');
    expect(openLink.getAttribute('href')).toBe('/documents/DOC-001?scope=demo&path=docs%2FP-001%2FDOC-001.md');
    await user.click(openLink);
    const page = await screen.findByTestId('page-document');
    await waitFor(() => expect(page.textContent).toContain('订单协作平台的目标'));
    expect(router.state.location.pathname).toBe('/documents/DOC-001');
  });

  it('returns to the original project search after opening a matching document', async () => {
    setupDocumentMock();
    const user = userEvent.setup();
    const { router } = renderApp('/projects/demo?tab=knowledge');
    const name = i18n.t('projectResources.search');
    await user.type(await screen.findByRole('searchbox', { name }), '订单{Enter}');
    await screen.findByRole('tab', { name: i18n.t('projectResources.results') });
    const locationKey = router.state.location.key;
    await user.click(await screen.findByTestId('library-open-document-detail'));
    await screen.findByTestId('document-content-viewer');
    await user.click(screen.getByRole('button', { name: /返回项目资料/ }));
    expect((await screen.findByRole<HTMLInputElement>('searchbox', { name })).value).toBe('订单');
    expect(router.state.location.key).toBe(locationKey);
  });

  it('restores both result pages and the exact selected document after returning from its detail', async () => {
    const { calls } = setupDocumentMock({
      resourcePage(query) {
        if (query.op === 'lessons.list') return json({ ok: true, result: { data: {
          items: [{ lesson_id: 'example', stage: 'project', state: 'active',
            title: query.cursor ? '订单改期经验' : '订单交付经验' }],
          next_cursor: query.cursor ? null : 'lesson-page-two', truncated: !query.cursor,
        } } });
        if (query.op === 'documents.list' && query.search === '订单') return json(query.cursor
          ? makeDocumentsList([makeDoc({ name: '订单交付', path: 'docs/other.md', document_position: 21 }),
            makeDoc({ document_position: 22 })])
          : makeDocumentsList([makeDoc({ name: '订单延期', path: 'docs/deferred.md' })], true));
      },
    });
    const { router } = renderApp('/projects/demo?tab=knowledge');
    const user = userEvent.setup();
    const search = await screen.findByRole('searchbox', { name: i18n.t('projectResources.search') });
    await user.type(search, '订单{Enter}');
    await user.click(await screen.findByRole('button', { name: i18n.t('knowledge.nextDocuments') }));
    await user.click(await screen.findByRole('button', { name: /订单协作平台的目标/ }));
    await user.click(await screen.findByRole('button', { name: i18n.t('projectResources.next') }));
    await screen.findByText('订单改期经验');
    const listUrl = router.state.location.search;
    expect(decodeURIComponent(listUrl)).not.toMatch(/订单|cursor-2|lesson-page-two/);
    await user.click(screen.getByTestId('library-open-document-detail'));
    await screen.findByTestId('document-content-viewer');
    const beforeReturn = calls.length;
    await user.click(screen.getByRole('button', { name: /返回项目资料/ }));
    await screen.findByText('订单改期经验');
    const selected = await screen.findByRole('button', { name: /订单协作平台的目标/ });
    expect(selected.getAttribute('aria-pressed')).toBe('true');
    expect(router.state.location.search).toBe(listUrl);
    expect(calls.slice(beforeReturn).map((call) => call.query?.cursor)).toEqual(expect.arrayContaining(['lesson-page-two', 'cursor-2']));
    expect(screen.queryByText('订单交付经验')).toBeNull();
    await user.click(screen.getByRole('button', { name: i18n.t('knowledge.previousDocuments') }));
    await screen.findByRole('button', { name: /订单延期/ });
    expect(screen.getByText('订单改期经验')).toBeTruthy();
  });

  it('waits for the project of an unscoped bookmark and retains the document path', async () => {
    const { calls } = setupDocumentMock();
    const { router } = renderApp('/documents/alpha?path=docs%2Falpha.md');
    const link = await screen.findByRole('link', { name: 'Docs stream' });
    expect(calls.some(({ op }) => op === 'documents.list')).toBe(false);
    await userEvent.click(link);
    await screen.findByTestId('document-content-viewer');
    expect(new URLSearchParams(router.state.location.search).get('scope')).toBe('docs');
    expect(new URLSearchParams(router.state.location.search).get('path')).toBe('docs/alpha.md');
  });

  it.each(['/documents/alpha?scope=demo', '/documents/alpha?scope=demo&path=alpha', '/documents/1?scope=demo'])(
    'does not replace an ambiguous or missing target with a similarly named document for %s', async (path) => {
      const { calls } = setupDocumentMock({
        documentsList: () => json(makeDocumentsList([makeDoc(), makeDoc({ document_position: 2, path: 'rules/alpha.md' })])),
      });
      renderApp(path);
      await screen.findByTestId('document-not-found');
      expect(calls.some(({ op }) => op === 'source.content' || op === 'document.history')).toBe(false);
    },
  );

  it('handles demo mode cleanly when document.history returns Unsupported and matches by stem', async () => {
    setupDocumentMock({
      documentsList: json(makeDocumentsList([makeDoc({ path: 'docs/P-001/DOC-001.md' })])),
      documentHistory: json({ ok: false, error: { code: 'Unsupported', message: 'Not supported in demo' } }),
    });
    renderApp('/documents/DOC-001?scope=demo');

    const page = await screen.findByTestId('page-document');
    await waitFor(() => expect(page.textContent).toContain('订单协作平台的目标'));
    expect(await screen.findByTestId('document-content-viewer')).toBeTruthy();
    // When document.history is unsupported, the history button stays quietly hidden instead of showing noise.
    expect(screen.queryByTestId('document-history-toggle')).toBeNull();
    expect(findHumanLanguageViolations(page)).toEqual([]);
  });

  it('omits content read and displays explicit notice when document is too_large or restricted', async () => {
    const { calls } = setupDocumentMock({
      documentsList: json(makeDocumentsList([
        makeDoc({
          readable: false,
          status: 'too_large',
          reason: 'content_exceeds_read_budget',
          byte_length: 300000,
        }),
      ])),
    });
    renderApp('/documents/docs%2Falpha.md?scope=demo');

    const unavailable = await screen.findByTestId('document-content-unavailable');
    expect(unavailable.textContent).toContain('256 KB');
    expect(calls.some((entry) => entry.op === 'source.content')).toBe(false);
    expect(findHumanLanguageViolations(screen.getByTestId('page-document'))).toEqual([]);
  });

  it('withholds tampered content when sha256 verification mismatches', async () => {
    setupDocumentMock({
      sourceContent: json({
        ok: true,
        result: {
          protocol_version: 1,
          data: {
            path: 'docs/alpha.md',
            sha256: DOC_SHA,
            byte_length: DOC_BYTES,
            text: 'Tampered unverified body that must never display',
          },
        },
        freshness: FRESHNESS,
      }),
    });
    renderApp('/documents/docs%2Falpha.md?scope=demo');

    const mismatch = await screen.findByTestId('document-content-mismatch');
    expect(mismatch.textContent).toContain('内容对不上');
    expect(screen.queryByTestId('document-content-viewer')).toBeNull();
    expect(screen.getByTestId('page-document').textContent).not.toContain('Tampered unverified body');
  });

  it('shows explicit forbidden or truncated notices on content read failures without hiding metadata', async () => {
    setupDocumentMock({
      sourceContent: json({ ok: false, error: { code: 'Forbidden', message: 'No body access' } }, 403),
    });
    renderApp('/documents/docs%2Falpha.md?scope=demo');

    const forbidden = await screen.findByTestId('document-content-forbidden');
    expect(forbidden.textContent).toContain('当前账号没有读取这份资料正文的权限');
    expect(screen.getByTestId('page-document').textContent).toContain('订单协作平台的目标');
  });

  it('shows explicit loading state while pending', async () => {
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(() => {})));
    renderApp('/documents/docs%2Falpha.md?scope=demo');
    expect(await screen.findByTestId('document-loading')).toBeTruthy();
  });

  it('shows honest not-found state without leaking raw route parameter', async () => {
    setupDocumentMock();
    renderApp('/documents/01JABCDEFGHJKMNPQRSTVWXYZ1?scope=demo');
    const notFound = await screen.findByTestId('document-not-found');
    expect(notFound.textContent).toContain('未找到该资料');
    expect(notFound.textContent).not.toContain('01JABCDEFGHJKMNPQRSTVWXYZ1');
    expect(findHumanLanguageViolations(screen.getByTestId('page-document'))).toEqual([]);
  });

  it('renders ObservationForbidden on 401/403 catalog reads and clears content on revocation', async () => {
    setupDocumentMock({
      documentsList: json({ ok: false, error: { code: 'Forbidden', message: 'Denied' } }, 403),
    });
    renderApp('/documents/docs%2Falpha.md?scope=demo');
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
  });

  it('clears rendered document content immediately after live session revocation', async () => {
    setupDocumentMock();
    const { queryClient } = renderApp('/documents/docs%2Falpha.md?scope=demo');
    await screen.findByTestId('document-content-viewer');
    act(() => revokeObservationReads(queryClient));
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    expect(screen.queryByTestId('document-content-viewer')).toBeNull();
  });

  it('evicts cached source.content, document.history, and documents.list entries on object-scoped 403 Forbidden without refetch looping', async () => {
    vi.stubGlobal('crypto', webcrypto);
    let deny = false;
    let catalogCalls = 0;
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes('/api/team/projects')) return json(DEMO_PROJECTS);
      if (url.includes('/api/team/read')) {
        const query = (JSON.parse(String(init?.body)) as { query?: Record<string, unknown> }).query ?? {};
        if (query.op === 'documents.list') {
          catalogCalls += 1;
          return deny
            ? json({ ok: false, error: { code: 'Forbidden', message: 'Access narrowed' } }, 403)
            : json(makeDocumentsList());
        }
        if (query.op === 'document.history') return json(LIVE_HISTORY_RESPONSE);
        if (query.op === 'source.content') {
          return json({
            ok: true,
            result: {
              protocol_version: 1,
              data: { path: 'docs/alpha.md', sha256: DOC_SHA, byte_length: DOC_BYTES, text: DOC_TEXT },
            },
            freshness: FRESHNESS,
          });
        }
      }
      return json({ ok: false, error: { code: 'NoRoute', message: 'Not stubbed' } });
    }));

    const { queryClient } = renderApp('/documents/docs%2Falpha.md?scope=demo');
    await screen.findByTestId('document-content-viewer');
    expect(queryClient.getQueriesData({ queryKey: ['team', 'source.content', 'demo'] }).length).toBeGreaterThan(0);

    deny = true;
    await act(async () => {
      await queryClient.invalidateQueries({ queryKey: ['team', 'documents.list', 'demo'] });
    });
    expect(await screen.findByTestId('state-forbidden')).toBeTruthy();
    await waitFor(() => {
      expect(queryClient.getQueriesData({ queryKey: ['team', 'source.content', 'demo'] })).toEqual([]);
      expect(queryClient.getQueriesData({ queryKey: ['team', 'document.history', 'demo'] })).toEqual([]);
      expect(queryClient.getQueriesData({ queryKey: ['team', 'documents.list', 'demo'] })).toEqual([]);
    });
    const callsAfterDeny = catalogCalls;
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 40)); });
    expect(catalogCalls).toBe(callsAfterDeny);
  });

  it('renders PartialFailure on transient history read failure and works cleanly in English on 375px mobile viewport', async () => {
    await act(async () => {
      await i18n.changeLanguage('en-US');
    });
    const viewport = mockViewport(375);
    try {
      setupDocumentMock({
        documentHistory: json({ ok: false, error: { code: 'ReadTimeout', message: 'History timed out' } }),
      });
      renderApp('/documents/docs%2Falpha.md?scope=demo');
      expect(await screen.findByTestId('state-partial')).toBeTruthy();
      expect(await screen.findByTestId('document-content-viewer')).toBeTruthy();
      const page = screen.getByTestId('page-document');
      expect(page.textContent).toContain('Back to Project Knowledge');
      expect(page.textContent).not.toContain('Availability & integrity');
      expect(findHumanLanguageViolations(page)).toEqual([]);
    } finally {
      viewport.restore();
    }
  });
});
