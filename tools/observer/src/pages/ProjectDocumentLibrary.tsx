import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, Button, Card, Col, List, Row, Space, Tag, Typography, theme } from 'antd';
import { useEffect, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useLocation, useSearchParams } from 'react-router';
import { ObservationEmpty, ObservationForbidden } from '../components/states';
import { documentDetailPath } from './DocumentDetailPage';
import { documentTitle, judgeContentRead, utf8ByteLength } from '../core/observation';
import { formatObservationValue } from '../i18n/craft';
import { ApiError, isAuthError } from '../lib/api';
import { formatUnixMs } from '../lib/format';
import { useProjectNavigation } from '../lib/project-navigation';
import { projectDocumentsQueryOptions, sourceContentQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { useTextDigest } from '../lib/text-digest';
import type { ProjectDocument } from '../lib/types';
import { craftSelectionStyle } from '../theme';

function StructuredDocumentBody({ content }: { content: string }) {
  const lines = content.split(/\r?\n/);
  const blocks: Array<{ kind: 'h1' | 'h2' | 'h3' | 'ul' | 'code' | 'p'; text: string; items?: string[] }> = [];
  let inCode = false;
  let codeLines: string[] = [];
  let listItems: string[] = [];
  const flushList = () => {
    if (listItems.length > 0) {
      blocks.push({ kind: 'ul', text: '', items: listItems });
      listItems = [];
    }
  };
  for (const raw of lines) {
    if (raw.trim().startsWith('```')) {
      flushList();
      if (inCode) {
        blocks.push({ kind: 'code', text: codeLines.join('\n') });
        codeLines = [];
        inCode = false;
      } else {
        inCode = true;
      }
      continue;
    }
    if (inCode) {
      codeLines.push(raw);
      continue;
    }
    const trimmed = raw.trim();
    if (!trimmed) {
      flushList();
      continue;
    }
    if (trimmed.startsWith('### ')) {
      flushList();
      blocks.push({ kind: 'h3', text: trimmed.slice(4) });
    } else if (trimmed.startsWith('## ')) {
      flushList();
      blocks.push({ kind: 'h2', text: trimmed.slice(3) });
    } else if (trimmed.startsWith('# ')) {
      flushList();
      blocks.push({ kind: 'h1', text: trimmed.slice(2) });
    } else if (/^[-*+]\s+/.test(trimmed)) {
      listItems.push(trimmed.replace(/^[-*+]\s+/, ''));
    } else {
      flushList();
      blocks.push({ kind: 'p', text: trimmed });
    }
  }
  flushList();
  if (codeLines.length > 0) blocks.push({ kind: 'code', text: codeLines.join('\n') });
  return (
    <div data-testid="library-document-text" style={{ display: 'flex', flexDirection: 'column', gap: 8, lineHeight: 1.65 }}>
      {blocks.map((block, idx) => {
        if (block.kind === 'h1') return <Typography.Title key={idx} level={4} style={{ margin: '8px 0 4px' }}>{block.text}</Typography.Title>;
        if (block.kind === 'h2') return <Typography.Title key={idx} level={5} style={{ margin: '8px 0 2px' }}>{block.text}</Typography.Title>;
        if (block.kind === 'h3') return <Typography.Text key={idx} strong style={{ marginTop: 4 }}>{block.text}</Typography.Text>;
        if (block.kind === 'code') return <pre key={idx} style={{ margin: 0, padding: '10px 12px', borderRadius: 8, background: 'var(--craft-color-raised)', overflowX: 'auto', fontSize: 12 }}>{block.text}</pre>;
        if (block.kind === 'ul') {
          return (
            <ul key={idx} style={{ margin: '2px 0', paddingLeft: 20 }}>
              {(block.items ?? []).map((item, i) => <li key={i}>{item}</li>)}
            </ul>
          );
        }
        return <Typography.Paragraph key={idx} style={{ marginBottom: 4 }}>{block.text}</Typography.Paragraph>;
      })}
    </div>
  );
}

/** Document bodies remain opt-in and reuse the existing authorized content read. */
function DocumentText({ project, document }: { project: string; document: ProjectDocument }) {
  const { t } = useTranslation();
  const { revoked } = useRevocation();
  const [requested, setRequested] = useState(false);
  const content = useQuery({
    ...sourceContentQueryOptions(project, document.path ?? '', document.sha256 ?? '', revoked, document.content_work_id),
    enabled: requested && document.readable && !revoked,
    staleTime: 0,
    refetchOnMount: 'always',
  });
  const data = content.isFetchedAfterMount && !content.isError ? content.data?.result.data : undefined;
  const text = typeof data?.text === 'string' ? data.text : null;
  const verdict = useTextDigest(text, document.sha256);
  const status = text === null || verdict === 'pending' ? null : judgeContentRead({
    verdict, byteLength: utf8ByteLength(text), declaredByteLength: document.byte_length, more: false,
  });
  if (revoked || isAuthError(content.error)) return <ObservationForbidden />;
  if (!requested) return <Button onClick={() => setRequested(true)}>{t('knowledge.readFull')}</Button>;
  if (content.isError) return <Space orientation="vertical">
    <Typography.Text type="warning">{t('knowledge.readFailed')}</Typography.Text>
    <Button onClick={() => void content.refetch()}>{t('knowledge.retry')}</Button>
  </Space>;
  if (content.isPending || !content.isFetchedAfterMount || verdict === 'pending') return <Typography.Text type="secondary">{t('common.loading')}</Typography.Text>;
  if (text === null) return <Typography.Text type="secondary">{t('knowledge.notPlainText')}</Typography.Text>;
  if (verdict === 'mismatch' || status === 'partial') return <Typography.Text type="warning">{t('knowledge.digestMismatch')}</Typography.Text>;
  return <Space orientation="vertical" size={12} style={{ width: '100%' }}>
    <Tag color={status === 'complete' ? 'success' : 'default'}>
      {t(verdict === 'verified' ? 'knowledge.digestVerified' : 'knowledge.digestUnverified')}
    </Tag>
    <StructuredDocumentBody content={text} />
  </Space>;
}

function documentKey(item: ProjectDocument) {
  return JSON.stringify([item.path ?? item.document_position, item.sha256, item.content_work_id]);
}

interface DocumentPosition {
  cursor: string | null;
  previous: Array<string | null>;
  selection: string | null;
}

/** A project-wide library, independent of how many work summaries are loaded. */
export function ProjectDocumentLibrary({ project, search, unsupportedFallback }: {
  project: string; search: string; unsupportedFallback?: ReactNode;
}) {
  const { t, i18n } = useTranslation();
  const { token } = theme.useToken();
  const queryClient = useQueryClient();
  const { revoked } = useRevocation();
  const { detailState } = useProjectNavigation(project);
  const { state } = useLocation();
  const [params, setParams] = useSearchParams();
  const saved = state?.resourceDocuments;
  const paging: DocumentPosition = saved?.project === project && saved.search === search
    ? saved : { cursor: null, previous: [], selection: null };
  const { selection } = paging;
  function remember(position: DocumentPosition) {
    setParams(params, { replace: true, preventScrollReset: true, state: {
      ...state, resourceDocuments: { project, search, ...position },
    } });
  }
  const library = useQuery(projectDocumentsQueryOptions(project, search, paging.cursor, revoked));
  const expired = library.error instanceof ApiError && library.error.code === 'CursorExpired';
  // A cursor can expire after permission narrowing. Hide retained data in the same render.
  const data = library.isFetchedAfterMount && !library.isError ? library.data?.result.data : undefined;
  useEffect(() => {
    if (!expired || !paging.cursor) return;
    for (const resource of ['documents.list', 'source.content']) {
      const queryKey = ['team', resource, project];
      void queryClient.cancelQueries({ queryKey });
      queryClient.removeQueries({ queryKey });
    }
    setParams(params, { replace: true, preventScrollReset: true, state: { ...state, resourceDocuments: null } });
  }, [expired, paging.cursor, project, queryClient, params, setParams, state]);
  const documents = data?.items ?? [];
  const selected = selection ? documents.find((item) => documentKey(item) === selection) : documents[0];
  const name = (item: ProjectDocument) => documentTitle(item.name, item.path, {
    language: i18n.language, position: item.document_position,
  }).text;

  if (revoked || isAuthError(library.error)) return <ObservationForbidden />;
  if (library.error instanceof ApiError && library.error.code === 'Unsupported' && unsupportedFallback) return unsupportedFallback;
  return <Space orientation="vertical" size={16} style={{ width: '100%' }} data-testid="project-document-library">
    {data ? (
      <Space size={16} wrap>
        <Typography.Text type="secondary">{data.total === 1 ? t('projectResources.oneDocument') : t('knowledge.libraryCount', { count: data.total })}</Typography.Text>
        {data.as_of?.at_unix_ms != null ? <Typography.Text type="secondary">
          {t('knowledge.libraryUpdated', { time: formatUnixMs(data.as_of.at_unix_ms, i18n.language) })}
        </Typography.Text> : null}
      </Space>
    ) : null}
    {library.isError && !(expired && paging.cursor) ? <Alert type="warning" title={t('knowledge.libraryFailed')}
      action={<Button loading={library.isFetching} onClick={() => void library.refetch()}>{t('knowledge.refreshLibrary')}</Button>} /> : null}
    {library.isPending || !library.isFetchedAfterMount && !library.isError ? <Typography.Text type="secondary">{t('common.loading')}</Typography.Text> : null}
    {data && selection && !selected ? <Alert type="warning" title={t('projectResources.documentChanged')} /> : null}
    {data && documents.length === 0 && !data.next_cursor && !data.truncated && !paging.cursor
      ? search ? <Typography.Text>{t('projectResources.noDocuments')}</Typography.Text> : <ObservationEmpty readAtUnixMs={data.as_of?.at_unix_ms} /> : null}
    {data && (documents.length > 0 || data.next_cursor || paging.cursor) ? <Row gutter={[16, 16]} style={{ width: '100%' }}>
      <Col xs={24} lg={8}>
        <Card size="small" title={t('knowledge.sources')}>
          <List locale={{ emptyText: t('projectResources.documentsPartial') }} dataSource={documents} rowKey={(item) => item.document_position} renderItem={(item) => <List.Item>
            <Button type="text" block onClick={() => remember({ ...paging, selection: documentKey(item) })}
              aria-pressed={selected?.document_position === item.document_position}
              style={{ ...craftSelectionStyle(token, selected?.document_position === item.document_position),
                height: 'auto', textAlign: 'start', whiteSpace: 'normal' }}>
              <Space orientation="vertical" size={4} style={{ width: '100%' }}>
                <Typography.Text style={{ overflowWrap: 'anywhere' }}>{formatObservationValue(name(item), i18n.language)}</Typography.Text>
                <Typography.Text type="secondary">{t(`knowledge.documentStatus.${item.status}`)}</Typography.Text>
              </Space>
            </Button>
          </List.Item>} />
          {paging.previous.length || data.next_cursor ? <Space style={{ width: '100%', justifyContent: 'flex-end', marginTop: 16 }}>
            <Button disabled={paging.previous.length === 0} onClick={() => {
              remember({ cursor: paging.previous.at(-1) ?? null, previous: paging.previous.slice(0, -1), selection: null });
            }}>{t('knowledge.previousDocuments')}</Button>
            <Button disabled={!data?.next_cursor} onClick={() => {
              remember({ cursor: data?.next_cursor ?? null, previous: [...paging.previous, paging.cursor], selection: null });
            }}>{t('knowledge.nextDocuments')}</Button>
          </Space> : null}
        </Card>
      </Col>
      {selected ? <Col xs={24} lg={16}>
        <Card
          size="small"
          title={formatObservationValue(name(selected), i18n.language)}
          extra={selected.path ? (
            <Link state={detailState} to={documentDetailPath(project, selected)} data-testid="library-open-document-detail">
              {t('documentDetail.openDetail')}
            </Link>
          ) : null}
        >
          <Space orientation="vertical" size={16} style={{ width: '100%' }}>
            <Typography.Text type="secondary">{t('knowledge.registeredDocument')}</Typography.Text>
            {selected.byte_length !== null ? <Typography.Text type="secondary">
              {t('knowledge.documentSize', { size: new Intl.NumberFormat(i18n.language, {
                style: 'unit', unit: 'kilobyte', maximumFractionDigits: 1,
              }).format(selected.byte_length / 1024) })}
            </Typography.Text> : null}
            {selected.readable ? <DocumentText key={documentKey(selected)} project={project} document={selected} />
              : <Typography.Text type="secondary">{t(`knowledge.documentStatus.${selected.status}`)}</Typography.Text>}
          </Space>
        </Card>
      </Col> : null}
    </Row> : null}
  </Space>;
}
