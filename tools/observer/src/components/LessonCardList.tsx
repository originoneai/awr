import { Flex, List, Space, Tag, Typography } from 'antd';
import type { TFunction } from 'i18next';
import { useTranslation } from 'react-i18next';
import type { LessonItem } from '../lib/types';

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
  items: LessonItem[];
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
        const stage = stageLabel(item.stage, t);
        const title = revoked
          ? t('plan.detail.lessonsWithdrawnTitle')
          : (item.content?.title ?? item.title ?? t('plan.detail.lessonsTitle'));
        const whenToUse = item.content?.when_to_use ?? item.applicable_when;
        const notApplicable = item.content?.not_applicable ?? item.not_applicable_when;
        const observedResult = item.content?.observed_result ?? item.result;
        const authorName = item.author?.display_name ?? null;

        return (
          <List.Item data-testid={`lesson-item-${item.lesson_id}`}>
            <Flex vertical gap={6} style={{ width: '100%' }}>
              <Flex justify="space-between" align="center" wrap gap={8}>
                <Typography.Text strong>{title}</Typography.Text>
                <Space size={4} wrap>
                  <Tag color={stage.color}>{stage.text}</Tag>
                  {revoked ? <Tag>{t('plan.detail.lessonsRevoked')}</Tag> : null}
                  {item.recheck_required ? (
                    <Tag color="warning">{t('plan.detail.lessonsRecheckRequired')}</Tag>
                  ) : null}
                  {typeof item.not_applicable_count === 'number' && item.not_applicable_count > 0 ? (
                    <Tag>{t('plan.detail.lessonsNotApplicableCount', { count: item.not_applicable_count })}</Tag>
                  ) : null}
                </Space>
              </Flex>

              {revoked ? (
                <Typography.Text type="secondary">{t('plan.detail.lessonsWithdrawnNote')}</Typography.Text>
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
                    <Typography.Text type="warning">{item.recheck_reason}</Typography.Text>
                  ) : null}
                  {item.disposition ? (
                    <Typography.Text type="secondary">{item.disposition}</Typography.Text>
                  ) : null}
                </Flex>
              )}

              {(authorName || item.source_title) ? (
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
