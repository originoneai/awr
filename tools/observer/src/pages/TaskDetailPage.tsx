import { useQuery } from '@tanstack/react-query';
import { Spin } from 'antd';
import { Fragment, useMemo, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useNavigate, useParams, useSearchParams } from 'react-router';
import { Notice } from '../components/display/Notice';
import { PageHeader } from '../components/display/PageHeader';
import { TaskStatusTag } from '../components/display/StatusTag';
import { BotIcon } from '../components/icons/prototype-icons';
import { InboxHumanActions, type HumanActionEntry } from '../components/InboxHumanActions';
import { projectGoalsQueryOptions, type ProjectGoalEntry } from '../components/projects/work-plan-model';
import { ObservationForbidden } from '../components/states';
import { WorkDetailPanel } from '../components/WorkDetailPanel';
import { workLabel } from '../core/observation';
import { readsAsName } from '../core/observation/owner';
import { deriveOverview, type DerivedTask, type DerivedTaskStatus } from '../core/overview';
import { isAuthError } from '../lib/api';
import { isUsableInboxModel, type InboxEntry } from '../lib/inbox-model';
import { useInboxModel } from '../lib/inbox-queries';
import { projectLabel } from '../lib/project-label';
import { projectPath } from '../lib/project-path';
import {
  overviewModelQueryOptions,
  overviewQueryOptions,
  projectsQueryOptions,
  workSnapshotQueryOptions,
} from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import type { TeamWork, WorkSnapshotData } from '../lib/types';
import './TaskDetailPage.css';

function mapRawTaskStatus(status: string | null | undefined): DerivedTaskStatus {
  const normalized = (status ?? '').trim().toLowerCase();
  switch (normalized) {
    case 'verified':
    case 'completed':
    case 'done':
      return 'verified';
    case 'claimed':
      return 'claimed';
    case 'returned':
    case 'reworking':
    case 'blocked':
      return 'returned';
    case 'review':
    case 'reviewing':
    case 'ready_for_review':
    case 'delivered':
      return 'review';
    case 'running':
    case 'in_progress':
    case 'implementing':
    case 'testing':
    case 'starting':
    case 'integrating':
      return 'running';
    case 'stalled':
      return 'stalled';
    case 'waiting':
    case 'waiting_user':
    case 'waiting_dependency':
      return 'waiting';
    case 'ready':
      return 'ready';
    case 'planned':
    case 'draft':
    case 'open':
    case 'unclaimed':
      return 'planned';
    default:
      return 'unknown';
  }
}

const DAY_MS = 86_400_000;
const ABNORMAL_LOCK_STATES = new Set(['stalled', 'abandoned', 'orphaned']);
const OPEN_REVIEW_STATES = new Set(['open', 'pending', 'in_review', 'awaiting_review', 'reviewing']);
const RETURNED_REVIEW_STATES = new Set(['rejected', 'returned', 'changes_requested']);

/** Checks authoritative snapshot recovery/lease signals plus derived stalled status. */
export function hasAbnormalLock(
  snapshot: WorkSnapshotData | null | undefined,
  derivedStatus: DerivedTaskStatus,
): boolean {
  const runtimeState = (snapshot?.runtime?.state ?? snapshot?.observation?.runtime?.state ?? '').trim().toLowerCase();
  if (derivedStatus === 'verified' || runtimeState === 'completed' || runtimeState === 'verified') {
    return false;
  }
  if (derivedStatus === 'stalled' || ABNORMAL_LOCK_STATES.has(runtimeState)) {
    return true;
  }
  const obsRuntime = snapshot?.observation?.runtime as Record<string, unknown> | undefined;
  if (obsRuntime?.recovery_blocked === true) return true;
  const recovery = obsRuntime?.recovery as Record<string, unknown> | undefined;
  if (
    recovery?.expired_claim === true
    || recovery?.unsettled_execution === true
    || recovery?.claim_binding_changed === true
  ) {
    return true;
  }
  const claim = snapshot?.observation?.claim as Record<string, unknown> | undefined;
  if (claim && (claim.lease_live === false || claim.epoch_matches_current === false)) {
    return true;
  }
  const execution = snapshot?.observation?.execution as Record<string, unknown> | undefined;
  if (execution?.recovery_blocked === true) return true;
  return false;
}

/**
 * Resolves an honest task status by preferring complete overview derivation and
 * falling back to authoritative work.snapshot runtime/review/phase facts when the
 * composed overview model left the task status unknown due to unread optional planes.
 */
export function resolveTaskStatus({
  workId,
  derivedTask,
  derivedOverview,
  snapshot,
  fallbackStatus,
  nowUnixMs,
  stalledAfterDays = 1,
}: {
  workId: string;
  derivedTask: DerivedTask | null;
  derivedOverview: ReturnType<typeof deriveOverview> | null;
  snapshot?: WorkSnapshotData | null;
  fallbackStatus?: string | null;
  nowUnixMs?: number | null;
  stalledAfterDays?: number;
}): DerivedTaskStatus {
  if (derivedTask?.status && derivedTask.status !== 'unknown') {
    return derivedTask.status;
  }

  const runtimeState = (snapshot?.runtime?.state ?? snapshot?.observation?.runtime?.state ?? '').trim().toLowerCase();
  if (runtimeState === 'completed' || runtimeState === 'verified') return 'verified';
  if (ABNORMAL_LOCK_STATES.has(runtimeState)) return 'stalled';

  const snapshotReviewState = (snapshot?.observation?.collaboration?.review?.state ?? '').trim().toLowerCase();
  if (OPEN_REVIEW_STATES.has(snapshotReviewState)) return 'review';
  if (RETURNED_REVIEW_STATES.has(snapshotReviewState)) return 'returned';

  const progress = snapshot?.observation?.progress;
  const progressPhase = typeof progress?.phase === 'string' ? progress.phase.trim().toLowerCase() : '';
  if (progressPhase === 'changes_requested' || progressPhase === 'returned') return 'returned';
  if (progressPhase === 'ready_for_review' || progressPhase === 'in_review') return 'review';

  const activeWait = derivedOverview?.waits.find((wait) => wait.task.id === workId) ?? null;
  const reportedAtRaw = snapshot?.observation?.reporting?.client_reported_at_unix_ms
    ?? snapshot?.observation?.last_activity_at_unix_ms
    ?? (typeof progress?.reported_at_unix_ms === 'number' ? progress.reported_at_unix_ms : null);
  const reportedAt = typeof reportedAtRaw === 'number' && Number.isFinite(reportedAtRaw) ? reportedAtRaw : null;
  const stalledAfterMs = Math.max(0, stalledAfterDays) * DAY_MS;

  if (
    runtimeState === 'claimed'
    && reportedAt != null
    && nowUnixMs != null
    && nowUnixMs >= reportedAt
    && (nowUnixMs - reportedAt) >= stalledAfterMs
    && (progressPhase === 'waiting_for_answer' || activeWait?.kind === 'decision')
  ) {
    return 'stalled';
  }

  if (activeWait) {
    if (activeWait.kind === 'review') return 'review';
    return 'waiting';
  }

  if (snapshot?.observation?.structured_waits?.status === 'provided' && (snapshot.observation.structured_waits.items?.length ?? 0) > 0) {
    return 'waiting';
  }

  if (progressPhase === 'waiting_for_answer' || progressPhase === 'waiting_user' || progressPhase === 'waiting_dependency' || progressPhase === 'blocked') {
    return 'waiting';
  }
  if (progressPhase === 'in_progress' || progressPhase === 'implementing' || progressPhase === 'testing') {
    return 'running';
  }
  if (progressPhase === 'ready') return 'ready';
  if (progressPhase === 'planned') return 'planned';

  return mapRawTaskStatus(runtimeState || fallbackStatus);
}

export interface TaskHumanActionResolution {
  entry: HumanActionEntry;
  allowDecision: boolean;
  allowReconcile: boolean;
  headingKey: 'waitingForYourAction' | 'waitingForYourReview' | null;
  prompt: string | null;
}

/**
 * Decides strictly on demand whether a task page should render human actions.
 * Healthy, completed, planned, or other members' review tasks render nothing.
 */
export function resolveTaskHumanAction({
  project,
  workId,
  reviewRoundId,
  derivedStatus,
  derivedOverview,
  inboxEntries,
  viewerPersonId,
  snapshot,
}: {
  project: string;
  workId: string;
  reviewRoundId: string | null;
  derivedStatus: DerivedTaskStatus;
  derivedOverview: ReturnType<typeof deriveOverview> | null;
  inboxEntries: readonly InboxEntry[];
  viewerPersonId: string | null;
  snapshot?: WorkSnapshotData | null;
}): TaskHumanActionResolution | null {
  if (!project || !workId) return null;

  const runtimeState = (snapshot?.runtime?.state ?? snapshot?.observation?.runtime?.state ?? '').trim().toLowerCase();
  const isCompleted = derivedStatus === 'verified' || runtimeState === 'completed' || runtimeState === 'verified';
  const allowReconcile = hasAbnormalLock(snapshot, derivedStatus);

  const matchedInbox = inboxEntries.find(
    (entry) => entry.mine && entry.projectKey === project && entry.taskId === workId,
  );
  if (matchedInbox) {
    return {
      entry: {
        key: matchedInbox.key,
        kind: matchedInbox.kind,
        projectKey: project,
        taskId: workId,
        sourceId: matchedInbox.sourceId ?? null,
      },
      allowDecision: true,
      allowReconcile,
      headingKey: 'waitingForYourAction',
      prompt: matchedInbox.question || matchedInbox.description || matchedInbox.title,
    };
  }

  if (!isCompleted) {
    const decisionWait = derivedOverview?.waits.find(
      (wait) => wait.kind === 'decision'
        && wait.task.id === workId
        && Boolean(viewerPersonId && wait.waitingOn.some((person) => person.id === viewerPersonId)),
    );
    if (decisionWait) {
      const isAnswer = Boolean(viewerPersonId && decisionWait.task.owner?.id === viewerPersonId);
      return {
        entry: {
          key: `decision:${project}:${workId}:${decisionWait.sourceId ?? 'current'}`,
          kind: isAnswer ? 'answer' : 'decision',
          projectKey: project,
          taskId: workId,
          sourceId: decisionWait.sourceId ?? null,
        },
        allowDecision: true,
        allowReconcile,
        headingKey: 'waitingForYourAction',
        prompt: decisionWait.what ?? null,
      };
    }

    const reviewWait = derivedOverview?.waits.find(
      (wait) => wait.kind === 'review' && wait.task.id === workId,
    );
    const isTaskOwner = Boolean(viewerPersonId && reviewWait?.task.owner?.id === viewerPersonId);
    // Never guess that an unknown reviewer queue belongs to the current viewer on normal browsing;
    // require either an explicit reviewer match or an explicit ?round= review link (non-owner).
    const waitTargetsViewer = Boolean(
      reviewWait && (
        (viewerPersonId && reviewWait.waitingOn.some((person) => person.id === viewerPersonId))
        || (Boolean(reviewRoundId) && reviewWait.waitingOnUnknown && !isTaskOwner)
      ),
    );
    const snapshotReview = snapshot?.observation?.collaboration?.review;
    const explicitOpenRound = Boolean(
      !derivedOverview
      && reviewRoundId
      && snapshotReview?.state
      && OPEN_REVIEW_STATES.has(snapshotReview.state.trim().toLowerCase()),
    );

    if (waitTargetsViewer || explicitOpenRound) {
      return {
        entry: {
          key: `review:${project}:${workId}:${reviewRoundId ?? reviewWait?.sourceId ?? snapshotReview?.id ?? 'current'}`,
          kind: 'decision',
          actionKind: 'review',
          projectKey: project,
          taskId: workId,
          sourceId: reviewRoundId ?? reviewWait?.sourceId ?? snapshotReview?.id ?? null,
        },
        allowDecision: true,
        allowReconcile,
        headingKey: 'waitingForYourReview',
        prompt: reviewWait?.what ?? null,
      };
    }
  }

  if (allowReconcile) {
    return {
      entry: {
        key: `reconcile:${project}:${workId}`,
        kind: 'decision',
        projectKey: project,
        taskId: workId,
        sourceId: null,
      },
      allowDecision: false,
      allowReconcile: true,
      headingKey: null,
      prompt: null,
    };
  }

  return null;
}

interface LinkedGoalRef {
  id: string;
  label: string;
}

function resolveLinkedGoals(
  workId: string,
  derivedTask: DerivedTask | null,
  projectGoals: readonly ProjectGoalEntry[],
  snapshot: WorkSnapshotData | undefined,
  fallbackLabel: (index: number) => string,
): LinkedGoalRef[] {
  const byId = new Map<string, ProjectGoalEntry>();
  for (const goal of projectGoals) {
    if (goal.goal_id) byId.set(goal.goal_id, goal);
  }
  const contractGoals = snapshot?.visible_contract?.goals ?? snapshot?.published_contract?.goals ?? [];

  const goalIds = derivedTask?.goalIds ?? [];
  if (goalIds.length > 0) {
    return goalIds.map((id, idx) => {
      const listedTitle = byId.get(id)?.title?.trim() ?? '';
      const contractTitle = typeof contractGoals[idx] === 'string' ? contractGoals[idx].trim() : '';
      const commitmentTitle = derivedTask?.commitments?.find((c) => c.kind === 'goal' && c.id === id)?.title?.trim() ?? '';
      const title = listedTitle || contractTitle || (commitmentTitle && commitmentTitle !== id ? commitmentTitle : '') || fallbackLabel(idx + 1);
      return { id, label: title };
    });
  }

  const matchedFromProject = projectGoals.filter((goal) =>
    Boolean(goal.tasks?.some((item) => item.work_id === workId || item.key === workId)),
  );
  if (matchedFromProject.length > 0) {
    return matchedFromProject.map((goal, idx) => ({
      id: goal.goal_id,
      label: goal.title?.trim() || fallbackLabel(idx + 1),
    }));
  }

  const contractTitles = new Set(
    contractGoals
      .filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
      .map((item) => item.trim()),
  );
  if (contractTitles.size > 0) {
    const matchedByTitle = projectGoals.filter((goal) => contractTitles.has(goal.title?.trim() ?? ''));
    if (matchedByTitle.length > 0) {
      return matchedByTitle.map((goal, idx) => ({
        id: goal.goal_id,
        label: goal.title?.trim() || fallbackLabel(idx + 1),
      }));
    }
  }

  return [];
}

export function TaskDetailPage() {
  const { t, i18n } = useTranslation();
  const navigate = useNavigate();
  const { task } = useParams();
  const [searchParams] = useSearchParams();
  const { projectKey } = useScope();
  const { revoked } = useRevocation();
  const projects = useQuery(projectsQueryOptions(revoked));
  const defaultProject = projects.data?.projects[0]?.key ?? null;
  const project = projectKey || searchParams.get('scope') || defaultProject || '';
  const reviewRoundId = searchParams.get('round');

  const overview = useQuery({
    ...overviewQueryOptions(project, revoked),
    enabled: Boolean(project) && !revoked,
  });
  const overviewModel = useQuery({
    ...overviewModelQueryOptions(project, revoked),
    enabled: Boolean(project) && !revoked,
  });
  const projectGoals = useQuery(projectGoalsQueryOptions(project, revoked));
  const inbox = useInboxModel();

  const workId = task ? decodeURIComponent(task) : '';
  const matchedWork = overview.data?.works.find((item) => item.key === workId);
  const fallbackWork: TeamWork | undefined = matchedWork ?? (workId && overview.data?.workstreams[0]
    ? {
      key: workId,
      title: workId,
      workstream_id: overview.data.workstreams[0].id,
      status: null,
      owner_person: null,
      agent: null,
      next_step: null,
      detail_loaded: false,
      contract_hash: '',
    }
    : undefined);

  const snapshot = useQuery(workSnapshotQueryOptions(
    fallbackWork && project ? project : null,
    fallbackWork?.key ?? '',
    fallbackWork?.workstream_id ?? '',
    revoked,
  ));

  const derivedOverview = useMemo(
    () => (overviewModel.data && isUsableInboxModel(overviewModel.data)
      ? deriveOverview(overviewModel.data.input)
      : null),
    [overviewModel.data],
  );
  const derivedTask = useMemo(
    () => derivedOverview?.tasks.find((item) => item.id === workId) ?? null,
    [derivedOverview, workId],
  );

  if (
    revoked
    || isAuthError(projects.error)
    || isAuthError(overview.error)
    || isAuthError(overviewModel.error)
    || isAuthError(snapshot.error)
  ) {
    return <ObservationForbidden />;
  }

  const backHref = project ? `/projects/${encodeURIComponent(project)}?tab=plan` : '/projects';
  const snapshotData = snapshot.data?.result.data;
  const derivedStatus: DerivedTaskStatus = resolveTaskStatus({
    workId,
    derivedTask,
    derivedOverview,
    snapshot: snapshotData,
    fallbackStatus: fallbackWork?.status,
    nowUnixMs: overviewModel.data?.input?.options?.nowUnixMs ?? null,
    stalledAfterDays: overviewModel.data?.input?.options?.stalledAfterDays ?? 1,
  });

  const rawTitle = derivedTask?.title ?? fallbackWork?.title ?? workId;
  const pageTitle = rawTitle
    ? workLabel(rawTitle, { language: i18n.language, recordedTitle: Boolean(derivedTask?.title || matchedWork?.title) }).text
    : t('plan.selectWork');

  const viewerPersonId = overviewModel.data?.input?.options?.views?.me?.personId ?? inbox.model.viewer?.id ?? null;
  const actionResolution = resolveTaskHumanAction({
    project,
    workId,
    reviewRoundId,
    derivedStatus,
    derivedOverview,
    inboxEntries: inbox.model.entries,
    viewerPersonId,
    snapshot: snapshotData,
  });

  const ownerRef = derivedTask?.owner;
  const ownerFallbackName = typeof fallbackWork?.owner_person === 'string' && readsAsName(fallbackWork.owner_person)
    ? fallbackWork.owner_person.trim()
    : null;
  const ownerName = ownerRef?.displayName ?? ownerFallbackName;
  const agentName = derivedTask?.agentName
    ?? (typeof fallbackWork?.agent === 'string' && fallbackWork.agent.trim() ? fallbackWork.agent.trim() : null);
  const projectList = projects.data?.projects ?? [];
  const matchedProjectIndex = projectList.findIndex((item) => item.key === project);
  const matchedProject = matchedProjectIndex >= 0 ? projectList[matchedProjectIndex] : null;
  const projectDisplayName = matchedProject ? projectLabel(matchedProject, matchedProjectIndex + 1) : null;
  const linkedGoals = resolveLinkedGoals(
    workId,
    derivedTask,
    projectGoals.data?.result?.data?.items ?? [],
    snapshotData,
    (index) => t('plan.detail.goalFallback', { index }),
  );

  const metaParts: ReactNode[] = [];
  if (ownerName) {
    metaParts.push(
      <span key="owner" className="task-detail-meta-item" data-testid="task-detail-owner">
        <span className="task-detail-meta-label">{t('plan.detail.ownerLabel')}</span>
        {ownerRef?.id ? (
          <Link
            to={`/members/${encodeURIComponent(ownerRef.id)}${project ? `?scope=${encodeURIComponent(project)}` : ''}`}
            className="task-detail-meta-link"
          >
            {ownerName}
          </Link>
        ) : (
          <span>{ownerName}</span>
        )}
      </span>,
    );
  }
  if (agentName) {
    metaParts.push(
      <span key="agent" className="task-detail-agent-chip" data-testid="task-detail-agent">
        <BotIcon size={13} strokeWidth={1.6} aria-hidden="true" />
        <span>{agentName}</span>
      </span>,
    );
  }
  if (linkedGoals.length > 0) {
    metaParts.push(
      <span key="goals" className="task-detail-meta-item" data-testid="task-detail-goals">
        <span className="task-detail-meta-label">{t('plan.detail.goalsLabel')}</span>
        {linkedGoals.map((goal, idx) => (
          <Fragment key={goal.id}>
            {idx > 0 ? <span>{t('common.listSeparator')}</span> : null}
            <Link
              to={`/goals/${encodeURIComponent(goal.id)}?scope=${encodeURIComponent(project)}`}
              className="task-detail-meta-link"
            >
              {goal.label}
            </Link>
          </Fragment>
        ))}
      </span>,
    );
  }
  if (project && projectDisplayName) {
    metaParts.push(
      <span key="project" className="task-detail-meta-item" data-testid="task-detail-project">
        <span className="task-detail-meta-label">{t('plan.detail.projectLabel')}</span>
        <Link to={projectPath(project)} className="task-detail-meta-link">
          {projectDisplayName}
        </Link>
      </span>,
    );
  }

  const isLoading = projects.isPending || (Boolean(project) && overview.isPending && !matchedWork);

  return (
    <div className="task-detail-page" data-testid="page-task-detail">
      <PageHeader
        variant="detail"
        title={pageTitle}
        subtitle={!isLoading && fallbackWork ? (
          <TaskStatusTag status={derivedStatus} live={derivedTask?.agentActive === true} />
        ) : undefined}
        meta={!isLoading && metaParts.length > 0 ? (
          <div className="task-detail-meta" data-testid="task-detail-meta">
            {metaParts.map((part, idx) => (
              <Fragment key={idx}>
                {idx > 0 ? <span className="task-detail-meta-sep" aria-hidden="true">·</span> : null}
                {part}
              </Fragment>
            ))}
          </div>
        ) : undefined}
        onBack={() => {
          if (window.history.length > 1) navigate(-1);
          else navigate(backHref);
        }}
        backLabel={t('plan.detail.backToPlan')}
      />

      {isLoading ? (
        <div className="task-detail-loading"><Spin /></div>
      ) : !project || (overview.isError && !fallbackWork) ? (
        <Notice tone="warning">{t('workPlan.partialDescription')}</Notice>
      ) : (
        <>
          {actionResolution && actionResolution.allowDecision ? (
            <InboxHumanActions
              standalone
              entry={actionResolution.entry}
              allowDecision
              allowReconcile={actionResolution.allowReconcile}
              heading={actionResolution.headingKey ? t(`plan.detail.${actionResolution.headingKey}`) : undefined}
              prompt={actionResolution.prompt}
            />
          ) : null}

          <WorkDetailPanel
            project={project}
            work={fallbackWork}
            reviewRoundId={reviewRoundId}
            hideHeader
            hideGoals={linkedGoals.length > 0}
          />

          {actionResolution && !actionResolution.allowDecision && actionResolution.allowReconcile && !overviewModel.isPending ? (
            <InboxHumanActions
              standalone
              entry={actionResolution.entry}
              allowDecision={false}
              allowReconcile
            />
          ) : null}
        </>
      )}
    </div>
  );
}
