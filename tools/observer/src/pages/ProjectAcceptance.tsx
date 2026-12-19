import { useQueries, useQuery } from '@tanstack/react-query';
import { Button, Card, List, Pagination, Space, Table, Tag, Typography } from 'antd';
import type { TFunction } from 'i18next';
import { useMemo, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useLocation, useNavigate, useSearchParams } from 'react-router';
import { ArtifactReader } from '../components/ArtifactReader';
import { DeliverySteps, type DeliveryStep } from '../components/DeliverySteps';
import { FreshnessBadge } from '../components/FreshnessBadge';
import { LessonCardList, type EnrichedLessonItem } from '../components/LessonCardList';
import { OutcomeActivity, OutcomeReviewHistory } from '../components/OutcomeObservations';
import { RecordedTime } from '../components/RecordedTime';
import { extractFiveFactsSummary, formatReleaseStep } from '../components/TaskDeliverySummary';
import { DataTable, type DataTableRow } from '../components/display/DataTable';
import { DisplayIcon } from '../components/display/DisplayIcon';
import { Notice } from '../components/display/Notice';
import { Section } from '../components/display/Section';
import { StatusLamp, type TaskLampState } from '../components/display/StatusTag';
import { ArrowLeftIcon, ArrowRightIcon, CheckIcon, CircleXIcon, ClockIcon } from '../components/icons/prototype-icons';
import {
  acceptanceReadPage,
  ACCEPTANCE_PAGE_SIZE,
  deriveProjectAcceptance,
  hasDeliveredOutcome,
  normalizeAcceptanceDetail,
  type AcceptanceDetailFilter,
  type AcceptanceOutcomeRow,
  type AcceptanceReviewState,
  type RoundsReadState,
  type SnapshotReadState,
} from '../components/projects/project-acceptance-model';
import type { ProjectListModel } from '../components/projects/project-list-model';
import { ObservationForbidden } from '../components/states';
import { checkLabel, readableNarrative, workLabel } from '../core/observation';
import { formatObservationValue, notProvided } from '../i18n/craft';
import { deriveDeliveryFacts, humanApprovalForDecision } from '../lib/delivery';
import { useProjectNavigation } from '../lib/project-navigation';
import { projectPath } from '../lib/project-path';
import { useMediaQuery } from '../lib/viewport';
import { isAuthError } from '../lib/api';
import { readClockOffsetUnixMs, referenceNowUnixMs } from '../lib/display-clock';
import { asArray, asObject, asText, at } from '../lib/json';
import { outcomeQueryOptions, reviewRoundsQueryOptions } from '../lib/outcome';
import {
  SNAPSHOT_POLL_INTERVAL_MS,
  lessonsListQueryOptions,
  overviewModelQueryOptions,
  overviewQueryOptions,
  workSnapshotQueryOptions,
} from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { taskPath } from '../lib/task-path';
import type { ReviewRoundsData, TeamFreshness, WorkSnapshotData } from '../lib/types';
import { visibleLesson } from './LessonsPage';
import './ProjectAcceptance.css';

const APPLIED_LESSONS_WORK_LIMIT = 6;

const FAILED_FRESHNESS: TeamFreshness = {
  report_received: { status: 'failed' },
  authoritative: { status: 'failed' },
  page_read: { status: 'failed' },
};

function validPage(value: string | null) {
  if (!value || !/^[1-9]\d*$/.test(value)) return 1;
  const page = Number(value);
  return Number.isSafeInteger(page) ? page : 1;
}

function reviewTagTone(state: AcceptanceReviewState): 'ok' | 'risk' | 'off' | undefined {
  if (state === 'approved') return 'ok';
  if (state === 'open') return 'risk';
  if (state === 'rejected') return 'off';
  return undefined;
}

function reviewTagLamp(state: AcceptanceReviewState): TaskLampState {
  if (state === 'approved') return 'done';
  if (state === 'open') return 'stalled';
  if (state === 'rejected') return 'blocked';
  return 'none';
}

function formatVersion(row: AcceptanceOutcomeRow, t: TFunction): string {
  if (row.version.kind === 'numbered') {
    return t('projectAcceptance.versionNumber', { count: row.version.number });
  }
  if (row.version.kind === 'current') return t('projectAcceptance.versionCurrent');
  if (row.version.kind === 'historical') return t('projectAcceptance.versionHistorical');
  return t('projectAcceptance.versionUnknown');
}

function formatReviewMeta(row: AcceptanceOutcomeRow, t: TFunction, language: string): string | null {
  const rev = row.latestReview;
  if (rev.restricted) return t('projectAcceptance.roundRestricted');
  const parts: string[] = [];
  if (rev.roundIndex !== null) {
    parts.push(t('projectAcceptance.roundNumber', { count: rev.roundIndex }));
  }
  const roleLabel = rev.reviewerRole ? t(`outcomeReviews.roles.${rev.reviewerRole}`) : null;
  if (rev.reviewerName && roleLabel) {
    parts.push(t('projectAcceptance.reviewerWithRole', { name: rev.reviewerName, role: roleLabel }));
  } else if (rev.reviewerName) {
    parts.push(rev.reviewerName);
  } else if (roleLabel) {
    parts.push(roleLabel);
  }
  if (rev.reasonFirstLine) {
    parts.push(formatObservationValue(rev.reasonFirstLine, language));
  } else if (rev.roundsFailed) {
    parts.push(t('projectAcceptance.roundReadFailed'));
  } else if (rev.state === 'open') {
    if (rev.waitDays !== null && rev.waitDays >= 1) {
      parts.push(t('projectAcceptance.openWaitDays', { days: rev.waitDays }));
    } else if (rev.waitDays === 0) {
      parts.push(t('projectAcceptance.openWaitToday'));
    } else {
      parts.push(t('projectAcceptance.openNoConclusion'));
    }
  }
  if (parts.length === 0) return null;
  let joined = parts[0];
  for (let i = 1; i < parts.length; i += 1) {
    joined += joined.endsWith('）') ? `· ${parts[i]}` : ` · ${parts[i]}`;
  }
  return joined;
}

/** Prototype pDelivery(): lead counts, outcomes/checks/review table, independent-review note,
 * and preserved per-work delivery/evidence/review/artifact detail view when a row is opened. */
export function ProjectAcceptance({ project }: { project: string }) {
  const { t, i18n } = useTranslation();
  const language = i18n.language;
  const { open } = useProjectNavigation(project);
  const location = useLocation();
  const navigate = useNavigate();
  const compact = useMediaQuery('(max-width: 899px)');
  const { revoked } = useRevocation();
  const [searchParams, setSearchParams] = useSearchParams();

  const overview = useQuery(overviewQueryOptions(project, revoked));
  const modelQuery = useQuery(overviewModelQueryOptions(project || null, revoked));
  const modelData = modelQuery.data?.project === project && modelQuery.data.input && modelQuery.data.input.options
    ? (modelQuery.data as ProjectListModel)
    : undefined;
  const nowUnixMs = referenceNowUnixMs(readClockOffsetUnixMs(modelData));

  const works = overview.data?.works ?? [];
  const requestedWork = searchParams.get('work');
  const activeDetail = normalizeAcceptanceDetail(searchParams.get('detail'));
  // Old links use work-list positions. New pages enumerate likely outcomes first.
  const legacyPage = searchParams.has('page') && !searchParams.has('outcomePage');
  const requestedPage = validPage(searchParams.get(legacyPage ? 'page' : 'outcomePage'));
  const { page, total, knownEmpty, visibleWorks } = useMemo(() => acceptanceReadPage(
    works, modelData, activeDetail, requestedWork, requestedPage, legacyPage,
  ), [works, modelData, activeDetail, requestedWork, requestedPage, legacyPage]);

  const snapshots = useQueries({
    queries: visibleWorks.map((work) => (
      workSnapshotQueryOptions(project, work.key, work.workstream_id, revoked, 'list')
    )),
  });

  const reviewRoundQueries = useQueries({
    queries: visibleWorks.map((work, index) => {
      const snapshot = snapshots[index]?.data?.result.data;
      const hasReview = hasDeliveredOutcome(snapshot) && Boolean(snapshot?.observation?.collaboration?.review?.id);
      const base = reviewRoundsQueryOptions(project, work.key, work.workstream_id, null, revoked);
      return {
        ...base,
        enabled: base.enabled && hasReview,
        refetchInterval: SNAPSHOT_POLL_INTERVAL_MS,
      };
    }),
  });

  const linked = requestedWork && searchParams.getAll('work').length === 1
    ? works.filter((work) => work.key === requestedWork) : [];
  const selectedWork = linked.length === 1 ? linked[0] : undefined;
  const selectedSnapshot = useQuery(workSnapshotQueryOptions(
    project, selectedWork?.key ?? '', selectedWork?.workstream_id ?? '', revoked,
  ));
  const requestedSnapshot = selectedSnapshot.data?.result.data;
  const snapshotData = requestedSnapshot?.work_id === selectedWork?.key && !selectedSnapshot.isError
    ? requestedSnapshot : undefined;
  const collaboration = snapshotData?.observation?.collaboration;
  const currentRound = collaboration?.review?.id;
  const selectedRound = searchParams.get('round') ?? currentRound;
  const workId = selectedWork?.key ?? '';
  const enabled = Boolean(selectedWork && snapshotData);

  const review = useQuery(outcomeQueryOptions(project, 'review.inspect', {
    work_id: workId, review_round_id: selectedRound ?? '',
  }, revoked, enabled && Boolean(selectedRound)));
  const currentReview = useQuery(outcomeQueryOptions(project, 'review.inspect', {
    work_id: workId, review_round_id: currentRound ?? '',
  }, revoked, enabled && Boolean(currentRound)));
  const selectedReview = asObject(at(review.data?.result.data, ['review']));
  const reviewObject = selectedReview?.round_id === selectedRound && selectedReview?.work_id === workId && !review.isError
    ? selectedReview : null;
  const currentReviewObject = asObject(at(currentReview.data?.result.data, ['review']));
  const evidenceId = asText(reviewObject?.evidence_id);
  const executionId = asText(reviewObject?.execution_id);
  const evidence = useQuery(outcomeQueryOptions(project, 'evidence.inspect', {
    work_id: workId, evidence_id: evidenceId ?? '',
  }, revoked, enabled && Boolean(evidenceId)));
  const execution = useQuery(outcomeQueryOptions(project, 'execution.inspect', {
    work_id: workId, execution_id: executionId ?? '',
  }, revoked, enabled && Boolean(executionId)));
  const claimId = asText(execution.data?.result.data.claim_id);
  const claim = useQuery(outcomeQueryOptions(project, 'claim.inspect', {
    work_id: workId, claim_id: claimId ?? '',
  }, revoked, enabled && Boolean(claimId)));
  const selectedCompletionId = snapshotData?.observation?.runtime?.selected_completion_id;
  const completion = useQuery(outcomeQueryOptions(project, 'completion.inspect', {
    work_id: workId,
  }, revoked, enabled && Boolean(selectedCompletionId)));
  const delivery = useQuery(outcomeQueryOptions(project, 'delivery.inspect', { work_id: workId }, revoked, enabled));
  const integrationId = collaboration?.integration?.id;
  const integration = useQuery(outcomeQueryOptions(project, 'delivery.integration.inspect', {
    work_id: workId, request_id: integrationId ?? '',
  }, revoked, enabled && Boolean(integrationId)));
  const source = useQuery(outcomeQueryOptions(project, 'delivery.source.status', {
    work_id: workId,
  }, revoked, enabled && Boolean(collaboration?.source_state)));

  const derived = useMemo(() => {
    const snapshotsByKey = new Map<string, WorkSnapshotData | undefined>();
    const snapshotStatusByKey = new Map<string, SnapshotReadState>();
    const reviewRoundsByKey = new Map<string, ReviewRoundsData | undefined>();
    const reviewRoundsStatusByKey = new Map<string, RoundsReadState>();

    for (let index = 0; index < visibleWorks.length; index += 1) {
      const work = visibleWorks[index];
      const snapQuery = snapshots[index];
      if (snapQuery?.data?.result?.data?.work_id === work.key && !snapQuery.isError) {
        snapshotsByKey.set(work.key, snapQuery.data.result.data);
        snapshotStatusByKey.set(work.key, 'ready');
      } else if (snapQuery?.isError || snapQuery?.isSuccess) {
        snapshotStatusByKey.set(work.key, 'failed');
      } else {
        snapshotStatusByKey.set(work.key, 'loading');
      }

      const roundQuery = reviewRoundQueries[index];
      if (roundQuery?.data?.result?.data?.work_id === work.key && !roundQuery.isError) {
        reviewRoundsByKey.set(work.key, roundQuery.data.result.data);
        reviewRoundsStatusByKey.set(work.key, 'ready');
      } else if (roundQuery?.isError || roundQuery?.isSuccess) {
        reviewRoundsStatusByKey.set(work.key, isAuthError(roundQuery.error) ? 'forbidden' : 'failed');
      } else if (roundQuery?.isFetching) {
        reviewRoundsStatusByKey.set(work.key, 'loading');
      } else {
        reviewRoundsStatusByKey.set(work.key, 'idle');
      }
    }

    return deriveProjectAcceptance({
      projectKey: project,
      overview: overview.data,
      visibleWorks,
      knownEmpty,
      overviewFailed: overview.isError,
      snapshotsByKey,
      snapshotStatusByKey,
      snapshotFreshness: selectedSnapshot?.data?.freshness,
      reviewRoundsByKey,
      reviewRoundsStatusByKey,
      model: modelData,
      nowUnixMs,
    });
  }, [
    project,
    overview.data,
    overview.isError,
    knownEmpty,
    visibleWorks,
    snapshots,
    reviewRoundQueries,
    selectedSnapshot?.data?.freshness,
    modelData,
    nowUnixMs,
  ]);

  const lessonTargets = useMemo(
    () => derived.rows.slice(0, APPLIED_LESSONS_WORK_LIMIT),
    [derived.rows],
  );
  const appliedLessonQueries = useQueries({
    queries: lessonTargets.map((row) => ({
      ...lessonsListQueryOptions(
        project,
        row.workKey,
        revoked,
        requestedWork === null && !derived.coverage.allSnapshotsFailed && !derived.coverage.snapshotsLoading,
      ),
      retry: false,
      refetchInterval: false as const,
      meta: { failureScope: 'object' },
    })),
  });
  const appliedLessons = useMemo(() => {
    const byId = new Map<string, EnrichedLessonItem>();
    appliedLessonQueries.forEach((query, index) => {
      if (!query.isSuccess) return;
      const target = lessonTargets[index];
      const page = query.data?.result?.data;
      if (!Array.isArray(page?.items)) return;
      for (const item of page.items) {
        if (!item?.lesson_id) continue;
        const normalized = visibleLesson(item, language, target?.rawTitle);
        if (normalized.status === 'revoked') continue;
        if (!byId.has(normalized.lesson_id)) byId.set(normalized.lesson_id, normalized);
      }
    });
    const active = [...byId.values()];
    const confirmed = active.filter((lesson) =>
      lesson.stage !== 'candidate'
      || (typeof lesson.adopted_count === 'number' && lesson.adopted_count > 0)
      || (typeof lesson.adjusted_count === 'number' && lesson.adjusted_count > 0)
      || (typeof lesson.not_applicable_count === 'number' && lesson.not_applicable_count > 0),
    );
    return confirmed.length > 0 ? confirmed : active;
  }, [appliedLessonQueries, lessonTargets, language]);

  const missing = notProvided(language);
  const value = (input: unknown, field?: string) => formatObservationValue(input, language, field);
  const readError = (testId: string) => (
    <Typography.Text type="warning" data-testid={testId}>
      {t('acceptance.readFailed')}
    </Typography.Text>
  );
  const loadingText = <Typography.Text type="secondary">{t('common.loading')}</Typography.Text>;
  const emptyText = <Typography.Text type="secondary">{t('acceptance.notObserved')}</Typography.Text>;

  const backToList = requestedWork !== null ? (
    <button
      type="button"
      className="acceptance-link-btn"
      data-testid="acceptance-detail-back"
      onClick={closeDetail}
    >
      <DisplayIcon icon={ArrowLeftIcon} />
      {t('projectAcceptance.detailBack')}
    </button>
  ) : null;

  if (revoked || isAuthError(overview.error)) return <>{backToList}<ObservationForbidden /></>;

  function retryReads() {
    if (overview.isError || derived.coverage.overviewPartial) void overview.refetch();
    for (const query of snapshots) if (query.isError) void query.refetch();
    for (const query of reviewRoundQueries) if (query.isError) void query.refetch();
  }

  function selectWork(key: string) {
    const next = new URLSearchParams(searchParams);
    next.set('tab', 'acceptance');
    next.set('work', key);
    next.delete('round');
    setSearchParams(next, { state: { ...location.state, fromOutcomes: project } });
  }

  function closeDetail() {
    if (location.state?.fromOutcomes === project) {
      navigate(-1);
      return;
    }
    const next = new URLSearchParams(searchParams);
    next.delete('work');
    next.delete('round');
    setSearchParams(next, { replace: true, state: location.state });
  }

  function selectFilter(filter: AcceptanceDetailFilter) {
    const next = new URLSearchParams(searchParams);
    next.set('tab', 'acceptance');
    next.delete('work');
    next.delete('round');
    next.delete('page');
    next.delete('outcomePage');
    if (filter === 'all') next.delete('detail');
    else next.set('detail', filter);
    setSearchParams(next, { state: { projectList: location.state?.projectList } });
  }

  function selectRound(round: string) {
    const next = new URLSearchParams(searchParams);
    next.set('work', workId);
    if (round === currentRound) next.delete('round');
    else next.set('round', round);
    setSearchParams(next, { replace: true, state: location.state, preventScrollReset: true });
  }

  if (overview.isPending) {
    return (
      <div className="acceptance-page" data-testid="acceptance-page">
        {backToList}
        <div className="acceptance-state" data-testid="acceptance-loading">
          {t('projectAcceptance.loading')}
        </div>
      </div>
    );
  }

  if (overview.isError && !overview.data) {
    return (
      <div className="acceptance-page" data-testid="acceptance-page">
        {backToList}
        <Notice
          tone="warning"
          title={t('projectAcceptance.failedTitle')}
          extra={<Button size="small" onClick={retryReads}>{t('projectAcceptance.retry')}</Button>}
          className="acceptance-notice"
        >
          <span data-testid="acceptance-failed">{t('projectAcceptance.failedDescription')}</span>
        </Notice>
        <footer className="acceptance-coverage-footer" data-testid="acceptance-coverage">
          <FreshnessBadge freshness={FAILED_FRESHNESS} />
        </footer>
      </div>
    );
  }

  // Historical review selection only changes the displayed evidence.
  let detailView: ReactNode = null;
  if (selectedWork) {
    const reviewCandidateCurrent = reviewObject?.candidate_current ?? at(reviewObject, ['submission', 'candidate_current']);
    const {
      completionKnown, completionConfirmed, completionConflict, completionBindingMissing, completionReviewKind,
      integrationUnknown, integrationIsHistorical, integrationConfirmed, integrationRejected, integrationPrepared,
      reviewApproved, reviewState, simulatedReview, humanApproval, humanIndependentReview, deliveryComplete,
    } = deriveDeliveryFacts({
      snapshot: snapshotData,
      currentReview: currentReview.isError ? undefined : currentReview.data?.result.data,
      completion: completion.isError ? undefined : completion.data?.result.data,
      delivery: delivery.isError ? undefined : delivery.data?.result.data,
      integration: integration.isError ? undefined : integration.data?.result.data,
    });
    const completionReviewLabels: Record<string, string> = {
      team_independent: t('outcomeReviews.roles.independent_reviewer'),
      personal_self_review: t('outcomeReviews.roles.author_reviewer'),
      agent_review: t('outcomeReviews.roles.agent_reviewer'),
      simulated_member_independent: value('simulated_member_independent', 'independence_kind'),
    };

    const integrationData = integration.data?.result.data;
    const observedAt = at(integrationData, ['confirmation', 'envelope', 'record', 'data', 'provenance', 'observed_at_unix_ms']);
    const recordedAt = at(integrationData, ['confirmation', 'envelope', 'record', 'data', 'provenance', 'recorded_at_unix_ms']);

    const submittedArtifacts = asArray(at(reviewObject, ['submission', 'artifacts']));
    const primaryEvidence = asObject(at(evidence.data?.result.data, ['evidence']));
    const primaryArtifactId = asText(primaryEvidence?.artifact_id);
    const primaryArtifactDigest = asText(primaryEvidence?.artifact_digest);
    const artifacts = submittedArtifacts.length > 0 ? submittedArtifacts
      : primaryArtifactId && primaryArtifactDigest && primaryEvidence?.evidence_id === evidenceId ? [{
        query: { op: 'artifact.content', work_id: workId, artifact_id: primaryArtifactId, expected_sha256: primaryArtifactDigest },
        segment_query: { op: 'artifact.segment', work_id: workId, artifact_id: primaryArtifactId, expected_sha256: primaryArtifactDigest },
      }] : [];

    const verification = asArray(collaboration?.verification);
    const reviewDecisions = asArray(reviewObject?.decisions);
    const reviewFindings = asArray(at(reviewObject, ['findings', 'findings']));
    const requiredDependencies = snapshotData?.visible_contract?.required_dependencies
      ?? snapshotData?.published_contract?.required_dependencies
      ?? asArray(at(snapshotData, ['adopted_dependencies']))
      ?? [];

    const candidatePresent = collaboration?.candidate != null || collaboration?.review != null || currentReviewObject != null;
    const reviewIsHistorical = (reviewCandidateCurrent === false && at(reviewObject, ['submission', 'delivery_required']) !== false)
      || at(reviewObject, ['evidence_provenance', 'review_contract_matches_current']) === false;
    const snapshotLoading = selectedSnapshot == null || selectedSnapshot.isPending;
    const snapshotFailed = selectedSnapshot.isError || (selectedSnapshot.isSuccess && !snapshotData);
    const reviewLoading = Boolean(currentRound) && currentReview.isPending;
    const integrationLoading = Boolean(integrationId) && integration.isPending;
    const completionLoading = Boolean(selectedCompletionId) && completion.isPending;
    const acceptanceLoading = snapshotLoading || reviewLoading || integrationLoading || completionLoading || (enabled && delivery.isPending);
    const acceptanceUnknown = snapshotFailed || currentReview.isError || integration.isError || completion.isError || delivery.isError || completionBindingMissing;
    const showIntegration = collaboration?.delivery_required === true || Boolean(integrationId);
    const reviewMethod = simulatedReview ? t('acceptance.simulatedReview')
      : humanIndependentReview ? t('acceptance.humanIndependentReview') : null;

    const reviewStep: DeliveryStep = {
      key: 'review', title: t('acceptance.stepReview'),
      text: snapshotLoading || reviewLoading
        ? t('common.loading')
        : snapshotFailed || currentReview.isError
          ? t('acceptance.statusUnknown')
          : reviewApproved
            ? reviewMethod ? t('projectAcceptance.reviewBy', { method: reviewMethod }) : t('acceptance.statusApproved')
            : reviewState === 'approved'
              ? reviewIsHistorical ? t('acceptance.historical') : t('acceptance.statusUnknown')
              : reviewState === 'open'
                ? t('acceptance.statusReviewPending')
                : reviewState
                  ? t('acceptance.statusNotApproved')
                  : t('acceptance.statusNotStarted'),
      tone: snapshotFailed || currentReview.isError ? 'warning' : snapshotLoading || reviewLoading ? 'neutral' : reviewApproved ? 'positive' : reviewState === 'open' ? 'warning' : reviewState ? 'negative' : 'neutral',
      testId: reviewApproved && !currentReview.isError ? 'acceptance-current-approval' : reviewIsHistorical ? 'acceptance-review-history' : undefined,
    };
    const integrationStep: DeliveryStep = {
      key: 'integration', title: t('acceptance.stepIntegration'),
      text: snapshotLoading || integrationLoading
        ? t('common.loading')
        : snapshotFailed || integration.isError || integrationUnknown
          ? t('acceptance.statusUnknown')
          : integrationConfirmed
            ? t('acceptance.statusIntegrated')
            : integrationRejected
              ? t('acceptance.statusIntegrationRejected')
              : integrationPrepared
                ? t('acceptance.statusIntegrationPending')
                : t('acceptance.statusIntegrationNotPrepared'),
      tone: snapshotLoading || integrationLoading ? 'neutral' : snapshotFailed || integration.isError || integrationUnknown ? 'warning' : integrationConfirmed ? 'positive' : integrationRejected ? 'negative' : integrationPrepared ? 'warning' : 'neutral',
      testId: integrationRejected && !snapshotFailed && !integration.isError ? 'acceptance-integration-rejected' : undefined,
    };
    const closureStep: DeliveryStep = {
      key: 'acceptance', title: t('acceptance.stepAcceptance'),
      text: completionConflict
        ? t('acceptance.statusConflict')
        : acceptanceLoading
          ? t('common.loading')
          : acceptanceUnknown
            ? t('acceptance.statusUnknown')
            : completionConfirmed
              ? t('acceptance.statusCompleted')
              : deliveryComplete || completionKnown
                ? t('acceptance.statusCompletionUnconfirmed')
                : t('acceptance.noCompletionReceipt'),
      tone: completionConflict ? 'negative' : acceptanceUnknown ? 'warning' : acceptanceLoading ? 'neutral' : completionConfirmed ? 'positive' : deliveryComplete || completionKnown ? 'warning' : 'neutral',
      testId: completionConflict ? 'acceptance-completion-conflict' : undefined,
    };
    const highlightReview = !acceptanceUnknown && !acceptanceLoading && !completionConflict
      && (reviewState === 'open' || reviewState === 'rejected');
    const headline = highlightReview ? reviewStep : closureStep;
    const contextSteps = [highlightReview ? closureStep : reviewStep];
    if (showIntegration) contextSteps.push(integrationStep);

    const fiveFacts = extractFiveFactsSummary({
      delivery: delivery.isError ? undefined : delivery.data?.result.data,
      completion: completion.isError ? undefined : completion.data?.result.data,
      snapshot: snapshotData,
      language,
    });
    const mergedConfirmed = integrationConfirmed || fiveFacts.mergedStatus === 'satisfied';
    const externalReleaseStep = (fiveFacts.release.status !== 'missing' || fiveFacts.mergedStatus === 'satisfied')
      ? formatReleaseStep({ release: fiveFacts.release, mergedConfirmed, t })
      : { text: t('acceptance.unconfirmed'), tone: 'neutral' as const };
    const implementedPresent = candidatePresent || fiveFacts.implementedStatus === 'satisfied';
    const verificationStep: Pick<DeliveryStep, 'text' | 'tone'> = (() => {
      if (snapshotLoading) return { text: t('common.loading'), tone: 'neutral' };
      if (snapshotFailed) return { text: t('acceptance.statusUnknown'), tone: 'warning' };
      if (fiveFacts.verifiedStatus === 'satisfied') {
        return { text: t('acceptance.statusPassRecord'), tone: 'positive' };
      }
      if (fiveFacts.verifiedStatus === 'revoked') {
        return { text: t('acceptance.fiveFacts.statusVerificationRevoked'), tone: 'negative' };
      }
      if (fiveFacts.verifiedStatus === 'failed') {
        return { text: t('acceptance.fiveFacts.statusVerificationFailed'), tone: 'negative' };
      }
      if (fiveFacts.verifiedStatus === 'stale') {
        return { text: t('acceptance.fiveFacts.statusVerificationStale'), tone: 'warning' };
      }
      if (fiveFacts.verifiedStatus === 'missing' || fiveFacts.verifiedStatus === 'not_executed') {
        return { text: t('acceptance.statusNoRecord'), tone: 'neutral' };
      }
      if (verification.length === 0) {
        return { text: t('acceptance.statusNoRecord'), tone: 'neutral' };
      }
      return verification.every((entry) => at(entry, ['outcome']) === 'passed')
        ? { text: t('acceptance.statusPassRecord'), tone: 'positive' }
        : { text: t('acceptance.statusCheckRecord'), tone: 'warning' };
    })();

    const steps: DeliveryStep[] = [
      {
        key: 'candidate', title: t('acceptance.stepCandidate'),
        text: snapshotLoading ? t('common.loading') : snapshotFailed ? t('acceptance.statusUnknown') : implementedPresent ? t('acceptance.statusRecorded') : t('acceptance.statusNotGenerated'),
        tone: snapshotFailed ? 'warning' : snapshotLoading ? 'neutral' : implementedPresent ? 'positive' : 'neutral',
      },
      {
        key: 'verification', title: t('acceptance.stepVerification'),
        ...verificationStep,
      },
      // Team's closure receipt does not attest business sign-off; external release reads live receipt fields when recorded.
      { key: 'business', title: t('acceptance.businessConfirmation'), text: t('acceptance.unconfirmed'), tone: 'neutral' },
      { key: 'external', title: t('acceptance.externalDelivery'), ...externalReleaseStep },
    ];

    const currentVersionText = collaboration?.candidate?.current === false
      ? t('acceptance.historyVersions')
      : t('acceptance.currentVersion');
    const selectedReviewState = asText(reviewObject?.state);
    const selectedReviewStatus = selectedReviewState === 'open' || selectedReviewState === 'approved'
      || selectedReviewState === 'rejected' || selectedReviewState === 'invalidated' ? selectedReviewState : 'unknown';
    const selectedReviewLabel = t(`outcomeReviews.states.${selectedReviewStatus}`);
    const acceptanceCriteria = snapshotData?.visible_contract?.acceptance ?? snapshotData?.published_contract?.acceptance;
    const sourceData = source.data?.result.data;
    const sourceUpdated = sourceData?.source_synchronized === true
      && sourceData?.cursor_current === true && sourceData?.projection_current === true;
    const verificationRows = verification.map((entry, index) => ({
      key: index,
      check: checkLabel(at(entry, ['check']), { language, position: index + 1 }).text,
      outcome: at(entry, ['outcome']) === 'passed' ? t('acceptance.statusPassed') : at(entry, ['outcome']) === 'failed' ? t('acceptance.statusFailed') : t('acceptance.statusUnknown'),
      version: currentVersionText,
    }));

    const selectedTitle = workLabel(selectedWork.title, { language, recordedTitle: true }).text;

    detailView = (
      <section className="acceptance-detail" data-testid="acceptance-detail">
        <div className="acceptance-detail-bar">
          <h2 className="acceptance-detail-title">{selectedTitle}</h2>
          <div className="acceptance-detail-actions">
            <button
              type="button"
              className="acceptance-link-btn"
              data-testid="acceptance-detail-task-link"
              onClick={() => open(taskPath(project, selectedWork.key))}
            >
              {t('projectAcceptance.detailOpenTask')}
              <DisplayIcon icon={ArrowRightIcon} />
            </button>
            {backToList}
          </div>
        </div>

        <Card className="acceptance-overview" data-testid="acceptance-evidence-chain">
          <section className="obs-focus" data-tone={headline.tone === 'warning' || headline.tone === 'negative' ? 'attention' : 'normal'}>
            <div className="obs-focus-label">{headline.title}</div>
            <h2 className="obs-focus-title" data-testid={`delivery-step-${headline.key}`}>
              <span data-testid={headline.testId}>{headline.text}</span>
            </h2>
            <p className="obs-focus-copy acceptance-context">
              {contextSteps.map(step => (
                <span key={step.key}>
                  {step === reviewStep && reviewMethod ? null : <span className="acceptance-step-label">{step.title}</span>}
                  <span data-testid={`delivery-step-${step.key}`}><span data-testid={step.testId}>{step.text}</span></span>
                </span>
              ))}
            </p>
            {integrationIsHistorical ? (
              <div className="obs-focus-note" data-testid="acceptance-integration-history">{t('acceptance.integrationHistorical')}</div>
            ) : null}
          </section>

          <div className="acceptance-basis">
            <div>
              <h3>{t('acceptance.evidenceChain')}</h3>
              <DeliverySteps steps={steps} testId="acceptance-supporting-facts" />
              {integrationId ? (
                <div className="acceptance-times" data-testid="acceptance-times">
                  <span>{t('acceptance.externalObserved')} <RecordedTime value={observedAt} /></span>
                  <span>{t('acceptance.awrRecorded')} <RecordedTime value={recordedAt} /></span>
                </div>
              ) : null}
            </div>
            {acceptanceCriteria && acceptanceCriteria.length > 0 ? (
              <div className="acceptance-requirements" data-testid="outcome-acceptance-requirements">
                <h3>{t('acceptance.currentRequirements')}</h3>
                <ul>{acceptanceCriteria.map((criterion, index) => <li key={index}>{value(criterion)}</li>)}</ul>
              </div>
            ) : null}
          </div>
          {simulatedReview ? (
            <div className="acceptance-pnote" data-testid="acceptance-independent-note">
              {t('projectAcceptance.independentNote')}
            </div>
          ) : null}
        </Card>

        <div className="acceptance-review-pair">
          <OutcomeReviewHistory
            key={`${project}:${workId}`}
            project={project}
            workId={workId}
            stream={selectedWork.workstream_id}
            currentRound={currentRound}
            selectedRound={selectedRound ?? undefined}
            onSelect={selectRound}
            revoked={revoked}
          />
          <Card size="small" title={t('acceptance.reviewChanges')} data-testid={`acceptance-review-${selectedRound ?? 'none'}`}>
            <Space direction="vertical" size={8} style={{ width: '100%' }}>
              <Space style={{ display: 'flex', justifyContent: 'space-between', width: '100%' }}>
                <Typography.Text>{t('outcomeReviews.selected')}</Typography.Text>
                <Typography.Text>{selectedRound === currentRound ? currentVersionText : t('acceptance.historyVersions')} · {selectedReviewLabel}</Typography.Text>
              </Space>
              {selectedRound && selectedRound !== currentRound ? <Typography.Text type="secondary">{t('outcomeReviews.browsingEarlier')}</Typography.Text> : null}
              {reviewCandidateCurrent == null ? (
                <Typography.Text type="secondary" data-testid="acceptance-review-currentness">{missing}</Typography.Text>
              ) : null}
              {reviewIsHistorical ? <Tag color="warning">{t('acceptance.historical')}</Tag> : null}
              <Typography.Text type="secondary">{t('acceptance.reviewChangeNote')}</Typography.Text>
              {selectedRound === currentRound && completionKnown && completionReviewKind ? (
                <Typography.Text type="secondary" data-testid="completion-independence">
                  {completionReviewLabels[completionReviewKind ?? ''] ?? t('outcomeReviews.methodUnknown')}
                </Typography.Text>
              ) : null}
              {at(reviewObject, ['evidence_provenance', 'author_self_report']) === true ? <Typography.Text type="secondary">{t('acceptance.selfReport')}</Typography.Text> : null}
              {at(reviewObject, ['evidence_provenance', 'execution_consistency', 'independent_verification']) === false ? <Typography.Text type="secondary">{t('acceptance.nonIndependent')}</Typography.Text> : null}
              {review.isError ? readError('acceptance-review-explanation-error')
                : selectedRound && review.isPending ? loadingText
                  : reviewObject ? (
                    <>
                      {reviewDecisions.map((decision, index) => (
                        <Space direction="vertical" size={4} key={asText(at(decision, ['decision_id'])) ?? index} data-testid="review-explanation" style={{ width: '100%' }}>
                          {humanApprovalForDecision(decision) !== null ? (
                            <Typography.Text type="secondary" data-testid="decision-human-approval">
                              {humanApprovalForDecision(decision) === false ? t('acceptance.noHumanApproval')
                                : selectedRound !== currentRound || humanApproval === true ? t('acceptance.humanApproved')
                                  : t('acceptance.unconfirmed')}
                            </Typography.Text>
                          ) : null}
                          <Typography.Text strong>{t('acceptance.reviewReason')}</Typography.Text>
                          <Typography.Paragraph ellipsis={{ rows: 4, expandable: true, symbol: t('acceptance.readMore') }} style={{ marginBottom: 0, whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>
                            {value(at(decision, ['reason']))}
                          </Typography.Paragraph>
                        </Space>
                      ))}
                      {reviewFindings.map((finding, index) => (
                        <Space key={asText(at(finding, ['finding_key'])) ?? index} direction="vertical" size={4} style={{ width: '100%', overflowWrap: 'anywhere' }} data-testid="review-finding">
                          <Space wrap>
                            <Typography.Text strong>{t('acceptance.reviewFinding')}</Typography.Text>
                            <Tag color={at(finding, ['severity']) === 'blocking' && at(finding, ['state']) === 'open' ? 'error' : 'default'}>{value(at(finding, ['severity']), 'severity')}</Tag>
                            <Tag>{at(finding, ['state']) === 'open' ? t('acceptance.findingOpen') : value(at(finding, ['state']), 'state')}</Tag>
                          </Space>
                          <Typography.Text>{value(at(finding, ['summary']))}</Typography.Text>
                          {asText(at(finding, ['criterion'])) ? <Typography.Text type="secondary">{t('acceptance.findingCriterion')}: {value(at(finding, ['criterion']))}</Typography.Text> : null}
                          {(['given', 'when', 'then'] as const).map((part) => (
                            asText(at(finding, ['counterexample', part])) ? (
                              <Typography.Text key={part} type="secondary">
                                {t(`acceptance.counterexample.${part}`)}: {value(at(finding, ['counterexample', part]))}
                              </Typography.Text>
                            ) : null
                          ))}
                        </Space>
                      ))}
                      {reviewDecisions.length === 0 && reviewFindings.length === 0 ? (
                        <Typography.Text type="secondary">{t('acceptance.noReviewExplanation')}</Typography.Text>
                      ) : null}
                    </>
                  ) : null}
            </Space>
          </Card>
        </div>

        {verificationRows.length > 0 ? (
          <Card size="small" title={t('acceptance.verificationTitle')} data-testid="acceptance-verification">
            <Table
              size="small"
              rowKey="key"
              pagination={false}
              dataSource={verificationRows}
              columns={[
                { title: t('acceptance.verificationContent'), dataIndex: 'check' },
                { title: t('acceptance.verificationResult'), dataIndex: 'outcome', render: (text) => <Tag color={text === t('acceptance.statusPassed') ? 'success' : text === t('acceptance.statusFailed') ? 'error' : 'default'}>{text}</Tag> },
                { title: t('acceptance.boundVersion'), dataIndex: 'version' },
              ]}
            />
            <Typography.Text type="secondary">{t('acceptance.verificationNote')}</Typography.Text>
          </Card>
        ) : null}

        {requiredDependencies.length > 0 ? (
          <Card size="small" title={t('acceptance.requiredWork')}>
            <List
              size="small"
              dataSource={requiredDependencies}
              renderItem={(dependency) => {
                const key = asText(dependency);
                const related = works.find((work) => work.key === key);
                return (
                  <List.Item>
                    <Typography.Text>{related ? workLabel(related.title, { language, recordedTitle: true }).text : t('acceptance.relatedWork')}</Typography.Text>
                  </List.Item>
                );
              }}
            />
          </Card>
        ) : null}

        {artifacts.length > 0 ? (
          <Card size="small" title={t('acceptance.artifacts')}>
            {artifacts.map((artifact, index) => {
              const artifactId = asText(at(artifact, ['query', 'artifact_id']));
              return (
                <div key={artifactId ?? index} data-testid={`acceptance-artifact-${artifactId}`}>
                  <ArtifactReader project={project} artifact={artifact} revoked={revoked} />
                </div>
              );
            })}
          </Card>
        ) : null}

        {collaboration?.source_state ? (
          <Card size="small" title={t('acceptance.projectRecords')} data-testid="outcome-project-records">
            <Space direction="vertical" size={8}>
              <Typography.Text>{source.isError ? t('acceptance.readFailed') : source.isPending ? t('common.loading')
                : sourceUpdated ? t('acceptance.recordsUpdated') : sourceData?.source_synchronized === false
                  ? t('acceptance.recordsPending') : t('acceptance.notObserved')}</Typography.Text>
              <Typography.Text type="secondary">{t('acceptance.recordsNote')}</Typography.Text>
            </Space>
          </Card>
        ) : null}

        <OutcomeActivity key={`activity:${project}:${workId}`} project={project} workId={workId} revoked={revoked} />

        {review.isError ? readError('acceptance-review-error') : null}
        {selectedRound !== currentRound && currentReview.isError ? readError('acceptance-current-review-error') : null}
        {evidence.isError ? readError('acceptance-evidence-error') : null}
        {execution.isError ? readError('acceptance-execution-error') : null}
        {claim.isError ? readError('acceptance-claim-error') : null}
        {completion.isError ? readError('acceptance-completion-error') : null}
        {integration.isError ? readError('acceptance-integration-error') : null}
        {source.isError ? readError('acceptance-source-error') : null}
        {delivery.isError ? readError('acceptance-delivery-error') : null}
        {selectedSnapshot?.isError ? readError('acceptance-snapshot-error') : null}
        {acceptanceLoading || (enabled && ((Boolean(evidenceId) && evidence.isPending) || (Boolean(executionId) && execution.isPending) || (Boolean(claimId) && claim.isPending) || (Boolean(collaboration?.source_state) && source.isPending))) ? loadingText : null}
        {!acceptanceLoading && !acceptanceUnknown && !selectedRound && !selectedCompletionId ? emptyText : null}
      </section>
    );
  }

  const { counts, coverage } = derived;
  const activeCountSlice = activeDetail === 'all' ? counts.total : counts[activeDetail];
  const visibleRows = activeCountSlice.items;
  const isPartial = !coverage.allSnapshotsFailed && (
    coverage.snapshotsFailed > 0
    || coverage.roundsFailed > 0
    || coverage.overviewPartial
  );
  const freshness = coverage.allSnapshotsFailed ? FAILED_FRESHNESS : derived.freshness;
  const coverageFooter = (
    <footer className="acceptance-coverage-footer" data-testid="acceptance-coverage">
      <div data-testid="acceptance-from-works">
        {t('projectAcceptance.coverageFromWorks', { count: coverage.snapshotsLoaded + coverage.knownEmpty, total: works.length })}
      </div>
      {freshness ? <FreshnessBadge freshness={freshness} /> : null}
    </footer>
  );
  const readNotices = (
    <>
      {coverage.allSnapshotsFailed ? (
        <Notice
          tone="warning"
          title={t('projectAcceptance.failedTitle')}
          extra={<Button size="small" onClick={retryReads}>{t('projectAcceptance.retry')}</Button>}
          className="acceptance-notice"
        >
          <span data-testid="acceptance-failed">{t('projectAcceptance.failedDescription')}</span>
        </Notice>
      ) : null}

      {isPartial ? (
        <Notice
          tone="warning"
          title={t('projectAcceptance.partialTitle')}
          extra={<Button size="small" onClick={retryReads}>{t('projectAcceptance.retry')}</Button>}
          className="acceptance-notice"
        >
          <span data-testid="acceptance-partial">
            {requestedWork === null ? t('projectAcceptance.partialDescription') : t('acceptance.readFailed')}
          </span>
        </Notice>
      ) : null}
    </>
  );

  if (requestedWork !== null) {
    return (
      <div className="acceptance-page" data-testid="acceptance-page">
        {detailView ?? (
          <>
            {backToList}
            <div role="status" className="acceptance-state" data-testid="acceptance-unavailable">
              {t('projectAcceptance.unavailable')}
            </div>
          </>
        )}
        {readNotices}
        {coverageFooter}
      </div>
    );
  }

  const showUnknown = !coverage.snapshotsLoading && !coverage.allSnapshotsFailed && !isPartial && coverage.hasUnknownFacts;

  const commonUnknownIntegration = showUnknown && visibleRows.length > 1
    && visibleRows.every((row) => row.integration === 'unknown');
  const showIntegrationColumn = !commonUnknownIntegration && visibleRows.some((row) => row.integration !== 'not_required');
  const tableRows: DataTableRow[] = visibleRows.map((row) => {
    const titleText = workLabel(row.rawTitle, { language, recordedTitle: true }).text;
    const ownerText = row.ownerName
      ? t('projectAcceptance.owner', { name: row.ownerName })
      : t('projectAcceptance.ownerUnknown');
    const reviewMeta = formatReviewMeta(row, t, language);
    const reviewStateLabel = t(`projectAcceptance.roundStates.${row.latestReview.state}`);

    return {
      key: row.workKey,
      testId: `acceptance-work-${row.workKey}`,
      highlighted: row.highlighted,
      onOpen: () => selectWork(row.workKey),
      cells: [
        <div>
          <div className="acceptance-task-title">{titleText}</div>
          <div className="acceptance-sm">
            {ownerText}
            {row.hasClosureRecord ? ` · ${t('projectAcceptance.closureRecord')}` : null}
          </div>
        </div>,
        formatVersion(row, t),
        row.checks.length > 0 ? (
          <div className="acceptance-chips">
            {row.checks.map((check, index) => (
              <span className="acceptance-chip" key={`${row.workKey}-check-${index}`}>
                <span className="acceptance-check-icon" data-outcome={check.outcome}>
                  {check.outcome === 'failed'
                    ? <CircleXIcon size={12} strokeWidth={1.5} aria-hidden="true" />
                    : check.outcome === 'unknown'
                      ? <ClockIcon size={12} strokeWidth={1.5} aria-hidden="true" />
                      : <CheckIcon size={12} strokeWidth={1.5} aria-hidden="true" />}
                </span>
                {checkLabel(check.rawCheck, { language, position: index + 1 }).text}
              </span>
            ))}
          </div>
        ) : (
          <span className="acceptance-sm">{t('projectAcceptance.noChecks')}</span>
        ),
        <div>
          <span className="obs-tag" data-tone={reviewTagTone(row.latestReview.state)}>
            <StatusLamp lamp={reviewTagLamp(row.latestReview.state)} />
            {reviewStateLabel}
          </span>
          {reviewMeta ? <div className="acceptance-review-meta">{reviewMeta}</div> : null}
        </div>,
        !showIntegrationColumn || row.integration === 'not_required' ? null
          : <span className="acceptance-sm">{t(`projectAcceptance.integration.${row.integration}`)}</span>,
      ],
    };
  });

  const renderLeadCount = (filter: AcceptanceDetailFilter, count: number | null, label: string) => {
    if (count === null) {
      return <span data-testid={`acceptance-summary-${filter}`}>{label}</span>;
    }
    return (
      <button
        type="button"
        className="obs-filter-option acceptance-lead-link"
        data-testid={`acceptance-summary-${filter}`}
        aria-pressed={activeDetail === filter}
        onClick={() => selectFilter(filter)}
      >
        {label}
      </button>
    );
  };

  const sectionCount = <span data-testid="acceptance-section-count">{activeCountSlice.count ?? '—'}</span>;

  const verifiedSummaryItems = derived.requirements.verified.length > 0
    ? derived.requirements.verified.map((item, idx) => ({
      key: `v-${item.workKey}-${idx}`,
      workKey: item.workKey,
      label: readableNarrative(item.criterion, language) ?? workLabel(item.workTitle, { language, recordedTitle: true }).text,
      taskTitle: workLabel(item.workTitle, { language, recordedTitle: true }).text,
      hasOutcome: true,
    }))
    : counts.approved.items.map((row) => ({
      key: `va-${row.workKey}`,
      workKey: row.workKey,
      label: workLabel(row.rawTitle, { language, recordedTitle: true }).text,
      taskTitle: null as string | null,
      hasOutcome: true,
    }));

  const missingSummaryItems = [
    ...derived.requirements.missing.map((item, idx) => ({
      key: `m-${item.workKey}-${idx}`,
      workKey: item.workKey,
      label: readableNarrative(item.criterion, language) ?? workLabel(item.workTitle, { language, recordedTitle: true }).text,
      reason: t(`projectAcceptance.requirementsSummary.reasons.${item.reason}`),
      hasOutcome: item.reason !== 'not_submitted',
    })),
    ...(derived.requirements.missing.length === 0 ? [
      ...counts.rejected.items.map((row) => ({
        key: `mr-${row.workKey}`,
        workKey: row.workKey,
        label: workLabel(row.rawTitle, { language, recordedTitle: true }).text,
        reason: t('projectAcceptance.requirementsSummary.reasons.review_rejected'),
        hasOutcome: true,
      })),
      ...counts.open.items.map((row) => ({
        key: `mo-${row.workKey}`,
        workKey: row.workKey,
        label: workLabel(row.rawTitle, { language, recordedTitle: true }).text,
        reason: t('projectAcceptance.requirementsSummary.reasons.review_open'),
        hasOutcome: true,
      })),
      ...derived.requirements.unsubmittedWorks.slice(0, 6).map((work) => ({
        key: `mu-${work.workKey}`,
        workKey: work.workKey,
        label: t('projectAcceptance.requirementsSummary.unsubmittedItem', {
          title: workLabel(work.rawTitle, { language, recordedTitle: true }).text,
        }),
        reason: t('projectAcceptance.requirementsSummary.reasons.not_submitted'),
        hasOutcome: false,
      })),
    ] : []),
  ];

  const showRequirementsSummary = !coverage.snapshotsLoading
    && !coverage.allSnapshotsFailed
    && !coverage.paginated
    && (verifiedSummaryItems.length > 0 || missingSummaryItems.length > 0);

  return (
    <div className="acceptance-page" data-testid="acceptance-page">
      {readNotices}

      <p className="acceptance-lead" data-testid="acceptance-lead">
        {coverage.snapshotsLoading ? (
          <span data-testid="acceptance-loading">{t('projectAcceptance.loading')}</span>
        ) : coverage.paginated && tableRows.length > 0 ? (
          <span data-testid="acceptance-partial-page">{t('projectAcceptance.partialPage', { count: tableRows.length })}</span>
        ) : counts.total.count === null ? null : (
          <>
            {renderLeadCount(
              'all',
              counts.total.count,
              t('projectAcceptance.leadTotal', { count: counts.total.count }),
            )}
            {renderLeadCount('approved', counts.approved.count, t('projectAcceptance.leadApproved', { count: counts.approved.count ?? '—' }))}
            {renderLeadCount('open', counts.open.count, t('projectAcceptance.leadOpen', { count: counts.open.count ?? '—' }))}
            {renderLeadCount('rejected', counts.rejected.count, t('projectAcceptance.leadRejected', { count: counts.rejected.count ?? '—' }))}
          </>
        )}
      </p>

      {showUnknown ? (
        <p className="acceptance-unknown" data-testid="acceptance-unknown">
          <span>{t(commonUnknownIntegration ? 'projectAcceptance.integrationUnconfirmed' : 'projectAcceptance.unknownTitle')}</span>
          {' '}{t('projectAcceptance.unknownDescription')}
        </p>
      ) : null}

      {showRequirementsSummary ? (
        <section className="acceptance-req-summary" data-testid="acceptance-requirements-summary">
          <div className="acceptance-req-col" data-testid="acceptance-verified-requirements">
            <h2 className="acceptance-req-heading">
              <CheckIcon size={14} strokeWidth={1.6} aria-hidden="true" />
              <span>{t('projectAcceptance.requirementsSummary.verifiedTitle')}</span>
              <span className="acceptance-req-count">{verifiedSummaryItems.length}</span>
            </h2>
            {verifiedSummaryItems.length > 0 ? (
              <ul className="acceptance-req-list">
                {verifiedSummaryItems.slice(0, 6).map((item) => (
                  <li key={item.key}>
                    <button
                      type="button"
                      className="acceptance-link-btn acceptance-req-item-btn"
                      onClick={() => selectWork(item.workKey)}
                    >
                      {item.label}
                    </button>
                    {item.taskTitle && item.taskTitle !== item.label ? (
                      <span className="acceptance-sm">{item.taskTitle}</span>
                    ) : null}
                  </li>
                ))}
              </ul>
            ) : (
              <p className="acceptance-sm">{t('projectAcceptance.requirementsSummary.verifiedEmpty')}</p>
            )}
          </div>
          <div className="acceptance-req-col" data-testid="acceptance-missing-requirements">
            <h2 className="acceptance-req-heading">
              <ClockIcon size={14} strokeWidth={1.6} aria-hidden="true" />
              <span>{t('projectAcceptance.requirementsSummary.missingTitle')}</span>
              <span className="acceptance-req-count">{missingSummaryItems.length}</span>
            </h2>
            {missingSummaryItems.length > 0 ? (
              <ul className="acceptance-req-list">
                {missingSummaryItems.slice(0, 6).map((item) => (
                  <li key={item.key}>
                    <button
                      type="button"
                      className="acceptance-link-btn acceptance-req-item-btn"
                      onClick={() => (item.hasOutcome ? selectWork(item.workKey) : open(taskPath(project, item.workKey)))}
                    >
                      {item.label}
                    </button>
                    <span className="acceptance-sm">{item.reason}</span>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="acceptance-sm">{t('projectAcceptance.requirementsSummary.missingEmpty')}</p>
            )}
          </div>
        </section>
      ) : null}

      <Section
        className="acceptance-section"
        title={t('projectAcceptance.sectionTitle')}
        count={coverage.snapshotsLoading ? undefined : sectionCount}
        extra={activeDetail !== 'all' && (counts.total.count === null || coverage.paginated) ? (
          <button
            type="button"
            className="acceptance-link-btn"
            data-testid="acceptance-clear-filter"
            onClick={() => selectFilter('all')}
          >
            {t('projectAcceptance.showAll')}
          </button>
        ) : undefined}
      >
        {coverage.snapshotsLoading && tableRows.length === 0 ? (
          <div className="acceptance-empty" data-testid="acceptance-table-loading">
            {t('projectAcceptance.loading')}
          </div>
        ) : tableRows.length > 0 ? (
          <div className="acceptance-table" data-testid="acceptance-table" data-filter={activeDetail}>
            <DataTable
              columns={compact ? [{ key: 'outcome' }] : [
                { key: 'task', title: t('projectAcceptance.columns.task'), width: '26%' },
                { key: 'version', title: t('projectAcceptance.columns.version'), width: 80 },
                { key: 'checks', title: t('projectAcceptance.columns.checks') },
                { key: 'latestReview', title: t('projectAcceptance.columns.latestReview'), width: '26%' },
                ...(showIntegrationColumn ? [{ key: 'integration', title: t('projectAcceptance.columns.integration'), width: 144 }] : []),
              ]}
              rows={compact ? tableRows.map((row) => ({
                ...row,
                cells: [<div className="acceptance-compact">
                  {row.cells[0]}
                  {row.cells[1]}
                  {row.cells[3]}
                  {row.cells[2]}
                  {row.cells[4]}
                </div>],
              })) : tableRows}
              navigationWidth={36}
              stickyNavigation={false}
            />
          </div>
        ) : activeCountSlice.count === null || isPartial ? (
          <div className="acceptance-empty" role="status" data-testid="acceptance-incomplete">
            {coverage.paginated ? t('projectAcceptance.emptyPage') : t('projectAcceptance.incomplete')}
          </div>
        ) : (
          <div className="acceptance-empty" data-testid={activeDetail === 'all' ? 'acceptance-empty' : 'acceptance-filter-empty'}>
            {activeDetail === 'all' ? t('projectAcceptance.emptyOutcomes') : t('projectAcceptance.emptyFilter')}
          </div>
        )}

        {total > ACCEPTANCE_PAGE_SIZE ? (
          <div className="acceptance-pagination" data-testid="acceptance-pagination">
            <Pagination
              current={page}
              total={total}
              simple={compact}
              pageSize={ACCEPTANCE_PAGE_SIZE}
              showSizeChanger={false}
              hideOnSinglePage
              onChange={(nextPage) => {
                const next = new URLSearchParams(searchParams);
                const pageKey = legacyPage ? 'page' : 'outcomePage';
                if (nextPage > 1 || legacyPage) next.set(pageKey, String(nextPage));
                else next.delete(pageKey);
                next.delete('work');
                next.delete('round');
                setSearchParams(next, { state: { projectList: location.state?.projectList } });
              }}
            />
          </div>
        ) : null}

        <div className="acceptance-pnote" data-testid="acceptance-independent-note">
          {t('projectAcceptance.independentNote')}
        </div>
      </Section>

      {appliedLessons.length > 0 ? (
        <div className="acceptance-applied-lessons" data-testid="acceptance-applied-lessons">
          <Section
            className="acceptance-section"
            title={t('projectAcceptance.appliedLessons.title')}
            count={appliedLessons.length}
            extra={(
              <Link
                to={`${projectPath(project)}?tab=knowledge&knowledge=lessons`}
                className="acceptance-link-btn"
                data-testid="acceptance-all-lessons-link"
              >
                {t('projectAcceptance.appliedLessons.viewAll')}
                <DisplayIcon icon={ArrowRightIcon} />
              </Link>
            )}
          >
            <p className="acceptance-pnote acceptance-lessons-note">
              {t('projectAcceptance.appliedLessons.subtitle')}
            </p>
            <div className="acceptance-lessons-body">
              <LessonCardList items={appliedLessons} testId="acceptance-applied-lessons-list" />
            </div>
          </Section>
        </div>
      ) : null}

      {coverageFooter}
    </div>
  );
}
