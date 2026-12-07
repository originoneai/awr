import { useQuery, type UseQueryResult } from '@tanstack/react-query';
import {
  Alert,
  Flex,
  List,
  Space,
  Spin,
  Tag,
  Typography,
} from 'antd';
import { useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router';
import { absoluteTimeText, deriveWorkState, describeProgressReport, documentLabel, workLabel } from '../core/observation';
import { isAuthError } from '../lib/api';
import { activityQueryOptions, lessonsListQueryOptions, reviewQueryOptions, workSnapshotQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import type {
  AcceptanceEvidence,
  AcceptanceEvidenceItem,
  LessonsListData,
  ReviewData,
  StructuredWaits,
  TeamActivityResponse,
  TeamReadResponse,
  TeamWork,
  WorkContractValue,
  WorkSnapshotData,
} from '../lib/types';
import { DependencyObservations } from './DependencyObservations';
import { DetailPanel, type DetailPanelTab } from './display/DetailPanel';
import { Notice } from './display/Notice';
import { LastReportText } from './LastReportText';
import { LessonCardList } from './LessonCardList';
import { FieldLabel, ObservationValue } from './ObservationValue';
import { ProgressReport } from './ProgressReport';
import { RecentChanges } from './RecentChanges';
import { NotReportedYet, ObservationForbidden, PartialFailure } from './states';
import { WorkProgress } from './WorkProgress';
import { WorkResponsibility } from './WorkResponsibility';
import './WorkDetailPanel.css';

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

function GoalValues({ values, project }: { values?: WorkContractValue[]; project: string }) {
  if (!values || values.length === 0) return null;
  return (
    <div className="work-detail-goals-row">
      {values.map((value, idx) => {
        const text = typeof value === 'string' ? value.trim() : null;
        if (text && /^[A-Za-z0-9][A-Za-z0-9_.-]{1,64}$/.test(text)) {
          return (
            <Link key={`${text}-${idx}`} to={`/goals/${encodeURIComponent(text)}?scope=${encodeURIComponent(project)}`}>
              <Tag>{text}</Tag>
            </Link>
          );
        }
        return <ObservationValue key={idx} value={value} />;
      })}
    </div>
  );
}

function StructuredWaitsSection({ waits }: { waits?: StructuredWaits | null }) {
  const { t, i18n } = useTranslation();
  if (!waits || waits.status !== 'provided' || !waits.items || waits.items.length === 0) return null;
  return (
    <section className="work-detail-section" data-testid="work-structured-waits">
      <div className="work-detail-section-head">
        <h2 className="work-detail-section-title">{t('plan.detail.waitsTitle')}</h2>
        <span className="work-detail-section-note">{t('plan.detail.waitsDeclaredNote')}</span>
      </div>
      <ul className="work-detail-list">
        {waits.items.map((item, idx) => {
          const kindKey: WaitKindKey = WAIT_KINDS.has(item.waiting_on.kind)
            ? item.waiting_on.kind
            : 'external_party';
          const sinceLabel = absoluteTimeText(item.since_unix_ms, { language: i18n.language }).text;
          return (
            <li key={`${item.waiting_on.name}-${idx}`} className="work-detail-list-item">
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
            </li>
          );
        })}
      </ul>
    </section>
  );
}

interface MergedAcceptanceRow {
  key: string;
  contractValue?: WorkContractValue;
  evidence?: AcceptanceEvidenceItem;
}

function mergeAcceptanceRows(
  criteria?: WorkContractValue[],
  evidence?: AcceptanceEvidence | null,
): MergedAcceptanceRow[] {
  const evidenceItems = evidence?.status === 'provided' && evidence.items ? evidence.items : [];
  const evidenceByKey = new Map<string, AcceptanceEvidenceItem[]>();
  for (const item of evidenceItems) {
    const normalized = item.criterion.trim();
    const bucket = evidenceByKey.get(normalized) ?? [];
    bucket.push(item);
    evidenceByKey.set(normalized, bucket);
  }

  const rows: MergedAcceptanceRow[] = [];
  const usedEvidence = new Set<AcceptanceEvidenceItem>();

  for (let idx = 0; idx < (criteria?.length ?? 0); idx += 1) {
    const value = criteria![idx];
    const normalized = typeof value === 'string' ? value.trim() : null;
    const matched = normalized ? evidenceByKey.get(normalized)?.find((item) => !usedEvidence.has(item)) : undefined;
    if (matched) usedEvidence.add(matched);
    rows.push({
      key: `criterion-${idx}`,
      contractValue: value,
      evidence: matched,
    });
  }

  for (let idx = 0; idx < evidenceItems.length; idx += 1) {
    const item = evidenceItems[idx];
    if (usedEvidence.has(item)) continue;
    rows.push({
      key: `evidence-${idx}`,
      evidence: item,
    });
  }

  return rows;
}

function MergedAcceptanceSection({
  criteria,
  evidence,
  contractAvailable,
}: {
  criteria?: WorkContractValue[];
  evidence?: AcceptanceEvidence | null;
  contractAvailable: boolean;
}) {
  const { t } = useTranslation();
  const hasEvidence = Boolean(evidence && evidence.status === 'provided' && evidence.items && evidence.items.length > 0);
  const rows = mergeAcceptanceRows(criteria, evidence);

  if (rows.length === 0) {
    if (contractAvailable) return null;
    return (
      <section className="work-detail-section">
        <h2 className="work-detail-section-title">{t('plan.detail.acceptanceTitle')}</h2>
        <Measured value={null} />
      </section>
    );
  }

  return (
    <section
      className="work-detail-section"
      data-testid={hasEvidence ? 'work-acceptance-evidence' : 'work-acceptance-section'}
    >
      <h2 className="work-detail-section-title">{t('plan.detail.acceptanceTitle')}</h2>
      {hasEvidence && evidence?.facts_truncated ? (
        <Notice tone="info">{t('plan.detail.acceptanceEvidenceTruncated')}</Notice>
      ) : null}
      <ul className="work-detail-list">
        {rows.map((row) => {
          const item = row.evidence;
          if (!item) {
            return (
              <li key={row.key} className="work-detail-list-item">
                <ObservationValue value={row.contractValue} />
              </li>
            );
          }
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
            <li key={row.key} className="work-detail-list-item">
              <div className="work-detail-list-row">
                <span className="work-detail-criterion-text">{item.criterion}</span>
                <Tag color={ACCEPTANCE_STATUS_COLORS[statusKey]}>
                  {t(`plan.detail.acceptanceEvidenceStatus.${statusKey}`)}
                </Tag>
              </div>
              {reasonText ? <Typography.Text type="secondary">{reasonText}</Typography.Text> : null}
              {item.examples_count > 0 || outcomeCounts.size > 0 ? (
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
              ) : null}
            </li>
          );
        })}
      </ul>
    </section>
  );
}

function ProgressTab({
  query,
  project,
  hideGoals,
}: {
  query: SnapshotQuery;
  project: string;
  hideGoals: boolean;
}) {
  const { t, i18n } = useTranslation();
  const data = query.data?.result.data;
  if (query.isPending) return <Spin />;
  if (query.isError) {
    return <PartialFailure errorCode={(query.error as { code?: string }).code}><div /></PartialFailure>;
  }
  const contract = data?.visible_contract ?? data?.published_contract;
  const state = deriveWorkState({ language: i18n.language, readState: 'ready', snapshot: data });
  const report = describeProgressReport(data?.observation?.progress, {
    language: i18n.language,
    finished: state.lastReport.finished,
  });
  const runtimeState = data?.runtime?.state ?? data?.observation?.runtime?.state;
  const requiredSpecs = data?.required_specs ?? [];
  const showSpecs = requiredSpecs.length > 0 || data?.context_complete === false;
  const showGoals = !hideGoals && Boolean(contract?.goals && contract.goals.length > 0);

  return (
    <div className="work-detail-stack">
      <div className="work-detail-facts-grid">
        <div className="work-detail-fact-item">
          <span className="work-detail-fact-label">{t('plan.detail.runtimeState')}</span>
          <div className="work-detail-fact-value">
            <Measured testId="plan-runtime-state" value={runtimeState} field="runtime_state" />
          </div>
        </div>
        <div className="work-detail-fact-item">
          <span className="work-detail-fact-label">{t('plan.detail.guidance')}</span>
          <div className="work-detail-fact-value">
            <Typography.Text
              data-testid="plan-guidance"
              data-reporter-text={state.next.kind === 'reported' ? '' : undefined}
            >
              {state.next.text}
            </Typography.Text>
          </div>
        </div>
        <div className="work-detail-fact-item">
          <span className="work-detail-fact-label">{t('plan.detail.lastReport')}</span>
          <div className="work-detail-fact-value">
            <LastReportText report={state.lastReport} testId={`last-report-${data?.work_id ?? ''}`} />
          </div>
        </div>
      </div>

      <StructuredWaitsSection waits={data?.observation?.structured_waits} />

      <MergedAcceptanceSection
        criteria={contract?.acceptance}
        evidence={data?.acceptance_evidence}
        contractAvailable={Boolean(contract)}
      />

      {showGoals ? (
        <section className="work-detail-section">
          <h2 className="work-detail-section-title">{t('workbench.detail.goals')}</h2>
          <GoalValues values={contract?.goals} project={project} />
        </section>
      ) : null}

      <section className="work-detail-section">
        <h2 className="work-detail-section-title">{t('workbench.detail.currentOutcome')}</h2>
        {report.kind === 'reported'
          ? <ProgressReport report={report} />
          : data?.observation ? <NotReportedYet /> : <Measured value={null} />}
      </section>

      {showSpecs ? (
        <section className="work-detail-section" data-testid="work-required-specs">
          <h2 className="work-detail-section-title">{t('plan.detail.requiredSpecs')}</h2>
          {data?.context_complete === false ? (
            <Notice tone="warning">{t('plan.detail.materialIncomplete')}</Notice>
          ) : null}
          {requiredSpecs.length > 0 ? (
            <ul className="work-detail-list">
              {requiredSpecs.map((spec, index) => (
                <li key={`${spec.path}-${index}`} className="work-detail-list-item">
                  <Link
                    to={`/projects/${encodeURIComponent(project)}?tab=knowledge`}
                    className="work-detail-spec-link"
                    data-testid="required-spec-name"
                  >
                    {documentLabel(spec.path, { language: i18n.language, position: index + 1 }).text}
                  </Link>
                  <span className="work-detail-section-note" data-testid="required-spec-text">
                    {t('plan.detail.materialReference')}
                  </span>
                </li>
              ))}
            </ul>
          ) : null}
        </section>
      ) : null}
    </div>
  );
}

function CollaborationTab({
  project,
  work,
  snapshot,
}: {
  project: string;
  work: TeamWork;
  snapshot: SnapshotQuery;
}) {
  const { t } = useTranslation();
  return (
    <div className="work-detail-stack">
      <section className="work-detail-section">
        <h2 className="work-detail-section-title">{t('plan.detail.responsibilityTitle')}</h2>
        {snapshot.isPending ? <Spin /> : snapshot.isError || !snapshot.data ? (
          <PartialFailure><div /></PartialFailure>
        ) : (
          <WorkResponsibility
            key={work.key}
            project={project}
            workId={work.key}
            snapshot={snapshot.data.result.data}
          />
        )}
      </section>
      <section className="work-detail-section">
        <h2 className="work-detail-section-title">{t('plan.detail.dependenciesTitle')}</h2>
        <DependencyObservations key={work.key} project={project} workId={work.key} />
      </section>
    </div>
  );
}

function ReviewOutcomes({
  query,
  roundId,
  currentRoundId,
}: {
  query: ReviewQuery;
  roundId: string | null;
  currentRoundId: string | null;
}) {
  const { t } = useTranslation();
  if (!roundId) {
    return (
      <p className="work-detail-muted" data-testid="review-round-unavailable">
        {t('plan.detail.reviewNotSubmitted')}
      </p>
    );
  }
  if (query.isPending) return <Spin />;
  if (query.isError) {
    return <PartialFailure errorCode={(query.error as { code?: string }).code}><div /></PartialFailure>;
  }
  const review = query.data?.result.data.review;
  if (!review) {
    return <p className="work-detail-muted" data-testid="review-absent">{t('plan.detail.reviewAbsent')}</p>;
  }
  return (
    <div data-testid="plan-review">
      {currentRoundId && roundId !== currentRoundId ? (
        <Typography.Paragraph type="secondary" data-testid="plan-historical-review">
          {t('plan.detail.historicalReviewSelected')}
        </Typography.Paragraph>
      ) : null}
      {review.decisions.length > 0 ? (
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
      ) : (
        <Space wrap data-testid="review-round-open">
          <ObservationValue testId="review-round-state" value={review.state} field="state" />
        </Space>
      )}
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
    content = <p className="work-detail-muted" data-testid="activity-unavailable">{t('projectOverview.activity.unavailable')}</p>;
  } else if (query.error) {
    content = <PartialFailure errorCode={errorCode}><div /></PartialFailure>;
  } else if (data) {
    content = data.items.length === 0
      ? <p className="work-detail-muted">{t('state.empty.title')}</p>
      : <RecentChanges items={data.items} maxSteps={10} viewAllHref={viewAllHref} testId="plan-recent-changes" />;
  }
  return (
    <div data-testid="plan-history">
      {content}
      {data?.next_cursor != null
        ? <Alert type="info" showIcon message={t('projectOverview.activity.earlier')} style={{ marginTop: 8 }} />
        : null}
    </div>
  );
}

function WorkLessons({ query }: { query: LessonsQuery }) {
  const { t } = useTranslation();
  const errorCode = (query.error as { code?: string } | null)?.code;
  if (query.isPending) return <Spin />;
  if (errorCode === 'Unsupported') {
    return <p className="work-detail-muted" data-testid="work-lessons-unavailable">{t('plan.detail.lessonsUnavailable')}</p>;
  }
  if (query.isError) {
    return <PartialFailure errorCode={errorCode}><div /></PartialFailure>;
  }
  const items = query.data?.result.data.items ?? [];
  if (items.length === 0) {
    return <p className="work-detail-muted" data-testid="work-lessons-empty">{t('plan.detail.lessonsEmpty')}</p>;
  }
  return (
    <div data-testid="work-lessons">
      <LessonCardList items={items} testId="work-lessons-list" />
    </div>
  );
}

function RecordsTab({
  review,
  roundId,
  currentRoundId,
  activity,
  lessons,
  project,
  workId,
}: {
  review: ReviewQuery;
  roundId: string | null;
  currentRoundId: string | null;
  activity: ActivityQuery;
  lessons: LessonsQuery;
  project: string;
  workId: string | null;
}) {
  const { t } = useTranslation();
  return (
    <div className="work-detail-stack">
      <section className="work-detail-section">
        <h2 className="work-detail-section-title">{t('plan.detail.reviewSectionTitle')}</h2>
        <ReviewOutcomes query={review} roundId={roundId} currentRoundId={currentRoundId} />
      </section>
      <section className="work-detail-section">
        <h2 className="work-detail-section-title">{t('plan.detail.historySectionTitle')}</h2>
        <History query={activity} project={project} workId={workId} />
      </section>
      <section className="work-detail-section">
        <h2 className="work-detail-section-title">{t('plan.detail.lessonsSectionTitle')}</h2>
        <WorkLessons query={lessons} />
      </section>
    </div>
  );
}

export function WorkDetailPanel({
  project,
  work,
  reviewRoundId,
  hideHeader = false,
  hideGoals = false,
}: {
  project: string;
  work?: TeamWork;
  reviewRoundId: string | null;
  /** Hide internal title/status header when TaskDetailPage owns the PageHeader. */
  hideHeader?: boolean;
  /** Hide goals subsection when TaskDetailPage already renders linked goals in its hero. */
  hideGoals?: boolean;
}) {
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const [activeTab, setActiveTab] = useState<'progress' | 'collaboration' | 'reviews'>('progress');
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
    Boolean(work) && activeTab === 'reviews',
  ));

  // Only the work-level read decides the whole panel's access: a Forbidden
  // from a review round of another work (stale/mistyped deep link) or from
  // the activity log must not blank requirements. Those failures stay inside
  // their own tabs as product-language partial failures.
  if (revoked || isAuthError(snapshot.error)) {
    return <ObservationForbidden />;
  }
  if (!work) {
    return (
      <div className="work-detail-empty-card" data-testid="plan-detail">
        {t('plan.selectWork')}
      </div>
    );
  }

  const tabs: DetailPanelTab[] = [
    {
      key: 'progress',
      label: t('plan.detail.tabProgress'),
      content: <ProgressTab query={snapshot} project={project} hideGoals={hideGoals} />,
    },
    {
      key: 'collaboration',
      label: t('plan.detail.tabCollaboration'),
      content: <CollaborationTab project={project} work={work} snapshot={snapshot} />,
    },
    {
      key: 'reviews',
      label: t('plan.detail.tabRecords'),
      content: (
        <RecordsTab
          review={review}
          roundId={selectedRoundId}
          currentRoundId={currentRoundId}
          activity={activity}
          lessons={lessons}
          project={project}
          workId={workId}
        />
      ),
    },
  ];

  return (
    <div
      className={`work-detail${hideHeader ? ' work-detail--embedded' : ''}`}
      data-testid="plan-detail"
    >
      {!hideHeader ? (
        <div className="work-detail-standalone-head">
          <h1 className="work-detail-standalone-title">
            {workLabel(work.title, { language: i18n.language, recordedTitle: true }).text}
          </h1>
          <Flex wrap gap={8}>
            <WorkProgress work={work} query={snapshot} testId="plan-detail-status" />
          </Flex>
        </div>
      ) : null}
      <DetailPanel
        tabs={tabs}
        activeKey={activeTab}
        onChange={(key) => setActiveTab(key as 'progress' | 'collaboration' | 'reviews')}
      />
    </div>
  );
}
