import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Button, Select } from 'antd';
import type { TFunction } from 'i18next';
import { useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useParams, useSearchParams } from 'react-router';
import { FreshnessBadge, freshnessIsHealthy } from '../components/FreshnessBadge';
import { DataTable, type DataTableRow } from '../components/display/DataTable';
import { DisplayIcon } from '../components/display/DisplayIcon';
import { ArrowRightIcon } from '../components/icons/prototype-icons';
import { EmptyState } from '../components/display/EmptyState';
import { Notice } from '../components/display/Notice';
import { PageHeader } from '../components/display/PageHeader';
import { Section } from '../components/display/Section';
import { SegmentedControl } from '../components/display/SegmentedControl';
import { StatusLamp, TaskStatusTag } from '../components/display/StatusTag';
import { ObservationForbidden, PartialFailure } from '../components/states';
import { readableNarrative, workLabel } from '../core/observation';
import { readsAsName } from '../core/observation/owner';
import { hasObservationValue } from '../core/observation/values';
import {
  deriveOverview,
  type DerivedTask,
  type DerivedTaskStatus,
  type DerivedWait,
  type OverviewDerivation,
  type PersonPendingItem,
  type PersonSummary,
} from '../core/overview';
import { FORBIDDEN_VISIBLE_PATTERNS, humanText } from '../i18n/human-language';
import { ApiError, apiPost, isAuthError } from '../lib/api';
import { projectLabel } from '../lib/project-label';
import { projectPath } from '../lib/project-path';
import {
  overviewModelQueryOptions,
  projectsQueryOptions,
  queryKeys,
  readQueryDefaults,
  SNAPSHOT_POLL_INTERVAL_MS,
} from '../lib/queries';
import { useProjectNavigation } from '../lib/project-navigation';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import { taskPath } from '../lib/task-path';
import type { TeamOverviewModelResponse, TeamProject, TeamReadResponse } from '../lib/types';
import './PersonDetailPage.css';

interface Department {
  key: string;
  name: string;
}

interface DirectoryProject {
  key: string;
  name: string;
}

interface DirectoryMember {
  personId: string;
  name: string | null;
  available: boolean;
  departments: Department[];
  duty?: string;
  projects?: DirectoryProject[];
}

interface Directory {
  configured: boolean;
  organization: string | null;
  departments: Department[];
  updated_at_ms: number | null;
  members: DirectoryMember[];
}

interface Connection {
  kind: 'browser' | 'agent' | 'shared_access';
  client_name?: string;
  state: 'active' | 'revoked';
}

interface ConnectionsResponse {
  data: { items: Connection[]; next_cursor: string | null };
}

interface PersonHandoffItem {
  handoff_id: string;
  work_id: string;
  work_title: string;
  kind: 'execution' | 'responsibility';
  status: string;
  effective_status: string;
  pending: boolean;
  expired: boolean;
  from_person_id: string;
  to_person_id: string;
  from_display_name: string | null;
  to_display_name: string | null;
  created_at_unix_ms: number;
  updated_at_unix_ms: number;
  expires_at_unix_ms: number | null;
}

interface PersonHandoffsListData {
  items: PersonHandoffItem[];
  total: number;
  next_cursor: string | null;
  truncated?: boolean;
  as_of?: { at_unix_ms: number };
}

type TaskFilter = 'active' | 'all' | 'verified';

const DAY_MS = 86_400_000;

function isBoundedSelector(value: string): boolean {
  return value.length > 0 && value.length <= 128 && !/[\x00-\x1f\x7f]/.test(value);
}

function sanitizeAgentName(value: string | null | undefined, fallback: string): string {
  const name = value?.split('（')[0].trim() ?? '';
  if (!name || !readsAsName(name) || FORBIDDEN_VISIBLE_PATTERNS.some(({ pattern }) => pattern.test(name)) || /\bMCP\b/i.test(name)) {
    return fallback;
  }
  return name;
}

function safePersonName(
  candidates: ReadonlyArray<string | null | undefined>,
  language: string,
  fallback: string,
): { name: string; rawName: string | null; hasNamedRecord: boolean } {
  let sawNonEmpty = false;
  for (const candidate of candidates) {
    if (typeof candidate !== 'string') continue;
    const trimmed = candidate.trim();
    if (!trimmed) continue;
    sawNonEmpty = true;
    if (readsAsName(trimmed)) {
      return { name: trimmed, rawName: trimmed, hasNamedRecord: true };
    }
  }
  if (sawNonEmpty) {
    return { name: humanText('nameUnavailable', language), rawName: null, hasNamedRecord: true };
  }
  return { name: fallback, rawName: null, hasNamedRecord: false };
}

function safeTaskTitle(title: string | null | undefined, language: string, fallback: string): string {
  if (!title) return fallback;
  return workLabel(title, { language, recordedTitle: true, fallback }).text;
}

function isActiveTask(task: DerivedTask): boolean {
  return !['verified', 'planned', 'unknown'].includes(task.status);
}

function taskRiskOrder(status: DerivedTaskStatus): number {
  switch (status) {
    case 'returned': return 0;
    case 'stalled': return 1;
    case 'waiting': return 2;
    case 'review': return 3;
    case 'claimed': return 4;
    case 'running': return 5;
    case 'ready': return 6;
    case 'planned': return 7;
    case 'unknown': return 8;
    case 'verified': return 9;
  }
}

function pendingKindLabel(item: PersonPendingItem, t: TFunction, isViewer: boolean): string {
  if (item.kind === 'approval') return t(isViewer ? 'memberFocus.yourApproval' : 'memberFocus.approval');
  if (item.kind === 'handoff') return t(isViewer ? 'memberFocus.yourHandoff' : 'personDetail.pendingKinds.handoff');
  switch (item.wait?.kind) {
    case 'review': return t(isViewer ? 'memberFocus.yourReview' : 'memberFocus.review');
    case 'decision': return t(isViewer ? 'memberFocus.yourDecision' : 'memberFocus.decision');
    case 'dependency': return t('personDetail.pendingKinds.dependency');
    case 'external': return t('personDetail.pendingKinds.external');
    default: return t('personDetail.pendingKinds.other');
  }
}

function waitKindLabel(wait: DerivedWait, t: TFunction): string {
  switch (wait.kind) {
    case 'review': return t('memberFocus.review');
    case 'decision': return t('memberFocus.decision');
    case 'dependency': return t('personDetail.pendingKinds.dependency');
    case 'external': return t('personDetail.pendingKinds.external');
    default: return t('personDetail.pendingKinds.other');
  }
}

function safeNarrativeText(value: string | null | undefined, language: string, fallback: string): string {
  if (!value) return fallback;
  return readableNarrative(value, language) ?? (hasObservationValue(value) ? humanText('contentUnavailable', language) : fallback);
}

function elapsedWaitDays(
  explicitDays: number | null | undefined,
  sinceUnixMs: number | null | undefined,
  nowUnixMs: number | null | undefined,
): number | null {
  if (typeof explicitDays === 'number' && Number.isFinite(explicitDays) && explicitDays >= 0) {
    return Math.floor(explicitDays);
  }
  if (
    typeof sinceUnixMs === 'number' && Number.isFinite(sinceUnixMs)
    && typeof nowUnixMs === 'number' && Number.isFinite(nowUnixMs)
    && nowUnixMs >= sinceUnixMs
  ) {
    return Math.floor((nowUnixMs - sinceUnixMs) / DAY_MS);
  }
  return null;
}

function formatWaitDuration(days: number | null, t: TFunction): string {
  if (days === null) return '—';
  if (days === 0) return t('personDetail.waitToday');
  return t('personDetail.waitDays', { count: days });
}

export function PersonDetailPage() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const { id, member } = useParams();
  const [searchParams] = useSearchParams();
  const { projectKey } = useScope();
  const { revoked } = useRevocation();

  const personId = id ?? member ?? '';
  const explicitProject = projectKey || searchParams.get('scope') || null;
  const [selectedProject, setSelectedProject] = useState<string | null>(null);
  const [deniedScope, setDeniedScope] = useState<string | null>(null);

  const projects = useQuery(projectsQueryOptions(revoked));
  const projectList = projects.data?.projects ?? [];
  const defaultProject = projectList.length === 1 ? projectList[0].key : null;
  const validSelected = selectedProject && projectList.some((entry) => entry.key === selectedProject)
    ? selectedProject
    : null;
  const activeProject: string | null = explicitProject ?? validSelected ?? defaultProject;

  const scopeKey = `${activeProject ?? ''}\0${personId}`;
  const denied = revoked || isAuthError(projects.error) || deniedScope === scopeKey;

  useEffect(() => {
    if (!denied) return;
    for (const queryKey of [
      queryKeys.overviewModel(activeProject),
      ['team', 'directory', activeProject],
      ['team', 'connections', 'person-detail', activeProject],
      ['team', 'handoff.list', activeProject],
    ]) {
      void queryClient.cancelQueries({ queryKey });
      queryClient.removeQueries({ queryKey });
    }
  }, [activeProject, denied, queryClient]);

  const { back, fromProject } = useProjectNavigation(activeProject);
  const backHref = explicitProject ? `/members?scope=${encodeURIComponent(explicitProject)}` : '/members';

  if (denied) {
    return (
      <div className="person-detail-page" data-testid="page-person">
        <PageHeader
          variant="detail"
          title={t('personDetail.fallbackTitle')}
          onBack={() => back(backHref)}
          backLabel={fromProject ? t('projectViews.return') : t('personDetail.backToMembers')}
        />
        <ObservationForbidden />
      </div>
    );
  }

  return (
    <PersonDetailContent
      personId={personId}
      explicitProject={explicitProject}
      activeProject={activeProject}
      backHref={backHref}
      projectList={projectList}
      projectsPending={projects.isPending}
      projectsError={projects.isError}
      onRefreshProjects={() => void projects.refetch()}
      onSelectProject={setSelectedProject}
      onDenied={() => setDeniedScope(scopeKey)}
    />
  );
}

function PersonDetailContent({
  personId,
  explicitProject,
  activeProject,
  backHref,
  projectList,
  projectsPending,
  projectsError,
  onRefreshProjects,
  onSelectProject,
  onDenied,
}: {
  personId: string;
  explicitProject: string | null;
  activeProject: string | null;
  backHref: string;
  projectList: readonly TeamProject[];
  projectsPending: boolean;
  projectsError: boolean;
  onRefreshProjects: () => void;
  onSelectProject: (project: string) => void;
  onDenied: () => void;
}) {
  const { t, i18n } = useTranslation();
  const language = i18n.language;
  const queryClient = useQueryClient();
  const { revoked } = useRevocation();

  const { back, fromProject, detailState, open } = useProjectNavigation(activeProject);
  const [explicitFilter, setExplicitFilter] = useState<TaskFilter | null>(null);

  useEffect(() => {
    setExplicitFilter(null);
  }, [activeProject, personId]);

  const directoryQuery = useQuery({
    queryKey: ['team', 'directory', activeProject],
    queryFn: async ({ signal }) => {
      try {
        return await apiPost<{ data: Directory }>('/api/team/directory', { project: activeProject }, signal);
      } catch (error) {
        if (isAuthError(error)) queryClient.setQueryData(['team', 'directory', activeProject], null);
        throw error;
      }
    },
    enabled: activeProject !== null && !revoked,
    meta: { failureScope: 'object' },
    gcTime: 0,
    refetchOnMount: 'always',
    refetchOnWindowFocus: true,
    refetchInterval: false,
    retry: false,
  });

  const directoryDenied = isAuthError(directoryQuery.error);

  const overviewQuery = useQuery({
    ...overviewModelQueryOptions(activeProject, revoked),
    enabled: activeProject !== null && !revoked && !directoryDenied,
    meta: { failureScope: 'object' },
  });

  const connectionsQuery = useQuery({
    queryKey: ['team', 'connections', 'person-detail', activeProject] as const,
    queryFn: async ({ signal }) => {
      const response = await apiPost<ConnectionsResponse>(
        '/api/team/connections/list',
        { project: activeProject, limit: 50 },
        signal,
      );
      if (!Array.isArray(response.data?.items) || response.data.items.length > 50) {
        throw new ApiError('InvalidResponse', 'Connection list unavailable');
      }
      return response;
    },
    enabled: activeProject !== null && !revoked && !directoryDenied && !isAuthError(overviewQuery.error),
    meta: { failureScope: 'object' },
    gcTime: 0,
    refetchOnMount: 'always',
    refetchOnWindowFocus: false,
    refetchInterval: false,
    retry: false,
  });

  const handoffsQuery = useQuery({
    queryKey: ['team', 'handoff.list', activeProject, personId] as const,
    queryFn: ({ signal }) =>
      apiPost<TeamReadResponse<PersonHandoffsListData>>(
        '/api/team/read',
        {
          project: activeProject,
          query: {
            protocol_version: 1,
            op: 'handoff.list',
            recipient_person_id: personId,
            handoff_state: 'pending',
            limit: 20,
          },
        },
        signal,
      ),
    enabled: Boolean(activeProject) && isBoundedSelector(personId) && !revoked && !directoryDenied && !isAuthError(overviewQuery.error),
    meta: { failureScope: 'object' },
    ...readQueryDefaults,
    refetchInterval: SNAPSHOT_POLL_INTERVAL_MS,
    retry: false,
  });

  const handoffSessionExpired = handoffsQuery.error instanceof ApiError
    && (handoffsQuery.error.code === 'Unauthenticated' || handoffsQuery.error.code === 'SessionExpired');
  const handoffForbidden = handoffsQuery.error instanceof ApiError && handoffsQuery.error.code === 'Forbidden';
  const handoffUnsupported = handoffsQuery.error instanceof ApiError
    && (handoffsQuery.error.code === 'Unsupported' || handoffsQuery.error.code === 'InvalidInput');

  const accessDenied = revoked
    || directoryDenied
    || isAuthError(overviewQuery.error)
    || isAuthError(connectionsQuery.error)
    || handoffSessionExpired;

  useEffect(() => {
    if (accessDenied) onDenied();
  }, [accessDenied, onDenied]);

  const directory = directoryQuery.isFetchedAfterMount && !isAuthError(directoryQuery.error)
    ? directoryQuery.data?.data
    : undefined;

  const overviewData: TeamOverviewModelResponse | undefined = !isAuthError(overviewQuery.error)
    && overviewQuery.data?.project === (activeProject ?? '')
    && overviewQuery.data.input
    ? overviewQuery.data
    : undefined;

  const derived: OverviewDerivation | null = useMemo(() => {
    if (!overviewData) return null;
    try {
      return deriveOverview(overviewData.input);
    } catch {
      return null;
    }
  }, [overviewData]);

  const nowUnixMs = overviewData?.input.options.nowUnixMs ?? overviewData?.read_at_unix_ms ?? null;

  const projectNames = useMemo(() => {
    const map = new Map<string, string>();
    projectList.forEach((entry: TeamProject, index: number) => {
      map.set(entry.key, projectLabel(entry, index + 1));
    });
    return map;
  }, [projectList]);

  const directoryMember = useMemo(
    () => (directory?.members ?? []).find((item) => item.personId === personId) ?? null,
    [directory, personId],
  );
  const overviewMember = useMemo(
    () => (overviewData?.input.members.items ?? []).find((item) => item.personId === personId) ?? null,
    [overviewData, personId],
  );
  const personSummary: PersonSummary | null = useMemo(
    () => (derived?.people ?? []).find((item) => item.person.id === personId) ?? null,
    [derived, personId],
  );
  const ownedTasks: DerivedTask[] = useMemo(() => {
    const raw = (derived?.tasks ?? []).filter((task) => task.owner?.id === personId);
    return [...raw].sort((a, b) => taskRiskOrder(a.status) - taskRiskOrder(b.status));
  }, [derived, personId]);

  const personFound = Boolean(directoryMember || overviewMember || personSummary || ownedTasks.length > 0);
  const resolvedIdentity = safePersonName(
    [directoryMember?.name, overviewMember?.displayName, personSummary?.person.displayName],
    language,
    t('personDetail.fallbackTitle'),
  );
  const viewerPersonId = overviewData?.input.options.views?.me?.personId ?? null;
  const isViewer = Boolean(personId && viewerPersonId && personId === viewerPersonId);

  const departmentLabels = useMemo(() => {
    const unavailableName = humanText('nameUnavailable', language);
    const allDepts = [
      ...(directory?.departments ?? []),
      ...(directoryMember?.departments ?? []),
    ];
    const unique = [...new Map(allDepts.map((item) => [item.key, item])).values()];
    return new Map(unique.map((item, index) => [
      item.key,
      readableNarrative(item.name, language)
        ?? (hasObservationValue(item.name) ? unavailableName : t('members.departmentUnnamed', { number: index + 1 })),
    ]));
  }, [directory, directoryMember, language, t]);

  const personDepartments = useMemo(() => {
    if (directoryMember && directoryMember.departments.length > 0) {
      return directoryMember.departments
        .map((d) => departmentLabels.get(d.key))
        .filter((name): name is string => Boolean(name));
    }
    if (overviewMember?.groupId && departmentLabels.has(overviewMember.groupId)) {
      return [departmentLabels.get(overviewMember.groupId)!];
    }
    return [];
  }, [departmentLabels, directoryMember, overviewMember]);

  const personAgents = useMemo(() => {
    const genericName = t('connections.agent');
    const result: Array<{ name: string; state: 'active' | 'inactive' | 'unknown' }> = [];
    const seen = new Set<string>();
    const add = (candidate: string | null | undefined) => {
      const name = sanitizeAgentName(candidate, genericName);
      if (seen.has(name)) return;
      seen.add(name);
      const facts = ownedTasks
        .filter((task) => sanitizeAgentName(task.agentName, genericName) === name)
        .map((task) => task.agentActive);
      const state = facts.some((value) => value === true)
        ? 'active'
        : facts.length > 0 && facts.every((value) => value === false)
          ? 'inactive'
          : 'unknown';
      result.push({ name, state });
    };
    const sameRawNameCount = resolvedIdentity.rawName
      ? (directory?.members ?? []).filter((m) => m.name === resolvedIdentity.rawName).length
      : 0;
    if (resolvedIdentity.rawName && sameRawNameCount <= 1) {
      for (const connection of connectionsQuery.data?.data.items ?? []) {
        if (connection.kind !== 'agent' || connection.state !== 'active' || !connection.client_name) continue;
        const parts = connection.client_name.split(/\s+·\s+/);
        if (parts.length === 2 && parts[0] === resolvedIdentity.rawName) add(parts[1]);
      }
    }
    for (const task of ownedTasks) {
      if (task.agentName) add(task.agentName);
    }
    return result;
  }, [connectionsQuery.data, directory, ownedTasks, resolvedIdentity.rawName, t]);

  const liveHandoffs = useMemo(() => {
    if (handoffsQuery.isError) return [];
    const items = handoffsQuery.data?.result?.data?.items;
    return Array.isArray(items) ? items.filter((item) => item.pending) : [];
  }, [handoffsQuery.data, handoffsQuery.isError]);

  interface AttentionRowItem {
    key: string;
    category: 'action' | 'blocked';
    kindLabel: string;
    title: string;
    detail: string;
    waitDays: number | null;
    href: string | null;
  }

  // Align wait-based pending count with MembersPage.waitPending() so cross-page numbers never disagree.
  const waitPendingItems = useMemo(
    () => (personSummary?.pending.items ?? []).filter((item) => item.kind === 'wait'),
    [personSummary],
  );
  const waitPendingUnknown = useMemo(() => {
    if (!derived) return true;
    const unknown = (personSummary?.pending.unknownItems ?? [])
      .filter((issue) => issue.part !== 'handoffs' && issue.part !== 'approvals');
    return unknown.length > 0 && waitPendingItems.length === 0;
  }, [derived, personSummary, waitPendingItems.length]);

  const waitingOnItems = personSummary?.waitingOn.items ?? [];

  const { attentionRows, extraActionCount } = useMemo(() => {
    const rows: AttentionRowItem[] = [];
    const seenHandoffIds = new Set<string>();
    const seenKeys = new Set<string>();
    const seenWaitKeys = new Set<string>();
    let extraCount = 0;

    for (const item of liveHandoffs) {
      seenHandoffIds.add(item.handoff_id);
      extraCount += 1;
      const sender = item.from_display_name && readsAsName(item.from_display_name)
        ? t('personDetail.handoffFrom', { name: item.from_display_name })
        : t('personDetail.handoffUnknownSender');
      const kindSub = item.kind === 'execution'
        ? t('personDetail.handoffKindExecution')
        : t('personDetail.handoffKindResponsibility');
      rows.push({
        key: `handoff-live-${item.handoff_id}`,
        category: 'action',
        kindLabel: t(isViewer ? 'memberFocus.yourHandoff' : 'personDetail.pendingKinds.handoff'),
        title: safeTaskTitle(item.work_title, language, t('personDetail.unnamedTask')),
        detail: `${kindSub} · ${sender}`,
        waitDays: elapsedWaitDays(null, item.updated_at_unix_ms, nowUnixMs),
        href: taskPath(activeProject, item.work_id),
      });
    }

    for (const [index, item] of (personSummary?.pending.items ?? []).entries()) {
      if (item.kind === 'handoff' && item.handoff?.id && seenHandoffIds.has(item.handoff.id)) {
        continue;
      }
      const dedupeKey = `${item.kind}:${item.wait?.sourceId ?? item.handoff?.id ?? item.approval?.id ?? item.task?.id ?? index}`;
      if (seenKeys.has(dedupeKey)) continue;
      seenKeys.add(dedupeKey);
      if (item.wait) {
        seenWaitKeys.add(item.wait.sourceId ?? `${item.wait.kind}:${item.wait.task.id ?? index}`);
      }
      if (item.kind !== 'wait') extraCount += 1;

      const itemProject = item.task?.projectId ?? item.approval?.projectId ?? activeProject;
      const title = item.task
        ? safeTaskTitle(item.task.title, language, t('personDetail.unnamedTask'))
        : safeNarrativeText(item.approval?.title, language, t('personDetail.pendingKinds.approval'));
      const detailText = item.wait?.what
        ? safeNarrativeText(item.wait.what, language, '—')
        : item.kind === 'handoff'
          ? (item.handoff?.kind === 'execution' ? t('personDetail.handoffKindExecution') : t('personDetail.handoffKindResponsibility'))
          : '—';
      const timestamp = item.wait?.startedAtUnixMs ?? item.handoff?.updatedAtUnixMs ?? item.approval?.sinceUnixMs ?? null;
      const href = item.task?.id
        ? taskPath(itemProject, item.task.id)
        : item.kind === 'approval'
          ? (itemProject ? `/inbox?scope=${encodeURIComponent(itemProject)}` : '/inbox')
          : null;

      rows.push({
        key: `pending-${dedupeKey}`,
        category: 'action',
        kindLabel: pendingKindLabel(item, t, isViewer),
        title,
        detail: detailText,
        waitDays: elapsedWaitDays(item.wait?.durationDays, timestamp, nowUnixMs),
        href,
      });
    }

    for (const [index, wait] of waitingOnItems.entries()) {
      const waitKey = wait.sourceId ?? `${wait.kind}:${wait.task.id ?? index}`;
      if (seenWaitKeys.has(waitKey)) continue;
      seenWaitKeys.add(waitKey);
      const taskTitle = safeTaskTitle(wait.task.title, language, t('personDetail.unnamedTask'));
      const waitProject = wait.task.projectId ?? activeProject;
      const href = wait.task.id ? taskPath(waitProject, wait.task.id) : null;
      const reason = wait.what
        ? safeNarrativeText(wait.what, language, '—')
        : wait.providerTask?.title
          ? safeTaskTitle(wait.providerTask.title, language, t('personDetail.unnamedTask'))
          : '—';
      rows.push({
        key: `wait-${wait.sourceId ?? wait.task.id ?? index}`,
        category: 'blocked',
        kindLabel: waitKindLabel(wait, t),
        title: taskTitle,
        detail: reason,
        waitDays: elapsedWaitDays(wait.durationDays, wait.startedAtUnixMs, nowUnixMs),
        href,
      });
    }

    rows.sort((a, b) => {
      const waitDiff = (b.waitDays ?? -1) - (a.waitDays ?? -1);
      if (waitDiff !== 0) return waitDiff;
      if (a.category !== b.category) return a.category === 'action' ? -1 : 1;
      return 0;
    });

    return { attentionRows: rows, extraActionCount: extraCount };
  }, [activeProject, isViewer, language, liveHandoffs, nowUnixMs, personSummary, t, waitingOnItems]);

  const activeTasks = useMemo(() => ownedTasks.filter(isActiveTask), [ownedTasks]);
  const verifiedTasks = useMemo(() => ownedTasks.filter((task) => task.status === 'verified'), [ownedTasks]);
  const effectiveTaskFilter: TaskFilter = explicitFilter ?? (activeTasks.length > 0 ? 'active' : 'all');
  const filteredTasks = effectiveTaskFilter === 'active'
    ? activeTasks
    : effectiveTaskFilter === 'verified'
      ? verifiedTasks
      : ownedTasks;

  const retryAll = () => {
    if (!activeProject) {
      onRefreshProjects();
      return;
    }
    void Promise.all([
      directoryQuery.refetch(),
      overviewQuery.refetch(),
      connectionsQuery.refetch(),
      handoffsQuery.refetch(),
    ]);
  };

  const projectChooserControl = explicitProject === null && projectList.length > 1 ? (
    <Select
      className="person-detail-project-select"
      aria-label={t('personDetail.chooseProjectPlaceholder')}
      placeholder={t('personDetail.chooseProjectPlaceholder')}
      value={activeProject ?? undefined}
      onChange={(value) => onSelectProject(value)}
      options={projectList.map((entry, index) => ({
        value: entry.key,
        label: projectLabel(entry, index + 1),
      }))}
    />
  ) : undefined;

  if (accessDenied) {
    return (
      <div className="person-detail-page" data-testid="page-person">
        <PageHeader
          variant="detail"
          title={t('personDetail.fallbackTitle')}
          onBack={() => back(backHref)}
          backLabel={fromProject ? t('projectViews.return') : t('personDetail.backToMembers')}
        />
        <ObservationForbidden />
      </div>
    );
  }

  const initialLoading = (!explicitProject && projectsPending)
    || (activeProject !== null && directoryQuery.isPending && !directory)
    || (activeProject !== null && overviewQuery.isPending && !overviewData && !directoryMember && !directoryQuery.isError);

  const coverageStates = Object.values(overviewData?.coverage ?? {}).map((part) => part.status);
  const hasPartialCoverage = coverageStates.includes('partial')
    || Boolean(connectionsQuery.data?.data.next_cursor)
    || Boolean(handoffsQuery.data?.result?.data?.truncated);
  const hasUnreadCoverage = coverageStates.includes('unread');
  const tasksUnread = !derived || overviewData?.coverage.tasks.status === 'unread';
  const handoffsFailed = Boolean(activeProject) && handoffsQuery.isError && !handoffUnsupported && !handoffForbidden;
  const partialFailure = personFound && (
    overviewQuery.isError
    || connectionsQuery.isError
    || handoffsFailed
    || hasPartialCoverage
  );

  const initialFailure = !initialLoading
    && !personFound
    && ((!explicitProject && projectsError) || directoryQuery.isError || (overviewQuery.isError && !directory));

  const directoryUnconfigured = !initialLoading
    && !initialFailure
    && !personFound
    && directory?.configured === false;

  const noProjectsAvailable = !initialLoading
    && !explicitProject
    && !projectsPending
    && !projectsError
    && projectList.length === 0;

  const safeDuty = directoryMember?.duty ? readableNarrative(directoryMember.duty, language) : null;
  const memberProjects: DirectoryProject[] = directoryMember?.projects ?? [];
  const showMultiProjects = memberProjects.length >= 2;

  const activeCountValue = tasksUnread || !derived
    ? '—'
    : (personSummary?.inProgress.count ?? activeTasks.length);
  const waitPendingValue = waitPendingUnknown ? '—' : waitPendingItems.length;
  const waitingUnknown = !derived
    || (personSummary?.waitingOn.count == null && waitingOnItems.length === 0);
  const blockedCountValue = waitingUnknown
    ? '—'
    : (personSummary?.waitingOn.count ?? waitingOnItems.length);

  const allClear = !waitPendingUnknown && !waitingUnknown && !handoffForbidden && !handoffsFailed
    && !handoffsQuery.isPending && !hasPartialCoverage && !hasUnreadCoverage && !overviewQuery.isError
    && waitPendingItems.length === 0
    && extraActionCount === 0
    && waitingOnItems.length === 0;

  const multiProject = activeProject === null;
  const anyTaskHasAgent = filteredTasks.some((task) => Boolean(task.agentName));

  const taskRows: DataTableRow[] = filteredTasks.map((task, index) => {
    const title = safeTaskTitle(task.title, language, t('personDetail.unnamedTask'));
    const taskProject = task.projectId ?? activeProject;
    const href = task.id ? taskPath(taskProject, task.id) : null;
    const agentDisplay = task.agentName
      ? sanitizeAgentName(task.agentName, t('connections.agent'))
      : null;
    const projDisplay = taskProject
      ? (projectNames.get(taskProject) ?? t('members.currentProject'))
      : '—';

    const cells = [
      href ? (
        <Link className="person-detail-link" to={href} state={detailState} title={title} data-testid={`person-task-link-${index}`}>
          {title}
        </Link>
      ) : (
        <span title={title}>{title}</span>
      ),
      <TaskStatusTag status={task.status} live={task.agentActive === true} />,
      ...(multiProject ? [<span className="person-detail-muted">{projDisplay}</span>] : []),
      ...(anyTaskHasAgent
        ? [
            agentDisplay ? (
              <span className="person-detail-chip">
                <StatusLamp lamp={task.agentActive === true ? 'running' : task.agentActive === false ? 'ready' : 'waiting'} live={task.agentActive === true} />
                <span>{agentDisplay}</span>
              </span>
            ) : (
              <span className="person-detail-muted">—</span>
            ),
          ]
        : []),
    ];

    return {
      key: task.id ?? `task-${index}`,
      testId: `person-task-row-${index}`,
      onOpen: href ? () => open(href) : undefined,
      cells,
    };
  });

  const [firstAttention, ...remainingAttention] = attentionRows;
  const attentionTableRows: DataTableRow[] = remainingAttention.map((item, index) => (
    {
      key: item.key,
      testId: `person-attention-row-${index + 1}`,
      onOpen: item.href ? () => open(item.href!) : undefined,
      cells: [
        <span className={item.category === 'blocked' ? 'person-detail-kind-pill person-detail-kind-pill--blocked' : 'person-detail-kind-pill'}>
          {item.kindLabel}
        </span>,
        <div className="person-detail-item">
          {item.href ? (
            <Link className="person-detail-link" to={item.href} state={detailState}>{item.title}</Link>
          ) : <span>{item.title}</span>}
          {item.detail !== '—' && item.detail !== item.title ? <span className="person-detail-muted">{item.detail}</span> : null}
        </div>,
        <span className={item.waitDays !== null && item.waitDays >= 3 ? 'person-detail-age person-detail-age--overdue' : 'person-detail-age'}>
          {formatWaitDuration(item.waitDays, t)}
        </span>,
      ],
    }
  ));

  const headerTitle = personFound ? (
    <span className="person-detail-title-wrap">
      <span className="person-detail-avatar" aria-hidden="true">
        {Array.from(resolvedIdentity.name)[0] ?? ''}
      </span>
      <span>{resolvedIdentity.name}</span>
      {isViewer ? (
        <span className="obs-tag" data-tone="info">{t('personDetail.viewerTag')}</span>
      ) : null}
    </span>
  ) : t('personDetail.fallbackTitle');

  const freshness = overviewData?.freshness ?? handoffsQuery.data?.freshness;
  const confirmedAtUnixMs = overviewData?.read_at_unix_ms ?? directory?.updated_at_ms ?? undefined;
  const showAttentionSection = attentionRows.length > 0 || handoffForbidden || (waitPendingUnknown && attentionRows.length === 0);
  const showFooter = partialFailure || hasUnreadCoverage || Boolean(freshness && !freshnessIsHealthy(freshness));

  const mainContent = (
    <>
      <div className="person-detail-lead" data-testid="person-lead-strip">
        <div className="person-detail-meta-row">
          {directoryMember ? (
            <span className="person-detail-availability">
              <StatusLamp lamp={directoryMember.available ? 'done' : 'none'} />
              <span>{directoryMember.available ? t('personDetail.available') : t('personDetail.unavailable')}</span>
            </span>
          ) : null}
          {personDepartments.length > 0 ? (
            <>
              {directoryMember ? <span className="person-detail-sep" aria-hidden="true">·</span> : null}
              <span>{personDepartments.join(' · ')}</span>
            </>
          ) : null}
          {safeDuty ? (
            <>
              {(directoryMember || personDepartments.length > 0) ? <span className="person-detail-sep" aria-hidden="true">·</span> : null}
              <span>{safeDuty}</span>
            </>
          ) : null}
          {showMultiProjects ? (
            <>
              <span className="person-detail-sep" aria-hidden="true">·</span>
              <span className="person-detail-links">
                {memberProjects.map((entry, index) => (
                  <span key={entry.key}>
                    {index > 0 ? t('common.listSeparator') : ''}
                    <Link className="person-detail-link" to={projectPath(entry.key)}>
                      {readableNarrative(entry.name, language) ?? projectNames.get(entry.key) ?? t('members.currentProject')}
                    </Link>
                  </span>
                ))}
              </span>
            </>
          ) : null}
          {personAgents.length > 0 ? (
            <>
              <span className="person-detail-sep" aria-hidden="true">·</span>
              <div className="person-detail-chips" data-testid="person-agents">
                {personAgents.map((agent, index) => {
                  const stateText = t(`personDetail.agentStates.${agent.state}`);
                  const lampState = agent.state === 'active' ? 'running' : agent.state === 'inactive' ? 'ready' : 'waiting';
                  return (
                    <span
                      key={`${agent.name}-${index}`}
                      className="person-detail-chip"
                      title={`${agent.name} · ${stateText}`}
                      aria-label={`${agent.name} · ${stateText}`}
                    >
                      <StatusLamp lamp={lampState} live={agent.state === 'active'} />
                      <span>{agent.name}</span>
                    </span>
                  );
                })}
              </div>
            </>
          ) : null}
        </div>

        <div className="person-detail-facts" data-testid="person-facts-strip">
          <span data-testid="person-fact-active">
            {t('personDetail.facts.active', { count: activeCountValue as unknown as number })}
          </span>
          {allClear ? (
            <>
              <span className="person-detail-sep" aria-hidden="true">·</span>
              <span className="person-detail-muted">{t('personDetail.facts.allClear')}</span>
            </>
          ) : (
            <>
              {(waitPendingUnknown || waitPendingItems.length > 0) ? (
                <>
                  <span className="person-detail-sep" aria-hidden="true">·</span>
                  <span
                    className={waitPendingItems.length > 0 ? 'person-detail-fact--warn' : undefined}
                    data-testid="person-fact-pending"
                  >
                    {t(isViewer ? 'memberFocus.waitingForYou' : 'memberFocus.waitingForMember', { count: waitPendingValue as unknown as number })}
                  </span>
                </>
              ) : null}
              {extraActionCount > 0 ? (
                <>
                  <span className="person-detail-sep" aria-hidden="true">·</span>
                  <span className="person-detail-fact--warn" data-testid="person-fact-handoffs">
                    {t('personDetail.facts.handoffsAndApprovals', { count: extraActionCount })}
                  </span>
                </>
              ) : null}
              {(waitingUnknown || waitingOnItems.length > 0) ? (
                <>
                  <span className="person-detail-sep" aria-hidden="true">·</span>
                  <span
                    className={waitingOnItems.length > 0 ? 'person-detail-fact--warn' : undefined}
                    data-testid="person-fact-blocked"
                  >
                    {t('personDetail.facts.blocked', { count: blockedCountValue as unknown as number })}
                  </span>
                </>
              ) : null}
            </>
          )}
        </div>
      </div>

      {showAttentionSection ? (
        <Section
          className="person-detail-attention"
          title={t('personDetail.attentionTitle')}
          count={attentionRows.length > 0 ? attentionRows.length : undefined}
        >
          {handoffForbidden ? (
            <div className="person-detail-inline-notice">
              <Notice tone="info">{t('personDetail.attentionRestricted')}</Notice>
            </div>
          ) : null}
          {firstAttention ? (
            <section
              className="obs-focus"
              data-tone={firstAttention.category === 'blocked' ? 'attention' : isViewer ? 'personal' : 'normal'}
              data-testid="person-attention-row-0"
            >
              <div className="obs-focus-label">
                {firstAttention.kindLabel}
                {firstAttention.waitDays !== null ? (
                  <span className="person-detail-age">
                    {firstAttention.waitDays === 0 ? t('personDetail.waitToday')
                      : t('memberFocus.waited', { duration: formatWaitDuration(firstAttention.waitDays, t) })}
                  </span>
                ) : null}
              </div>
              <h2 className="obs-focus-title">
                {firstAttention.href ? (
                  <Link className="person-detail-link" to={firstAttention.href} state={detailState}>
                    {firstAttention.title} <DisplayIcon icon={ArrowRightIcon} />
                  </Link>
                ) : firstAttention.title}
              </h2>
              {firstAttention.detail !== '—' && firstAttention.detail !== firstAttention.title
                ? <p className="obs-focus-copy">{firstAttention.detail}</p> : null}
            </section>
          ) : null}
          {waitPendingUnknown && attentionRows.length === 0 ? (
            <div className="person-detail-inline-notice" data-testid="person-pending-unread">
              <Notice tone="info">{t('personDetail.attentionUnread')}</Notice>
            </div>
          ) : attentionTableRows.length ? (
            <DataTable
              columns={[
                { key: 'kind', title: t('personDetail.attentionColumns.kind'), width: 'var(--person-kind-width)' },
                { key: 'item', title: t('personDetail.attentionColumns.item') },
                { key: 'waited', title: t('personDetail.attentionColumns.waited'), width: 68, align: 'right' },
              ]}
              rows={attentionTableRows}
            />
          ) : null}
        </Section>
      ) : null}

      <Section
        title={t('personDetail.tasksTitle')}
        extra={tasksUnread ? undefined :
          <SegmentedControl
            label={t('personDetail.tasksTitle')}
            value={effectiveTaskFilter}
            onChange={(next) => setExplicitFilter(next)}
            options={[
              { value: 'active', label: `${t('personDetail.tasksFilterActive')} (${activeTasks.length})` },
              { value: 'all', label: `${t('personDetail.tasksFilterAll')} (${ownedTasks.length})` },
              { value: 'verified', label: `${t('personDetail.tasksFilterVerified')} (${verifiedTasks.length})` },
            ]}
          />
        }
      >
        {tasksUnread ? (
          <div className="person-detail-inline-notice" data-testid="person-tasks-unread">
            <Notice tone="info">{t('personDetail.tasksUnread')}</Notice>
          </div>
        ) : (
          <DataTable
            columns={[
              { key: 'title', title: t('personDetail.taskColumns.title') },
              { key: 'status', title: t('personDetail.taskColumns.status'), width: 132 },
              ...(multiProject ? [{ key: 'project', title: t('personDetail.taskColumns.project'), width: 160, hideOnSmall: true }] : []),
              ...(anyTaskHasAgent ? [{ key: 'agent', title: t('personDetail.taskColumns.agent'), width: 152, hideOnSmall: true }] : []),
            ]}
            rows={taskRows}
            empty={
              <EmptyState
                title={effectiveTaskFilter === 'all' ? t('personDetail.tasksEmpty') : t('personDetail.tasksEmptyFiltered')}
              />
            }
          />
        )}
      </Section>

      {showFooter ? (
        <footer className="person-detail-footer" data-testid="person-coverage-footer">
          {partialFailure ? (
            <div data-testid="person-coverage-text">{t('personDetail.coveragePartial')}</div>
          ) : hasUnreadCoverage ? (
            <div data-testid="person-coverage-text">{t('personDetail.coverageUnknown')}</div>
          ) : null}
          {freshness && !freshnessIsHealthy(freshness) ? <FreshnessBadge freshness={freshness} /> : null}
        </footer>
      ) : null}
    </>
  );

  return (
    <div className="person-detail-page" data-testid="page-person">
      <PageHeader
        variant="detail"
        title={headerTitle}
        actions={projectChooserControl}
        onBack={() => back(backHref)}
        backLabel={fromProject ? t('projectViews.return') : t('personDetail.backToMembers')}
      />

      {initialLoading ? (
        <div className="person-detail-state-card" data-testid="person-loading">
          <span className="person-detail-state-text">{t('personDetail.loading')}</span>
        </div>
      ) : multiProject && projectList.length > 1 ? (
        <div className="person-detail-state-card"><EmptyState title={t('projectViews.pickProject')} /></div>
      ) : noProjectsAvailable ? (
        <div className="person-detail-state-card" data-testid="person-empty">
          <EmptyState title={t('personDetail.noProjects')} />
        </div>
      ) : initialFailure ? (
        <div className="person-detail-state-card" data-testid="person-error">
          <Notice
            tone="warning"
            extra={<Button onClick={retryAll}>{t('personDetail.retry')}</Button>}
          >
            {t('personDetail.readFailed')}
          </Notice>
        </div>
      ) : directoryUnconfigured ? (
        <div className="person-detail-state-card" data-testid="person-empty">
          <EmptyState title={t('personDetail.directoryNotConfigured')} />
        </div>
      ) : !personFound ? (
        <div className="person-detail-state-card" data-testid="person-not-found">
          <EmptyState
            title={t('personDetail.notFoundTitle')}
            description={t('personDetail.notFoundDescription')}
          />
          <Button onClick={() => back(backHref)}>{fromProject ? t('projectViews.return') : t('personDetail.backToMembers')}</Button>
        </div>
      ) : partialFailure ? (
        <PartialFailure confirmedAtUnixMs={confirmedAtUnixMs}>
          {mainContent}
        </PartialFailure>
      ) : (
        mainContent
      )}
    </div>
  );
}
