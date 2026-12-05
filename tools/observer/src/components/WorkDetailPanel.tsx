import { useQuery, type UseQueryResult } from '@tanstack/react-query';
import {
  Alert,
  Card,
  Descriptions,
  Empty,
  Flex,
  List,
  Space,
  Spin,
  Tabs,
  Tag,
  Typography,
} from 'antd';
import { useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router';
import { LastReportText } from './LastReportText';
import { LessonCardList } from './LessonCardList';
import { WorkProgress } from './WorkProgress';
import { ProgressReport } from './ProgressReport';
import { NotReportedYet, ObservationEmpty, ObservationForbidden, PartialFailure } from './states';
import { FieldLabel, ObservationValue } from './ObservationValue';
import { absoluteTimeText, deriveWorkState, describeProgressReport, documentLabel, workLabel } from '../core/observation';
import { RecentChanges } from './RecentChanges';
import { WorkResponsibility } from './WorkResponsibility';
import { DependencyObservations } from './DependencyObservations';
import { isAuthError } from '../lib/api';
import { activityQueryOptions, lessonsListQueryOptions, reviewQueryOptions, workSnapshotQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import type {
  AcceptanceEvidence,
  LessonsListData,
  ReviewData,
  StructuredWaits,
  TeamActivityResponse,
  TeamReadResponse,
  TeamWork,
  WorkContractValue,
  WorkSnapshotData,
} from '../lib/types';

type SnapshotQuery = UseQueryResult<TeamReadResponse<WorkSnapshotData>, unknown>;
type ReviewQuery = UseQueryResult<TeamReadResponse<ReviewData>, unknown>;
type ActivityQuery = UseQueryResult<TeamActivityResponse, unknown>;
type LessonsQuery = UseQueryResult<TeamReadResponse<LessonsListData>, unknown>;

type AcceptanceStatusKey = 'supported' | 'failed' | 'waiting' | 'no_bound_check' | 'not_started' | 'unknown';
type AcceptanceReasonKey =
  | 'bound_checks_passed_and_review_approved'
  | 'bound_check_failed'
  | 'review_returned'
  | 'awaiting_current_candidate'
  | 'facts_truncated'
  | 'awaiting_review_approval'
  | 'awaiting_bound_checks'
  | 'no_bound_check'
  | 'work_not_started'
  | 'work_inactive';
type CheckOutcomeKey = 'passed' | 'failed' | 'running' | 'unknown' | 'not_recorded';
type WaitKindKey = 'person' | 'group' | 'external_party';

const ACCEPTANCE_STATUS_COLORS: Record<AcceptanceStatusKey, string | undefined> = {
  supported: 'success',
  failed: 'error',
  waiting: 'warning',
  no_bound_check: undefined,
  not_started: undefined,
  unknown: undefined,
};

const ACCEPTANCE_REASONS = new Set<AcceptanceReasonKey>([
  'bound_checks_passed_and_review_approved',
  'bound_check_failed',
  'review_returned',
  'awaiting_current_candidate',
  'facts_truncated',
  'awaiting_review_approval',
  'awaiting_bound_checks',
  'no_bound_check',
  'work_not_started',
  'work_inactive',
]);

const CHECK_OUTCOMES = new Set<CheckOutcomeKey>(['passed', 'failed', 'running', 'unknown', 'not_recorded']);
const WAIT_KINDS = new Set<WaitKindKey>(['person', 'group', 'external_party']);

function Measured({ value, testId, field }: { value: unknown; testId?: string; field?: string }) {
  return <ObservationValue value={value} testId={testId} field={field} />;
}

function ContractValues({ values }: { values?: WorkContractValue[] }) {
  const { t } = useTranslation();
  if (!values) return <Measured value={null} />;
  if (values.length === 0) {
    return <Typography.Text type="secondary">{t('workbench.detail.none')}</Typography.Text>;
  }
  return (
    <List
      size="small"
      dataSource={values}
      renderItem={(value) => (
        <List.Item>
          <ObservationValue value={value} />
        </List.Item>
      )}
    />
  );
}

function GoalValues({ values, project }: { values?: WorkContractValue[]; project: string }) {
  const { t } = useTranslation();
  if (!values) return <Measured value={null} />;
  if (values.length === 0) {
    return <Typography.Text type="secondary">{t('workbench.detail.none')}</Typography.Text>;
  }
  return (
    <Space wrap size={[6, 6]} style={{ marginTop: 6, marginBottom: 12, display: 'flex' }}>
      {values.map((value, idx) => {
        const text = typeof value === 'string' ? value.trim() : null;
        if (text && /^[A-Za-z0-9][A-Za-z0-9_.-]{1,64}$/.test(text)) {
          return (
            <Link key={`${text}-${idx}`} to={`/projects/${encodeURIComponent(project)}?tab=knowledge`}>
              <Tag>{text}</Tag>
            </Link>
          );
        }
        return <ObservationValue key={idx} value={value} />;
      })}
    </Space>
  );
}

function StructuredWaitsSection({ waits }: { waits?: StructuredWaits | null }) {
  const { t, i18n } = useTranslation();
  if (!waits || waits.status !== 'provided' || !waits.items || waits.items.length === 0) return null;
  return (
    <section data-testid="work-structured-waits">
      <Flex justify="space-between" align="baseline" wrap gap={8}>
        <Typography.Title level={5} style={{ marginBottom: 4 }}>{t('plan.detail.waitsTitle')}</Typography.Title>
        <Typography.Text type="secondary">{t('plan.detail.waitsDeclaredNote')}</Typography.Text>
      </Flex>
      <List
        size="small"
        dataSource={waits.items}
        renderItem={(item, idx) => {
          const kindKey: WaitKindKey = WAIT_KINDS.has(item.waiting_on.kind)
            ? item.waiting_on.kind
            : 'external_party';
          const sinceLabel = absoluteTimeText(item.since_unix_ms, { language: i18n.language }).text;
          return (
            <List.Item key={`${item.waiting_on.name}-${idx}`}>
              <Flex vertical gap={4} style={{ width: '100%' }}>
                <Space size={6} wrap>
                  <Tag color="warning">{t(`plan.detail.waitsKind.${kindKey}`)}</Tag>
                  <Typography.Text strong>{item.waiting_on.name}</Typography.Text>
                  <Typography.Text type="secondary">
                    {t('plan.detail.waitsSince', { time: sinceLabel })}
                  </Typography.Text>
                </Space>
                <Typography.Text>{item.what}</Typography.Text>
                <Typography.Text type="secondary">
                  {t('plan.detail.waitsReleaseCondition', { condition: item.release_condition })}
                </Typography.Text>
              </Flex>
            </List.Item>
          );
        }}
      />
    </section>
  );
}

function AcceptanceEvidenceSection({ evidence }: { evidence?: AcceptanceEvidence | null }) {
  const { t } = useTranslation();
  if (!evidence || evidence.status !== 'provided' || !evidence.items || evidence.items.length === 0) return null;
  return (
    <div data-testid="work-acceptance-evidence" style={{ marginTop: 12 }}>
      <div style={{ marginBottom: 6 }}>
        <Typography.Text strong>{t('plan.detail.acceptanceEvidenceTitle')}</Typography.Text>
      </div>
      {evidence.facts_truncated ? (
        <Alert
          type="info"
          showIcon
          style={{ marginBottom: 8 }}
          message={t('plan.detail.acceptanceEvidenceTruncated')}
        />
      ) : null}
      <List
        size="small"
        dataSource={evidence.items}
        renderItem={(item, idx) => {
          const statusKey: AcceptanceStatusKey = item.status in ACCEPTANCE_STATUS_COLORS
            ? (item.status as AcceptanceStatusKey)
            : 'unknown';
          const reasonText = ACCEPTANCE_REASONS.has(item.reason as AcceptanceReasonKey)
            ? t(`plan.detail.acceptanceEvidenceReason.${item.reason as AcceptanceReasonKey}`)
            : null;
          const outcomeCounts = new Map<CheckOutcomeKey, number>();
          for (const check of item.checks) {
            const key: CheckOutcomeKey = CHECK_OUTCOMES.has(check.outcome as CheckOutcomeKey)
              ? (check.outcome as CheckOutcomeKey)
              : 'unknown';
            outcomeCounts.set(key, (outcomeCounts.get(key) ?? 0) + 1);
          }
          return (
            <List.Item key={`${item.criterion}-${idx}`}>
              <Flex vertical gap={4} style={{ width: '100%' }}>
                <Flex justify="space-between" align="center" wrap gap={8}>
                  <Typography.Text strong>{item.criterion}</Typography.Text>
                  <Tag color={ACCEPTANCE_STATUS_COLORS[statusKey]}>
                    {t(`plan.detail.acceptanceEvidenceStatus.${statusKey}`)}
                  </Tag>
                </Flex>
                {reasonText ? <Typography.Text type="secondary">{reasonText}</Typography.Text> : null}
                <Space size={6} wrap>
                  {item.examples_count > 0 ? (
                    <Typography.Text type="secondary">
                      {t('plan.detail.acceptanceEvidenceExamples', {
                        count: item.examples_count,
                        positive: item.positive_examples,
                        negative: item.negative_examples,
                      })}
                    </Typography.Text>
                  ) : null}
                  {[...outcomeCounts.entries()].map(([outcome, count]) => (
                    <Tag
                      key={outcome}
                      color={outcome === 'passed' ? 'success' : outcome === 'failed' ? 'error' : undefined}
                    >
                      {t(`plan.detail.acceptanceCheckOutcome.${outcome}`)} × {count}
                    </Tag>
                  ))}
                </Space>
              </Flex>
            </List.Item>
          );
        }}
      />
    </div>
  );
}

function Requirements({ query, project }: { query: SnapshotQuery; project: string }) {
  const { t, i18n } = useTranslation();
  const data = query.data?.result.data;
  if (query.isPending) return <Spin />;
  if (query.isError) {
    return <PartialFailure errorCode={(query.error as { code?: string }).code}><div /></PartialFailure>;
  }
  const contract = data?.visible_contract ?? data?.published_contract;
  const state = deriveWorkState({ language: i18n.language, readState: 'ready', snapshot: data });
  const report = describeProgressReport(data?.observation?.progress, { language: i18n.language, finished: state.lastReport.finished });
  const runtimeState = data?.runtime?.state ?? data?.observation?.runtime?.state;
  return (
    <Flex vertical gap={16}>
      <Descriptions
        size="small"
        column={1}
        items={[
          {
            key: 'runtime',
            label: t('plan.detail.runtimeState'),
            children: <Measured testId="plan-runtime-state" value={runtimeState} field="runtime_state" />,
          },
          {
            key: 'guidance',
            label: t('plan.detail.guidance'),
            children: <Typography.Text data-testid="plan-guidance" data-reporter-text={state.next.kind === 'reported' ? '' : undefined}>{state.next.text}</Typography.Text>,
          },
          {
            key: 'report',
            label: t('plan.detail.lastReport'),
            children: <LastReportText report={state.lastReport} testId={`last-report-${data?.work_id ?? ''}`} />,
          },
        ]}
      />

      <section>
        <Typography.Title level={5}>{t('workbench.detail.goalsAcceptance')}</Typography.Title>
        <div style={{ marginBottom: 12 }}>
          <div style={{ marginBottom: 4 }}><Typography.Text strong>{t('workbench.detail.goals')}</Typography.Text></div>
          <GoalValues values={contract?.goals} project={project} />
        </div>
        <div>
          <div style={{ marginBottom: 4 }}><Typography.Text strong>{t('workbench.detail.acceptance')}</Typography.Text></div>
          <ContractValues values={contract?.acceptance} />
          <AcceptanceEvidenceSection evidence={data?.acceptance_evidence} />
        </div>
      </section>
      <StructuredWaitsSection waits={data?.observation?.structured_waits} />
      <section>
        <Typography.Title level={5}>{t('plan.detail.requiredSpecs')}</Typography.Title>
        {data?.required_specs ? (
          <List
            size="small"
            dataSource={data.required_specs}
            renderItem={(spec, index) => (
              <List.Item>
                <Flex vertical style={{ minWidth: 0 }}>
                  <Link to={`/projects/${encodeURIComponent(project)}?tab=knowledge`}>
                    <Typography.Text strong data-testid="required-spec-name" style={{ color: 'var(--craft-color-accent)' }}>
                      {documentLabel(spec.path, { language: i18n.language, position: index + 1 }).text}
                    </Typography.Text>
                  </Link>
                  <Typography.Text type="secondary" data-testid="required-spec-text">
                    {t('plan.detail.materialReference')}
                  </Typography.Text>
                </Flex>
              </List.Item>
            )}
          />
        ) : <Measured value={null} />}
      </section>
      <section>
        <Typography.Title level={5}>{t('workbench.detail.currentOutcome')}</Typography.Title>
        {report.kind === 'reported'
          ? <ProgressReport report={report} />
          : data?.observation ? <NotReportedYet /> : <Measured value={null} />}
      </section>
    </Flex>
  );
}

function ReviewOutcomes({ query, roundId, currentRoundId }: { query: ReviewQuery; roundId: string | null; currentRoundId: string | null }) {
  const { t, i18n } = useTranslation();
  if (!roundId) {
    return (
      <Empty
        data-testid="review-round-unavailable"
        description={i18n.language.startsWith('zh') ? '该任务尚未提交复核记录。' : 'No review round has been submitted for this task yet.'}
      />
    );
  }
  if (query.isPending) return <Spin />;
  if (query.isError) {
    return <PartialFailure errorCode={(query.error as { code?: string }).code}><div /></PartialFailure>;
  }
  const review = query.data?.result.data.review;
  if (!review) {
    return <Empty data-testid="review-absent" description={t('plan.detail.reviewAbsent')} />;
  }
  return (
    <div data-testid="plan-review">
      {currentRoundId && roundId !== currentRoundId ? (
        <Typography.Paragraph type="secondary" data-testid="plan-historical-review">
          {t('plan.detail.historicalReviewSelected')}
        </Typography.Paragraph>
      ) : null}
      <List
        size="small"
        dataSource={review.decisions}
        rowKey="decision_id"
        renderItem={(decision) => (
          <List.Item>
            <Space wrap data-testid={`review-decision-${decision.decision_id}`}>
              <ObservationValue testId="review-decision-code" value={decision.decision} field="decision" />
              <ObservationValue value={decision.approval_basis} field="approval_basis" />
              <ObservationValue value={decision.independence_kind} field="independence_kind" />
              <Typography.Text type="secondary">
                <FieldLabel field="human_approval" />: <ObservationValue value={decision.human_approval} />
              </Typography.Text>
            </Space>
          </List.Item>
        )}
      />

      <Typography.Paragraph type="secondary">
        {t('state.placeholder.title')} — {t('plan.detail.deliveryPending')}
      </Typography.Paragraph>
    </div>
  );
}

function History({ query, project, workId }: { query: ActivityQuery; project: string; workId: string | null }) {
  const { t } = useTranslation();
  const data = query.data?.data;
  const errorCode = (query.error as { code?: string } | null)?.code;
  const viewAllHref = `/activity?project=${encodeURIComponent(project)}${workId ? `&work=${encodeURIComponent(workId)}` : ''}`;
  let content: ReactNode = <Spin />;
  if (errorCode === 'Unsupported') {
    content = <Empty data-testid="activity-unavailable" description={t('projectOverview.activity.unavailable')} />;
  } else if (query.error) {
    content = <PartialFailure errorCode={errorCode}><div /></PartialFailure>;
  } else if (data) {
    content = data.items.length === 0
      ? <ObservationEmpty />
      : <RecentChanges items={data.items} maxSteps={10} viewAllHref={viewAllHref} testId="plan-recent-changes" />;
  }
  return (
    <div data-testid="plan-history">
      {content}
      {data?.next_cursor != null
        ? <Alert type="info" showIcon message={t('projectOverview.activity.earlier')} />
        : null}
    </div>
  );
}

function WorkLessons({ query }: { query: LessonsQuery }) {
  const { t } = useTranslation();
  const errorCode = (query.error as { code?: string } | null)?.code;
  if (query.isPending) return <Spin />;
  if (errorCode === 'Unsupported') {
    return <Empty data-testid="work-lessons-unavailable" description={t('plan.detail.lessonsUnavailable')} />;
  }
  if (query.isError) {
    return <PartialFailure errorCode={errorCode}><div /></PartialFailure>;
  }
  const items = query.data?.result.data.items ?? [];
  if (items.length === 0) {
    return <Empty data-testid="work-lessons-empty" description={t('plan.detail.lessonsEmpty')} />;
  }
  return (
    <div data-testid="work-lessons">
      <LessonCardList items={items} testId="work-lessons-list" />
    </div>
  );
}

/** The required project material and its current availability. */
function SourceState({ query }: { query: SnapshotQuery }) {
  const { t, i18n } = useTranslation();
  if (query.isPending) return <Spin />;
  if (query.isError) return null;
  const data = query.data?.result.data;
  return (
    <div data-testid="source-state-card">
      <Alert
        type={data?.context_complete === true ? 'success' : 'info'}
        showIcon
        message={t(data?.context_complete === true ? 'plan.detail.materialReady' : 'plan.detail.materialIncomplete')}
      />
      <List
        size="small"
        dataSource={data?.required_specs ?? []}
        renderItem={(spec, index) => <List.Item>{documentLabel(spec.path, { language: i18n.language, position: index + 1 }).text}</List.Item>}
      />
    </div>
  );
}

export function WorkDetailPanel({
  project,
  work,
  reviewRoundId,
}: {
  project: string;
  work?: TeamWork;
  reviewRoundId: string | null;
}) {
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const [activeTab, setActiveTab] = useState('requirements');
  const workId = work?.key ?? null;
  const snapshot = useQuery(workSnapshotQueryOptions(
    work ? project : null,
    workId ?? '',
    work?.workstream_id ?? '',
    revoked,
  ));
  const currentRoundId = snapshot.isSuccess && snapshot.data.result.data.work_id === workId
    ? snapshot.data.result.data.observation?.collaboration?.review?.id ?? null
    : null;
  const selectedRoundId = reviewRoundId ?? currentRoundId;
  const review = useQuery(reviewQueryOptions(work ? project : null, workId, selectedRoundId, revoked));
  const activity = useQuery(activityQueryOptions(work ? project : null, revoked, workId ?? undefined));
  const lessons = useQuery(lessonsListQueryOptions(
    work ? project : null,
    workId,
    revoked,
    Boolean(work) && activeTab === 'lessons',
  ));

  // Only the work-level read decides the whole panel's access: a Forbidden
  // from a review round of another work (stale/mistyped deep link) or from
  // the activity log must not blank requirements and source state. Those
  // failures stay inside their own tabs as product-language partial failures.
  if (revoked || isAuthError(snapshot.error)) {
    return <ObservationForbidden />;
  }
  if (!work) {
    return (
      <Card data-testid="plan-detail">
        <Typography.Text type="secondary">{t('plan.selectWork')}</Typography.Text>
      </Card>
    );
  }
  return (
    <Flex vertical gap={16} style={{ minWidth: 0 }}>
      <Card data-testid="plan-detail">
        <Flex vertical gap={12}>
          <div>
            <Typography.Title level={3} style={{ marginTop: 0 }}>{workLabel(work.title, { language: i18n.language, recordedTitle: true }).text}</Typography.Title>
            <Space wrap>
              <WorkProgress work={work} query={snapshot} testId="plan-detail-status" />
            </Space>
          </div>
          <Tabs
            activeKey={activeTab}
            onChange={setActiveTab}
            items={[
              {
                key: 'requirements',
                label: t('plan.detail.requirements'),
                children: <Requirements query={snapshot} project={project} />,
              },
              {
                key: 'responsibility',
                label: t('collaboration.people'),
                children: snapshot.isPending ? <Spin /> : snapshot.isError || !snapshot.data
                  ? <PartialFailure><div /></PartialFailure>
                  : <WorkResponsibility key={work.key} project={project} workId={work.key} snapshot={snapshot.data.result.data} />,
              },
              {
                key: 'dependencies',
                label: t('collaboration.list'),
                children: <DependencyObservations key={work.key} project={project} workId={work.key} />,
              },
              {
                key: 'outcomes',
                label: t('plan.detail.outcomes'),
                children: <ReviewOutcomes query={review} roundId={selectedRoundId} currentRoundId={currentRoundId} />,
              },
              {
                key: 'lessons',
                label: t('plan.detail.lessons'),
                children: <WorkLessons query={lessons} />,
              },
              {
                key: 'history',
                label: t('plan.detail.history'),
                children: <History query={activity} project={project} workId={workId} />,
              },
            ]}
          />
        </Flex>
      </Card>
      <SourceState query={snapshot} />
    </Flex>
  );
}
