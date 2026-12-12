import { useInfiniteQuery, useQuery, useQueryClient } from '@tanstack/react-query';
import { Button, Input, Popover, Select } from 'antd';
import type { TFunction } from 'i18next';
import { useMemo, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useNavigate, useSearchParams } from 'react-router';

import { AdminProject, dutyLabel } from './AdminProject';
import { MemberInviteButton } from '../components/MemberInviteButton';
import { DataTable, type DataTableRow } from '../components/display/DataTable';
import { DetailPanel } from '../components/display/DetailPanel';
import { Notice } from '../components/display/Notice';
import { PageHeader } from '../components/display/PageHeader';
import { Section } from '../components/display/Section';
import { ObservationForbidden } from '../components/states';
import { readableNarrative, workLabel } from '../core/observation';
import { readsAsName } from '../core/observation/owner';
import { hasObservationValue } from '../core/observation/values';
import { deriveOverview, type DerivedTask, type OverviewDerivation, type PersonPendingItem, type PersonSummary } from '../core/overview';
import { FORBIDDEN_VISIBLE_PATTERNS, humanText } from '../i18n/human-language';
import { ApiError, apiPost, isAuthError } from '../lib/api';
import { managedMembersQueryOptions } from '../lib/managed-members';
import { overviewModelQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { taskPath } from '../lib/task-path';
import type { TeamIdentity, TeamOverviewModelResponse } from '../lib/types';
import { useMediaQuery } from '../lib/viewport';
import './MembersPage.css';

export const PERSON_ROUTE_BASE = 'people';

export function personPath(personId: string, project?: string) {
  return `/${PERSON_ROUTE_BASE}/${encodeURIComponent(personId)}${project ? `?scope=${encodeURIComponent(project)}` : ''}`;
}

interface Department {
  key: string;
  name: string;
}

interface DirectoryMember {
  personId: string;
  name: string | null;
  available: boolean;
  departments: Department[];
  /** Demo-only recorded duty; absent until the real service supplies one. */
  duty?: string;
}

interface Directory {
  configured: boolean;
  organization: string | null;
  departments: Department[];
  updated_at_ms: number | null;
  members: DirectoryMember[];
}

interface MemberRow {
  key: string;
  rowId: string;
  index: number;
  name: string;
  available: boolean;
  departments: Department[];
  duty: string | null;
  personId: string | null;
  summary: PersonSummary | null;
}

type DetailKey = 'members' | 'groups' | 'pending';
type SortDirection = 'ascending' | 'descending' | null;

const DETAIL_KEYS: readonly string[] = ['members', 'groups', 'pending'];

function detailKey(value: string | null): DetailKey | null {
  return value && DETAIL_KEYS.includes(value) ? value as DetailKey : null;
}

function agentName(value: string | null | undefined, fallback: string) {
  const name = value?.split('（')[0].trim() ?? '';
  if (!name || !readsAsName(name) || FORBIDDEN_VISIBLE_PATTERNS.some(({ pattern }) => pattern.test(name)) || /\bMCP\b/i.test(name)) {
    return fallback;
  }
  return name;
}

function taskTitle(task: DerivedTask, language: string, fallback: string) {
  if (!task.title) return fallback;
  return workLabel(task.title, { language, recordedTitle: true, fallback }).text;
}

function pendingKind(item: PersonPendingItem, t: TFunction) {
  if (item.kind === 'approval') return t('members.pendingKinds.approval');
  if (item.kind === 'handoff') return t('members.pendingKinds.handoff');
  switch (item.wait?.kind) {
    case 'decision': return t('members.pendingKinds.decision');
    case 'review': return t('members.pendingKinds.review');
    case 'dependency': return t('members.pendingKinds.dependency');
    case 'external': return t('members.pendingKinds.external');
    default: return t('members.pendingKinds.other');
  }
}

/** The prototype's members table counts what blocks work for the person: the waits they must
 * answer, review or chase (app.js queueOf). Inbox-only confirmations and dispatches stay on the
 * workbench, so this count reads the wait items alone; an unread wait plane still nulls it. */
function waitPending(summary: PersonSummary | null): { count: number | null; items: PersonPendingItem[] } {
  if (!summary) return { count: null, items: [] };
  const items = summary.pending.items.filter((item) => item.kind === 'wait');
  const unknown = summary.pending.unknownItems
    .filter((issue) => issue.part !== 'handoffs' && issue.part !== 'approvals');
  return { count: unknown.length > 0 ? null : items.length, items };
}

/** The prototype composes the doing cell for a recorded reviewer duty from their review queue. */
const REVIEWER_DUTY = '复核';

function AgentLamp({ state }: { state: 'active' | 'inactive' | 'unknown' }) {
  return <span className="obs-lamp" data-lamp={state === 'active' ? 'running' : state === 'inactive' ? 'ready' : 'waiting'} data-ring={state === 'active' ? undefined : 'true'} aria-hidden />;
}

function ProjectDirectory({ project }: { project: string }) {
  const { t, i18n } = useTranslation();
  const language = i18n.language;
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { revoked } = useRevocation();
  const compactViewport = useMediaQuery('(max-width: 899px)');
  const [searchParams, setSearchParams] = useSearchParams();
  const [search, setSearch] = useState('');
  const [department, setDepartment] = useState<string | null>(null);
  const [sortDirection, setSortDirection] = useState<SortDirection>(null);

  const directoryQuery = useQuery({
    queryKey: ['team', 'directory', project],
    queryFn: async ({ signal }) => {
      try {
        return await apiPost<{ data: Directory }>('/api/team/directory', { project }, signal);
      } catch (error) {
        if (isAuthError(error)) queryClient.setQueryData(['team', 'directory', project], null);
        throw error;
      }
    },
    enabled: !revoked,
    meta: { failureScope: 'object' },
    gcTime: 0,
    refetchOnMount: 'always',
    refetchOnWindowFocus: true,
    refetchInterval: false,
    retry: false,
  });
  const denied = isAuthError(directoryQuery.error);
  const overview = useQuery({
    ...overviewModelQueryOptions(project, revoked),
    enabled: !revoked && !denied && directoryQuery.data?.data.configured === true,
    meta: { failureScope: 'object' },
  });
  const accessDenied = revoked || denied || isAuthError(overview.error);

  const directory = directoryQuery.isFetchedAfterMount && !isAuthError(directoryQuery.error)
    ? directoryQuery.data?.data : undefined;
  const overviewData: TeamOverviewModelResponse | undefined = !isAuthError(overview.error)
    && overview.data?.project === project && overview.data.input ? overview.data : undefined;
  const derived: OverviewDerivation | null = useMemo(() => {
    if (!overviewData) return null;
    try {
      return deriveOverview(overviewData.input);
    } catch {
      return null;
    }
  }, [overviewData]);

  const unavailableName = humanText('nameUnavailable', language);
  const label = (value: string, fallback: string) => readableNarrative(value, language)
    ?? (hasObservationValue(value) ? unavailableName : fallback);
  const departments = [...new Map([
    ...(directory?.departments ?? []),
    ...(directory?.members.flatMap((member) => member.departments) ?? []),
  ].map((item) => [item.key, item])).values()].map((item, index) => ({
    key: item.key,
    name: label(item.name, t('members.departmentUnnamed', { number: index + 1 })),
  }));
  const departmentLabels = new Map(departments.map((item, index) => [item.key,
    departments.filter((other) => other.name === item.name).length > 1
      ? t('members.sameNameDepartment', { name: item.name, number: index + 1 }) : item.name,
  ]));
  const selectedDepartment = department && departmentLabels.has(department) ? department : null;
  const organization = directory?.organization
    ? label(directory.organization, t('members.organizationUnnamed')) : t('members.noOrganization');
  const viewerPersonId = overviewData?.input.options.views?.me?.personId ?? null;

  const rows = useMemo<MemberRow[]>(() => {
    const overviewPersonIds = new Set((overviewData?.input.members.items ?? [])
      .flatMap((member) => member.personId ? [member.personId] : []));
    const summaries = new Map((derived?.people ?? []).map((summary) => [summary.person.id, summary]));
    return (directory?.members ?? []).map((member, index) => {
      const rawName = typeof member.name === 'string' ? member.name : null;
      const name = rawName && readsAsName(rawName) ? rawName
        : hasObservationValue(rawName) ? unavailableName : t('members.unnamed', { number: index + 1 });
      // Only stable person IDs in this project can link work to a directory entry.
      const personId = overviewPersonIds.has(member.personId) ? member.personId : null;
      return {
        key: personId ?? `directory-${index}`,
        rowId: personId ?? `unknown-${index}`,
        index,
        name,
        available: member.available,
        departments: member.departments,
        duty: member.duty ? readableNarrative(member.duty, language) : null,
        personId,
        summary: personId ? summaries.get(personId) ?? null : null,
      };
    });
  }, [derived, directory, language, overviewData, t, unavailableName]);

  const filtered = rows.filter((member) => (!selectedDepartment
    || member.departments.some((item) => item.key === selectedDepartment))
    && [member.name, ...member.departments.map((item) => departmentLabels.get(item.key) ?? '')]
      .some((value) => value.toLocaleLowerCase().includes(search.trim().toLocaleLowerCase())));
  const visibleRows = [...filtered].sort((left, right) => sortDirection === null ? left.index - right.index
    : left.name.localeCompare(right.name, language) * (sortDirection === 'ascending' ? 1 : -1));

  function openDetail(key: DetailKey, personId?: string) {
    const next = new URLSearchParams(searchParams);
    next.set('detail', key);
    if (personId) next.set('member', personId);
    else next.delete('member');
    setSearchParams(next);
  }

  function closeDetail() {
    const next = new URLSearchParams(searchParams);
    next.delete('detail');
    next.delete('member');
    setSearchParams(next);
  }

  function cycleSort() {
    setSortDirection((current) => current === null ? 'ascending' : current === 'ascending' ? 'descending' : null);
  }

  function agentsFor(row: MemberRow) {
    const tasks = row.personId ? derived?.tasks.filter((task) => task.owner?.id === row.personId) ?? [] : [];
    const genericName = t('connections.agent');
    const result: Array<{ name: string; state: 'active' | 'inactive' | 'unknown' }> = [];
    const seen = new Set<string>();
    const add = (candidate: string | null | undefined) => {
      const name = agentName(candidate, genericName);
      if (seen.has(name)) return;
      seen.add(name);
      const facts = tasks.filter((task) => agentName(task.agentName, genericName) === name).map((task) => task.agentActive);
      const state = facts.some((value) => value === true) ? 'active'
        : facts.length > 0 && facts.every((value) => value === false) ? 'inactive' : 'unknown';
      result.push({ name, state });
    };
    for (const task of tasks) if (task.agentName) add(task.agentName);
    return result;
  }

  /** The prototype's doing cell (app.js doing): a recorded reviewer reads their review queue;
   * everyone else reads their first owned task with an agent running, waiting or stalled, then
   * any other owned task that is still open work. */
  function doingCell(row: MemberRow) {
    const reviews = waitPending(row.summary).items.filter((item) => item.wait?.kind === 'review');
    if (row.duty === REVIEWER_DUTY && reviews.length > 0) {
      const heading = reviews[0].task ? taskTitle(reviews[0].task, language, t('members.unnamedTask')).split('：')[0] : t('members.unnamedTask');
      return <span data-testid={`member-doing-${row.rowId}`}>{t('members.doingReviewQueue', { title: heading, count: reviews.length })}</span>;
    }
    const owned = row.personId ? derived?.tasks.filter((task) => task.owner?.id === row.personId) ?? [] : [];
    const doing = owned.find((task) => task.agentName != null && ['running', 'waiting', 'stalled'].includes(task.status))
      ?? owned.find((task) => !['verified', 'planned', 'unknown'].includes(task.status));
    if (doing) {
      const title = taskTitle(doing, language, t('members.unnamedTask'));
      return doing.id ? <Link className="members-doing members-cell-inline" data-testid={`member-doing-${row.rowId}`} title={title} to={taskPath(project, doing.id)}>{title}</Link>
        : <span data-testid={`member-doing-${row.rowId}`} title={title}>{title}</span>;
    }
    const knownEmpty = row.summary?.inProgress.count === 0;
    return <span className="members-dim" data-testid={`member-doing-${row.rowId}`}>{t(knownEmpty ? 'members.noDoing' : 'members.doingUnknown')}</span>;
  }

  function pendingCell(row: MemberRow) {
    const { count } = waitPending(row.summary);
    if (count == null) {
      return <span className="members-dim members-quiet-count" data-testid={`member-pending-${row.rowId}`} aria-label={t('members.pendingUnknown')}>—</span>;
    }
    if (count === 0) {
      return <span className="members-dim members-quiet-count" data-testid={`member-pending-${row.rowId}`}>{t('members.noPending')}</span>;
    }
    return <button type="button" className="members-pending-button" data-testid={`member-pending-${row.rowId}`} onClick={() => row.personId && openDetail('pending', row.personId)}>{t('members.pendingCount', { count })}</button>;
  }

  const tableRows: DataTableRow[] = visibleRows.map((row) => {
    const agents = agentsFor(row);
    const pending = waitPending(row.summary).count;
    return {
      key: row.key,
      testId: `member-row-${row.rowId}`,
      highlighted: pending != null && pending >= 3,
      onOpen: row.personId ? () => navigate(personPath(row.personId!, project)) : undefined,
      cells: [
        <div className="members-who" data-testid={`member-who-${row.rowId}`} data-viewer={row.personId && row.personId === viewerPersonId ? 'true' : undefined}>
          <span className="members-avatar" aria-hidden>{Array.from(row.name)[0] ?? ''}</span>
          <span className="members-name members-clamp" title={row.name}>{row.name}</span>
        </div>,
        <div className="members-group-cell">
          <div className="members-small members-clamp">
            {row.departments.map((item) => departmentLabels.get(item.key)).join(' · ') || t('members.noDepartment')}
          </div>
          <div className={row.available && row.duty ? undefined : 'members-small'}>{row.available ? row.duty ?? t('members.roleMissing') : t('members.unavailableMember')}</div>
        </div>,
        <><span className="members-mobile-label">{t('members.doing')}</span>{doingCell(row)}</>,
        <div className="members-chips" data-testid={`member-agents-${row.rowId}`}>
          {agents.length ? agents.map((agent, index) => {
            const stateText = t(`members.agentStates.${agent.state}`);
            return <span className="members-chip" data-testid={`member-agent-${row.rowId}-${index}`} data-agent-state={agent.state} title={`${agent.name} · ${stateText}`} aria-label={`${agent.name} · ${stateText}`} key={`${agent.name}-${index}`}>
              <AgentLamp state={agent.state} />
              <span>{agent.name}</span>
            </span>;
          }) : <span className="members-dim">{overviewData?.coverage.tasks.status === 'complete' && row.summary ? t('members.noAgents') : '—'}</span>}
        </div>,
        <><span className="members-mobile-label">{t('members.pending')}</span>{pendingCell(row)}</>,
      ],
    };
  });

  const coverageStates = Object.values(overviewData?.coverage ?? {}).map((part) => part.status);
  const hasPartialCoverage = coverageStates.includes('partial');
  const hasUnreadCoverage = coverageStates.includes('unread');
  const partial = Boolean(directory && (overview.isError || hasPartialCoverage));
  const unknown = Boolean(directory && !overview.isPending && !overview.isError && (!derived || hasUnreadCoverage));
  const initialLoading = directoryQuery.isPending;
  const initialFailure = !initialLoading && directoryQuery.isError && !directory;
  const selectedDetailKey = detailKey(searchParams.get('detail'));
  const selectedPersonId = searchParams.get('member');
  const selectedPerson = rows.find((row) => row.personId && row.personId === selectedPersonId) ?? null;
  const selectedPending = selectedDetailKey === 'pending' ? waitPending(selectedPerson?.summary ?? null) : null;

  let detail: { title: string; items: PersonPendingItem[] | MemberRow[] | Department[]; content: ReactNode } | null = null;
  if (selectedDetailKey === 'members' && directory) {
    const content = visibleRows.length ? <div className="members-detail-list">{visibleRows.map((row) => (
      row.personId ? <Link className="members-detail-row" data-testid="members-detail-row" key={row.key} to={personPath(row.personId, project)}>{row.name}</Link>
        : <div className="members-detail-row" data-testid="members-detail-row" key={row.key}>{row.name}</div>
    ))}</div> : <div className="members-detail-empty" data-testid="members-detail-empty">{t('members.detailEmpty')}</div>;
    detail = { title: t('members.detailMembers'), items: visibleRows, content };
  } else if (selectedDetailKey === 'groups' && directory) {
    const content = departments.length ? <div className="members-detail-list">{departments.map((item) => (
      <button type="button" className="members-detail-row" data-testid="members-detail-row" key={item.key} onClick={() => { setDepartment(item.key); closeDetail(); }}>{departmentLabels.get(item.key)}</button>
    ))}</div> : <div className="members-detail-empty" data-testid="members-detail-empty">{t('members.detailEmpty')}</div>;
    detail = { title: t('members.detailGroups'), items: departments, content };
  } else if (selectedDetailKey === 'pending' && selectedPerson != null && selectedPending != null && selectedPending.count != null) {
    const items = selectedPending.items;
    const content = items.length ? <div className="members-detail-list">{items.map((item, index) => {
      const title = item.task ? taskTitle(item.task, language, t('members.unnamedTask'))
        : item.approval?.title?.trim() || t('members.pendingItem');
      const body = <><span className="members-small">{pendingKind(item, t)}</span><span className="members-ellipsis" title={title}>{title}</span></>;
      const href = item.task?.id ? taskPath(project, item.task.id)
        : item.kind === 'approval' ? project ? `/inbox?scope=${encodeURIComponent(project)}` : '/inbox' : null;
      return href ? <Link className="members-detail-row" data-testid="members-detail-row" key={`${item.kind}-${index}`} to={href}>{body}</Link>
        : <div className="members-detail-row" data-testid="members-detail-row" key={`${item.kind}-${index}`}>{body}</div>;
    })}</div> : <div className="members-detail-empty" data-testid="members-detail-empty">{t('members.detailEmpty')}</div>;
    detail = { title: t('members.detailPending', { name: selectedPerson.name }), items, content };
  }

  const retry = <Button onClick={() => {
    if (directoryQuery.isError) void directoryQuery.refetch();
    if (overview.isError) void overview.refetch();
  }}>{t('members.retry')}</Button>;
  const filterFields = <>
    <Input className="members-search" aria-label={t('members.search')} placeholder={t('members.search')} value={search} onChange={(event) => setSearch(event.target.value)} allowClear disabled={!directory} />
    <Select className="members-department-filter" aria-label={t('members.departmentFilter')} placeholder={t('members.allDepartments')} value={selectedDepartment ?? undefined} onChange={(value) => setDepartment(value ?? null)} allowClear disabled={!directory}
      options={departments.map((item) => ({ value: item.key, label: departmentLabels.get(item.key) }))} />
  </>;
  const controls = <div className="members-controls">
    {compactViewport ? <Popover trigger="click" placement="bottomRight" content={<div className="members-mobile-filters">{filterFields}</div>}>
      <Button>{t('members.filterShort')}</Button>
    </Popover> : filterFields}
  </div>;

  if (accessDenied) return <div><ObservationForbidden />{retry}</div>;
  if (initialLoading) return <div className="members-state" data-testid="members-loading">{t('members.readLoading')}</div>;
  if (directoryQuery.error instanceof ApiError && directoryQuery.error.code === 'Unsupported') return null;
  if (initialFailure) return <div className="members-state" data-testid="members-read-error">
    <Notice tone="warning" extra={retry}>{t('members.readFailed')}</Notice>
  </div>;
  if (!directory?.configured) return null;
  return <>
    <Section title={t('members.sectionTitle')} count={visibleRows.length} onCountClick={() => openDetail('members')}
      countTestId="members-section-count" extra={rows.length > 2 || search || department ? controls : undefined} className="members-section">
      {directory.organization || departments.length > 1 ? <div className="members-lead">
        {directory.organization ? <span>{organization}</span> : null}
        {departments.length > 1 ? <button type="button" data-testid="members-summary-groups" onClick={() => openDetail('groups')}>
          {t('members.summaryGroups', { count: departments.length })}
        </button> : null}
      </div> : null}
      {directoryQuery.isError ? <div className="members-notice"><Notice tone="warning" extra={retry}>{t('members.refreshFailed')}</Notice></div> : null}
      {partial ? <div className="members-notice" data-testid="members-partial"><Notice tone="warning" extra={overview.isError ? retry : null}>{t(overview.isError ? 'members.partialRead' : 'members.partialCoverage')}</Notice></div> : null}
      {unknown ? <div className="members-notice" data-testid="members-unknown">{t('members.unknownRead')}</div> : null}
      {visibleRows.length ? <div className="members-table" data-testid="member-table"><DataTable navigationWidth="var(--members-column-navigation)" stickyNavigation={false} columns={[
        { key: 'member', title: <button type="button" className="members-sort" aria-label={t('members.sortByName')} aria-sort={sortDirection ?? 'none'} onClick={cycleSort}>{t('members.name')}</button>, width: 'var(--members-column-member)' },
        { key: 'group', title: t('members.groupRole'), width: 'var(--members-column-group)' },
        { key: 'doing', title: t('members.doing') },
        { key: 'agents', title: t('members.agentsColumn'), width: 'var(--members-column-agents)', hideOnSmall: true },
        { key: 'pending', title: <span className="members-number">{t('members.pending')}</span>, width: 'var(--members-column-pending)', align: compactViewport ? 'left' : 'right' },
      ]} rows={tableRows} /></div> : <div className="members-state" data-testid="members-empty">{t(rows.length ? 'members.noMatch' : 'members.empty')}</div>}
    </Section>
    {detail ? <div className="members-detail" data-testid="members-detail"><DetailPanel tabs={[{
      key: 'detail',
      label: <span>{detail.title}<span className="members-detail-count" data-testid="members-detail-count">{detail.items.length}</span></span>,
      content: detail.content,
    }]} extra={<Button type="text" onClick={closeDetail}>{t('members.closeDetail')}</Button>} /></div> : null}
  </>;
}

function ManagedMembers({ project, projectName, identity }: { project: string; projectName: string; identity: TeamIdentity }) {
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const [search, setSearch] = useState('');
  const members = useInfiniteQuery(managedMembersQueryOptions(project, revoked));
  if (revoked || isAuthError(members.error)) return <ObservationForbidden />;

  const language = i18n.language;
  const entries = members.data?.pages.flatMap((page) => page.items.map((member) => ({ member, streams: page.workstreams }))) ?? [];
  const rows: DataTableRow[] = [];
  for (const [index, { member, streams }] of entries.entries()) {
    const name = readsAsName(member.display_name) && member.display_name !== member.actor_id
      ? member.display_name : t('members.unnamed', { number: index + 1 });
    if (search && !name.toLocaleLowerCase().includes(search.trim().toLocaleLowerCase())) continue;
    const duties = member.business_roles?.map((role) => dutyLabel(role, t));
    const records = new Map<string, string>();
    for (const grant of member.grants) {
      const catalogEntry = streams.find((stream) => stream.id === grant.workstream_id);
      const rawName = catalogEntry?.title ?? catalogEntry?.external_key;
      const stream = workLabel(rawName, { language });
      const title = stream.kind === 'named' && rawName !== grant.workstream_id ? stream.text : t('memberInvite.unnamedWorkstream');
      const grants = (['read', 'write', 'manage'] as const).filter((action) => grant[action])
        .map((action) => t(`members.grants.${action}`));
      if (grants.length > 0) records.set(JSON.stringify([grant.workstream_id, grants]), `${title} · ${grants.join(' / ')}`);
    }
    rows.push({
      key: member.actor_id,
      cells: [
        <div className="members-who">
          <span className="members-avatar" aria-hidden>{Array.from(name)[0] ?? ''}</span>
          <span className="members-name">{name}</span>
        </div>,
        <span><span className="members-mobile-label">{t('members.duty')}</span>{duties?.length ? duties.join(' / ') : t('members.roleMissing')}</span>,
        <div className="members-grants">
          <span className="members-mobile-label">{t('members.access')}</span>
          {[...records].map(([key, label]) => <div key={key}>{label}</div>)}
          {member.incomplete ? <span className="members-dim">{t('members.incomplete')}</span>
            : !records.size ? <span className="members-dim">{t('members.noGrants')}</span> : null}
        </div>,
      ],
    });
  }
  const retry = <Button onClick={() => void members.refetch()}>{t('members.retry')}</Button>;
  return <div className="members-page" data-testid="page-members">
    <PageHeader title={t('members.title')} subtitle={projectName}
      actions={members.data ? <MemberInviteButton projectKey={project} projectName={projectName} identity={identity} /> : null} />
    <ProjectDirectory project={project} />
    <Section title={t('members.authorized')} className="members-section" extra={entries.length > 5 || search
      ? <Input className="members-search" aria-label={t('members.findMember')} placeholder={t('members.findMember')}
        allowClear value={search} onChange={(event) => setSearch(event.target.value)} /> : undefined}>
      {members.isPending ? <div role="status" className="members-state">{t('members.accessLoading')}</div>
        : members.isError && !members.isFetchNextPageError ? <Notice tone="warning" extra={retry}>{t('members.accessFailed')}</Notice>
          : <div className="managed-members" data-testid="managed-members">
            {rows.length ? <>
              <DataTable columns={[
                { key: 'name', title: t('members.name'), width: '26%' },
                { key: 'duty', title: t('members.duty'), width: '26%' },
                { key: 'access', title: t('members.access') },
              ]} rows={rows} />
              <div className="members-pnote">{t('members.grantScope')}</div>
            </> : <div className="members-state">{t(members.hasNextPage ? 'members.morePossible' : search ? 'members.noMatch' : 'members.noAccessRecords')}</div>}
            {members.isFetchNextPageError ? <Notice tone="warning">{t('members.accessPartial')}</Notice> : null}
            {members.hasNextPage ? <div className="members-state">
              <Button loading={members.isFetchingNextPage} onClick={() => void members.fetchNextPage()}>
                {t(members.isFetchNextPageError ? 'members.retry' : 'members.loadMore')}
              </Button>
            </div> : null}
          </div>}
    </Section>
  </div>;
}

export function MembersPage() {
  return <AdminProject permission="can_manage_members">
    {(project, name, result) => <ManagedMembers key={project} project={project} projectName={name} identity={result.identity!} />}
  </AdminProject>;
}
