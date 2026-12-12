import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, Button, Flex, List, Space, Typography } from 'antd';
import { useEffect, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useLocation, useSearchParams } from 'react-router';
import { ObservationEmpty, ObservationForbidden } from '../components/states';
import { StampIcon } from '../components/icons/prototype-icons';
import { DocumentContentBody, documentDetailPath } from './DocumentDetailPage';
import { documentTitle, judgeContentRead, utf8ByteLength } from '../core/observation';
import { formatObservationValue } from '../i18n/craft';
import { ApiError, isAuthError } from '../lib/api';
import { formatUnixMs } from '../lib/format';
import { useProjectNavigation } from '../lib/project-navigation';
import { projectDocumentsQueryOptions, sourceContentQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { useTextDigest } from '../lib/text-digest';
import type { ProjectDocument } from '../lib/types';
import './ProjectDocumentLibrary.css';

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
  if (!requested) return <Button type="primary" onClick={() => setRequested(true)}>{t('knowledge.readFull')}</Button>;
  if (content.isError) return <Space orientation="vertical">
    <Typography.Text type="warning">{t('knowledge.readFailed')}</Typography.Text>
    <Button onClick={() => void content.refetch()}>{t('knowledge.retry')}</Button>
  </Space>;
  if (content.isPending || !content.isFetchedAfterMount || verdict === 'pending') return <Typography.Text type="secondary">{t('common.loading')}</Typography.Text>;
  if (text === null) return <Typography.Text type="secondary">{t('knowledge.notPlainText')}</Typography.Text>;
  if (verdict === 'mismatch' || status === 'partial') return <Typography.Text type="warning">{t('knowledge.digestMismatch')}</Typography.Text>;
  return <>
    {status !== 'complete' ? <Typography.Text type="warning">{t('knowledge.digestUnverified')}</Typography.Text> : null}
    <DocumentContentBody content={text} testId="library-document-text" />
    {status === 'complete' ? <span className="document-check">
      <StampIcon size={16} strokeWidth={1.5} aria-hidden="true" />
      {t('knowledge.digestVerified')}
    </span> : null}
  </>;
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
  return <Flex vertical gap={16} data-testid="project-document-library">
    {library.isError && !(expired && paging.cursor) ? <Alert type="warning" title={t('knowledge.libraryFailed')}
      action={<Button loading={library.isFetching} onClick={() => void library.refetch()}>{t('knowledge.refreshLibrary')}</Button>} /> : null}
    {library.isPending || !library.isFetchedAfterMount && !library.isError ? <Typography.Text type="secondary">{t('common.loading')}</Typography.Text> : null}
    {data && selection && !selected ? <Alert type="warning" title={t('projectResources.documentChanged')} /> : null}
    {data && documents.length === 0 && !data.next_cursor && !data.truncated && !paging.cursor
      ? search ? <Typography.Text>{t('projectResources.noDocuments')}</Typography.Text> : <ObservationEmpty readAtUnixMs={data.as_of?.at_unix_ms} /> : null}
    {data && (documents.length > 0 || data.next_cursor || paging.cursor) ? <div className="document-library">
      <aside className="document-directory" aria-label={t('knowledge.sources')}>
        <div className="document-directory-count">
          {data.total === 1 ? t('projectResources.oneDocument') : t('knowledge.libraryCount', { count: data.total })}
        </div>
        <List split={false} locale={{ emptyText: t('projectResources.documentsPartial') }} dataSource={documents}
          rowKey={(item) => item.document_position} renderItem={(item) => <List.Item>
            <Button type="text" block onClick={() => remember({ ...paging, selection: documentKey(item) })}
              aria-pressed={selected?.document_position === item.document_position}>
              <span>{formatObservationValue(name(item), i18n.language)}</span>
              {item.status !== 'available' ? <span className="document-status">
                {t(`knowledge.documentStatus.${item.status}`)}
              </span> : null}
            </Button>
          </List.Item>} />
        {paging.previous.length || data.next_cursor ? <Space wrap style={{ width: '100%', justifyContent: 'flex-end', marginTop: 16 }}>
            <Button disabled={paging.previous.length === 0} onClick={() => {
              remember({ cursor: paging.previous.at(-1) ?? null, previous: paging.previous.slice(0, -1), selection: null });
            }}>{t('knowledge.previousDocuments')}</Button>
            <Button disabled={!data?.next_cursor} onClick={() => {
              remember({ cursor: data?.next_cursor ?? null, previous: [...paging.previous, paging.cursor], selection: null });
            }}>{t('knowledge.nextDocuments')}</Button>
          </Space> : null}
        {data.as_of?.at_unix_ms != null ? <div className="document-checked-at">
          {t('knowledge.libraryUpdated', { time: formatUnixMs(data.as_of.at_unix_ms, i18n.language) })}
        </div> : null}
      </aside>
      {selected ? <article className="document-preview">
        <header>
          <h2>{formatObservationValue(name(selected), i18n.language)}</h2>
          {selected.path ? (
            <Link state={detailState} to={documentDetailPath(project, selected)} data-testid="library-open-document-detail">
              {t('documentDetail.openDetail')}
            </Link>
          ) : null}
        </header>
        {selected.readable ? <DocumentText key={documentKey(selected)} project={project} document={selected} />
          : <Typography.Text type="secondary">{t(`knowledge.documentStatus.${selected.status}`)}</Typography.Text>}
      </article> : null}
    </div> : null}
  </Flex>;
}
