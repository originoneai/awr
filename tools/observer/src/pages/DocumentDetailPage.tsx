import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, Button, Drawer } from 'antd';
import { useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useNavigate, useParams, useSearchParams } from 'react-router';
import { FreshnessBadge, freshnessIsHealthy } from '../components/FreshnessBadge';
import { EmptyState } from '../components/display/EmptyState';
import { Notice } from '../components/display/Notice';
import { PageHeader } from '../components/display/PageHeader';
import { Timeline, type TimelineItem } from '../components/display/Timeline';
import { ClockIcon, StampIcon } from '../components/icons/prototype-icons';
import { ObservationForbidden, PartialFailure } from '../components/states';
import {
  absoluteTimeText,
  documentTitle,
  judgeContentRead,
  readableNarrative,
  utf8ByteLength,
} from '../core/observation';
import { readsAsName } from '../core/observation/owner';
import { FORBIDDEN_VISIBLE_PATTERNS } from '../i18n/human-language';
import { ApiError, apiPost, isAuthError } from '../lib/api';
import { useDisplayTimeZone } from '../lib/display-clock';
import { useProjectNavigation } from '../lib/project-navigation';
import { projectLabel } from '../lib/project-label';
import { projectPath } from '../lib/project-path';
import {
  projectDocumentsQueryOptions,
  projectsQueryOptions,
  readableSourceRef,
  readQueryDefaults,
  revokeObservationReads,
  SNAPSHOT_POLL_INTERVAL_MS,
  sourceContentQueryOptions,
} from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import { taskPath } from '../lib/task-path';
import { useTextDigest } from '../lib/text-digest';
import type { ProjectDocument, TeamReadResponse } from '../lib/types';
import './DocumentDetailPage.css';

interface DocumentHistorySubmitter {
  person_id: string;
  display_name: string;
}

interface DocumentHistoryEntry {
  source_snapshot_id: string;
  recorded_at_unix_ms: number;
  digest_prefix: string;
  submitted_by: DocumentHistorySubmitter | null;
}

interface DocumentHistoryData {
  path: string;
  work_id: string | null;
  items: DocumentHistoryEntry[];
  total: number;
  limit: number;
  truncated: boolean;
  order: 'newest_first' | string;
  source_kind: string;
  attribution_basis: string;
  read_only: boolean;
  execution_authorized: boolean;
  as_of?: {
    at_unix_ms: number;
    source_snapshot_id?: string;
    project_revision?: string;
  };
}

/**
 * Build an extension-free detail URL so direct navigation and browser reloads always hit the SPA
 * instead of triggering static-asset 404 handling for `.md` or other file extensions.
 */
export function documentDetailPath(
  project: string,
  doc: { path?: string | null; document_position?: number | null },
): string {
  const params = new URLSearchParams();
  if (project) params.set('scope', project);
  const path = doc.path ?? '';
  const filename = path.split('/').at(-1) ?? '';
  const stem = filename.replace(/\.[^.]+$/, '');
  if (path) params.set('path', path);
  const slug = stem && !stem.includes('.')
    ? stem
    : doc.document_position != null
      ? String(doc.document_position)
      : 'by-path';
  const query = params.toString();
  return `/documents/${encodeURIComponent(slug)}${query ? `?${query}` : ''}`;
}

function isControlledPath(value: string | null | undefined): value is string {
  if (typeof value !== 'string' || value.length === 0 || value.length > 512) return false;
  return ![/^\//, /\.\./, /\\/, /:/, /[\x00-\x1f\x7f]/].some((pattern) => pattern.test(value));
}

function matchDocument(items: readonly ProjectDocument[], rawParam: string, exactOnly: boolean): ProjectDocument | null {
  if (!rawParam) return null;
  const exactPath = items.filter((item) => item.path === rawParam);
  if (exactOnly || rawParam.includes('/') || exactPath.length) return exactPath.length === 1 ? exactPath[0] : null;

  // Older bookmarks used a filename or title. A non-unique alias or a list
  // position cannot establish which document the original reader opened.
  const lower = rawParam.toLowerCase();
  const aliases = items.filter((item) => {
    if (!item.path) return false;
    const filename = item.path.split('/').at(-1) ?? '';
    const stem = filename.replace(/\.[^.]+$/, '');
    return item.name === rawParam
      || filename.toLowerCase() === lower
      || stem.toLowerCase() === lower;
  });
  return aliases.length === 1 ? aliases[0] : null;
}

function humanDocumentLocation(path: string | null | undefined, language: string): string | null {
  if (!path) return null;
  const rawSegments = path.split('/').filter(Boolean);
  const safeSegments: string[] = [];
  rawSegments.forEach((segment, index) => {
    const cleaned = index === rawSegments.length - 1
      ? segment.replace(/\.[A-Za-z0-9]{1,8}$/, '')
      : segment;
    const normalized = cleaned.replace(/[-_]+/g, ' ').replace(/\s+/g, ' ').trim();
    if (!normalized) return;
    if (FORBIDDEN_VISIBLE_PATTERNS.some(({ pattern }) => pattern.test(normalized))) return;
    if (readableNarrative(normalized, language) !== normalized) return;
    // Avoid opaque project/document codes like P 001 or DOC 001 when showing human location.
    if (/^[A-Z]{1,4}\s+\d+$/i.test(normalized)) return;
    safeSegments.push(normalized);
  });
  return safeSegments.length > 0 ? safeSegments.join(' / ') : null;
}

function abnormalStatusTone(status: ProjectDocument['status']): 'risk' | 'off' | undefined {
  switch (status) {
    case 'too_large':
    case 'changed':
    case 'unverified': return 'risk';
    case 'missing':
    case 'restricted': return 'off';
    default: return undefined;
  }
}

function unavailableNoticeKey(status: ProjectDocument['status']) {
  switch (status) {
    case 'too_large': return 'documentDetail.contentUnavailableTooLarge' as const;
    case 'restricted': return 'documentDetail.contentUnavailableRestricted' as const;
    case 'missing': return 'documentDetail.contentUnavailableMissing' as const;
    case 'changed': return 'documentDetail.contentUnavailableChanged' as const;
    default: return 'documentDetail.contentUnavailableUnverified' as const;
  }
}

function DocumentContentBody({ content }: { content: string }) {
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
    } else if (/^[-*+•]\s+/.test(trimmed)) {
      listItems.push(trimmed.replace(/^[-*+•]\s+/, ''));
    } else {
      flushList();
      blocks.push({ kind: 'p', text: trimmed });
    }
  }
  flushList();
  if (codeLines.length > 0) blocks.push({ kind: 'code', text: codeLines.join('\n') });

  return (
    <div className="document-detail-viewer" data-testid="document-content-viewer">
      {blocks.map((block, idx) => {
        if (block.kind === 'h1') return <h2 key={idx} className="document-detail-h1">{block.text}</h2>;
        if (block.kind === 'h2') return <h3 key={idx} className="document-detail-h2">{block.text}</h3>;
        if (block.kind === 'h3') return <h4 key={idx} className="document-detail-h3">{block.text}</h4>;
        if (block.kind === 'code') return <pre key={idx} className="document-detail-code">{block.text}</pre>;
        if (block.kind === 'ul') {
          return (
            <ul key={idx} className="document-detail-ul">
              {(block.items ?? []).map((item, i) => <li key={i}>{item}</li>)}
            </ul>
          );
        }
        return <p key={idx} className="document-detail-p">{block.text}</p>;
      })}
    </div>
  );
}

export function DocumentDetailPage() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const { document: docParam } = useParams();
  const [searchParams] = useSearchParams();
  const { projectKey } = useScope();
  const { revoked } = useRevocation();

  const pathQueryParam = searchParams.get('path') ?? '';
  const exactOnly = searchParams.has('path');
  const rawParam = exactOnly ? pathQueryParam : (docParam && docParam !== 'by-path' ? docParam : '');
  const projects = useQuery(projectsQueryOptions(revoked));
  const projectList = projects.data?.projects ?? [];
  const project = projectKey ?? (projectList.length === 1 ? projectList[0].key : '');
  const { back } = useProjectNavigation(project);

  const scopeKey = `${project}\0${rawParam}`;
  const [deniedScope, setDeniedScope] = useState<string | null>(null);
  const denied = revoked || isAuthError(projects.error) || deniedScope === scopeKey
    || Boolean(project && projects.isSuccess && !projectList.some((entry) => entry.key === project));

  useEffect(() => {
    if (!denied) return;
    for (const resource of ['documents.list', 'document.history', 'source.content'] as const) {
      const queryKey = ['team', resource, project];
      void queryClient.cancelQueries({ queryKey });
      queryClient.removeQueries({ queryKey });
    }
  }, [denied, project, queryClient]);

  const backHref = project ? `${projectPath(project)}?tab=knowledge` : '/projects';
  const backLabel = project ? t('documentDetail.backToLibrary') : t('documentDetail.backToProjects');

  if (denied) {
    return (
      <div className="document-detail-page" data-testid="page-document">
        <PageHeader
          variant="detail"
          title={t('documentDetail.fallbackTitle')}
          onBack={() => back(backHref)}
          backLabel={backLabel}
        />
        <ObservationForbidden />
      </div>
    );
  }

  if (projects.isError) return <Alert type="warning" title={t('projectResources.projectsFailed')}
    action={<Button onClick={() => void projects.refetch()}>{t('knowledge.retry')}</Button>} />;
  if (!project && projectList.length) return <div className="document-detail-page" data-testid="page-document">
    <PageHeader title={t('projectResources.chooseProject')} />
    {projectList.map((entry, index) => {
      const next = new URLSearchParams(searchParams);
      next.set('scope', entry.key);
      return <Link key={entry.key} to={{ search: next.toString() }}>{projectLabel(entry, index + 1)}</Link>;
    })}
  </div>;
  return (
    <DocumentDetailContent
      key={scopeKey}
      project={projects.isPending ? '' : project}
      rawParam={rawParam}
      exactOnly={exactOnly}
      projectsPending={projects.isPending}
      onDenied={() => setDeniedScope(scopeKey)}
    />
  );
}

function DocumentDetailContent({
  project,
  rawParam,
  exactOnly,
  projectsPending,
  onDenied,
}: {
  project: string;
  rawParam: string;
  exactOnly: boolean;
  projectsPending: boolean;
  onDenied: () => void;
}) {
  const { t, i18n } = useTranslation();
  const language = i18n.language;
  const navigate = useNavigate();
  const { back } = useProjectNavigation(project);
  const queryClient = useQueryClient();
  const { revoked } = useRevocation();
  const displayTimeZone = useDisplayTimeZone();

  const [historyOpen, setHistoryOpen] = useState(false);
  useEffect(() => {
    setHistoryOpen(false);
  }, [project, rawParam]);

  const catalogQuery = useQuery({
    ...projectDocumentsQueryOptions(project, '', null, revoked),
    enabled: Boolean(project) && !revoked,
    meta: { failureScope: 'object' },
  });

  const catalogData = catalogQuery.isFetchedAfterMount && !catalogQuery.isError
    ? catalogQuery.data?.result?.data
    : undefined;
  const firstPageMatch = useMemo(
    () => matchDocument(catalogData?.items ?? [], rawParam, exactOnly || Boolean(catalogData?.truncated)),
    [catalogData, rawParam, exactOnly],
  );

  const needsSearchFallback = Boolean(
    project
    && rawParam
    && catalogData
    && !firstPageMatch
    && (catalogData.truncated || catalogData.next_cursor !== null),
  );

  const searchQuery = useQuery({
    ...projectDocumentsQueryOptions(project, rawParam, null, revoked),
    enabled: needsSearchFallback && !revoked,
    meta: { failureScope: 'object' },
  });

  const searchData = needsSearchFallback && searchQuery.isFetchedAfterMount && !searchQuery.isError
    ? searchQuery.data?.result?.data
    : undefined;
  const matchedDoc: ProjectDocument | null = useMemo(
    () => firstPageMatch ?? matchDocument(searchData?.items ?? [], rawParam, exactOnly || Boolean(searchData?.truncated)),
    [firstPageMatch, rawParam, searchData, exactOnly],
  );

  const catalogUnsupported = catalogQuery.error instanceof ApiError && catalogQuery.error.code === 'Unsupported';
  const resolvedSourcePath = matchedDoc?.path ?? (catalogUnsupported && isControlledPath(rawParam) ? rawParam : null);

  const accessDenied = revoked
    || isAuthError(catalogQuery.error)
    || isAuthError(searchQuery.error);

  const historyQuery = useQuery({
    queryKey: ['team', 'document.history', project, resolvedSourcePath, matchedDoc?.content_work_id ?? null] as const,
    queryFn: ({ signal }) =>
      apiPost<TeamReadResponse<DocumentHistoryData>>(
        '/api/team/read',
        {
          project,
          query: {
            protocol_version: 1,
            op: 'document.history',
            source_path: resolvedSourcePath,
            ...(matchedDoc?.content_work_id ? { work_id: matchedDoc.content_work_id } : {}),
            max_context_bytes: 65536,
          },
        },
        signal,
      ),
    enabled: Boolean(project) && isControlledPath(resolvedSourcePath) && !revoked && !accessDenied,
    refetchOnMount: 'always',
    meta: { failureScope: 'object' },
    ...readQueryDefaults,
    refetchInterval: SNAPSHOT_POLL_INTERVAL_MS,
    retry: false,
  });

  const historySessionExpired = historyQuery.error instanceof ApiError
    && (historyQuery.error.code === 'Unauthenticated' || historyQuery.error.code === 'SessionExpired');
  const historyForbidden = historyQuery.error instanceof ApiError && historyQuery.error.code === 'Forbidden';
  const historyUnsupported = historyQuery.error instanceof ApiError && historyQuery.error.code === 'Unsupported';
  const historyNotFound = historyQuery.error instanceof ApiError && historyQuery.error.code === 'InvalidInput';

  const canReadContent = Boolean(
    project
    && matchedDoc
    && matchedDoc.readable
    && readableSourceRef(matchedDoc.path, matchedDoc.sha256)
    && !revoked
    && !accessDenied,
  );

  const contentQuery = useQuery({
    ...sourceContentQueryOptions(
      project,
      matchedDoc?.path ?? '',
      matchedDoc?.sha256 ?? '',
      revoked || !canReadContent,
      matchedDoc?.content_work_id,
    ),
    enabled: canReadContent,
    refetchOnMount: 'always',
    staleTime: 0,
    meta: { failureScope: 'object' },
  });

  const contentSessionExpired = contentQuery.error instanceof ApiError
    && (contentQuery.error.code === 'Unauthenticated' || contentQuery.error.code === 'SessionExpired');
  const contentForbidden = contentQuery.error instanceof ApiError && contentQuery.error.code === 'Forbidden';
  const contentBudgetExceeded = contentQuery.error instanceof ApiError
    && (contentQuery.error.code === 'ContextIncomplete' || contentQuery.error.code === 'ResponseTooLarge');

  const effectiveAccessDenied = accessDenied || historySessionExpired || contentSessionExpired;

  useEffect(() => {
    if (!effectiveAccessDenied) return;
    if (historySessionExpired || contentSessionExpired) {
      revokeObservationReads(queryClient);
    }
    onDenied();
  }, [contentSessionExpired, effectiveAccessDenied, historySessionExpired, onDenied, queryClient]);

  useEffect(() => {
    if (!contentForbidden) return;
    const queryKey = ['team', 'source.content', project];
    void queryClient.cancelQueries({ queryKey });
    queryClient.removeQueries({ queryKey });
  }, [contentForbidden, project, queryClient]);

  const contentData = canReadContent && contentQuery.isFetchedAfterMount && !contentQuery.isError ? contentQuery.data?.result?.data : undefined;
  const rawContentText = typeof contentData?.text === 'string' ? contentData.text : null;
  const digestVerdict = useTextDigest(rawContentText, matchedDoc?.sha256 ?? null);
  const contentJudgment = rawContentText === null || digestVerdict === 'pending'
    ? null
    : judgeContentRead({
      verdict: digestVerdict,
      byteLength: utf8ByteLength(rawContentText),
      declaredByteLength: matchedDoc?.byte_length ?? undefined,
      more: false,
    });

  const historyData = historyQuery.isFetchedAfterMount && !historyQuery.isError ? historyQuery.data?.result?.data : undefined;
  const historyEntries = historyData?.items ?? [];

  const backHref = project ? `${projectPath(project)}?tab=knowledge` : '/projects';
  const backLabel = project ? t('documentDetail.backToLibrary') : t('documentDetail.backToProjects');

  const retryAll = () => {
    void Promise.all([
      catalogQuery.refetch(),
      needsSearchFallback ? searchQuery.refetch() : Promise.resolve(),
      resolvedSourcePath ? historyQuery.refetch() : Promise.resolve(),
      canReadContent ? contentQuery.refetch() : Promise.resolve(),
    ]);
  };

  if (effectiveAccessDenied) {
    return (
      <div className="document-detail-page" data-testid="page-document">
        <PageHeader
          variant="detail"
          title={t('documentDetail.fallbackTitle')}
          onBack={() => back(backHref)}
          backLabel={backLabel}
        />
        <ObservationForbidden />
      </div>
    );
  }

  const hasHistoryFallback = catalogUnsupported && Boolean(historyData);
  const resolved = Boolean(matchedDoc || hasHistoryFallback);

  const isLoading = projectsPending
    || (Boolean(project) && !catalogQuery.isFetchedAfterMount && !catalogQuery.isError)
    || (needsSearchFallback && !searchQuery.isFetchedAfterMount && !searchQuery.isError)
    || (catalogUnsupported && isControlledPath(rawParam) && !historyQuery.isFetchedAfterMount && !historyQuery.isError);

  const noProject = !projectsPending && !project;
  const isUnsupported = !isLoading && !noProject && catalogUnsupported && !hasHistoryFallback
    && (!isControlledPath(rawParam) || historyUnsupported);
  const isNotFound = !isLoading && !noProject && !isUnsupported && !resolved
    && ((!needsSearchFallback && Boolean(catalogData)) || Boolean(searchData && !searchData.truncated) || historyNotFound);
  const isReadError = !isLoading && !noProject && !isUnsupported && !isNotFound && !resolved
    && (catalogQuery.isError || searchQuery.isError || historyQuery.isError || searchData?.truncated);

  const titleText = matchedDoc
    ? documentTitle(matchedDoc.name, matchedDoc.path, { language, position: matchedDoc.document_position }).text
    : hasHistoryFallback
      ? documentTitle(null, historyData?.path, { language, position: 1 }).text
      : t('documentDetail.fallbackTitle');

  const safeLocation = humanDocumentLocation(matchedDoc?.path ?? historyData?.path, language);

  const verifiedSeal = Boolean(
    matchedDoc?.readable
    && rawContentText !== null
    && digestVerdict === 'verified'
    && contentJudgment === 'complete',
  );

  const latestEntry = historyEntries[0] ?? null;
  const latestUpdateLine = latestEntry
    ? (() => {
        const timeText = absoluteTimeText(latestEntry.recorded_at_unix_ms, {
          language,
          timeZone: displayTimeZone,
        }).text;
        const submitter = latestEntry.submitted_by && readsAsName(latestEntry.submitted_by.display_name)
          ? latestEntry.submitted_by.display_name
          : null;
        return submitter
          ? t('documentDetail.latestUpdatedBy', { time: timeText, name: submitter })
          : t('documentDetail.latestUpdated', { time: timeText });
      })()
    : null;

  const timelineItems: TimelineItem[] = historyEntries.map((entry, index) => {
    const itemKey = `${entry.recorded_at_unix_ms}-${index}`;
    const isCurrent = index === 0;
    const timeLabel = absoluteTimeText(entry.recorded_at_unix_ms, {
      language,
      timeZone: displayTimeZone,
    }).text;
    const versionLabel = isCurrent
      ? t('documentDetail.historyCurrentVersion')
      : t('documentDetail.historyEarlierVersion', { index: historyEntries.length - index });
    const submitterLabel = entry.submitted_by && readsAsName(entry.submitted_by.display_name)
      ? t('documentDetail.historySubmittedBy', { name: entry.submitted_by.display_name })
      : undefined;

    return {
      key: itemKey,
      time: <span className="document-detail-tabular">{timeLabel}</span>,
      title: <span data-testid={`document-history-entry-${index}`}>{versionLabel}</span>,
      detail: submitterLabel,
      tone: isCurrent ? 'current' : 'default',
    };
  });

  const safeSummary = matchedDoc?.summary
    ? readableNarrative(matchedDoc.summary, language)
    : null;

  const historyTransientError = historyQuery.isError
    && !historyUnsupported
    && !historyForbidden
    && !historyNotFound
    && !historySessionExpired;
  const contentTransientError = contentQuery.isError
    && !contentForbidden
    && !contentBudgetExceeded
    && !contentSessionExpired;
  const hasPartialFailure = resolved && (historyTransientError || contentTransientError);
  const freshness = catalogQuery.data?.freshness ?? historyQuery.data?.freshness ?? contentQuery.data?.freshness;

  const showHistoryButton = historyEntries.length > 0 || historyForbidden || historyTransientError;

  const headerMeta = matchedDoc && matchedDoc.status !== 'available' ? (
    <span className="obs-tag" data-tone={abnormalStatusTone(matchedDoc.status)}>
      {t(`knowledge.documentStatus.${matchedDoc.status}`)}
    </span>
  ) : undefined;

  const bodyReady = Boolean(
    matchedDoc?.readable
    && readableSourceRef(matchedDoc.path, matchedDoc.sha256)
    && !contentForbidden
    && !contentBudgetExceeded
    && !contentQuery.isError
    && !contentQuery.isPending
    && digestVerdict !== 'pending'
    && rawContentText !== null
    && digestVerdict !== 'mismatch'
    && contentJudgment !== 'partial'
    && rawContentText.trim().length > 0,
  );

  const renderContentBody = () => {
    if (!matchedDoc) {
      return <EmptyState title={t('documentDetail.contentEmpty')} />;
    }
    if (!matchedDoc.readable) {
      return (
        <div data-testid="document-content-unavailable">
          <Notice tone="warning">{t(unavailableNoticeKey(matchedDoc.status))}</Notice>
        </div>
      );
    }
    if (!readableSourceRef(matchedDoc.path, matchedDoc.sha256)) {
      return (
        <div data-testid="document-content-unavailable">
          <Notice tone="warning">{t('documentDetail.contentUnavailableUnverified')}</Notice>
        </div>
      );
    }
    if (contentForbidden) {
      return (
        <div data-testid="document-content-forbidden">
          <Notice tone="warning">{t('documentDetail.contentForbidden')}</Notice>
        </div>
      );
    }
    if (contentBudgetExceeded) {
      return (
        <div data-testid="document-content-truncated">
          <Notice tone="warning">{t('documentDetail.contentTruncated')}</Notice>
        </div>
      );
    }
    if (contentQuery.isError) {
      return (
        <div data-testid="document-content-error">
          <Notice
            tone="warning"
            extra={<Button onClick={() => void contentQuery.refetch()}>{t('documentDetail.retry')}</Button>}
          >
            {t('documentDetail.contentReadFailed')}
          </Notice>
        </div>
      );
    }
    if (contentQuery.isPending || !contentQuery.isFetchedAfterMount || digestVerdict === 'pending') {
      return <span className="document-detail-state-text">{t('documentDetail.contentLoading')}</span>;
    }
    if (rawContentText === null) {
      return <EmptyState title={t('documentDetail.contentNotPlainText')} />;
    }
    if (digestVerdict === 'mismatch') {
      return (
        <div data-testid="document-content-mismatch">
          <Notice tone="warning">{t('documentDetail.integrityMismatch')}</Notice>
        </div>
      );
    }
    if (contentJudgment === 'partial') {
      return (
        <div data-testid="document-content-truncated">
          <Notice tone="warning">{t('documentDetail.contentTruncated')}</Notice>
        </div>
      );
    }
    if (rawContentText.trim().length === 0) {
      return <EmptyState title={t('documentDetail.contentEmpty')} />;
    }
    return <DocumentContentBody content={rawContentText} />;
  };

  const renderHistoryDrawerContent = () => {
    if (historyQuery.isPending && isControlledPath(resolvedSourcePath)) {
      return <span className="document-detail-state-text">{t('documentDetail.historyLoading')}</span>;
    }
    if (historyForbidden) {
      return <Notice tone="info">{t('documentDetail.historyForbidden')}</Notice>;
    }
    if (historyQuery.isError) {
      return (
        <Notice
          tone="warning"
          extra={<Button onClick={() => void historyQuery.refetch()}>{t('documentDetail.retry')}</Button>}
        >
          {t('documentDetail.historyFailed')}
        </Notice>
      );
    }
    if (timelineItems.length === 0) {
      return <EmptyState title={t('documentDetail.historyEmpty')} />;
    }
    return (
      <>
        {historyData?.truncated ? (
          <div className="document-detail-history-note">
            <Notice tone="info">
              {t('documentDetail.historyTruncated', {
                shown: timelineItems.length,
                total: historyData.total,
              })}
            </Notice>
          </div>
        ) : null}
        <Timeline items={timelineItems} />
      </>
    );
  };

  const showByline = Boolean(safeLocation || latestUpdateLine || verifiedSeal || showHistoryButton);
  const showFooter = hasPartialFailure || Boolean(freshness && !freshnessIsHealthy(freshness));
  const relatedTaskHref = matchedDoc?.content_work_id && project
    ? taskPath(project, matchedDoc.content_work_id)
    : null;

  const mainContent = (
    <>
      {showByline ? (
        <div className="document-detail-byline" data-testid="document-byline">
          <div className="document-detail-byline-facts">
            {safeLocation ? <span>{safeLocation}</span> : null}
            {safeLocation && latestUpdateLine ? (
              <span className="document-detail-byline-sep" aria-hidden="true">·</span>
            ) : null}
            {latestUpdateLine ? <span className="document-detail-tabular">{latestUpdateLine}</span> : null}
            {verifiedSeal ? (
              <span
                role="img"
                className="document-detail-seal-icon"
                data-testid="document-integrity-verified"
                title={t('documentDetail.integrityVerified')}
                aria-label={t('documentDetail.integrityVerified')}
              >
                <StampIcon size={14} strokeWidth={1.5} aria-hidden="true" />
              </span>
            ) : null}
          </div>

          {showHistoryButton ? (
            <Button
              type="text"
              size="small"
              data-testid="document-history-toggle"
              icon={<ClockIcon size={14} strokeWidth={1.5} />}
              onClick={() => setHistoryOpen(true)}
            >
              {historyData
                ? t('documentDetail.historyButton', { count: historyData.total })
                : t('documentDetail.historyButtonFallback')}
            </Button>
          ) : null}
        </div>
      ) : null}

      <article className="document-detail-paper">
        {!bodyReady && safeSummary ? (
          <p className="document-detail-excerpt" data-testid="document-excerpt">{safeSummary}</p>
        ) : null}
        {renderContentBody()}
        {relatedTaskHref ? (
          <div className="document-detail-related">
            <Link className="document-detail-link" to={relatedTaskHref} data-testid="document-related-task">
              {t('documentDetail.relatedTaskLink')}
            </Link>
          </div>
        ) : null}
      </article>

      {showFooter ? (
        <footer className="document-detail-footer" data-testid="document-coverage-footer">
          {hasPartialFailure ? (
            <div data-testid="document-coverage-text">{t('documentDetail.coveragePartial')}</div>
          ) : null}
          {freshness && !freshnessIsHealthy(freshness) ? <FreshnessBadge freshness={freshness} /> : null}
        </footer>
      ) : null}

      <Drawer
        title={t('documentDetail.historyTitle')}
        open={historyOpen}
        onClose={() => setHistoryOpen(false)}
        size="default"
      >
        {renderHistoryDrawerContent()}
      </Drawer>
    </>
  );

  return (
    <div className="document-detail-page" data-testid="page-document">
      <PageHeader
        variant="detail"
        title={titleText}
        meta={headerMeta}
        onBack={() => back(backHref)}
        backLabel={backLabel}
      />

      {isLoading ? (
        <div className="document-detail-state-card" data-testid="document-loading">
          <span className="document-detail-state-text">{t('documentDetail.loading')}</span>
        </div>
      ) : noProject ? (
        <div className="document-detail-state-card" data-testid="document-empty">
          <EmptyState
            title={t('documentDetail.noProjectTitle')}
            description={t('documentDetail.noProjectDescription')}
          />
          <Button onClick={() => navigate('/projects')}>{t('documentDetail.backToProjects')}</Button>
        </div>
      ) : isUnsupported ? (
        <div className="document-detail-state-card" data-testid="document-unsupported">
          <Notice tone="info" title={t('documentDetail.unsupportedTitle')}>
            {t('documentDetail.unsupportedDescription')}
          </Notice>
        </div>
      ) : isNotFound ? (
        <div className="document-detail-state-card" data-testid="document-not-found">
          <EmptyState
            title={t('documentDetail.notFoundTitle')}
            description={t('documentDetail.notFoundDescription')}
          />
        </div>
      ) : isReadError ? (
        <div className="document-detail-state-card" data-testid="document-error">
          <Notice
            tone="warning"
            extra={<Button onClick={retryAll}>{t('documentDetail.retry')}</Button>}
          >
            {t('documentDetail.readFailed')}
          </Notice>
        </div>
      ) : hasPartialFailure ? (
        <PartialFailure confirmedAtUnixMs={catalogData?.as_of?.at_unix_ms ?? historyData?.as_of?.at_unix_ms}>
          {mainContent}
        </PartialFailure>
      ) : (
        mainContent
      )}
    </div>
  );
}
