import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, Button, Card, Descriptions, Empty, Flex, Space, Tabs, Tag, Typography } from 'antd';
import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router';
import { ObservationForbidden } from './states';
import { documentTitle, readableNarrative, workLabel } from '../core/observation';
import { ApiError, isAuthError } from '../lib/api';
import { formatUnixMs } from '../lib/format';
import { useProjectNavigation } from '../lib/project-navigation';
import { ordinaryDecisionsQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { taskPath } from '../lib/task-path';
import type { OrdinaryDecision } from '../lib/types';

function QuestionCard({ item, project }: { item: OrdinaryDecision; project: string }) {
  const { t, i18n } = useTranslation();
  const { detailState } = useProjectNavigation(project);
  const text = (value: string | null, fallback: string) => readableNarrative(value ?? '', i18n.language) ?? fallback;
  const name = (value: string | null, fallback: string) => {
    const label = documentTitle(value, null, { language: i18n.language, position: 1 });
    return label.kind === 'named' ? label.text : fallback;
  };
  const person = (value: string | null) => name(value, t('inbox.nameMissing'));
  const workName = workLabel(item.work_title, { language: i18n.language, recordedTitle: true });
  const changed = !item.baseline_matches_current && item.state !== 'cancelled';
  const status = changed ? 'changed' : item.state;
  const resolved = item.state !== 'open' && item.resolution !== null;
  return <Card data-testid="ordinary-question" title={text(item.question, t('inbox.questionMissing'))}
    styles={{ title: { whiteSpace: 'normal', overflowWrap: 'anywhere' }, header: { paddingTop: 16, paddingBottom: 16 } }}
    extra={<Tag color={status === 'replied' ? 'success' : status === 'cancelled' ? 'default' : 'warning'}>{t(`inbox.status.${status}`)}</Tag>}>
    <Space orientation="vertical" size={16} style={{ width: '100%' }}>
      <Link state={detailState} to={taskPath(project, item.work_id)}>
        {workName.kind === 'named' ? workName.text : t('inbox.workMissing')}
      </Link>
      {changed ? <Alert type="warning" showIcon title={t('inbox.changed')} /> : null}
      <section>
        <Typography.Text strong>{t('inbox.impact')}</Typography.Text>
        <Typography.Paragraph style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', marginBottom: 0 }}>
          {text(item.impact, t('inbox.impactMissing'))}
        </Typography.Paragraph>
      </section>
      {resolved ? <section>
        <Typography.Text strong>{t(item.state === 'cancelled' ? 'inbox.withdrawal' : 'inbox.answer')}</Typography.Text>
        <Typography.Paragraph style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', marginBottom: 0 }}>
          {text(item.reply, t('inbox.replyMissing'))}
        </Typography.Paragraph>
      </section> : null}
      <Descriptions size="small" column={{ xs: 1, sm: 2 }} colon={false} items={[
        { key: 'requester', label: t('inbox.requestedBy'), children: person(item.requester.display_name) },
        { key: 'raised', label: t('inbox.raisedAt'), children: formatUnixMs(item.created_at_unix_ms, i18n.language) },
        ...(resolved && item.resolution ? [
          { key: 'responder', label: t(item.state === 'cancelled' ? 'inbox.withdrawnBy' : 'inbox.answeredBy'), children: person(item.resolution.display_name) },
          { key: 'responded', label: t('inbox.respondedAt'), children: formatUnixMs(item.resolution.at_unix_ms, i18n.language) },
        ] : [{ key: 'responders', label: t('inbox.responders'), children: item.allowed_responders.map((entry) => person(entry.display_name)).join(i18n.language.startsWith('zh') ? '、' : ', ') }]),
      ]} />
    </Space>
  </Card>;
}

export function ProjectQuestions({ project, confirmedOnly = false }: { project: string; confirmedOnly?: boolean }) {
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const queryClient = useQueryClient();
  const [view, setView] = useState<'open' | 'replied' | 'all'>(confirmedOnly ? 'replied' : 'open');
  const labels = confirmedOnly ? {
    unavailable: 'knowledge.confirmationsUnavailable', refresh: 'knowledge.refreshConfirmations',
    failed: 'knowledge.confirmationsFailed', empty: 'knowledge.confirmationsEmpty',
    previous: 'knowledge.previousConfirmations', next: 'knowledge.nextConfirmations',
  } as const : {
    unavailable: 'inbox.unavailable', refresh: 'inbox.refresh', failed: 'inbox.failed',
    empty: view === 'open' ? 'inbox.emptyPending' : 'inbox.emptyAll',
    previous: 'inbox.previous', next: 'inbox.next',
  } as const;
  const [paging, setPaging] = useState<{ cursor: string | null; previous: Array<string | null> }>({ cursor: null, previous: [] });
  const questions = useQuery(ordinaryDecisionsQueryOptions(project, view, paging.cursor, revoked));
  const expired = questions.error instanceof ApiError && questions.error.code === 'CursorExpired';
  const data = questions.isFetchedAfterMount && !questions.isError ? questions.data?.result.data : undefined;
  useEffect(() => {
    if (!expired || !paging.cursor) return;
    const queryKey = ['team', 'decisions.list', project];
    void queryClient.cancelQueries({ queryKey });
    queryClient.removeQueries({ queryKey });
    setPaging({ cursor: null, previous: [] });
  }, [expired, paging.cursor, project, queryClient]);
  const refresh = () => {
    setPaging({ cursor: null, previous: [] });
    if (!paging.cursor) void questions.refetch();
  };
  if (revoked || isAuthError(questions.error)) return <ObservationForbidden />;
  if (questions.error instanceof ApiError && questions.error.code === 'Unsupported') return <Space orientation="vertical" size={12}>
    <Typography.Text strong>{t(labels.unavailable)}</Typography.Text>
    <Typography.Text type="secondary">{t('inbox.unavailableHelp')}</Typography.Text>
    <Link to={`/workbench?scope=${encodeURIComponent(project)}&tab=needs-me`}>{t('inbox.openWorkbench')}</Link>
  </Space>;
  return <Space orientation="vertical" size={16} style={{ width: '100%' }} data-testid="project-questions">
    <Flex justify="space-between" align="center" gap={12} wrap>
      {confirmedOnly ? <Typography.Text type="secondary">{t('knowledge.confirmationsDescription')}</Typography.Text> : <Tabs activeKey={view} style={{ minWidth: 240 }} items={[
        { key: 'open', label: t('inbox.pending') }, { key: 'all', label: t('inbox.all') },
      ]} onChange={(key) => { setView(key as 'open' | 'all'); setPaging({ cursor: null, previous: [] }); }} />}
      {!confirmedOnly ? <Button aria-label={t(labels.refresh)} loading={questions.isFetching} onClick={refresh}>{t(labels.refresh)}</Button> : null}
    </Flex>
    {questions.isError ? <Alert type="warning" showIcon title={t(labels.failed)} action={<Button onClick={refresh}>{t('inbox.retry')}</Button>} /> : null}
    {questions.isPending || !questions.isFetchedAfterMount && !questions.isError ? <Typography.Text type="secondary">{t('common.loading')}</Typography.Text> : null}
    {data?.items.length === 0 && !data.next_cursor && !data.truncated && !paging.cursor ? <Empty description={t(labels.empty)} /> : null}
    {data?.items.map((item) => <QuestionCard key={item.decision_id} project={project} item={item} />)}
    {data ? <Flex justify="space-between" align="center" gap={12} wrap>
      <Typography.Text type="secondary">{t('inbox.updated', { time: formatUnixMs(data.as_of.at_unix_ms, i18n.language) })}</Typography.Text>
      {paging.previous.length > 0 || data.next_cursor ? <Space wrap>
        <Button disabled={paging.previous.length === 0} onClick={() => setPaging({
          cursor: paging.previous.at(-1) ?? null, previous: paging.previous.slice(0, -1),
        })}>{t(labels.previous)}</Button>
        <Button disabled={!data.next_cursor} onClick={() => setPaging({
          cursor: data.next_cursor, previous: [...paging.previous, paging.cursor],
        })}>{t(labels.next)}</Button>
      </Space> : null}
    </Flex> : null}
  </Space>;
}
