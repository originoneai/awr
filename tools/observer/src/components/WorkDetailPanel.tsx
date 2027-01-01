import { useQuery, type UseQueryResult } from '@tanstack/react-query';
import {
  Alert,
  Button,
  List,
  Space,
  Spin,
  Tag,
  Typography,
} from 'antd';
import { useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router';
import { absoluteTimeText, deriveWorkState, describeProgressReport, documentTitle, readsAsName, workLabel } from '../core/observation';
import { classifyFeedbackState, FEEDBACK_STATE_I18N_KEY } from '../core/observation/feedback-diagnostic';
import { readableReportLabel, readableReviewReason } from '../core/observation/readable';
import { reportedWaitState, type ReportedWaitState } from '../core/observation/reported-wait';
import { blockingReturnSummary, currentReview, decisionReviewer } from '../core/observation/review';
import { statementText } from '../core/observation/values';
import { waitPartyLabel } from '../core/observation/wait-party';
import { humanText } from '../i18n/human-language';
import { formatObservationValue } from '../i18n/craft';
import type { OverviewInput } from '../core/overview';
import { awaitingProgressReport, reportPrecedesEvent } from '../core/overview/execution';
import { isReviewPhase } from '../core/overview/review';
import { isAuthError } from '../lib/api';
import { criterionCheckOutcome, humanApprovalForDecision, requirementSupport } from '../lib/delivery';
import { asArray, asObject } from '../lib/json';
import { outcomeQueryOptions } from '../lib/outcome';
import { useProjectNavigation } from '../lib/project-navigation';
import { projectPath } from '../lib/project-path';
import { activityQueryOptions, lessonsListQueryOptions, requestFreshProjectRead, workSnapshotQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import type {
  AcceptanceEvidence,
  AcceptanceEvidenceItem,
  LessonsListData,
  StructuredWaits,
  TeamActivityResponse,
  TeamReadResponse,
  TeamWork,
  WorkContractValue,
  WorkSnapshotData,
} from '../lib/types';
import { DependencyObservations, DownstreamObservations } from './DependencyObservations';
import { DetailPanel, type DetailPanelTab } from './display/DetailPanel';
import { Notice } from './display/Notice';
import { ObservationErrorBoundary } from './ObservationErrorBoundary';
import { TaskFocus, type TaskFocusFacts } from './TaskFocus';
import { ArrowRightIcon } from './icons/prototype-icons';
import { LessonCardList } from './LessonCardList';
import { ObservationValue } from './ObservationValue';
import { ProgressReport } from './ProgressReport';
import { RecentChanges } from './RecentChanges';
import { RecordedTime } from './RecordedTime';
import { ObservationForbidden, PartialFailure } from './states';
import { TaskDeliverySummary } from './TaskDeliverySummary';
import { hasDeliveredOutcome } from './projects/project-acceptance-model';
import { WorkResponsibility } from './WorkResponsibility';
import './WorkDetailPanel.css';

type SnapshotQuery = UseQueryResult<TeamReadResponse<WorkSnapshotData>, unknown>;
type ActivityQuery = UseQueryResult<TeamActivityResponse, unknown>;
type LessonsQuery = UseQueryResult<TeamReadResponse<LessonsListData>, unknown>;

// The last work-wide checkpoint can belong to the reviewer. Keep their
// formal decision, without presenting their notes as the executor's report.
function taskSnapshot(response: TeamReadResponse<WorkSnapshotData>) {
  const { data } = response.result;
  const observation = data.observation;
  const report = observation?.progress;
  const origin = asObject(report?.origin);
  const approval = observation?.five_facts?.approved;
  const review = observation?.collaboration?.review;
  if (report?.phase !== 'reviewing' || !review?.id || approval?.round_id !== review.id
    || !approval.reviewer_actor_id || approval.reviewer_actor_id !== origin?.actor_id
    || approval.reviewer_actor_id === review.author_actor_id) return response;
  return { ...response, result: { ...response.result, data: { ...data, observation: { ...observation, progress: null } } } };
}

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

function GoalValues({ values }: { values?: WorkContractValue[] }) {
  const { t } = useTranslation();
  if (!values || values.length === 0) return null;
  return (
    <div className="work-detail-goals-row">
      {values.map((value, idx) => {
        const text = typeof value === 'string' ? value.trim() : null;
        if (text && /^(?:[A-Z]+[-_.]\d+|[A-Z0-9]{26})$/.test(text)) {
          return <span key={idx}>{t('plan.detail.goalFallback', { index: idx + 1 })}</span>;
        }
        return <ObservationValue key={idx} value={value} />;
      })}
    </div>
  );
}

function StructuredWaitsSection({ waits, current }: { waits?: StructuredWaits | null; current: boolean }) {
  const { t, i18n } = useTranslation();
  if (!waits || waits.status !== 'provided' || !waits.items || waits.items.length === 0) return null;
  return (
    <section className="work-detail-section" data-testid="work-structured-waits">
      <div className="work-detail-section-head">
        <h2 className="work-detail-section-title">{t(current ? 'plan.detail.waitsTitle' : 'plan.detail.reportedWaits')}</h2>
        <span className="work-detail-section-note">{t(current ? 'plan.detail.waitsDeclaredNote' : 'plan.detail.waitsNeedReview')}</span>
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
                <Typography.Text strong>{waitPartyLabel(item.waiting_on.name, item.waiting_on.kind) ?? humanText('nameUnavailable', i18n.language)}</Typography.Text>
                <Typography.Text type="secondary">
                  {t('plan.detail.waitsSince', { time: sinceLabel })}
                </Typography.Text>
              </Space>
              <ObservationValue value={item.what} />
              <Typography.Text type="secondary">
                {t('plan.detail.waitsReleaseCondition', { condition: formatObservationValue(item.release_condition, i18n.language) })}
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
  snapshot,
  contractAvailable,
}: {
  criteria?: WorkContractValue[];
  snapshot: WorkSnapshotData;
  contractAvailable: boolean;
}) {
  const { t } = useTranslation();
  const evidence = snapshot.acceptance_evidence;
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
          const support = requirementSupport(snapshot, item);
          const statusKey: AcceptanceStatusKey = Object.hasOwn(ACCEPTANCE_STATUS_COLORS, item.status) && (item.status !== 'supported' || support === 'verified')
            ? (item.status as AcceptanceStatusKey)
            : 'unknown';
          const showReason = ACCEPTANCE_REASONS.has(item.reason as AcceptanceReasonKey)
            && (item.reason !== 'bound_checks_passed_and_review_approved' || statusKey === 'supported');
          const reasonText = support === 'review_unconfirmed'
            ? t('projectAcceptance.requirementsSummary.reasons.review_unconfirmed')
            : showReason ? t(`plan.detail.acceptanceEvidenceReason.${item.reason as AcceptanceReasonKey}`) : null;
          const outcomeCounts = new Map<CheckOutcomeKey, number>();
          for (const check of item.checks) {
            const outcome = criterionCheckOutcome(snapshot, check);
            const key: CheckOutcomeKey = CHECK_OUTCOMES.has(outcome as CheckOutcomeKey)
              ? (outcome as CheckOutcomeKey)
              : 'unknown';
            outcomeCounts.set(key, (outcomeCounts.get(key) ?? 0) + 1);
          }
          return (
            <li key={row.key} className="work-detail-list-item">
              <div className="work-detail-list-row">
                <span className="work-detail-criterion-text"><ObservationValue value={item.criterion} /></span>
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

function ReportRecord({ data, currentWait }: { data: WorkSnapshotData; currentWait: boolean }) {
  const { t, i18n } = useTranslation();
  const state = deriveWorkState({ language: i18n.language, readState: 'ready', snapshot: data });
  const report = describeProgressReport(data.observation?.progress, {
    language: i18n.language, finished: state.lastReport.finished,
  });
  const waits = data.observation?.structured_waits;
  const reporter = asObject(data.observation?.progress?.origin)?.actor_name;
  if (report.kind === 'reported' && (typeof reporter !== 'string' || !readsAsName(reporter))) {
    report.declaration = [state.lastReport.timeText, ...report.declaration.slice(1)]
      .filter((line): line is string => Boolean(line));
  }
  if (report.kind === 'missing' && !state.next.fullText && !waits?.items?.length) return null;
  return (
    <section className="work-detail-section">
      <h2 className="work-detail-section-title">{t('plan.detail.focus.fullReport')}</h2>
      {report.kind === 'reported' ? <ProgressReport report={report} /> : null}
      {state.next.fullText ? (
        <p className="work-detail-muted">{t('plan.detail.focus.reportedNext')} <span data-reporter-text>{state.next.fullText}</span></p>
      ) : null}
      <StructuredWaitsSection waits={waits} current={currentWait} />
    </section>
  );
}

interface ProgressProps {
  query: SnapshotQuery;
  waitState: ReportedWaitState | 'before-review';
  beforeReview: boolean;
  finished: boolean;
  project: string;
  hideGoals: boolean;
  overview?: OverviewInput;
  focus?: TaskFocusFacts;
  references?: ReactNode;
  revisionConflict?: boolean;
  lastTrustedAtUnixMs?: number | null;
  onRetry?: () => void;
}

function resolveSnapshotTrustedAt(query: SnapshotQuery, fallback?: number | null): number | null {
  if (typeof fallback === 'number' && Number.isFinite(fallback)) return fallback;
  const response = query.data as (TeamReadResponse<WorkSnapshotData> & { last_trusted_at_unix_ms?: number | null }) | undefined;
  if (typeof response?.last_trusted_at_unix_ms === 'number' && Number.isFinite(response.last_trusted_at_unix_ms)) {
    return response.last_trusted_at_unix_ms;
  }
  const authAt = response?.freshness?.authoritative?.at_unix_ms;
  if (typeof authAt === 'number' && Number.isFinite(authAt)) return authAt;
  const pageAt = response?.freshness?.page_read?.at_unix_ms;
  if (typeof pageAt === 'number' && Number.isFinite(pageAt)) return pageAt;
  const observedAt = response?.result?.data?.observation?.observed_at_unix_ms;
  if (typeof observedAt === 'number' && Number.isFinite(observedAt)) return observedAt;
  return null;
}

function ProgressTab({
  query,
  waitState,
  beforeReview,
  finished,
  project,
  hideGoals,
  overview,
  focus,
  references,
  revisionConflict = false,
  lastTrustedAtUnixMs = null,
  onRetry,
}: ProgressProps) {
  const { t, i18n } = useTranslation();
  const { detailState } = useProjectNavigation(project);
  const data = query.data?.result.data;
  if (query.isPending) return <Spin />;
  if (query.isError || !data) {
    return <PartialFailure errorCode={(query.error as { code?: string } | null)?.code}><div /></PartialFailure>;
  }
  const contract = data.visible_contract ?? data.published_contract;
  const state = deriveWorkState({ language: i18n.language, readState: 'ready', snapshot: data });
  const progress = data.observation?.progress;
  const report = describeProgressReport(progress, {
    language: i18n.language, finished: state.lastReport.finished,
  });
  const outdated = Boolean(report.contractNote || state.lastReport.staleText);
  const showDelivery = Boolean(finished || hasDeliveredOutcome(data));
  const waits = data.observation?.structured_waits;
  const visibleWaits = waitState !== 'previous' ? waits?.items?.filter((item) =>
    !focus?.waits.some((wait) => wait.kind === 'external' && wait.externalParty === item.waiting_on.name
      && wait.what === item.what)) : null;
  const requiredSpecs = data.required_specs ?? [];
  const specs = requiredSpecs.map((spec, index) =>
    documentTitle(null, spec.path, { language: i18n.language, position: index + 1 }))
    .filter((item) => item.kind === 'named');
  const showSpecs = requiredSpecs.length > 0 || data.context_complete === false;
  const showGoals = !hideGoals && Boolean(contract?.goals?.length);
  const unavailable = humanText('reportedContentUnavailable', i18n.language);
  const sentences = [report.summary, ...report.completed.shown, ...report.blockers.shown];
  const summary = sentences.find((text) => text && text !== unavailable) ?? sentences.find(Boolean);
  const waitShown = waitState === 'current' && visibleWaits?.length && waits?.checkpoint_id === progress?.checkpoint_id;
  const action = statementText(progress?.next_action);
  // A wait can coexist with independent work in the same update.
  const nextText = waitShown && action
    ? readableReportLabel(action, i18n.language)
    : state.next.fullText ?? (action && state.next.kind === 'reported' ? t('workPlan.nextStepUnavailable') : null);
  const repeatsWait = waitShown && visibleWaits?.some((item) => item.what === action || item.release_condition === action);
  const authoritativeStatus = query.data?.freshness?.authoritative?.status;
  const observedAt = query.data?.freshness?.authoritative?.at_unix_ms;
  // A work-wide wait can move on while the executor's own last report stays
  // unchanged. Only a later, visible checkpoint can replace its dependency guidance.
  const beforeWait = !revisionConflict && authoritativeStatus === 'measured' && Boolean(visibleWaits?.length)
    && progress?.phase === 'waiting_dependency' && progress.contract_matches_current === true
    && typeof progress.checkpoint_id === 'string' && progress.checkpoint_id.trim() !== ''
    && typeof waits?.checkpoint_id === 'string' && waits.checkpoint_id.trim() !== '' && waits.checkpoint_id !== progress.checkpoint_id
    && reportPrecedesEvent(progress.reported_at_unix_ms, waits.reported_at_unix_ms, observedAt);
  const earlierReport = finished || outdated || beforeReview || beforeWait;
  const next = !earlierReport && !repeatsWait && !focus?.loading && !focus?.unavailable
    && !focus?.integrationRejection
    && progress?.contract_matches_current === true
    && authoritativeStatus !== 'failed' && authoritativeStatus !== 'stale'
    && !awaitingProgressReport(data.observation?.execution_health)
    && progress.phase !== 'waiting_for_answer' && progress.phase !== 'waiting_user'
    && !focus?.waits.some((wait) => wait.kind === 'decision' || (wait.kind === 'review' && !wait.waitingOnUnknown))
    && nextText !== summary ? nextText : null;
  const showReport = report.kind === 'reported' || state.lastReport.atUnixMs != null || Boolean(next);
  const effectiveTrustedAt = resolveSnapshotTrustedAt(query, lastTrustedAtUnixMs);
  const feedbackDiagnostic = classifyFeedbackState({
    observation: (data.observation as Record<string, unknown> | undefined) ?? null,
    revisionConflict,
    stale: authoritativeStatus === 'stale',
    readFailed: authoritativeStatus === 'failed',
    lastTrustedAtUnixMs: effectiveTrustedAt,
  });
  // The page already presents a single retry for conflicting reads.
  const needsReport = !finished && !focus?.reviewed && !focus?.awaitingProgress && !['planned', 'ready'].includes(focus?.status ?? '')
    && (!revisionConflict || feedbackDiagnostic.state === 'permission_restricted');
  const handleRetryFeedback = () => {
    requestFreshProjectRead(project);
    if (onRetry) onRetry();
    else void query.refetch();
  };
  const liveFiveFacts = data.observation?.five_facts;
  const mergedConfirmed = data.observation?.collaboration?.integration?.state === 'confirmed'
    || liveFiveFacts?.merged?.status === 'satisfied';
  const hasLiveDeliveryStage = Boolean(
    liveFiveFacts && (
      liveFiveFacts.merged?.status === 'satisfied'
      || liveFiveFacts.released_or_delivered?.status === 'satisfied'
      || liveFiveFacts.released_or_delivered?.status === 'rolled_back'
      || liveFiveFacts.released_or_delivered?.status === 'pending'
      || liveFiveFacts.verified?.status === 'revoked'
    ),
  );
  const delivery = (finished || mergedConfirmed || hasLiveDeliveryStage) && data.work_id
    ? <TaskDeliverySummary project={project} workId={data.work_id} snapshot={data} /> : null;
  return (
    <div className="work-detail-overview">
      {finished ? delivery : focus?.loading ? <Spin /> : focus && (focus.integrationRejection
        || focus.reviewed?.state === 'rejected' || waitState === 'before-review' || !visibleWaits?.length || focus.waits.length > 0 || data.observation?.execution_health?.wait_review_due) ? (
        <TaskFocus facts={focus} input={overview} snapshot={data} project={project} />
      ) : null}
      {!finished && (mergedConfirmed || hasLiveDeliveryStage) ? delivery : null}
      {waits && visibleWaits?.length
        ? <StructuredWaitsSection waits={{ ...waits, items: visibleWaits }} current={waitState === 'current'} /> : null}
      <div className="work-detail-body">
        <div className="work-detail-stack">
          {showReport || needsReport ? (
            <section className="work-detail-section work-detail-update">
              <div className="work-detail-section-head">
                <h2 className="work-detail-section-title">
                  {t(earlierReport ? 'plan.detail.focus.earlier' : 'plan.detail.focus.update')}
                </h2>
                {state.lastReport.atUnixMs != null ? (
                  <span className="work-detail-section-note" data-testid="last-report">
                    {new Intl.DateTimeFormat(i18n.language, { dateStyle: 'medium', timeStyle: 'short' }).format(state.lastReport.atUnixMs)}
                  </span>
                ) : null}
              </div>
              {outdated ? <Notice tone="warning">{report.contractNote || state.lastReport.staleText}</Notice> : null}
              {showReport ? (
                summary ? <p data-reporter-text>{summary}</p>
                  : !next ? <p>{t('plan.detail.focus.detailsInRecords')}</p> : null
              ) : (
                <div
                  className="work-detail-feedback-diagnostic"
                  data-testid="work-feedback-diagnostic"
                  data-diagnostic-state={feedbackDiagnostic.state}
                >
                  <p className="work-detail-muted">
                    {t(FEEDBACK_STATE_I18N_KEY[feedbackDiagnostic.state] as 'plan.detail.feedback.noNewReport')}
                  </p>
                  {feedbackDiagnostic.canRetry ? (
                    <Space size={8} wrap>
                      {feedbackDiagnostic.lastTrustedAtUnixMs != null ? (
                        <span className="work-detail-section-note" data-testid="feedback-last-trusted-at">
                          {t('plan.detail.feedback.lastTrustedAt', {
                            time: new Intl.DateTimeFormat(i18n.language, { dateStyle: 'medium', timeStyle: 'short' })
                              .format(feedbackDiagnostic.lastTrustedAtUnixMs),
                          })}
                        </span>
                      ) : null}
                      <Button
                        size="small"
                        onClick={handleRetryFeedback}
                        data-testid="feedback-retry-button"
                      >
                        {t('plan.detail.feedback.retry')}
                      </Button>
                    </Space>
                  ) : null}
                </div>
              )}
              {next ? <p><span className="work-detail-next">{t('plan.detail.guidance')}</span> <span data-reporter-text>{next}</span></p> : null}
            </section>
          ) : null}
          <MergedAcceptanceSection
            criteria={contract?.acceptance}
            snapshot={data}
            contractAvailable={Boolean(contract)}
          />
        </div>
        {references || showGoals || showSpecs || (!finished && showDelivery) ? (
          <aside className="work-detail-references">
            {references}
            {showGoals ? (
              <section className="work-detail-section">
                <h2 className="work-detail-section-title">{t('workbench.detail.goals')}</h2>
                <GoalValues values={contract?.goals} />
              </section>
            ) : null}
            {!finished && showDelivery && data.work_id ? (
              <Link state={detailState} to={projectPath(project) + '?tab=acceptance&work=' + encodeURIComponent(data.work_id)} className="work-detail-spec-link">
                {t('activity.openOutcome')} <ArrowRightIcon size={16} strokeWidth={1.5} aria-hidden="true" />
              </Link>
            ) : null}
            {showSpecs ? (
              <section className="work-detail-section" data-testid="work-required-specs">
                {specs.length > 0 ? (
                  <>
                    <h2 className="work-detail-section-title">{t('plan.detail.requiredSpecs')}</h2>
                    {specs.map((spec, index) => <span key={index} data-testid="required-spec-name">{spec.text}</span>)}
                  </>
                ) : null}
                {data.context_complete === false ? (
                  <Notice tone="warning">{t('plan.detail.materialIncomplete')}</Notice>
                ) : null}
                <Link to={projectPath(project) + '?tab=knowledge'} className="work-detail-spec-link">
                  {t('plan.detail.materialReference')}
                  <ArrowRightIcon size={16} strokeWidth={1.5} aria-hidden="true" />
                </Link>
              </section>
            ) : null}
          </aside>
        ) : null}
      </div>
    </div>
  );
}

function CollaborationTab({
  project,
  work,
  snapshot,
  overview,
}: {
  project: string;
  work: TeamWork;
  snapshot: SnapshotQuery;
  overview?: OverviewInput;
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
        <DependencyObservations key={work.key} project={project} workId={work.key} snapshot={snapshot.isSuccess ? snapshot.data : undefined} />
      </section>
      <DownstreamObservations project={project} workId={work.key} input={overview} />
    </div>
  );
}

function ReviewOutcomes({
  project,
  workId,
  roundId,
  snapshot,
}: {
  project: string;
  workId: string;
  roundId: string | null;
  snapshot: TeamReadResponse<WorkSnapshotData>;
}) {
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const query = useQuery(outcomeQueryOptions(project, 'review.inspect', {
    work_id: workId, review_round_id: roundId ?? '',
  }, revoked, Boolean(roundId)));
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
  const review = asObject(query.data?.result.data.review);
  if (!review) {
    return <p className="work-detail-muted" data-testid="review-absent">{t('plan.detail.reviewAbsent')}</p>;
  }
  if (review.work_id !== workId || review.round_id !== roundId) {
    return <p className="work-detail-muted">{t('plan.detail.reviewRoundUnavailable')}</p>;
  }
  const current = snapshot.result.data.observation?.collaboration?.review;
  const historical = !currentReview(review, snapshot.result.data, current?.id ?? null);
  const decisions = asArray(review.decisions).map(asObject).filter((decision) => decision !== null);
  const reviewer = !historical && current?.state === review.state
    && query.data.freshness.authoritative.status === 'measured' && snapshot.freshness.authoritative.status === 'measured'
    && (['project_revision', 'source_snapshot_id', 'coordinator_epoch'] as const)
      .every((key) => query.data.result[key] && query.data.result[key] === snapshot.result[key])
    ? decisionReviewer(review) : null;
  const findings = blockingReturnSummary(review, i18n.language);
  const explanation = (decision: Record<string, unknown>) => {
    const reason = readableReviewReason(decision.reason, i18n.language);
    if (!reason && !findings) {
      return decision.reason ? <span>{t('acceptance.reviewReasonUnavailable')}</span> : null;
    }
    return <>
      {reason ? <span>{reason}</span> : null}
      {findings && findings !== reason ? <span>{t('acceptance.reviewFinding')} · {findings}</span> : null}
    </>;
  };
  return (
    <div data-testid="plan-review">
      {historical ? (
        <Typography.Paragraph type="secondary" data-testid="plan-historical-review">
          {t('plan.detail.historicalReviewSelected')}
        </Typography.Paragraph>
      ) : null}
      {decisions.length > 0 ? (
        <List
          size="small"
          dataSource={decisions}
          rowKey="decision_id"
          renderItem={(decision) => (
            <List.Item>
              <Space wrap data-testid="review-decision">
                <span data-testid="review-decision-code">
                  {t(decision.decision === 'approve' ? 'outcomeReviews.states.approved'
                    : decision.decision === 'reject' ? 'outcomeReviews.states.rejected' : 'outcomeReviews.states.unknown')}
                </span>
                <span>{reviewer ? t('plan.detail.reviewedBy', { name: reviewer }) : t('plan.detail.reviewerNameUnavailable')}</span>
                {decision.independence_kind === 'simulated_member_independent' || decision.approval_basis === 'simulated_member_independent_review'
                  ? <span>{t('acceptance.simulatedReview')}</span>
                  : <ObservationValue value={decision.independence_kind} field="independence_kind" />}
                {decision.decision === 'approve' && humanApprovalForDecision(decision) !== null ? (
                  <Typography.Text type="secondary">
                    {t(humanApprovalForDecision(decision) ? 'acceptance.humanApproved' : 'acceptance.noHumanApproval')}
                  </Typography.Text>
                ) : null}
                {decision.decided_at_unix_ms != null ? <RecordedTime value={decision.decided_at_unix_ms} /> : null}
                {explanation(decision)}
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
  roundId,
  currentWait,
  snapshot,
  activity,
  lessons,
  project,
  workId,
}: {
  roundId: string | null;
  currentWait: boolean;
  snapshot: SnapshotQuery;
  activity: ActivityQuery;
  lessons: LessonsQuery;
  project: string;
  workId: string;
}) {
  const { t } = useTranslation();
  const collaboration = snapshot.data?.result.data.observation?.collaboration;
  const currentRoundId = collaboration?.review?.id ?? null;
  const selected = roundId ?? currentRoundId;
  const incomplete = !selected && (!collaboration || collaboration.facts_truncated || Boolean(collaboration.review));
  return (
    <div className="work-detail-stack">
      <section className="work-detail-section">
        <h2 className="work-detail-section-title">{t('plan.detail.reviewSectionTitle')}</h2>
        {snapshot.isPending ? <Spin /> : snapshot.isError || incomplete ? (
          <p className="work-detail-muted">{t('plan.detail.reviewRoundUnavailable')}</p>
        ) : (
          <ReviewOutcomes project={project} workId={workId} roundId={selected} snapshot={snapshot.data} />
        )}
      </section>
      {snapshot.isSuccess && !roundId ? <ReportRecord data={snapshot.data.result.data} currentWait={currentWait} /> : null}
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
  overview,
  focus,
  references,
  reviewRoundId,
  hideHeader = false,
  hideGoals = false,
  revisionConflict = false,
  lastTrustedAtUnixMs = null,
  onRetry,
}: {
  project: string;
  work?: TeamWork;
  overview?: OverviewInput;
  focus?: TaskFocusFacts;
  references?: ReactNode;
  reviewRoundId: string | null;
  /** Hide internal title/status header when TaskDetailPage owns the PageHeader. */
  hideHeader?: boolean;
  /** Hide goals subsection when TaskDetailPage provides linked goals. */
  hideGoals?: boolean;
  /** True when cross-read authoritative revisions disagree. */
  revisionConflict?: boolean;
  /** Last confirmed authoritative timestamp (unix ms) for degraded/error notices. */
  lastTrustedAtUnixMs?: number | null;
  /** Optional retry callback invoked by recovery triggers. */
  onRetry?: () => void;
}) {
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const [activeTab, setActiveTab] = useState<'progress' | 'collaboration' | 'reviews'>(reviewRoundId ? 'reviews' : 'progress');
  const workId = work?.key ?? null;
  const snapshot = useQuery({
    ...workSnapshotQueryOptions(work ? project : null, workId ?? '', work?.workstream_id ?? '', revoked),
    select: taskSnapshot,
  });
  const activity = useQuery(activityQueryOptions(work && activeTab === 'reviews' ? project : null, revoked, workId ?? undefined));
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
  if (snapshot.isSuccess && snapshot.data.result.data.work_id !== workId) {
    return <PartialFailure><div /></PartialFailure>;
  }
  if (!work) {
    return (
      <div className="work-detail-empty-card" data-testid="plan-detail">
        {t('plan.selectWork')}
      </div>
    );
  }

  const data = snapshot.data?.result.data;
  const hasServerProgress = Boolean(data?.observation?.progress);
  const runtimeState = data?.runtime?.state ?? data?.observation?.runtime?.state;
  const finished = ['completed', 'verified', 'done'].includes(runtimeState ?? '')
    || Boolean(data?.observation?.runtime?.selected_completion_id) || focus?.status === 'verified';
  // Only the service timestamps can establish that a review superseded the
  // submission. Keep any waits in that report visible as history in both tabs.
  const progress = data?.observation?.progress;
  const waits = data?.observation?.structured_waits;
  const beforeReview = progress?.contract_matches_current === true
    && isReviewPhase(typeof progress.phase === 'string' ? progress.phase : null)
    && reportPrecedesEvent(progress.reported_at_unix_ms, focus?.reviewDecisionAtUnixMs,
      snapshot.data?.freshness.authoritative.at_unix_ms);
  const reported = finished ? 'previous' : reportedWaitState(data?.observation, revisionConflict ? null : snapshot.data?.freshness);
  const waitState = reported === 'current' && beforeReview && focus?.reviewed?.state === 'approved'
    && !!progress.checkpoint_id && waits?.checkpoint_id === progress.checkpoint_id
    && waits.reported_at_unix_ms === progress.reported_at_unix_ms ? 'before-review' : reported;
  const boundaryTrustedAt = resolveSnapshotTrustedAt(snapshot, lastTrustedAtUnixMs);
  const handleBoundaryRetry = () => {
    requestFreshProjectRead(project);
    if (onRetry) onRetry();
    else void snapshot.refetch();
  };

  const tabs: DetailPanelTab[] = [
    {
      key: 'progress',
      label: t('plan.detail.tabProgress'),
      content: (
        <ObservationErrorBoundary
          serverReceived={hasServerProgress}
          lastTrustedAtUnixMs={boundaryTrustedAt}
          diagnosticContext={{ project, workId: work.key, tab: 'progress' }}
          onRetry={handleBoundaryRetry}
          resetKey={`${project}:${work.key}:${activeTab}`}
        >
          <ProgressTab
            query={snapshot}
            waitState={waitState}
            beforeReview={beforeReview}
            finished={finished}
            project={project}
            hideGoals={hideGoals}
            overview={overview}
            focus={focus}
            references={references}
            revisionConflict={revisionConflict}
            lastTrustedAtUnixMs={boundaryTrustedAt}
            onRetry={handleBoundaryRetry}
          />
        </ObservationErrorBoundary>
      ),
    },
    {
      key: 'collaboration',
      label: t('plan.detail.tabCollaboration'),
      content: <CollaborationTab project={project} work={work} snapshot={snapshot} overview={overview} />,
    },
    {
      key: 'reviews',
      label: t('plan.detail.tabRecords'),
      content: (
        <ObservationErrorBoundary
          serverReceived={hasServerProgress}
          lastTrustedAtUnixMs={boundaryTrustedAt}
          diagnosticContext={{ project, workId: work.key, tab: 'reviews' }}
          onRetry={handleBoundaryRetry}
          resetKey={`${project}:${work.key}:${activeTab}`}
        >
          <RecordsTab
            roundId={reviewRoundId}
            currentWait={waitState === 'current'}
            snapshot={snapshot}
            activity={activity}
            lessons={lessons}
            project={project}
            workId={work.key}
          />
        </ObservationErrorBoundary>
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
