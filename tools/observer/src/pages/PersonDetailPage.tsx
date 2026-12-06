import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Button, Select, Tag } from 'antd';
import type { TFunction } from 'i18next';
import { useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useNavigate, useParams, useSearchParams } from 'react-router';
import { FreshnessBadge } from '../components/FreshnessBadge';
import { DataTable, type DataTableRow } from '../components/display/DataTable';
import { EmptyState } from '../components/display/EmptyState';
import { KeyValueTable, type KeyValueItem } from '../components/display/KeyValueTable';
import { KpiStrip, type KpiMetric } from '../components/display/KpiStrip';
import { Notice } from '../components/display/Notice';
import { PageHeader } from '../components/display/PageHeader';
import { Section } from '../components/display/Section';
import { SegmentedControl } from '../components/display/SegmentedControl';
import { StatusLamp, TaskStatusTag } from '../components/display/StatusTag';
import { RefreshCwIcon } from '../components/icons/prototype-icons';
import { ObservationForbidden, PartialFailure } from '../components/states';
import { absoluteTimeText, readableNarrative, workLabel } from '../core/observation';
import { readsAsName } from '../core/observation/owner';
import { hasObservationValue } from '../core/observation/values';
import {
  deriveOverview,
  type DerivedTask,
  type DerivedWait,
  type OverviewDerivation,
  type PersonPendingItem,
  type PersonSummary,
} from '../core/overview';
import { FORBIDDEN_VISIBLE_PATTERNS, humanText } from '../i18n/human-language';
import { ApiError, apiPost, isAuthError } from '../lib/api';
import { useDisplayTimeZone } from '../lib/display-clock';
import { projectLabel } from '../lib/project-label';
import { projectPath } from '../lib/project-path';
import {
  overviewModelQueryOptions,
  projectsQueryOptions,
  queryKeys,
  readQueryDefaults,
  SNAPSHOT_POLL_INTERVAL_MS,
} from '../lib/queries';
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

type TaskFilter = 'all' | 'active' | 'verified';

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

function pendingKindLabel(item: PersonPendingItem, t: TFunction): string {
  if (item.kind === 'approval') return t('personDetail.pendingKinds.approval');
  if (item.kind === 'handoff') return t('personDetail.pendingKinds.handoff');
  switch (item.wait?.kind) {
    case 'review': return t('personDetail.pendingKinds.review');
    case 'decision': return t('personDetail.pendingKinds.decision');
    case 'dependency': return t('personDetail.pendingKinds.dependency');
    case 'external': return t('personDetail.pendingKinds.external');
    default: return t('personDetail.pendingKinds.other');
  }
}

function waitKindLabel(wait: DerivedWait, t: TFunction): string {
  switch (wait.kind) {
    case 'review': return t('personDetail.pendingKinds.review');
    case 'decision': return t('personDetail.pendingKinds.decision');
    case 'dependency': return t('personDetail.pendingKinds.dependency');
    case 'external': return t('personDetail.pendingKinds.external');
    default: return t('personDetail.pendingKinds.other');
  }
}

function safeNarrativeText(value: string | null | undefined, language: string, fallback: string): string {
  if (!value) return fallback;
  return readableNarrative(value, language) ?? (hasObservationValue(value) ? humanText('contentUnavailable', language) : fallback);
}

export function PersonDetailPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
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
  const defaultProject = projectList[0]?.key ?? null;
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

  const backHref = explicitProject ? `/members?scope=${encodeURIComponent(explicitProject)}` : '/members';

  if (denied) {
    return (
      <div className="person-detail-page" data-testid="page-person">
        <PageHeader
          variant="detail"
          title={t('personDetail.fallbackTitle')}
          onBack={() => navigate(backHref)}
          backLabel={t('personDetail.backToMembers')}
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
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { revoked } = useRevocation();
  const displayTimeZone = useDisplayTimeZone();

  const [taskFilter, setTaskFilter] = useState<TaskFilter>('all');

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
  const ownedTasks: DerivedTask[] = useMemo(
    () => (derived?.tasks ?? []).filter((task) => task.owner?.id === personId),
    [derived, personId],
  );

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
      return directoryMember.departments.map((d) => departmentLabels.get(d.key) ?? t('personDetail.noDepartment'));
    }
    if (overviewMember?.groupId && departmentLabels.has(overviewMember.groupId)) {
      return [departmentLabels.get(overviewMember.groupId)!];
    }
    return [];
  }, [departmentLabels, directoryMember, overviewMember, t]);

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

  interface CombinedPendingRow {
    key: string;
    kindLabel: string;
    title: string;
    detail: string;
    updatedAt: string;
    href: string | null;
  }

  const pendingRows = useMemo<CombinedPendingRow[]>(() => {
    const rows: CombinedPendingRow[] = [];
    const seenHandoffIds = new Set<string>();
    const seenKeys = new Set<string>();

    for (const item of liveHandoffs) {
      seenHandoffIds.add(item.handoff_id);
      const sender = item.from_display_name && readsAsName(item.from_display_name)
        ? t('personDetail.handoffFrom', { name: item.from_display_name })
        : t('personDetail.handoffUnknownSender');
      const kindSub = item.kind === 'execution'
        ? t('personDetail.handoffKindExecution')
        : t('personDetail.handoffKindResponsibility');
      rows.push({
        key: `handoff-live-${item.handoff_id}`,
        kindLabel: t('personDetail.pendingKinds.handoff'),
        title: safeTaskTitle(item.work_title, language, t('personDetail.unnamedTask')),
        detail: `${kindSub} · ${sender}`,
        updatedAt: absoluteTimeText(item.updated_at_unix_ms, { language, timeZone: displayTimeZone }).text,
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
      const updatedAt = timestamp != null
        ? absoluteTimeText(timestamp, { language, timeZone: displayTimeZone }).text
        : t('common.notProvided');
      const href = item.task?.id
        ? taskPath(itemProject, item.task.id)
        : item.kind === 'approval'
          ? (itemProject ? `/inbox?scope=${encodeURIComponent(itemProject)}` : '/inbox')
          : null;

      rows.push({
        key: `pending-${dedupeKey}`,
        kindLabel: pendingKindLabel(item, t),
        title,
        detail: detailText,
        updatedAt,
        href,
      });
    }
    return rows;
  }, [activeProject, displayTimeZone, language, liveHandoffs, personSummary, t]);

  const activeTasks = useMemo(() => ownedTasks.filter(isActiveTask), [ownedTasks]);
  const verifiedTasks = useMemo(() => ownedTasks.filter((task) => task.status === 'verified'), [ownedTasks]);
  const filteredTasks = taskFilter === 'active'
    ? activeTasks
    : taskFilter === 'verified'
      ? verifiedTasks
      : ownedTasks;

  const refreshAll = () => {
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
  ) : null;

  const headerActions = (
    <div className="person-detail-actions">
      {projectChooserControl}
      <Button
        icon={<RefreshCwIcon size={16} strokeWidth={1.5} />}
        aria-label={t('personDetail.refresh')}
        loading={directoryQuery.isFetching || overviewQuery.isFetching || handoffsQuery.isFetching}
        onClick={refreshAll}
      >
        {t('personDetail.refresh')}
      </Button>
    </div>
  );

  if (accessDenied) {
    return (
      <div className="person-detail-page" data-testid="page-person">
        <PageHeader
          variant="detail"
          title={t('personDetail.fallbackTitle')}
          onBack={() => navigate(backHref)}
          backLabel={t('personDetail.backToMembers')}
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
  const tasksUnread = overviewData?.coverage.tasks.status === 'unread';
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

  const subtitleParts: string[] = [];
  if (personFound) {
    if (personDepartments.length > 0) subtitleParts.push(personDepartments.join(' · '));
    const dutyText = directoryMember?.duty
      ? readableNarrative(directoryMember.duty, language)
      : null;
    if (dutyText) subtitleParts.push(dutyText);
  }

  const profileItems: KeyValueItem[] = [];
  if (personFound) {
    profileItems.push({
      key: 'availability',
      label: t('personDetail.fields.availability'),
      value: directoryMember
        ? (
          <Tag color={directoryMember.available ? 'success' : 'default'}>
            {directoryMember.available ? t('personDetail.available') : t('personDetail.unavailable')}
          </Tag>
        )
        : t('common.notProvided'),
    });
    profileItems.push({
      key: 'departments',
      label: t('personDetail.fields.departments'),
      value: personDepartments.length > 0 ? personDepartments.join(' · ') : t('personDetail.noDepartment'),
    });
    const safeDuty = directoryMember?.duty ? readableNarrative(directoryMember.duty, language) : null;
    profileItems.push({
      key: 'role',
      label: t('personDetail.fields.role'),
      value: safeDuty ?? t('personDetail.roleNotProvided'),
    });

    const memberProjects: DirectoryProject[] = directoryMember?.projects
      ?? (activeProject
        ? [{ key: activeProject, name: projectNames.get(activeProject) ?? t('members.currentProject') }]
        : []);
    profileItems.push({
      key: 'projects',
      label: t('personDetail.fields.projects'),
      value: memberProjects.length > 0 ? (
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
      ) : t('common.notProvided'),
    });

    profileItems.push({
      key: 'agents',
      label: t('personDetail.fields.agents'),
      value: personAgents.length > 0 ? (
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
      ) : <span className="person-detail-muted">{t('personDetail.noAgents')}</span>,
    });
  }

  const waitingOnItems = personSummary?.waitingOn.items ?? [];
  const activeCountValue = tasksUnread || !derived
    ? '—'
    : (personSummary?.inProgress.count ?? activeTasks.length);
  const totalAssignedValue = tasksUnread || !derived ? '—' : ownedTasks.length;
  const pendingUnknown = !derived && liveHandoffs.length === 0
    || (Boolean(derived) && personSummary?.pending.count == null && pendingRows.length === 0);
  const pendingCountValue = pendingUnknown ? '—' : pendingRows.length;
  const waitingUnknown = !derived
    || (personSummary?.waitingOn.count == null && waitingOnItems.length === 0);
  const waitingCountValue = waitingUnknown
    ? '—'
    : (personSummary?.waitingOn.count ?? waitingOnItems.length);

  const kpiMetrics: KpiMetric[] = [
    {
      key: 'active',
      label: t('personDetail.kpi.activeTasks'),
      value: String(activeCountValue),
      emphasized: typeof activeCountValue === 'number' && activeCountValue > 0,
    },
    { key: 'assigned', label: t('personDetail.kpi.assignedTasks'), value: String(totalAssignedValue) },
    { key: 'pending', label: t('personDetail.kpi.pendingItems'), value: String(pendingCountValue) },
    { key: 'waiting', label: t('personDetail.kpi.waitingTasks'), value: String(waitingCountValue) },
  ];

  const multiProject = activeProject === null;
  const taskRows: DataTableRow[] = filteredTasks.map((task, index) => {
    const title = safeTaskTitle(task.title, language, t('personDetail.unnamedTask'));
    const taskProject = task.projectId ?? activeProject;
    const href = task.id ? taskPath(taskProject, task.id) : null;
    const agentDisplay = task.agentName
      ? sanitizeAgentName(task.agentName, t('connections.agent'))
      : null;
    const projDisplay = taskProject
      ? (projectNames.get(taskProject) ?? t('members.currentProject'))
      : t('common.notProvided');

    const cells = [
      href ? (
        <Link className="person-detail-link" to={href} title={title} data-testid={`person-task-link-${index}`}>
          {title}
        </Link>
      ) : (
        <span title={title}>{title}</span>
      ),
      <TaskStatusTag status={task.status} live={task.agentActive === true} />,
      ...(multiProject ? [<span className="person-detail-muted">{projDisplay}</span>] : []),
      agentDisplay ? (
        <span className="person-detail-chip">
          <StatusLamp lamp={task.agentActive === true ? 'running' : task.agentActive === false ? 'ready' : 'waiting'} live={task.agentActive === true} />
          <span>{agentDisplay}</span>
        </span>
      ) : (
        <span className="person-detail-muted">{t('personDetail.noAgentAssigned')}</span>
      ),
    ];

    return {
      key: task.id ?? `task-${index}`,
      testId: `person-task-row-${index}`,
      onOpen: href ? () => navigate(href) : undefined,
      cells,
    };
  });

  const pendingTableRows: DataTableRow[] = pendingRows.map((item, index) => ({
    key: item.key,
    testId: `person-pending-row-${index}`,
    onOpen: item.href ? () => navigate(item.href!) : undefined,
    cells: [
      <span className="person-detail-kind-pill">{item.kindLabel}</span>,
      item.href ? (
        <Link className="person-detail-link" to={item.href} title={item.title}>
          {item.title}
        </Link>
      ) : (
        <span title={item.title}>{item.title}</span>
      ),
      <span className="person-detail-muted">{item.detail}</span>,
      <span className="person-detail-tabular">{item.updatedAt}</span>,
    ],
  }));

  const waitingRows: DataTableRow[] = waitingOnItems.map((wait, index) => {
    const taskTitle = safeTaskTitle(wait.task.title, language, t('personDetail.unnamedTask'));
    const waitProject = wait.task.projectId ?? activeProject;
    const href = wait.task.id ? taskPath(waitProject, wait.task.id) : null;
    const reason = wait.what
      ? safeNarrativeText(wait.what, language, '—')
      : wait.providerTask?.title
        ? safeTaskTitle(wait.providerTask.title, language, t('personDetail.unnamedTask'))
        : '—';
    const since = wait.startedAtUnixMs != null
      ? absoluteTimeText(wait.startedAtUnixMs, { language, timeZone: displayTimeZone }).text
      : t('common.notProvided');

    return {
      key: `wait-${wait.sourceId ?? wait.task.id ?? index}`,
      testId: `person-waiting-row-${index}`,
      onOpen: href ? () => navigate(href) : undefined,
      cells: [
        <span className="person-detail-kind-pill">{waitKindLabel(wait, t)}</span>,
        href ? <Link className="person-detail-link" to={href}>{taskTitle}</Link> : <span>{taskTitle}</span>,
        <span className="person-detail-muted">{reason}</span>,
        <span className="person-detail-tabular">{since}</span>,
      ],
    };
  });

  const headerTitle = personFound ? (
    <span className="person-detail-title-wrap">
      <span className="person-detail-avatar" aria-hidden="true">
        {Array.from(resolvedIdentity.name)[0] ?? ''}
      </span>
      <span>{resolvedIdentity.name}</span>
      {isViewer ? <Tag color="processing">{t('personDetail.viewerTag')}</Tag> : null}
    </span>
  ) : t('personDetail.fallbackTitle');

  const freshness = overviewData?.freshness ?? handoffsQuery.data?.freshness;
  const confirmedAtUnixMs = overviewData?.read_at_unix_ms ?? directory?.updated_at_ms ?? undefined;

  const mainContent = (
    <>
      <KpiStrip items={kpiMetrics} />

      <Section title={t('personDetail.profileTitle')} padded>
        <KeyValueTable items={profileItems} />
      </Section>

      <Section
        title={t('personDetail.tasksTitle')}
        count={typeof totalAssignedValue === 'number' ? filteredTasks.length : undefined}
        extra={
          <SegmentedControl
            label={t('personDetail.tasksTitle')}
            value={taskFilter}
            onChange={(next) => setTaskFilter(next)}
            options={[
              { value: 'all', label: `${t('personDetail.tasksFilterAll')} (${ownedTasks.length})` },
              { value: 'active', label: `${t('personDetail.tasksFilterActive')} (${activeTasks.length})` },
              { value: 'verified', label: `${t('personDetail.tasksFilterVerified')} (${verifiedTasks.length})` },
            ]}
          />
        }
      >
        {tasksUnread ? (
          <div className="person-detail-state-card" data-testid="person-tasks-unread">
            <Notice tone="info">{t('personDetail.tasksUnread')}</Notice>
          </div>
        ) : (
          <DataTable
            columns={[
              { key: 'title', title: t('personDetail.taskColumns.title') },
              { key: 'status', title: t('personDetail.taskColumns.status'), width: 132 },
              ...(multiProject ? [{ key: 'project', title: t('personDetail.taskColumns.project'), width: 160, hideOnSmall: true }] : []),
              { key: 'agent', title: t('personDetail.taskColumns.agent'), width: 160, hideOnSmall: true },
            ]}
            rows={taskRows}
            empty={
              <EmptyState
                title={taskFilter === 'all' ? t('personDetail.tasksEmpty') : t('personDetail.tasksEmptyFiltered')}
              />
            }
          />
        )}
      </Section>

      <Section
        title={t('personDetail.pendingTitle')}
        count={typeof pendingCountValue === 'number' ? pendingCountValue : undefined}
      >
        {handoffForbidden ? (
          <div style={{ padding: '12px 16px 0' }}>
            <Notice tone="info">{t('personDetail.pendingRestricted')}</Notice>
          </div>
        ) : null}
        {pendingUnknown && pendingRows.length === 0 ? (
          <div className="person-detail-state-card" data-testid="person-pending-unread">
            <Notice tone="info">{t('personDetail.pendingUnread')}</Notice>
          </div>
        ) : (
          <DataTable
            columns={[
              { key: 'kind', title: t('personDetail.pendingColumns.kind'), width: 120 },
              { key: 'item', title: t('personDetail.pendingColumns.item') },
              { key: 'source', title: t('personDetail.pendingColumns.source'), hideOnSmall: true },
              { key: 'updatedAt', title: t('personDetail.pendingColumns.updatedAt'), width: 168, hideOnSmall: true },
            ]}
            rows={pendingTableRows}
            empty={<EmptyState title={t('personDetail.pendingEmpty')} />}
          />
        )}
      </Section>

      {waitingRows.length > 0 ? (
        <Section title={t('personDetail.waitingOnTitle')} count={waitingRows.length}>
          <DataTable
            columns={[
              { key: 'kind', title: t('personDetail.pendingColumns.kind'), width: 120 },
              { key: 'task', title: t('personDetail.taskColumns.title') },
              { key: 'reason', title: t('personDetail.pendingColumns.source'), hideOnSmall: true },
              { key: 'since', title: t('personDetail.pendingColumns.updatedAt'), width: 168, hideOnSmall: true },
            ]}
            rows={waitingRows}
            empty={<EmptyState title={t('personDetail.waitingOnEmpty')} />}
          />
        </Section>
      ) : null}

      <footer className="person-detail-footer" data-testid="person-coverage-footer">
        <div data-testid="person-coverage-text">
          {t(partialFailure
            ? 'personDetail.coveragePartial'
            : hasUnreadCoverage
              ? 'personDetail.coverageUnknown'
              : 'personDetail.coverageComplete')}
        </div>
        {freshness ? <FreshnessBadge freshness={freshness} /> : null}
      </footer>
    </>
  );

  return (
    <div className="person-detail-page" data-testid="page-person">
      <PageHeader
        variant="detail"
        title={headerTitle}
        subtitle={subtitleParts.length > 0 ? subtitleParts.join(' · ') : undefined}
        actions={headerActions}
        onBack={() => navigate(backHref)}
        backLabel={t('personDetail.backToMembers')}
      />

      {initialLoading ? (
        <div className="person-detail-state-card" data-testid="person-loading">
          <span className="person-detail-state-text">{t('personDetail.loading')}</span>
        </div>
      ) : noProjectsAvailable ? (
        <div className="person-detail-state-card" data-testid="person-empty">
          <EmptyState title={t('personDetail.noProjects')} />
        </div>
      ) : initialFailure ? (
        <div className="person-detail-state-card" data-testid="person-error">
          <Notice
            tone="warning"
            extra={<Button onClick={refreshAll}>{t('personDetail.retry')}</Button>}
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
          <Button onClick={() => navigate(backHref)}>{t('personDetail.backToMembers')}</Button>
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
