import { createHash, webcrypto } from 'node:crypto';
import { QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from './i18n';
import { defaultVisibleText, findForbiddenVisibleText } from './lib/human-language-guard';
import { createAppQueryClient } from './lib/queries';
import { RevocationProvider } from './lib/revocation';
import { ProjectKnowledge } from './pages/ProjectKnowledge';
import type { ProjectDocument } from './lib/types';
import { PROJECT_DOCUMENT_STATUSES } from './core/observation/types';

const TEXT = '# Delivery guide\n\nCheck the outcome before sharing it.';
const DIGEST = createHash('sha256').update(TEXT).digest('hex');
const AT = 1793534400000;

function document(position = 1, overrides: Partial<ProjectDocument> = {}): ProjectDocument {
  return { document_position: position, path: 'docs/delivery-guide.md', name: 'Delivery guide',
    summary: 'Check the outcome before sharing it.', summary_kind: 'source_excerpt',
    sha256: DIGEST, byte_length: Buffer.byteLength(TEXT), source_kind: 'registered_source',
    readable: true, status: 'available', reason: null, ...overrides };
}

function catalog(items = [document()], total = items.length, nextCursor: string | null = null) {
  return { ok: true, result: { data: { work_id: null, items, total, next_cursor: nextCursor,
    truncated: nextCursor !== null, read_only: true, execution_authorized: false,
    scope: 'authorized_workstreams', content_read_limit_bytes: 262144,
    as_of: { at_unix_ms: AT, project_revision: '12', source_snapshot_id: 'private-snapshot' } } } };
}

function setup(respond: (query: Record<string, unknown>) => unknown = () => catalog(),
  discovery: () => unknown = () => ({ ok: true, result: { queries: ['documents.list'] } })) {
  const calls: Array<Record<string, unknown>> = [];
  vi.stubGlobal('crypto', webcrypto);
  vi.stubGlobal('fetch', vi.fn(async (_url, init) => {
    const query = JSON.parse(init.body).query;
    calls.push(query);
    const payload = await (query.op === 'capabilities'
      ? discovery()
      : respond(query));
    return new Response(JSON.stringify(payload), { status: 200, headers: { 'content-type': 'application/json' } });
  }));
  const client = createAppQueryClient();
  client.setDefaultOptions({ queries: { retry: false } });
  render(<QueryClientProvider client={client}><RevocationProvider><MemoryRouter>
    <ProjectKnowledge project="portal" />
  </MemoryRouter></RevocationProvider></QueryClientProvider>);
  return { calls, client };
}

afterEach(() => vi.unstubAllGlobals());

describe('project document library', () => {
  it('reports document read failures and retries without issuing work reads', async () => {
    await i18n.changeLanguage('en-US');
    let failed = true;
    const { calls } = setup(() => failed
      ? { ok: false, error: { code: 'InternalError', message: 'private-discovery-error' } }
      : catalog());
    await screen.findByText(i18n.t('knowledge.libraryFailed'));
    expect(calls.length).toBeGreaterThan(0);
    expect(calls.every((query) => query.op === 'documents.list')).toBe(true);
    expect(globalThis.document.body.textContent).not.toContain('private-discovery-error');
    failed = false;
    await userEvent.click(screen.getByRole('button', { name: i18n.t('knowledge.refreshLibrary') }));
    await screen.findByRole('button', { name: /Delivery guide/ });
    expect(calls.some((query) => query.op === 'work.snapshot')).toBe(false);
  });
  it.each(['zh-CN', 'en-US'])('discovers the project without per-work reads and keeps technical metadata off the %s interface', async (language) => {
    await i18n.changeLanguage(language);
    const { calls } = setup();
    const page = await screen.findByTestId('project-document-library');
    await screen.findByRole('button', { name: /Delivery guide/ });
    expect(calls.map((query) => query.op)).toEqual(['documents.list']);
    expect(calls.some((query) => 'work_id' in query)).toBe(false);
    const visible = defaultVisibleText(page);
    expect(visible).not.toContain(i18n.t('knowledge.registeredDocument'));
    expect(visible).not.toContain(i18n.t('knowledge.documentStatus.available'));
    expect(screen.getByRole('heading', { name: 'Delivery guide' })).toBeTruthy();
    expect(findForbiddenVisibleText(visible)).toEqual([]);
    for (const value of [DIGEST, 'docs/delivery-guide.md', 'private-snapshot', 'source_excerpt', 'registered_source']) {
      expect(visible).not.toContain(value);
      expect(page.innerHTML).not.toContain(`title="${value}"`);
    }
    expect(screen.queryByTestId('library-document-text')).toBeNull();
  });

  it('reads authorized documents without a project-wide capability query', async () => {
    await i18n.changeLanguage('en-US');
    const { calls } = setup(() => catalog(), () => ({ ok: false, error: { code: 'Forbidden', message: 'Task scope only' } }));
    await screen.findByRole('button', { name: /Delivery guide/ });
    expect(calls.map((query) => query.op)).toEqual(['documents.list']);
    expect(screen.queryByTestId('state-forbidden')).toBeNull();
  });

  it('reads the chosen document on request and verifies content before displaying it', async () => {
    await i18n.changeLanguage('en-US');
    const { calls } = setup((query) => query.op === 'source.content'
      ? { ok: true, result: { data: { text: TEXT, sha256: DIGEST, byte_length: Buffer.byteLength(TEXT) } } }
      : catalog());
    await userEvent.click(await screen.findByRole('button', { name: 'Read the full text' }));
    const rendered = (await screen.findByTestId('library-document-text')).textContent ?? '';
    expect(rendered).toContain('Delivery guide');
    expect(rendered).toContain('Check the outcome before sharing it.');
    expect(screen.getByText('Content unchanged')).not.toBeNull();
    expect(calls.filter((query) => query.op === 'source.content')).toEqual([
      { protocol_version: 1, op: 'source.content', source_path: 'docs/delivery-guide.md', expected_sha256: DIGEST, max_context_bytes: 262144 },
    ]);
  });

  it('groups plain-text bullets and leaves their content unchanged', async () => {
    const text = 'Scope\n\n• Confirm dates\n\n• Check prices';
    const sha256 = createHash('sha256').update(text).digest('hex');
    setup((query) => query.op === 'source.content'
      ? { ok: true, result: { data: { text } } }
      : catalog([document(1, { sha256, byte_length: Buffer.byteLength(text) })]));
    await userEvent.click(await screen.findByRole('button', { name: i18n.t('knowledge.readFull') }));
    const body = await screen.findByTestId('library-document-text');
    expect(body.querySelectorAll('ul')).toHaveLength(1);
    expect(Array.from(body.querySelectorAll('li'), (item) => item.textContent)).toEqual(['Confirm dates', 'Check prices']);
  });

  it('carries the authorized task selector into the controlled document read', async () => {
    await i18n.changeLanguage('en-US');
    const selected = catalog([document(1, { content_work_id: 'task-read-one' })]);
    selected.result.data.scope = 'authorized_works';
    const { calls } = setup((query) => query.op === 'source.content'
      ? { ok: true, result: { data: { text: TEXT, sha256: DIGEST, byte_length: Buffer.byteLength(TEXT) } } }
      : selected);
    await userEvent.click(await screen.findByRole('button', { name: 'Read the full text' }));
    await screen.findByTestId('library-document-text');
    expect(calls.filter((query) => query.op === 'source.content')).toEqual([
      { protocol_version: 1, op: 'source.content', work_id: 'task-read-one', source_path: 'docs/delivery-guide.md', expected_sha256: DIGEST, max_context_bytes: 262144 },
    ]);
    expect(defaultVisibleText(globalThis.document.body)).not.toContain('task-read-one');
  });

  it.each(['zh-CN', 'en-US'])('keeps raw source headings and excerpts behind the explicit content read in %s', async (language) => {
    await i18n.changeLanguage(language);
    setup(() => catalog([document(1, { name: '/var/lib/awr-beta/sources/private/customer-plan',
      summary: 'status=claimed reason=Forbidden source=/var/lib/awr-beta/sources/private/customer-plan actor=client-obs-657' })]));
    const page = await screen.findByTestId('project-document-library');
    const button = await screen.findByRole('button', { name: /delivery guide/i });
    for (const value of ['/var/lib', 'claimed', 'Forbidden', 'client-obs-657']) {
      expect(defaultVisibleText(page)).not.toContain(value);
      expect(button.getAttribute('title') ?? '').not.toContain(value);
      expect(button.textContent).not.toContain(value);
    }
  });

  it.each(['zh-CN', 'en-US'])('uses numbered labels for diagnostic headings and opaque filenames in %s', async (language) => {
    await i18n.changeLanguage(language);
    setup(() => catalog([document(1, { name: 'status claimed actor clientobs657',
      path: 'docs/clientobs657.md', summary: 'reason Forbidden actor clientobs657' })]));
    const page = await screen.findByTestId('project-document-library');
    await screen.findByRole('button', { name: new RegExp(language === 'zh-CN' ? '文档 1' : 'Document 1') });
    for (const value of ['claimed', 'clientobs657', 'Forbidden', 'status', 'actor']) expect(defaultVisibleText(page)).not.toContain(value);
  });

  it.each(PROJECT_DOCUMENT_STATUSES.flatMap((status) => ['zh-CN', 'en-US'].map((language) => ({ status, language }))))(
    'keeps the declared document state $status out of automatic titles in $language', async ({ status, language }) => {
      await i18n.changeLanguage(language);
      const headings = [`${status}.`, `status ${status}, actor member`, `status (${status}) actor member`, null];
      setup(() => catalog(headings.map((name, index) => document(index + 1, {
        name, path: `docs/${status}${index % 2 ? '_' : '-'}.md`,
      }))));
      const page = await screen.findByTestId('project-document-library');
      for (let index = 1; index <= headings.length; index += 1) {
        await screen.findByRole('button', { name: new RegExp(language === 'zh-CN' ? `文档 ${index}` : `Document ${index}`) });
      }
      expect(defaultVisibleText(page)).not.toContain(status);
      expect(defaultVisibleText(page)).not.toContain('actor member');
    },
  );

  it.each([65537, 262144])('opens an advertised %i-byte document using the supported whole-document budget', async (size) => {
    await i18n.changeLanguage('en-US');
    const text = 'x'.repeat(size);
    const digest = createHash('sha256').update(text).digest('hex');
    setup((query) => query.op === 'source.content'
      ? Number(query.max_context_bytes ?? 65536) >= size
        ? { ok: true, result: { data: { text, sha256: digest, byte_length: size } } }
        : { ok: false, error: { code: 'ContextIncomplete', message: 'Read budget exceeded' } }
      : catalog([document(1, { sha256: digest, byte_length: size })]));
    await userEvent.click(await screen.findByRole('button', { name: 'Read the full text' }));
    expect((await screen.findByTestId('library-document-text')).textContent).toHaveLength(size);
  });

  it('reads a valid maximum-length Unicode metadata page within its declared response budget', async () => {
    await i18n.changeLanguage('en-US');
    const items = Array.from({ length: 20 }, (_, i) => document(i + 1, {
      name: '🌍'.repeat(256), summary: '🌍'.repeat(512), path: `docs/${'p'.repeat(490)}-${i}.md`,
    }));
    const response = catalog(items);
    const size = Buffer.byteLength(JSON.stringify(response));
    expect(size).toBeGreaterThan(65536);
    setup((query) => Number(query.max_context_bytes ?? 65536) >= size
      ? response : { ok: false, error: { code: 'ResponseTooLarge', message: 'Page budget exceeded' } });
    await screen.findByText('20 project documents');
    expect(screen.queryByText(i18n.t('knowledge.libraryFailed'))).toBeNull();
  });

  it.each(['permission narrowing', 'source change'])('discards the expired page and cached content after %s', async () => {
    await i18n.changeLanguage('en-US');
    let changed = false;
    let finishRefresh: (value: ReturnType<typeof catalog>) => void = () => {};
    const refreshing = new Promise<ReturnType<typeof catalog>>((resolve) => { finishRefresh = resolve; });
    const { client, calls } = setup((query) => {
      if (query.op === 'source.content') return { ok: true, result: { data: { text: TEXT } } };
      if (changed && query.cursor) return { ok: false, error: { code: 'CursorExpired', message: 'private-scope-change' } };
      if (changed) return refreshing;
      if (query.cursor) return catalog([document(21, { name: 'Previously visible private guide' })], 21);
      return catalog(Array.from({ length: 20 }, (_, i) => document(i + 1, { name: `Previous project guide ${i + 1}` })), 21, 'page-two');
    });
    await userEvent.click(await screen.findByRole('button', { name: 'Next' }));
    await screen.findByRole('button', { name: /Previously visible private guide/ });
    await userEvent.click(screen.getByRole('button', { name: 'Read the full text' }));
    await screen.findByTestId('library-document-text');
    changed = true;
    await act(async () => { await client.refetchQueries({ queryKey: ['team', 'documents.list', 'portal', '', 'page-two'] }); });
    await waitFor(() => expect(globalThis.document.body.textContent).not.toContain('Previously visible private guide'));
    expect(globalThis.document.body.textContent).not.toContain('Previous project guide');
    expect(screen.queryByTestId('library-document-text')).toBeNull();
    expect(client.getQueriesData({ queryKey: ['team', 'source.content', 'portal'] })).toEqual([]);
    expect(calls.filter((query) => changed && query.cursor).length).toBe(2);
    await act(async () => { finishRefresh(catalog([document(1, { name: 'Current public guide' })])); });
    await screen.findByRole('button', { name: /Current public guide/ });
  });

  it('keeps changed text off the page and describes the failure in product language', async () => {
    await i18n.changeLanguage('en-US');
    setup((query) => query.op === 'source.content'
      ? { ok: true, result: { data: { text: 'Unverified private replacement' } } } : catalog());
    await userEvent.click(await screen.findByRole('button', { name: 'Read the full text' }));
    await screen.findByText('Content does not match; do not rely on it');
    expect(screen.queryByTestId('library-document-text')).toBeNull();
    expect(globalThis.document.body.textContent).not.toContain('Unverified private replacement');
  });

  it('keeps a selected version across reordering and does not substitute a replacement at the same position', async () => {
    await i18n.changeLanguage('en-US');
    const other = { name: 'Store policy', path: 'docs/store-policy.md' };
    let items = [document(1), document(2, other)];
    const { client } = setup(() => catalog(items));
    await userEvent.click(await screen.findByRole('button', { name: /Store policy/ }));
    items = [document(1, other), document(2)];
    await act(async () => { await client.refetchQueries({ queryKey: ['team', 'documents.list'] }); });
    await waitFor(() => expect(screen.getByRole('button', { name: /Store policy/ }).getAttribute('aria-pressed')).toBe('true'));
    expect(screen.getByTestId('library-open-document-detail').getAttribute('href')).toContain('store-policy');
    items = [document(1, { ...other, sha256: 'f'.repeat(64) }), document(2)];
    await act(async () => { await client.refetchQueries({ queryKey: ['team', 'documents.list'] }); });
    await screen.findByText(i18n.t('projectResources.documentChanged'));
    expect(screen.queryByTestId('library-open-document-detail')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Read the full text' })).toBeNull();
  });

  it('offers the next document page when an empty page still has a cursor', async () => {
    await i18n.changeLanguage('en-US');
    setup((query) => query.cursor ? catalog() : catalog([], 1, 'later'));
    await userEvent.click(await screen.findByRole('button', { name: 'Next' }));
    await screen.findByRole('button', { name: /Delivery guide/ });
    expect(screen.queryByTestId('state-empty')).toBeNull();
  });

  it('searches across the project and returns to the first page when the search changes', async () => {
    await i18n.changeLanguage('en-US');
    const { calls } = setup((query) => {
      if (query.search) return catalog([document(1, { name: 'Release guide' })]);
      return query.cursor ? catalog([document(21, { name: 'Support guide' })], 21)
        : catalog(Array.from({ length: 20 }, (_, i) => document(i + 1, { name: `Delivery guide ${i + 1}` })), 21, 'private-next-page');
    });
    await userEvent.click(await screen.findByRole('button', { name: 'Next' }));
    await screen.findByRole('button', { name: /Support guide/ });
    expect(calls.at(-1)?.cursor).toBe('private-next-page');
    expect(screen.queryByRole('button', { name: 'Refresh documents' })).toBeNull();
    const search = screen.getByRole('searchbox', { name: 'Search documents and lessons' });
    await userEvent.type(search, 'Release{Enter}');
    await screen.findByRole('button', { name: /Release guide/ });
    expect(calls.at(-1)?.search).toBe('Release');
    expect(calls.at(-1)).not.toHaveProperty('cursor');
  });

  it.each(['zh-CN', 'en-US'].flatMap((language) =>
    (['missing', 'restricted', 'changed', 'unverified', 'too_large'] as const).map((status) => ({ language, status })),
  ))('explains $status documents in $language without offering a body read', async ({ language, status }) => {
    await i18n.changeLanguage(language);
    const unavailable = status === 'too_large'
      ? { byte_length: 262145 }
      : { name: null, summary: null, path: status === 'restricted' ? null : 'docs/guide.md', sha256: null, byte_length: null };
    const { calls } = setup(() => catalog([document(1, { ...unavailable,
      readable: false, status, reason: 'internal-reason' })]));
    const page = await screen.findByTestId('project-document-library');
    await screen.findAllByText(i18n.t(`knowledge.documentStatus.${status}`));
    expect(screen.queryByRole('button', { name: i18n.t('knowledge.readFull') })).toBeNull();
    expect(page.textContent).not.toContain('internal-reason');
    expect(findForbiddenVisibleText(defaultVisibleText(page))).toEqual([]);
    expect(calls.some((query) => query.op === 'source.content')).toBe(false);
  });

  it.each(['zh-CN', 'en-US'])('distinguishes empty, failed and recovered catalog reads in %s', async (language) => {
    await i18n.changeLanguage(language);
    let failed = false;
    const { client } = setup(() => failed
      ? { ok: false, error: { code: 'InternalError', message: 'private-query-diagnostics' } }
      : catalog([]));
    await screen.findByTestId('state-empty');
    failed = true;
    await act(async () => { await client.refetchQueries({ queryKey: ['team', 'documents.list'] }); });
    await screen.findByText(i18n.t('knowledge.libraryFailed'));
    expect(globalThis.document.body.textContent).not.toContain('private-query-diagnostics');
    failed = false;
    await userEvent.click(screen.getByRole('button', { name: i18n.t('knowledge.refreshLibrary') }));
    await waitFor(() => expect(screen.queryByText(i18n.t('knowledge.libraryFailed'))).toBeNull());
    expect(screen.getByTestId('state-empty')).not.toBeNull();
  });

  it('clears the catalog and opened body when access is revoked', async () => {
    await i18n.changeLanguage('en-US');
    let forbidden = false;
    const { client } = setup((query) => forbidden
      ? { ok: false, error: { code: 'Forbidden', message: 'Internal access decision' } }
      : query.op === 'source.content' ? { ok: true, result: { data: { text: TEXT } } } : catalog());
    await userEvent.click(await screen.findByRole('button', { name: 'Read the full text' }));
    await screen.findByTestId('library-document-text');
    forbidden = true;
    await act(async () => { await client.refetchQueries({ queryKey: ['team', 'documents.list'] }); });
    await screen.findByTestId('state-forbidden');
    expect(screen.queryByTestId('library-document-text')).toBeNull();
    expect(globalThis.document.body.textContent).not.toContain('Delivery guide');
    expect(globalThis.document.body.textContent).not.toContain('Internal access decision');
  });
});
