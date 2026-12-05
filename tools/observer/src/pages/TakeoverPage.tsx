import { useQuery } from '@tanstack/react-query';
import { Alert, Card, Col, Flex, List, Row, Space, Spin, Statistic, Tag, Typography } from 'antd';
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

  return (
    <Card
      data-testid="takeover-result-detail"
      title={(
        <Space wrap>
          <Typography.Text strong>{title}</Typography.Text>
          <Tag color="processing">{t('display.healthStatus.info.label')}</Tag>
        </Space>
      )}
      extra={recordedTime ? (
        <Typography.Text type="secondary">
          {t('takeover.recordedAt', { time: recordedTime })}
        </Typography.Text>
      ) : null}
    >
      <Flex vertical gap={16}>
        <Row gutter={[16, 16]}>
          <Col xs={24} sm={8}>
            <Statistic
              title={t('takeover.metricWorkstreams')}
              value={takeover.workstreams ?? '—'}
            />
          </Col>
          <Col xs={24} sm={8}>
            <Statistic
              title={t('takeover.metricVerified')}
              value={takeover.verifiedTasks ?? '—'}
            />
          </Col>
          <Col xs={24} sm={8}>
            <Statistic
              title={t('takeover.metricQuestions')}
              value={takeover.questions ?? '—'}
            />
          </Col>
        </Row>

        {takeover.verifiedTasks === 0 ? (
          <Alert
            type="info"
            showIcon
            message={t('projects.noVerifiedAfterTakeover')}
          />
        ) : null}

        {typeof takeover.questions === 'number' && takeover.questions > 0 ? (
          <Typography.Text type="secondary">
            {t('takeover.pendingQuestionsNote', { count: takeover.questions })}
          </Typography.Text>
        ) : null}

        <Space wrap size={16}>
          <Link to="/inbox">{t('takeover.reviewQuestions')}</Link>
          <Link to="/projects">{t('takeover.backToProjects')}</Link>
        </Space>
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
      style={{ display: 'flex', flexDirection: 'column', gap: 16 }}
    >
      <PageHeader
        title={t('nav.takeover')}
        subtitle={t('takeover.subtitle')}
      />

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
              message={t('takeover.resultNotFound')}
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
                        title={(
                          <Space wrap>
                            <span>{projectDisplayName(item, t('takeover.unnamedProject'))}</span>
                            <Tag color="processing">{t('display.healthStatus.info.label')}</Tag>
                          </Space>
                        )}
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

          <Card data-testid="takeover-connected-projects" title={t('takeover.connectedTitle')}>
            {activeProjects.length === 0 && takeoverProjects.length === 0 ? (
              <EmptyState title={t('takeover.connectedEmpty')} description={t('takeover.guideNote')} />
            ) : activeProjects.length === 0 ? (
              <Typography.Text type="secondary">{t('takeover.guideNote')}</Typography.Text>
            ) : (
              <Flex vertical gap={12}>
                <Typography.Text type="secondary">{t('takeover.guideNote')}</Typography.Text>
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
                          <Space wrap>
                            <Link to={projectPath(item.key)}>
                              {projectDisplayName(item, t('takeover.unnamedProject'))}
                            </Link>
                            <Tag color="success">{t('takeover.activeBadge')}</Tag>
                          </Space>
                        )}
                        description={item.groupName ?? undefined}
                      />
                    </List.Item>
                  )}
                />
              </Flex>
            )}
          </Card>
        </Flex>
      )}
    </div>
  );
}
