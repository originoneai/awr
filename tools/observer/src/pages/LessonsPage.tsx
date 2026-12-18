import { useQueries, useQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, Button, Flex, Typography } from 'antd';
import pLimit from 'p-limit';
import { useEffect } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useLocation, useSearchParams } from 'react-router';
import { EmptyState, PageHeader } from '../components/display';
import { LessonCardList, type EnrichedLessonItem, type LessonOutcomeBreakdown } from '../components/LessonCardList';
import { ObservationForbidden } from '../components/states';
import { readableNarrative } from '../core/observation';
import { ApiError, isAuthError } from '../lib/api';
import { projectLabel } from '../lib/project-label';
import { projectPath } from '../lib/project-path';
import {
  lessonsListQueryOptions,
  overviewQueryOptions,
  projectsQueryOptions,
  shellQueryOptions,
} from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import type { LessonItem } from '../lib/types';
import './LessonsPage.css';

// The live service only supports reads scoped to one work. Page through those
// reads and their continuations without polling every work in a large project.
const WORKS_PER_PAGE = 12;
const limitRead = pLimit(4);
type LessonRead = { workId: string | null; cursor: string | null };
type LessonPosition = { offset: number; continuations: LessonRead[] };

function finiteCount(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? Math.floor(value) : undefined;
}

function sanitizeOutcomes(raw: unknown): LessonOutcomeBreakdown | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined;
  const record = raw as Record<string, unknown>;
  const passed = finiteCount(record.passed);
  const verified = finiteCount(record.verified);
  const failed = finiteCount(record.failed);
  const unknown = finiteCount(record.unknown);
  if (passed === undefined && verified === undefined && failed === undefined && unknown === undefined) {
    return undefined;
  }
  return { passed, verified, failed, unknown };
}

function sanitizeAffectedTitles(raw: Record<string, unknown>, language: string): string[] | undefined {
  const candidates: string[] = [];
  if (Array.isArray(raw.affected_work_titles)) {
    for (const entry of raw.affected_work_titles) {
      if (typeof entry === 'string') candidates.push(entry);
    }
  }
  if (Array.isArray(raw.affected_works)) {
    for (const entry of raw.affected_works) {
      if (entry && typeof entry === 'object' && typeof (entry as { title?: unknown }).title === 'string') {
        candidates.push((entry as { title: string }).title);
      }
    }
  }
  const clean = [...new Set(
    candidates
      .map((entry) => readableNarrative(entry.trim(), language))
      .filter((entry): entry is string => Boolean(entry)),
  )];
  return clean.length > 0 ? clean : undefined;
}

export function visibleLesson(item: LessonItem, language: string, source?: string): EnrichedLessonItem {
  const raw = item as unknown as Record<string, unknown>;
  const text = (value?: unknown) => typeof value === 'string' && value.trim()
    ? readableNarrative(value.trim(), language) ?? undefined
    : undefined;
  if (item.status === 'revoked' || item.state === 'revoked') {
    const affectedTitles = sanitizeAffectedTitles(raw, language);
    const affectedCount = finiteCount(raw.affected_work_count)
      ?? (Array.isArray(raw.affected_works) ? raw.affected_works.length : undefined);
    return {
      lesson_id: item.lesson_id,
      stage: item.stage,
      status: 'revoked',
      revocation_reason: text(raw.revocation_reason),
      affected_work_count: affectedCount,
      affected_work_titles: affectedTitles,
    };
  }
  return {
    lesson_id: item.lesson_id, stage: item.stage,
    title: text(item.content?.title ?? item.title),
    applicable_when: text(item.content?.when_to_use ?? item.applicable_when),
    not_applicable_when: text(item.content?.not_applicable ?? item.not_applicable_when),
    result: text(item.content?.observed_result ?? item.result),
    source_title: text(item.source_title ?? source),
    author: { display_name: text(item.author?.display_name) },
    recheck_required: item.recheck_required, recheck_reason: text(item.recheck_reason),
    suspended: raw.suspended === true,
    not_applicable_count: finiteCount(item.not_applicable_count),
    adopted_count: finiteCount(raw.adopted_count),
    adjusted_count: finiteCount(raw.adjusted_count),
    display_count: finiteCount(raw.display_count),
    passed_count: finiteCount(raw.passed_count),
    outcomes: sanitizeOutcomes(raw.outcomes),
    disposition: text(item.disposition),
  };
}

function LessonResults({ project, works, incomplete, search }: {
  project: string;
  works: Map<string | null, string | undefined>;
  incomplete: boolean;
  search: string;
}) {
  const { t, i18n } = useTranslation();
  const location = useLocation();
  const [params, setParams] = useSearchParams();
  const selected = params.get('item');
  const { revoked } = useRevocation();
  const client = useQueryClient();
  const workIds = [...works.keys()];
  const scope = JSON.stringify([project, search, selected, workIds]);
  const saved = location.state?.resourceLessons;
  const previous: LessonPosition[] = saved?.scope === scope ? saved.previous : [];
  function remember(pages: LessonPosition[]) {
    setParams(params, { replace: true, preventScrollReset: true, state: {
      ...location.state, resourceLessons: pages.length ? { scope, previous: pages } : null,
    } });
  }
  // Store only the offset and outstanding cursors, never a copy of lesson
  // content or every remaining work on every page.
  const { offset, continuations } = previous.at(-1) ?? { offset: 0, continuations: [] };
  const end = Math.min(workIds.length, offset + WORKS_PER_PAGE - continuations.length);
  const batch = [...continuations, ...workIds.slice(offset, end).map((workId) => ({ workId, cursor: null }))];
  const queries = useQueries({
    queries: batch.map(({ workId, cursor }) => {
      const read = lessonsListQueryOptions(project, workId, revoked, true, cursor);
      return {
        ...read, refetchOnMount: 'always' as const,
        queryFn: ({ signal }: { signal: AbortSignal }) => limitRead(() => {
          signal.throwIfAborted();
          return read.queryFn({ signal });
        }),
      };
    }),
  });
  const seen = new Map<string, EnrichedLessonItem>();
  const next: LessonRead[] = [];
  const denied: Array<string | null> = [];
  const failures: number[] = [];
  let unsupported = false;
  let loading = false;
  let expired = false;
  queries.forEach((query, index) => {
    const { workId, cursor } = batch[index];
    if (query.isError) {
      if (cursor && query.error instanceof ApiError && query.error.code === 'CursorExpired') expired = true;
      else if (isAuthError(query.error)) denied.push(workId);
      else if (query.error instanceof ApiError && query.error.code === 'Unsupported') unsupported = true;
      else failures.push(index);
      return;
    }
    if (!query.isFetchedAfterMount) {
      loading = true;
      return;
    }
    const page = query.data?.result?.data;
    if (!Array.isArray(page?.items) || (workId && page.work_id !== workId)
      || page.items.some((item) => workId && item.work_id !== workId)
      || (page.truncated && !page.next_cursor) || (cursor && page.next_cursor === cursor)) {
      failures.push(index);
      return;
    }
    for (const item of page.items) {
      const lesson = visibleLesson(item, i18n.language, works.get(workId));
      if (!seen.has(item.lesson_id) || lesson.status === 'revoked') seen.set(item.lesson_id, lesson);
    }
    if (page.next_cursor) next.push({ workId, cursor: page.next_cursor });
  });
  const hasNext = next.length > 0 || end < workIds.length;

  // An object-scoped denial does not revoke other authorized work. Evict all
  // pages of just that work, including pages the reader already left.
  useEffect(() => {
    for (const workId of denied) {
      client.removeQueries({ queryKey: ['team', 'lessons.list', project, workId] });
    }
    if (expired) client.removeQueries({ queryKey: ['team', 'lessons.list', project] });
    if (expired || continuations.some(({ workId }) => denied.includes(workId))) {
      setParams(params, { replace: true, state: { ...location.state, resourceLessons: null } });
    }
  }, [client, denied, expired, project, params, setParams, location.state, continuations]);
  if (expired) return <span role="status">{t('common.loading')}</span>;

  const needle = search.toLowerCase();
  const visible = [...seen.values()].filter((item) => {
    if (selected !== null) return item.lesson_id === selected;
    if (!needle) return true;
    if (item.status === 'revoked') return false;
    return [item.title, item.applicable_when, item.not_applicable_when, item.result,
      item.source_title, item.author?.display_name, item.disposition, item.recheck_reason]
      .some((value) => value?.toLowerCase().includes(needle));
  });
  const available = visible.filter((item) => item.status !== 'revoked');
  const withdrawn = visible.filter((item) => item.status === 'revoked');
  const withdrawnCount = withdrawn.length;
  const withdrawnDetails = withdrawn.filter((item) =>
    Boolean(item.revocation_reason)
    || Boolean(item.affected_work_titles?.length)
    || (typeof item.affected_work_count === 'number' && item.affected_work_count > 0),
  );
  const paged = previous.length > 0 || hasNext;
  const complete = !paged && !incomplete && !unsupported && !loading && !failures.length && !denied.length;

  return <Flex vertical gap={16}>
    {selected !== null ? <Flex align="center" justify="space-between" wrap gap={8}>
      {visible.length > 0 ? <Typography.Text type="secondary" data-testid="lessons-selected-banner">
        {t('plan.detail.lessonsSelectedFilter')}
      </Typography.Text> : null}
      <Button onClick={() => {
        const nextParams = new URLSearchParams(params);
        nextParams.delete('item');
        setParams(nextParams, { replace: true, state: { ...location.state, resourceLessons: null } });
      }}>{t('plan.detail.lessonsShowAll')}</Button>
    </Flex> : null}
    {denied.length > 0 ? <Alert type="warning" title={t('projectResources.denied')} /> : null}
    {failures.length > 0 ? <Alert type="warning" title={t('projectResources.lessonsFailed')}
      action={<Button onClick={() => failures.forEach((index) => void queries[index].refetch())}>{t('knowledge.retry')}</Button>} /> : null}
    {unsupported ? <Typography.Text data-testid="lessons-list-unavailable">{t('plan.detail.lessonsUnavailable')}</Typography.Text> : null}
    {incomplete ? <Typography.Text type="warning">{t('projectResources.partial')}</Typography.Text> : null}
    {available.length > 0 ? <LessonCardList items={available} testId="lessons-page-list" /> : null}
    {withdrawnCount > 0 ? <aside className="lessons-withdrawn" data-testid="lessons-withdrawn">
      <span>{t('plan.detail.lessonsWithdrawnTitle')}</span>
      {withdrawnCount > 1 ? <span>{t('plan.detail.lessonsCount', { count: withdrawnCount })}</span> : null}
      <p>{t('plan.detail.lessonsWithdrawnNote')}</p>
      {withdrawnDetails.length > 0 ? (
        <ul className="lessons-withdrawn-details" data-testid="lessons-withdrawn-details">
          {withdrawnDetails.map((item) => (
            <li key={item.lesson_id}>
              {item.revocation_reason ? (
                <span>{t('plan.detail.lessonsRevocationReason', { reason: item.revocation_reason })}</span>
              ) : null}
              {item.affected_work_titles && item.affected_work_titles.length > 0 ? (
                <span>{t('plan.detail.lessonsAffectedWorks', { works: item.affected_work_titles.join(t('common.listSeparator')) })}</span>
              ) : typeof item.affected_work_count === 'number' && item.affected_work_count > 0 ? (
                <span>{t('plan.detail.lessonsAffectedWorkCount', { count: item.affected_work_count })}</span>
              ) : null}
            </li>
          ))}
        </ul>
      ) : null}
    </aside> : null}
    {loading ? <span role="status">{t('common.loading')}</span> : null}
    {complete && !visible.length ? <Typography.Text data-testid="lessons-list-empty">
      {selected !== null ? t('projectResources.unavailable') : search ? t('projectResources.noLessons') : t('plan.detail.lessonsProjectEmpty')}
    </Typography.Text> : null}
    {paged ? <Flex align="center" wrap gap={8}>
      <Typography.Text type="secondary">{t('projectResources.page')}</Typography.Text>
      {previous.length > 0 ? <Button onClick={() => remember(previous.slice(0, -1))}>{t('projectResources.previous')}</Button> : null}
      {hasNext ? <Button disabled={loading} onClick={() => remember([...previous, { offset: end, continuations: next }])}>{t('projectResources.next')}</Button> : null}
    </Flex> : null}
  </Flex>;
}

export function ProjectLessonsSection({ project, search = '' }: { project: string; search?: string }) {
  const { t } = useTranslation();
  const { revoked } = useRevocation();
  const shell = useQuery(shellQueryOptions(revoked));
  const live = shell.data?.source === 'live';
  const overview = useQuery({
    ...overviewQueryOptions(project, revoked),
    enabled: Boolean(project) && live && !revoked && !shell.isError,
    refetchOnMount: 'always',
  });
  if (revoked || isAuthError(shell.error) || isAuthError(overview.error)) return <ObservationForbidden />;
  const pending = shell.isPending || (live && !shell.isError && !overview.isError && !overview.isFetchedAfterMount);
  const failed = shell.isError || (live
    ? overview.isError || overview.data?.project !== project || !Array.isArray(overview.data.works)
    : shell.data?.source !== 'demo');
  const coverage = overview.data?.coverage;
  const incomplete = live && (!coverage || coverage.scope?.status !== 'succeeded'
    || coverage.truncated || coverage.scope.truncated || coverage.failed > 0
    || coverage.streams?.some((part) => part.status === 'failed' || part.truncated)
    || (coverage.works_total != null && coverage.works_total > (overview.data?.works.length ?? 0)));
  const works = new Map<string | null, string | undefined>();
  if (live && !failed) {
    for (const work of overview.data?.works ?? []) works.set(work.key, work.title);
  } else if (!live) works.set(null, undefined);

  return <section className="project-lessons" data-testid="lessons-list-section">
    {search ? <h2>{t('nav.lessons')}</h2> : null}
    {pending ? <span role="status">{t('common.loading')}</span>
      : failed ? <Alert type="warning" title={t('projectResources.lessonsFailed')} action={
        <Button onClick={() => void (live && !shell.isError ? overview.refetch() : shell.refetch())}>{t('knowledge.retry')}</Button>
      } /> : <LessonResults key={JSON.stringify([project, search, ...works.keys()])}
        project={project} works={works} incomplete={incomplete} search={search} />}
  </section>;
}

/** Existing bookmarks may specify a lesson without specifying its project. */
export function LessonsPage() {
  const { t } = useTranslation();
  const { projectKey } = useScope();
  const [params] = useSearchParams();
  const { revoked } = useRevocation();
  const projects = useQuery(projectsQueryOptions(revoked));
  if (revoked || isAuthError(projects.error)) return <ObservationForbidden />;
  const available = projects.data?.projects ?? [];
  const project = projectKey ?? (available.length === 1 ? available[0].key : null);
  const lesson = params.get('item');

  return <div className="lessons-page" data-testid="page-lessons">
    <PageHeader title={t('nav.lessons')} />
    {projects.isPending ? <span role="status">{t('common.loading')}</span>
      : projects.isError ? <Alert type="warning" title={t('projectResources.projectsFailed')}
        action={<Button onClick={() => void projects.refetch()}>{t('knowledge.retry')}</Button>} />
      : project !== null && !available.some((entry) => entry.key === project) ? <ObservationForbidden />
      : project ? <>
        <div className="lessons-nav-links">
          <Link to={`${projectPath(project)}?tab=knowledge`} className="lessons-knowledge-link">{t('plan.detail.lessonsViewKnowledge')}</Link>
          <Link to={`${projectPath(project)}?tab=acceptance`} className="lessons-knowledge-link">{t('plan.detail.lessonsViewAcceptance')}</Link>
        </div>
        <ProjectLessonsSection key={project} project={project} />
      </> : available.length ? <>
        <Typography.Text>{t('projectResources.chooseProject')}</Typography.Text>
        {available.map((entry, index) => {
          const next = new URLSearchParams({ tab: 'knowledge', knowledge: 'lessons' });
          if (lesson !== null) next.set('item', lesson);
          return <Link className="lessons-knowledge-link" key={entry.key}
            to={`${projectPath(entry.key)}?${next}`}>{projectLabel(entry, index + 1)}</Link>;
        })}
      </> : <EmptyState />}
  </div>;
}
