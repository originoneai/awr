import { Flex, List, Space, Tag, Typography } from 'antd';
import type { TFunction } from 'i18next';
import { useTranslation } from 'react-i18next';
import type { LessonItem } from '../lib/types';

export interface LessonOutcomeBreakdown {
  passed?: number | null;
  verified?: number | null;
  failed?: number | null;
  unknown?: number | null;
}

export interface EnrichedLessonItem extends LessonItem {
  suspended?: boolean;
  adopted_count?: number | null;
  adjusted_count?: number | null;
  display_count?: number | null;
  passed_count?: number;
  outcomes?: LessonOutcomeBreakdown | null;
  revocation_reason?: string | null;
  affected_work_count?: number | null;
  affected_work_titles?: string[] | null;
  affected_works?: Array<{ work_id?: string; title?: string | null }> | null;
}

function positiveCount(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? Math.floor(value) : null;
}

function stageLabel(stage: string, t: TFunction): { text: string; color?: string } {
  switch (stage) {
    case 'candidate':
      return { text: t('plan.detail.lessonsStage.candidate'), color: 'processing' };
    case 'project':
      return { text: t('plan.detail.lessonsStage.project'), color: 'success' };
    case 'team_rule':
      return { text: t('plan.detail.lessonsStage.team_rule'), color: 'warning' };
    case 'group':
      return { text: t('plan.detail.lessonsStage.group'), color: 'warning' };
    default:
      return { text: t('plan.detail.lessonsStage.project') };
  }
}

export function LessonCardList({
  items,
  testId = 'lesson-card-list',
}: {
  items: EnrichedLessonItem[];
  testId?: string;
}) {
  const { t } = useTranslation();

  return (
    <List
      data-testid={testId}
      size="small"
      dataSource={items}
      rowKey={(item) => item.lesson_id}
      renderItem={(item) => {
        const revoked = item.status === 'revoked' || item.state === 'revoked';
        const suspended = Boolean(item.recheck_required || item.suspended);
        const stage = stageLabel(item.stage, t);
        const title = revoked
          ? t('plan.detail.lessonsWithdrawnTitle')
          : (item.content?.title ?? item.title ?? t('plan.detail.lessonsTitle'));
        const whenToUse = item.content?.when_to_use ?? item.applicable_when;
        const notApplicable = item.content?.not_applicable ?? item.not_applicable_when;
        const observedResult = item.content?.observed_result ?? item.result;
        const authorName = item.author?.display_name ?? null;

        const adoptedCount = positiveCount(item.adopted_count);
        const adjustedCount = positiveCount(item.adjusted_count);
        const notApplicableCount = positiveCount(item.not_applicable_count);
        const displayCount = positiveCount(item.display_count);
        const outcomes = item.outcomes ?? null;
        const verifiedCount = positiveCount(outcomes?.verified);
        const passedCount = positiveCount(outcomes?.passed ?? item.passed_count);
        const failedCount = positiveCount(outcomes?.failed);
        const hasMetrics = !revoked && (
          adoptedCount !== null
          || adjustedCount !== null
          || (notApplicableCount !== null && notApplicableCount > 0)
          || displayCount !== null
          || verifiedCount !== null
          || passedCount !== null
          || (failedCount !== null && failedCount > 0)
        );
        const affectedTitles = (item.affected_work_titles ?? [])
          .filter((entry): entry is string => typeof entry === 'string' && entry.trim().length > 0);
        const affectedCount = positiveCount(item.affected_work_count);

        return (
          <List.Item data-testid={`lesson-item-${item.lesson_id}`}>
            <Flex vertical gap={6} style={{ width: '100%' }}>
              <Flex justify="space-between" align="center" wrap gap={8}>
                <Typography.Text strong>{title}</Typography.Text>
                <Space size={4} wrap>
                  <Tag color={stage.color}>{stage.text}</Tag>
                  {revoked ? <Tag>{t('plan.detail.lessonsRevoked')}</Tag> : null}
                  {!revoked && suspended ? (
                    <Tag color="warning" data-testid="lesson-recheck-badge">
                      {t('plan.detail.lessonsSuspendedRecheck')}
                    </Tag>
                  ) : null}
                  {!revoked && notApplicableCount !== null && notApplicableCount > 0 ? (
                    <Tag>{t('plan.detail.lessonsNotApplicableCount', { count: notApplicableCount })}</Tag>
                  ) : null}
                </Space>
              </Flex>

              {revoked ? (
                <Flex vertical gap={4}>
                  <Typography.Text type="secondary">{t('plan.detail.lessonsWithdrawnNote')}</Typography.Text>
                  {item.revocation_reason ? (
                    <Typography.Text type="secondary" data-testid="lesson-revocation-reason">
                      {t('plan.detail.lessonsRevocationReason', { reason: item.revocation_reason })}
                    </Typography.Text>
                  ) : null}
                  {affectedTitles.length > 0 ? (
                    <Typography.Text type="secondary" data-testid="lesson-affected-works">
                      {t('plan.detail.lessonsAffectedWorks', { works: affectedTitles.join(t('common.listSeparator')) })}
                    </Typography.Text>
                  ) : affectedCount !== null && affectedCount > 0 ? (
                    <Typography.Text type="secondary" data-testid="lesson-affected-works">
                      {t('plan.detail.lessonsAffectedWorkCount', { count: affectedCount })}
                    </Typography.Text>
                  ) : null}
                </Flex>
              ) : (
                <Flex vertical gap={4}>
                  {whenToUse ? (
                    <Typography.Text>
                      <Typography.Text type="secondary">{t('plan.detail.lessonsWhenToUse')}: </Typography.Text>
                      {whenToUse}
                    </Typography.Text>
                  ) : null}
                  {notApplicable ? (
                    <Typography.Text>
                      <Typography.Text type="secondary">{t('plan.detail.lessonsNotApplicable')}: </Typography.Text>
                      {notApplicable}
                    </Typography.Text>
                  ) : null}
                  {observedResult ? (
                    <Typography.Text>
                      <Typography.Text type="secondary">{t('plan.detail.lessonsObservedResult')}: </Typography.Text>
                      {observedResult}
                    </Typography.Text>
                  ) : null}
                  {item.recheck_reason ? (
                    <Typography.Text type="warning" data-testid="lesson-recheck-reason">
                      {t('plan.detail.lessonsRecheckReasonLabel')}: {item.recheck_reason}
                    </Typography.Text>
                  ) : null}
                  {item.disposition ? (
                    <Typography.Text type="secondary">{item.disposition}</Typography.Text>
                  ) : null}
                  {hasMetrics ? (
                    <Space size={6} wrap data-testid="lesson-metrics">
                      {adoptedCount !== null ? (
                        <Tag color="success">{t('plan.detail.lessonsAdoptedCount', { count: adoptedCount })}</Tag>
                      ) : null}
                      {adjustedCount !== null ? (
                        <Tag color="processing">{t('plan.detail.lessonsAdjustedCount', { count: adjustedCount })}</Tag>
                      ) : null}
                      {displayCount !== null ? (
                        <Tag color="default">{t('plan.detail.lessonsDisplayCount', { count: displayCount })}</Tag>
                      ) : null}
                      {verifiedCount !== null ? (
                        <Tag color="success">{t('plan.detail.lessonsOutcomeVerified', { count: verifiedCount })}</Tag>
                      ) : passedCount !== null ? (
                        <Tag color="success">{t('plan.detail.lessonsOutcomePassed', { count: passedCount })}</Tag>
                      ) : null}
                      {failedCount !== null && failedCount > 0 ? (
                        <Tag color="error">{t('plan.detail.lessonsOutcomeFailed', { count: failedCount })}</Tag>
                      ) : null}
                    </Space>
                  ) : null}
                </Flex>
              )}

              {!revoked && (authorName || item.source_title) ? (
                <Space size={12} wrap>
                  {authorName ? (
                    <Typography.Text type="secondary">
                      {t('plan.detail.lessonsAuthor', { name: authorName })}
                    </Typography.Text>
                  ) : null}
                  {item.source_title ? (
                    <Typography.Text type="secondary">
                      {t('plan.detail.lessonsSource', { source: item.source_title })}
                    </Typography.Text>
                  ) : null}
                </Space>
              ) : null}
            </Flex>
          </List.Item>
        );
      }}
    />
  );
}
