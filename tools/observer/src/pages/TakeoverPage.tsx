import { useQuery } from '@tanstack/react-query';
import { Alert, Card, Flex, List, Space, Spin } from 'antd';
import { useTranslation } from 'react-i18next';
import { Link, useParams } from 'react-router';
import { EmptyState, PageHeader } from '../components/display';
import { ObservationForbidden, PartialFailure } from '../components/states';
import { absoluteTimeText } from '../core/observation';
import { isAuthError } from '../lib/api';
import { projectPath, takeoverResultPath } from '../lib/project-path';
import { projectsQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import type { TeamProject } from '../lib/types';
import './TakeoverPage.css';

function projectDisplayName(project: TeamProject, fallback: string): string {
  const title = typeof project.title === 'string' ? project.title.trim() : '';
  return title.length > 0 ? title : fallback;
}

function TakeoverDetailCard({ project }: { project: TeamProject }) {
  const { t, i18n } = useTranslation();
  const takeover = project.takeover;
  if (!takeover) return null;

  const title = projectDisplayName(project, t('takeover.unnamedProject'));
  const recordedTime = typeof takeover.recordedAtUnixMs === 'number' && Number.isFinite(takeover.recordedAtUnixMs)
    ? absoluteTimeText(takeover.recordedAtUnixMs, { language: i18n.language }).text
    : null;

  const pending = typeof takeover.questions === 'number' && takeover.questions > 0;
  return (
    <Card data-testid="takeover-result-detail">
      <Flex vertical gap={20}>
        <section className="obs-focus" data-tone={pending ? 'attention' : 'normal'}>
          <div className="obs-focus-label">
            {recordedTime ? t('takeover.recordedAt', { time: recordedTime }) : t('accessFocus.recorded')}
          </div>
          <h2 className="obs-focus-title">{title}</h2>
          {pending && <p className="obs-focus-copy">{t('accessFocus.pending', { count: takeover.questions })}</p>}
          {takeover.verifiedTasks === 0 && <p className="obs-focus-note">{t('projects.noVerifiedAfterTakeover')}</p>}
          <Space wrap size={16}>
            {pending && <Link to={`/inbox?scope=${encodeURIComponent(project.key)}`}>{t('accessFocus.viewQuestions')}</Link>}
            <Link to={`${projectPath(project.key)}?tab=plan`}>{t('takeover.openPlan')}</Link>
            <Link to="/projects">{t('takeover.backToProjects')}</Link>
          </Space>
        </section>
        <dl className="takeover-facts">
          <div><dt>{t('takeover.metricWorkstreams')}</dt><dd>{takeover.workstreams ?? '—'}</dd></div>
          {takeover.verifiedTasks !== 0 && (
            <div><dt>{t('takeover.metricVerified')}</dt><dd>{takeover.verifiedTasks ?? '—'}</dd></div>
          )}
          {!pending && <div><dt>{t('takeover.metricQuestions')}</dt><dd>{takeover.questions ?? '—'}</dd></div>}
        </dl>
      </Flex>
    </Card>
  );
}

export function TakeoverPage() {
  const { t } = useTranslation();
  const { result: resultId } = useParams();
  const { revoked } = useRevocation();
  const projects = useQuery(projectsQueryOptions(revoked));

  if (revoked || isAuthError(projects.error)) {
    return <ObservationForbidden />;
  }

  const allProjects = projects.data?.projects ?? [];
  const takeoverProjects = allProjects.filter((project) => project.takeover != null);
  const activeProjects = allProjects.filter((project) => project.takeover == null);
  const matchedTakeover = resultId
    ? takeoverProjects.find((project) => project.takeover?.resultId === resultId) ?? null
    : null;

  return (
    <div
      className="takeover-page"
      data-testid="page-takeover"
    >
      <PageHeader title={t('nav.takeover')} />

      {projects.isPending ? (
        <div style={{ padding: 32, textAlign: 'center' }}><Spin /></div>
      ) : projects.isError ? (
        <PartialFailure errorCode={(projects.error as { code?: string } | null)?.code}><div /></PartialFailure>
      ) : (
        <Flex vertical gap={16}>
          {resultId && !matchedTakeover ? (
            <Alert
              data-testid="takeover-result-not-found"
              type="info"
              showIcon
              title={t('takeover.resultNotFound')}
            />
          ) : null}

          {matchedTakeover ? <TakeoverDetailCard project={matchedTakeover} /> : null}

          {!matchedTakeover && takeoverProjects.length > 0 ? (
            <Card data-testid="takeover-recent-list" title={t('takeover.recentTitle')}>
              <List
                dataSource={takeoverProjects}
                rowKey={(item) => item.key}
                renderItem={(item) => {
                  const fact = item.takeover;
                  return (
                    <List.Item
                      actions={fact ? [
                        <Link key="detail" to={takeoverResultPath(fact.resultId)}>
                          {t('takeover.openDetail')}
                        </Link>,
                      ] : undefined}
                    >
                      <List.Item.Meta
                        title={projectDisplayName(item, t('takeover.unnamedProject'))}
                        description={fact ? t('projects.takeoverSummary', {
                          workstreams: fact.workstreams ?? '—',
                          verified: fact.verifiedTasks ?? '—',
                          questions: fact.questions ?? '—',
                        }) : undefined}
                      />
                    </List.Item>
                  );
                }}
              />
            </Card>
          ) : null}

          {(activeProjects.length > 0 || takeoverProjects.length === 0) && (
            <Card data-testid="takeover-connected-projects" title={t('takeover.connectedTitle')}>
              {activeProjects.length === 0 ? (
                <EmptyState title={t('takeover.connectedEmpty')} description={t('takeover.guideNote')} />
              ) : (
                <List
                  size="small"
                  dataSource={activeProjects}
                  rowKey={(item) => item.key}
                  renderItem={(item) => (
                    <List.Item
                      actions={[
                        <Link key="plan" to={`${projectPath(item.key)}?tab=plan`}>
                          {t('takeover.openPlan')}
                        </Link>,
                        <Link key="knowledge" to={`${projectPath(item.key)}?tab=knowledge`}>
                          {t('takeover.openKnowledge')}
                        </Link>,
                      ]}
                    >
                      <List.Item.Meta
                        title={(
                          <Link to={projectPath(item.key)}>
                            {projectDisplayName(item, t('takeover.unnamedProject'))}
                          </Link>
                        )}
                        description={item.groupName ?? undefined}
                      />
                    </List.Item>
                  )}
                />
              )}
            </Card>
          )}
        </Flex>
      )}
    </div>
  );
}
