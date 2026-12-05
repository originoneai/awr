import { useQueries, useQuery } from '@tanstack/react-query';
import { Button, Card, Empty, Flex, Spin, Tag, Typography } from 'antd';
import { useTranslation } from 'react-i18next';
import { useSearchParams } from 'react-router';
import { EmptyState, PageHeader } from '../components/display';
import { LessonCardList } from '../components/LessonCardList';
import { ObservationForbidden, PartialFailure } from '../components/states';
import { isAuthError } from '../lib/api';
import {
  lessonsListQueryOptions,
  overviewQueryOptions,
  projectsQueryOptions,
  shellQueryOptions,
} from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import type { LessonItem } from '../lib/types';
import { ProjectKnowledge } from './ProjectKnowledge';

const LIVE_LESSON_WORK_LIMIT = 12;

function ProjectLessonsSection({ project, revoked }: { project: string; revoked: boolean }) {
  const { t } = useTranslation();
  const [searchParams, setSearchParams] = useSearchParams();
  const selectedItemId = searchParams.get('item');

  const shell = useQuery(shellQueryOptions(revoked));
  const isDemo = shell.data?.source === 'demo';
  const isLive = shell.data?.source === 'live';

  const demoLessons = useQuery(lessonsListQueryOptions(project, null, revoked, isDemo));
  const overview = useQuery({
    ...overviewQueryOptions(project, revoked),
    enabled: Boolean(project) && isLive && !revoked,
  });
  const liveWorks = isLive ? (overview.data?.works ?? []).slice(0, LIVE_LESSON_WORK_LIMIT) : [];
  const liveLessonQueries = useQueries({
    queries: liveWorks.map((work) => lessonsListQueryOptions(project, work.key, revoked, isLive)),
  });

  if (shell.isPending) {
    return (
      <Card data-testid="lessons-list-section" title={t('plan.detail.lessonsProjectSectionTitle')}>
        <div style={{ padding: 16, textAlign: 'center' }}><Spin /></div>
      </Card>
    );
  }
  if (!isDemo && !isLive) {
    return null;
  }

  let isPending = false;
  let allUnsupported = false;
  let firstErrorCode: string | undefined;
  let allItems: LessonItem[] = [];

  if (isDemo) {
    isPending = demoLessons.isPending;
    const errorCode = (demoLessons.error as { code?: string } | null)?.code;
    allUnsupported = errorCode === 'Unsupported';
    if (demoLessons.isError && !allUnsupported) firstErrorCode = errorCode;
    allItems = demoLessons.data?.result.data.items ?? [];
  } else {
    isPending = overview.isPending || (liveWorks.length > 0 && liveLessonQueries.every((q) => q.isPending));
    const settledErrors = liveLessonQueries.filter((q) => q.isError);
    allUnsupported = liveLessonQueries.length > 0
      && settledErrors.length === liveLessonQueries.length
      && settledErrors.every((q) => (q.error as { code?: string } | null)?.code === 'Unsupported');
    if (!allUnsupported && liveLessonQueries.length > 0 && settledErrors.length === liveLessonQueries.length) {
      firstErrorCode = (settledErrors[0].error as { code?: string } | null)?.code;
    }
    const seen = new Map<string, LessonItem>();
    for (const q of liveLessonQueries) {
      for (const item of q.data?.result.data.items ?? []) {
        if (!seen.has(item.lesson_id)) seen.set(item.lesson_id, item);
      }
    }
    allItems = [...seen.values()];
  }

  const matchedItem = selectedItemId ? allItems.find((item) => item.lesson_id === selectedItemId) : null;
  const visibleItems = matchedItem ? [matchedItem] : allItems;

  return (
    <Card
      data-testid="lessons-list-section"
      title={(
        <Flex align="center" gap={8} wrap>
          <span>{t('plan.detail.lessonsProjectSectionTitle')}</span>
          {!isPending && !firstErrorCode && !allUnsupported && allItems.length > 0 ? (
            <Tag>{t('plan.detail.lessonsCount', { count: allItems.length })}</Tag>
          ) : null}
        </Flex>
      )}
      extra={matchedItem ? (
        <Button
          size="small"
          onClick={() => {
            const next = new URLSearchParams(searchParams);
            next.delete('item');
            setSearchParams(next, { replace: true });
          }}
        >
          {t('plan.detail.lessonsShowAll')}
        </Button>
      ) : null}
    >
      {isPending ? (
        <div style={{ padding: 16, textAlign: 'center' }}><Spin /></div>
      ) : allUnsupported ? (
        <Empty data-testid="lessons-list-unavailable" description={t('plan.detail.lessonsUnavailable')} />
      ) : firstErrorCode ? (
        <PartialFailure errorCode={firstErrorCode}><div /></PartialFailure>
      ) : visibleItems.length === 0 ? (
        <Empty data-testid="lessons-list-empty" description={t('plan.detail.lessonsProjectEmpty')} />
      ) : (
        <Flex vertical gap={8}>
          {matchedItem ? (
            <Typography.Text type="secondary" data-testid="lessons-selected-banner">
              {t('plan.detail.lessonsSelectedFilter')}
            </Typography.Text>
          ) : null}
          <LessonCardList items={visibleItems} testId="lessons-page-list" />
        </Flex>
      )}
    </Card>
  );
}

export function LessonsPage() {
  const { t, i18n } = useTranslation();
  const { projectKey } = useScope();
  const { revoked } = useRevocation();
  const projects = useQuery(projectsQueryOptions(revoked));

  if (revoked || isAuthError(projects.error)) {
    return <ObservationForbidden />;
  }

  const effectiveProject = projectKey || projects.data?.projects?.[0]?.key || null;
  const isZh = i18n.language.startsWith('zh');

  return (
    <div className="lessons-page" data-testid="page-lessons" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
      <PageHeader
        title={t('nav.lessons')}
        subtitle={isZh ? '项目规范文档、已确认记录与沉淀知识' : 'Project specifications, confirmed records, and team knowledge'}
      />
      {projects.isPending ? (
        <div style={{ padding: 32, textAlign: 'center' }}><Spin /></div>
      ) : effectiveProject ? (
        <>
          <ProjectLessonsSection project={effectiveProject} revoked={revoked} />
          <ProjectKnowledge project={effectiveProject} />
        </>
      ) : (
        <EmptyState />
      )}
    </div>
  );
}
