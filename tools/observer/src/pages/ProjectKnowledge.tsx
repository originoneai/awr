import { ProjectQuestions } from '../components/ProjectQuestions';
import { ObservationValue } from '../components/ObservationValue';
import { useQueries, useQuery } from '@tanstack/react-query';
import { Alert, Button, Card, Col, Flex, Input, List, Pagination, Row, Space, Tabs, Tag, Typography, theme } from 'antd';
import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useLocation, useSearchParams } from 'react-router';
import { StampIcon } from '../components/icons/prototype-icons';
import { ObservationEmpty, ObservationForbidden } from '../components/states';

import {
  documentLabel,
  workLabel,
  judgeContentRead,
  utf8ByteLength,
  type ContentReadStatus,
} from '../core/observation';
import { isAuthError } from '../lib/api';
import { OBSERVATION_PAGE_SIZE, validObservationPage } from '../lib/pagination';
import { contractGroups } from '../lib/contract-groups';
import { overviewQueryOptions, readableSourceRef, sourceContentQueryOptions, workSnapshotQueryOptions } from '../lib/queries';
import { ProjectDocumentLibrary } from './ProjectDocumentLibrary';
import { ProjectLessonsSection } from './LessonsPage';
import { projectPath } from '../lib/project-path';
import { useProjectNavigation } from '../lib/project-navigation';
import { taskPath } from '../lib/task-path';
import { useRevocation } from '../lib/revocation';
import { useTextDigest, type DigestCheck } from '../lib/text-digest';
import { useCompactViewport } from '../lib/viewport';
import { craftSelectionStyle } from '../theme';
import type { WorkContractValue } from '../lib/types';

interface CitingWork {
  key: string;
  title: string;
  goals?: WorkContractValue[];
  acceptance?: WorkContractValue[];
}

/** One version of one document, as the works that cite it name it. Every field the service may leave out is optional. */
interface SourceEntry {
  key: string;
  path: string | null;
  sha256: string | null;
  byteLength?: number;
  contentIncluded: boolean;
  /** A document the works must follow (it carries text), rather than a reference they may read. */
  isSpec: boolean;
  text?: string;
  citingWorks: CitingWork[];
}

/** The words of the digest check; a check that has not finished reads as not checked. */
const DIGEST_LABEL = {
  verified: 'knowledge.digestVerified',
  mismatch: 'knowledge.digestMismatch',
  unverified: 'knowledge.digestUnverified',
  pending: 'knowledge.digestUnverified',
} as const satisfies Record<DigestCheck, string>;

export function ProjectKnowledge({ project }: { project: string }) {
  const { revoked } = useRevocation();
  const { state } = useLocation();
  const [params, setParams] = useSearchParams();
  useEffect(() => {
    if (revoked && (state?.resourceSearch || state?.resourceDocuments || state?.resourceLessons)) {
      setParams(params, { replace: true, state: {
        ...state, resourceSearch: null, resourceDocuments: null, resourceLessons: null,
      } });
    }
  }, [revoked, params, setParams, state]);
  return revoked ? <ObservationForbidden /> : <ProjectResources key={project} project={project} />;
}

function ProjectResources({ project }: { project: string }) {
  const { t } = useTranslation();
  const location = useLocation();
  const [searchParams, setSearchParams] = useSearchParams();
  const view = searchParams.get('knowledge');
  // Keep the query in the current history entry so a return from a detail
  // restores it without sharing private search terms in a link.
  const saved = location.state?.resourceSearch;
  const search: string = saved?.project === project && typeof saved.text === 'string' ? saved.text : '';
  const [draft, setDraft] = useState(search);
  useEffect(() => setDraft(search), [search]);
  const activeTab = view === 'confirmations' || view === 'lessons' ? view : 'documents';
  function changeView(key: string, text = '') {
    const next = new URLSearchParams(searchParams);
    next.set('knowledge', key);
    next.delete('page');
    next.delete('item');
    setDraft(text);
    setSearchParams(next, {
      replace: true,
      state: {
        ...location.state, resourceSearch: text ? { project, text } : null,
        resourceDocuments: null, resourceLessons: null,
      },
    });
  }
  const compact = useCompactViewport();
  const searchField = activeTab !== 'confirmations' ? <Input.Search
      placeholder={t('projectResources.search')} aria-label={t('projectResources.search')}
      value={draft} onChange={(event) => setDraft(event.target.value)}
      allowClear maxLength={512} enterButton={t('shell.search')}
      onSearch={(text) => changeView('documents', text.trim())}
    /> : null;
  return <div className="project-resources">
    {compact ? searchField : null}
    <Tabs className="resource-tabs" tabBarExtraContent={compact ? undefined : searchField}
      destroyOnHidden animated={false} activeKey={activeTab} onChange={(key) => changeView(key)} items={[
      { key: 'documents', label: search ? t('projectResources.results') : t('knowledge.sources'),
        children: <Flex vertical gap={16}>
          <ProjectDocumentLibrary key={search} project={project} search={search}
            unsupportedFallback={<WorkDocumentReferences project={project} filter={draft.trim()} />} />
          {search ? <ProjectLessonsSection project={project} search={search} /> : null}
        </Flex> },
      { key: 'lessons', label: t('nav.lessons'), children: <Flex vertical gap={12}>
        <Link to={`${projectPath(project)}?tab=acceptance`} className="lessons-knowledge-link" data-testid="knowledge-lessons-results-link">
          {t('plan.detail.lessonsViewAcceptance')}
        </Link>
        <ProjectLessonsSection project={project} />
      </Flex> },
      { key: 'confirmations', label: t('knowledge.confirmations'), children: <ProjectQuestions project={project} confirmedOnly /> },
    ]} />
  </div>;
}

/** Compatibility for services that have not published project document discovery. */
function WorkDocumentReferences({ project, filter }: { project: string; filter: string }) {
  const { t, i18n } = useTranslation();
  const { token } = theme.useToken();
  const { revoked } = useRevocation();
  const overview = useQuery(overviewQueryOptions(project, revoked));
  const works = !overview.isError && overview.data?.project === project ? overview.data.works : [];
  const { detailState } = useProjectNavigation(project);
  const location = useLocation();
  const [searchParams, setSearchParams] = useSearchParams();
  const page = Math.min(
    validObservationPage(searchParams.get('page')),
    Math.max(1, Math.ceil(works.length / OBSERVATION_PAGE_SIZE)),
  );
  const visibleWorks = works.slice((page - 1) * OBSERVATION_PAGE_SIZE, page * OBSERVATION_PAGE_SIZE);
  const snapshots = useQueries({
    queries: visibleWorks.map((work) => ({
      ...workSnapshotQueryOptions(project, work.key, work.workstream_id, revoked, 'list'),
      refetchOnMount: 'always' as const,
    })),
  });
  const [selectedKey, setSelectedKey] = useState<string | null>(null);

  const failedReads = snapshots.filter((query) => query.isError).length;
  const entries = new Map<string, SourceEntry>();
  snapshots.forEach((query, index) => {
    const data = query.isFetchedAfterMount && !query.isError ? query.data?.result.data : undefined;
    const work = visibleWorks[index];
    if (!data || !work) return;
    const sources: Array<{
      path: string | null;
      sha256: string | null;
      byte_length?: number;
      text?: string;
      contentIncluded: boolean;
      isSpec: boolean;
    }> = [
      ...(data.required_specs ?? []).map((spec) => ({
        path: spec.path ?? null,
        sha256: spec.sha256 ?? null,
        byte_length: spec.byte_length,
        text: spec.text,
        contentIncluded: spec.content_included !== false,
        isSpec: true,
      })),
      ...(data.authorized_readable_refs ?? []).map((ref) => ({
        path: ref.path ?? null,
        sha256: ref.sha256 ?? null,
        byte_length: ref.byte_length,
        contentIncluded: false,
        isSpec: false,
      })),
    ];
    for (const source of sources) {
      const key = `${source.path ?? ''}::${source.sha256 ?? ''}`;
      const existing = entries.get(key);
      const citing: CitingWork = {
        key: work.key,
        title: work.title,
        goals: data.visible_contract?.goals,
        acceptance: data.visible_contract?.acceptance,
      };
      if (existing) {
        // De-duplicate citing works by key only (same titles are allowed).
        if (!existing.citingWorks.some((w) => w.key === citing.key)) {
          existing.citingWorks.push(citing);
        }
        if (source.text && !existing.text) {
          existing.text = source.text;
          existing.contentIncluded = true;
          existing.byteLength = source.byte_length;
        }
        if (source.isSpec) existing.isSpec = true;
      } else {
        entries.set(key, {
          key,
          path: source.path,
          sha256: source.sha256,
          byteLength: source.byte_length,
          contentIncluded: source.contentIncluded,
          isSpec: source.isSpec,
          text: source.text,
          citingWorks: [citing],
        });
      }
    }
  });
  const allEntries = Array.from(entries.values());
  const names = new Map(allEntries.map((entry, index) => [entry.key, documentLabel(entry.path, { language: i18n.language, position: index + 1 }).text]));
  const needle = filter.toLowerCase();
  const visibleEntries = allEntries.filter((entry) => (
    (entry.path ?? '').toLowerCase().includes(needle) || (names.get(entry.key) ?? '').toLowerCase().includes(needle)
  ));
  const selected = selectedKey === null ? visibleEntries[0] : visibleEntries.find((entry) => entry.key === selectedKey);
  const loadedCount = snapshots.filter((query) => query.isFetchedAfterMount && !query.isError && query.data).length;
  const otherVersions = selected ? allEntries.filter((entry) => entry.path === selected.path) : [];
  const groups = [
    { id: 'specs', title: t('knowledge.groupSpecs'), entries: visibleEntries.filter((entry) => entry.isSpec) },
    { id: 'refs', title: t('knowledge.groupRefs'), entries: visibleEntries.filter((entry) => !entry.isSpec) },
  ].filter((group) => group.entries.length > 0);

  // The displayed text is verified against its declared digest; without Web Crypto the badge reads
  // not checked, never verified.
  const digestCheck = useTextDigest(selected?.contentIncluded ? selected.text : null, selected?.sha256);

  // Explicit full-text requests recheck authorization after remount or selection.
  // Bodies are never polled or refetched on focus.
  const [requestedKeys, setRequestedKeys] = useState<ReadonlySet<string>>(() => new Set());
  const selectedTruncated = Boolean(
    selected?.text && selected.byteLength != null && utf8ByteLength(selected.text) !== selected.byteLength,
  );
  const needsFullRead = selected !== undefined && (!selected.contentIncluded || selectedTruncated);
  const refReadable = readableSourceRef(selected?.path, selected?.sha256);
  const readRequested = selected !== undefined && requestedKeys.has(selected.key);
  const contentRead = useQuery({
    ...sourceContentQueryOptions(
      project,
      selected?.path ?? '',
      selected?.sha256 ?? '',
      revoked,
      selected?.citingWorks[0]?.key,
    ),
    enabled: readRequested && refReadable && !revoked,
    staleTime: 0,
    refetchOnMount: 'always',
  });
  const readData = contentRead.isFetchedAfterMount && !contentRead.isError ? contentRead.data?.result?.data : undefined;
  const readText = typeof readData?.text === 'string' ? readData.text : null;
  const readVerdict = useTextDigest(readRequested && readText != null ? readText : null, selected?.sha256);
  // A 503 is a failed read, never a confirmed change: only the two digests in hand can say changed,
  // and only when the held extent does not already explain the difference.
  // While the digest check is still running the text is not shown at all: a text that turns
  // out not to match must never be on the page, not even for one render.
  const readStatus: ContentReadStatus | 'not-text' | 'checking' | null = readRequested && !contentRead.isFetchedAfterMount && !contentRead.isError
    ? 'checking'
    : readData
    ? (readText == null
        ? 'not-text'
        : readVerdict === 'pending'
          ? 'checking'
          : judgeContentRead({
            verdict: readVerdict,
            byteLength: utf8ByteLength(readText),
            declaredByteLength: selected?.byteLength ?? null,
            more: false,
          }))
    : null;
  const showingReadResult = readRequested && (readData != null || contentRead.isError);

  if (revoked || isAuthError(overview.error) || isAuthError(contentRead.error)) return <ObservationForbidden />;
  if (overview.isError || overview.data && overview.data.project !== project) {
    return <Alert type="warning" title={t('knowledge.libraryFailed')}
      action={<Button onClick={() => void overview.refetch()}>{t('knowledge.retry')}</Button>} />;
  }
  const coverage = overview.data?.coverage;
  const partial = works.length > visibleWorks.length || coverage?.truncated || coverage?.failed
    || coverage?.scope?.status === 'failed' || coverage?.streams?.some((part) => part.truncated || part.status === 'failed');

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }} data-testid="page-knowledge">
      <Card size="small">
        <Space size={16} wrap>
          <Typography.Text type="secondary" data-testid="knowledge-from-works">
            {t('knowledge.fromWorks', { count: loadedCount, total: works.length })}
          </Typography.Text>
          {partial ? <Typography.Text type="secondary">{t('projectResources.documentsPartial')}</Typography.Text> : null}
          {failedReads > 0 ? (
            <Typography.Text type="warning">{t('knowledge.failedReads', { count: failedReads })}</Typography.Text>
          ) : null}
        </Space>
      </Card>
      <Pagination
        hideOnSinglePage
        current={page}
        total={works.length}
        pageSize={OBSERVATION_PAGE_SIZE}
        showSizeChanger={false}
        onChange={(nextPage) => {
          const next = new URLSearchParams(searchParams);
          if (nextPage > 1) next.set('page', String(nextPage));
          else next.delete('page');
          setSelectedKey(null);
          setSearchParams(next, { state: location.state, replace: true });
        }}
        style={{ display: 'flex', justifyContent: 'flex-end' }}
      />
      {visibleEntries.length === 0 && (overview.isPending || snapshots.some((query) => query.isPending || !query.isFetchedAfterMount && !query.isError)) ? (
        <Typography.Text type="secondary">{t('common.loading')}</Typography.Text>
      ) : visibleEntries.length === 0 ? (
        failedReads > 0 || partial ? null : filter ? <Typography.Text>{t('projectResources.noDocuments')}</Typography.Text> : <ObservationEmpty />
      ) : (
        <Row gutter={[16, 16]} style={{ width: '100%' }}>
          <Col xs={24} lg={8}>
            <Card size="small" style={{ width: '100%' }} title={t('knowledge.sources')}>
              {groups.map((group) => (
                <List
                  key={group.id}
                  size="small"
                  header={<Typography.Text type="secondary">{group.title}</Typography.Text>}
                  dataSource={group.entries}
                  rowKey={(entry) => entry.key}
                  renderItem={(entry) => (
                    <List.Item>
                      <Button type="text" block
                        data-testid={`knowledge-source-${entry.path ?? ''}-${(entry.sha256 ?? '').slice(0, 12)}`}
                        onClick={() => setSelectedKey(entry.key)}
                        aria-pressed={selected?.key === entry.key}
                        style={{ ...craftSelectionStyle(token, selected?.key === entry.key),
                          height: 'auto', textAlign: 'start', whiteSpace: 'normal' }}
                      >
                        <Space direction="vertical" size={4} style={{ minWidth: 0 }}>
                          <Typography.Text strong style={{ overflowWrap: 'anywhere' }}>{names.get(entry.key)}</Typography.Text>
                          <Typography.Text type="secondary">
                            {t('knowledge.citedBy', { count: entry.citingWorks.length })}
                          </Typography.Text>
                        </Space>
                      </Button>
                    </List.Item>
                  )}
                />
              ))}
            </Card>
          </Col>
          {selected ? (
            <Col xs={24} lg={16}>
              <Card size="small" style={{ width: '100%', minWidth: 0 }} title={<Typography.Text strong style={{ overflowWrap: 'anywhere' }}>{names.get(selected.key)}</Typography.Text>}>
                <Space direction="vertical" size={12} style={{ width: '100%' }}>
                  {showingReadResult ? (
                    <Space size={8} wrap data-testid="read-result">
                      {contentRead.isError ? (
                        <>
                          <Tag color="error" data-testid="read-failed">{t('knowledge.readFailed')}</Tag>
                          <Button
                            size="small"
                            data-testid="read-retry"
                            onClick={() => void contentRead.refetch()}
                          >
                            {t('knowledge.retry')}
                          </Button>
                        </>
                      ) : readStatus === 'checking' ? null
                      : readStatus === 'not-text' ? (
                        <Tag>{t('knowledge.notPlainText')}</Tag>
                      ) : readStatus === 'changed' ? (
                        <Tag color="error">{t('knowledge.digestMismatch')}</Tag>
                      ) : readStatus === 'partial' ? (
                        // A partial read's digest check says nothing (the front part is not the
                        // whole file), so only the honest extent note shows, never "do not rely".
                        <Tag color="warning">{t('knowledge.partial')}</Tag>
                      ) : (
                        <Tag data-testid="read-digest" color={readVerdict === 'verified' ? 'success' : 'default'}>
                          {readVerdict === 'verified' ? <StampIcon size={16} strokeWidth={1.5} aria-label={t('knowledge.digestVerified')} /> : null}
                          {t(DIGEST_LABEL[readVerdict === 'pending' ? 'pending' : readVerdict])}
                        </Tag>
                      )}
                    </Space>
                  ) : (
                    <Space size={8} wrap>
                      <Tag color={selected.contentIncluded ? 'success' : 'default'}>
                        {selected.contentIncluded ? t('knowledge.contentIncluded') : t('knowledge.contentMissing')}
                      </Tag>
                      {selectedTruncated ? (
                        <Tag color="warning">{t('knowledge.partial')}</Tag>
                      ) : null}
                      {selected.contentIncluded && selected.text ? (
                        <Tag
                          data-testid="digest-check"
                          color={digestCheck === 'verified' ? 'success' : digestCheck === 'mismatch' ? 'error' : 'default'}
                        >
                          {digestCheck === 'verified' ? <StampIcon size={16} strokeWidth={1.5} aria-label={t('knowledge.digestVerified')} /> : null}
                          {t(DIGEST_LABEL[digestCheck])}
                        </Tag>
                      ) : null}
                      {needsFullRead && !refReadable ? (
                        <Typography.Text type="secondary" data-testid="read-unavailable">
                          {t('knowledge.unreadableRef')}
                        </Typography.Text>
                      ) : null}
                      {needsFullRead && refReadable ? (
                        <Button
                          size="small"
                          data-testid="read-full"
                          // A not-yet-requested read is also "pending" in the query cache;
                          // only a request actually in flight shows as loading.
                          loading={readRequested && contentRead.isFetching}
                          onClick={() => {
                            setRequestedKeys((keys) => new Set(keys).add(selected.key));
                          }}
                        >
                          {t('knowledge.readFull')}
                        </Button>
                      ) : null}
                    </Space>
                  )}
                  {otherVersions.length > 1 ? (
                    <Typography.Text type="warning" data-testid="path-digest-notice">
                      {t('knowledge.multipleVersions', { count: otherVersions.length })}
                    </Typography.Text>
                  ) : null}
                  <Typography.Text type="secondary" data-testid="knowledge-citing-works">
                    {t('knowledge.citingWorks')}:{' '}
                    {selected.citingWorks.map((work, index) => (
                      <span key={work.key}>
                        {index > 0 ? ' · ' : ''}
                        <Link state={detailState} to={taskPath(project, work.key)}>{workLabel(work.title, { language: i18n.language, recordedTitle: true }).text}</Link>
                      </span>
                    ))}
                  </Typography.Text>
                  {showingReadResult && readText != null && (readStatus === 'complete' || readStatus === 'partial' || readStatus === 'unverified') ? (
                    <Typography.Paragraph data-testid="read-text" style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>{readText}</Typography.Paragraph>
                  ) : null}
                  {!showingReadResult && selected.text && selected.contentIncluded ? (
                    <Typography.Paragraph style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>{selected.text}</Typography.Paragraph>
                  ) : null}
                  {readStatus === 'checking' ? (
                    <Typography.Text type="secondary" data-testid="read-checking">{t('common.loading')}</Typography.Text>
                  ) : null}
                  {contractGroups(selected.citingWorks).map((group) => (
                    <Card key={group.titles.join('\u0000')} size="small" type="inner" title={t('knowledge.contractFor', { title: group.titles.map((title) => workLabel(title, { language: i18n.language, recordedTitle: true }).text).join(t('knowledge.titleSeparator')) })}>
                      {group.goals?.length ? (
                        <List size="small" header={t('workbench.detail.goals')} dataSource={group.goals} renderItem={(goal) => <List.Item><ObservationValue value={goal} /></List.Item>} />
                      ) : null}
                      {group.acceptance?.length ? (
                        <List size="small" header={t('workbench.detail.acceptance')} dataSource={group.acceptance} renderItem={(item) => <List.Item><ObservationValue value={item} /></List.Item>} />
                      ) : null}
                    </Card>
                  ))}
                </Space>
              </Card>
            </Col>
          ) : null}
        </Row>
      )}
    </Space>
  );
}
