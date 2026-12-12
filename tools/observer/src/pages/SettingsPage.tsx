import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Button } from 'antd';
import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { DataTable, DisplayIcon, EmptyState, Notice, PageHeader, Section, type DataTableRow } from '../components/display';
import { BuildingIcon, CheckIcon } from '../components/icons/prototype-icons';
import { ObservationForbidden } from '../components/states';
import { readableNarrative } from '../core/observation';
import { apiPost, isAuthError } from '../lib/api';
import { useRevocation } from '../lib/revocation';
import { useMediaQuery } from '../lib/viewport';
import { AdminProject, dutyLabel } from './AdminProject';
import './SettingsPage.css';

interface DirectoryDepartment {
  key: string;
  name: string;
  parentKey?: string | null;
}

interface DirectoryMember {
  personId?: string;
  name: string | null;
  available: boolean;
  departments: DirectoryDepartment[];
}

interface Directory {
  configured: boolean;
  organization: string | null;
  departments: DirectoryDepartment[];
  allDepartments?: DirectoryDepartment[];
  updated_at_ms: number | null;
  members: DirectoryMember[];
}

interface DutyCapabilities {
  identity?: { business_roles?: string[] };
  business_role_presets?: {
    roles?: unknown;
    action_ceilings?: unknown;
  };
}

interface DutyAbilityRowDefinition {
  key: 'readWork' | 'executeAndSubmit' | 'reviewOthers' | 'assignAndPlan' | 'confirmIntegration' | 'manageAccess' | 'readAudit';
  actions: readonly string[];
}

/** Product rows and their server action identifiers from docs/dev/reference/business-duty-actions.md. */
const DUTY_ABILITY_ROWS: readonly DutyAbilityRowDefinition[] = [
  { key: 'readWork', actions: ['work.read'] },
  {
    key: 'executeAndSubmit',
    actions: ['claim.manage_own', 'execution.request_and_report_own', 'delivery.submit_and_request_review'],
  },
  { key: 'reviewOthers', actions: ['review.decide'] },
  {
    key: 'assignAndPlan',
    actions: ['work.assign', 'planning.propose', 'planning.edit_draft', 'planning.approve', 'planning.publish'],
  },
  { key: 'confirmIntegration', actions: ['delivery.finalize'] },
  { key: 'manageAccess', actions: ['access.manage_project', 'directory.manage_project'] },
  { key: 'readAudit', actions: ['audit.read_project'] },
];

type DutyPresetsStatus = 'empty' | 'missing' | 'malformed' | 'partial' | 'complete';

interface ParsedDutyPresets {
  roles: string[];
  ceilings: Map<string, ReadonlySet<string>>;
  status: DutyPresetsStatus;
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value);
}

function parseDutyPresets(presets: DutyCapabilities['business_role_presets'] | undefined): ParsedDutyPresets {
  const emptyCeilings = new Map<string, ReadonlySet<string>>();
  if (!presets || !isPlainObject(presets)) return { roles: [], ceilings: emptyCeilings, status: 'missing' };
  if (!Array.isArray(presets.roles)) return { roles: [], ceilings: emptyCeilings, status: 'missing' };
  const roles = [...new Set(presets.roles.filter((role): role is string => typeof role === 'string' && role.trim().length > 0))];
  if (roles.length === 0) return { roles: [], ceilings: emptyCeilings, status: 'empty' };
  if (presets.action_ceilings === undefined) return { roles, ceilings: emptyCeilings, status: 'missing' };
  if (!isPlainObject(presets.action_ceilings)) return { roles: [], ceilings: emptyCeilings, status: 'malformed' };

  const ceilings = new Map<string, ReadonlySet<string>>();
  for (const role of roles) {
    if (!Object.hasOwn(presets.action_ceilings, role)) continue;
    const raw = presets.action_ceilings[role];
    if (!Array.isArray(raw) || !raw.every((action): action is string => typeof action === 'string' && action.length > 0)) {
      return { roles: [], ceilings: emptyCeilings, status: 'malformed' };
    }
    ceilings.set(role, new Set(raw));
  }
  if (ceilings.size === 0) return { roles, ceilings, status: 'missing' };
  if (ceilings.size < roles.length) return { roles, ceilings, status: 'partial' };
  return { roles, ceilings, status: 'complete' };
}

interface DepartmentTreeNode {
  department: DirectoryDepartment;
  orderIndex: number;
  children: DepartmentTreeNode[];
}

interface BuiltDepartmentTree {
  roots: DepartmentTreeNode[];
  hasHierarchy: boolean;
  invalidHierarchy: boolean;
}

function collectDepartments(directory: Directory | undefined): DirectoryDepartment[] {
  if (!directory) return [];
  const byKey = new Map<string, DirectoryDepartment>();
  const raw = [
    ...(directory.allDepartments ?? []),
    ...(directory.departments ?? []),
    ...(directory.members.flatMap((member) => member.departments) ?? []),
  ];
  for (const department of raw) {
    if (!department || typeof department.key !== 'string' || !department.key) continue;
    const parentKey = typeof department.parentKey === 'string' && department.parentKey.length > 0
      ? department.parentKey : null;
    const existing = byKey.get(department.key);
    if (!existing) {
      byKey.set(department.key, { key: department.key, name: department.name, parentKey });
    } else if (existing.parentKey === null && parentKey !== null) {
      byKey.set(department.key, { ...existing, parentKey });
    }
  }
  return [...byKey.values()];
}

function buildDepartmentTree(departments: readonly DirectoryDepartment[]): BuiltDepartmentTree {
  const byKey = new Map(departments.map((department) => [department.key, department]));
  for (const department of departments) {
    const visited = new Set<string>([department.key]);
    let parentKey = department.parentKey ?? null;
    if (parentKey === department.key) return { roots: [], hasHierarchy: false, invalidHierarchy: true };
    while (parentKey !== null && byKey.has(parentKey)) {
      if (visited.has(parentKey)) return { roots: [], hasHierarchy: false, invalidHierarchy: true };
      visited.add(parentKey);
      parentKey = byKey.get(parentKey)?.parentKey ?? null;
    }
  }
  const nodes = new Map<string, DepartmentTreeNode>(
    departments.map((department, orderIndex) => [department.key, { department, orderIndex, children: [] }]),
  );
  const roots: DepartmentTreeNode[] = [];
  let hasHierarchy = false;
  for (const department of departments) {
    const node = nodes.get(department.key);
    if (!node) continue;
    const parentKey = department.parentKey ?? null;
    if (parentKey !== null && nodes.has(parentKey)) {
      nodes.get(parentKey)?.children.push(node);
      hasHierarchy = true;
    } else {
      roots.push(node);
    }
  }
  return { roots, hasHierarchy, invalidHierarchy: false };
}

function TableReadState({ children, testId }: { children: ReactNode; testId: string }) {
  return <div data-testid={testId}><EmptyState title={children as string} /></div>;
}

export function SettingsPage() {
  return <AdminProject permission="can_manage_members">
    {(project, name, result) => <ProjectSettings key={project} project={project} projectName={name} duties={result as DutyCapabilities} />}
  </AdminProject>;
}

function ProjectSettings({ project, projectName, duties }: {
  project: string;
  projectName: string;
  duties: DutyCapabilities;
}) {
  const { t, i18n } = useTranslation();
  const compact = useMediaQuery('(max-width: 899px)');
  const { revoked } = useRevocation();
  const queryClient = useQueryClient();
  const directoryQuery = useQuery({
    queryKey: ['team', 'directory', project],
    queryFn: async ({ signal }: { signal: AbortSignal }) => {
      try {
        return await apiPost<{ data: Directory }>('/api/team/directory', { project }, signal);
      } catch (error) {
        if (isAuthError(error)) queryClient.setQueryData(['team', 'directory', project], null);
        throw error;
      }
    },
    enabled: Boolean(project) && !revoked,
    meta: { failureScope: 'object' },
    gcTime: 0,
    refetchOnMount: 'always',
    refetchOnWindowFocus: true,
    refetchInterval: false,
    retry: false,
  });

  if (revoked || isAuthError(directoryQuery.error)) return <ObservationForbidden />;

  const directory = directoryQuery.isFetchedAfterMount && directoryQuery.isSuccess ? directoryQuery.data?.data : undefined;
  const parsedDuties = parseDutyPresets(duties.business_role_presets);
  const { roles: dutyRoles, status: dutyStatus } = parsedDuties;
  const businessRoles = duties.identity?.business_roles;
  const viewerRoles = dutyStatus === 'complete' && Array.isArray(businessRoles)
    && businessRoles.every((role) => dutyRoles.includes(role) && dutyLabel(role, t) !== t('settings.dutyUnknown'))
    ? [...new Set(businessRoles)] : [];
  const departmentTree = buildDepartmentTree(collectDepartments(directory));
  const organizationFailed = directoryQuery.isError || (!directoryQuery.isPending && !directory)
    || departmentTree.invalidHierarchy;
  const state = directoryQuery.isPending ? 'loading'
    : organizationFailed || ['malformed', 'missing', 'partial'].includes(dutyStatus) ? 'partial'
      : directory?.configured === false ? 'empty' : 'data';
  const dutyColumns = [
    { key: 'ability', title: <span aria-hidden="true" /> },
    ...dutyRoles.map((role) => ({
      key: role,
      title: <span data-viewer={viewerRoles.includes(role) || undefined}>{dutyLabel(role, t)}</span>,
      align: 'center' as const,
      width: 'var(--settings-duty-column)',
    })),
  ];
  const dutyRows: DataTableRow[] = dutyStatus === 'complete' || dutyStatus === 'partial'
    ? DUTY_ABILITY_ROWS.map((ability) => ({
      key: ability.key,
      testId: `settings-duty-row-${ability.key}`,
      cells: [
        t(`settings.duties.abilities.${ability.key}`),
        ...dutyRoles.map((role) => {
          const ceiling = parsedDuties.ceilings.get(role);
          if (!ceiling) {
            return (
              <span
                key={role}
                className="settings-duty-unknown"
                data-testid={`settings-duty-cell-${ability.key}-${role}`}
                data-allowed="unknown"
              >
                {t('settings.duties.cellUnknown')}
              </span>
            );
          }
          const allowed = ability.actions.every((action) => ceiling.has(action));
          if (allowed) {
            return (
              <span
                key={role}
                className="settings-duty-allowed"
                data-testid={`settings-duty-cell-${ability.key}-${role}`}
                data-allowed="true"
                aria-label={t('settings.duties.allowed')}
              >
                <DisplayIcon icon={CheckIcon} />
              </span>
            );
          }
          return (
            <span
              key={role}
              className="settings-duty-denied"
              data-testid={`settings-duty-cell-${ability.key}-${role}`}
              data-allowed="false"
              aria-label={t('settings.duties.notIncluded')}
            >
              —
            </span>
          );
        }),
      ],
    }))
    : [];
  const dutyState = dutyStatus === 'empty' ? (
    <TableReadState testId="settings-duty-empty">{t('settings.dutiesEmpty')}</TableReadState>
  ) : dutyStatus === 'malformed' ? (
    <TableReadState testId="settings-duty-read-failed">{t('settings.dutyReadFailed')}</TableReadState>
  ) : dutyStatus === 'missing' ? (
    <TableReadState testId="settings-duty-definitions-missing">{t('settings.dutyDefinitionsMissing')}</TableReadState>
  ) : null;

  const name = (value: string | null, fallback: string) => value ? readableNarrative(value, i18n.language) ?? fallback : fallback;
  const organizationName = name(directory?.organization ?? null, t('settings.organizationUnknown'));
  const departmentCount = (key: string) => directory?.members.filter((member) => (
    member.departments.some((department) => department.key === key)
  )).length ?? 0;

  const renderDepartmentNodes = (nodes: readonly DepartmentTreeNode[]): ReactNode => {
    if (nodes.length === 0) return null;
    return (
      <ul>
        {nodes.map(({ department, orderIndex, children }) => {
          const displayName = name(department.name, t('settings.departmentUnknown', { number: orderIndex + 1 }));
          const count = departmentCount(department.key);
          const label = count > 0
            ? t('settings.departmentMembers', { name: displayName, count })
            : displayName;
          return (
            <li key={department.key}>
              <span className="nd settings-org-node">
                <span className="settings-org-node-label">
                  {label}
                </span>
              </span>
              {renderDepartmentNodes(children)}
            </li>
          );
        })}
      </ul>
    );
  };

  return (
    <div className="settings-page" data-testid="page-settings" data-state={state}>
      <PageHeader title={t('settings.title')} subtitle={projectName} />
      <div className="settings-columns">
        <Section title={t('settings.dutiesTitle')} className="settings-duties">
          {viewerRoles.length > 0 ? (
            <section className="obs-focus" data-tone="personal" data-testid="settings-viewer-duties">
              <div className="obs-focus-label">{t('memberFocus.yourDuties')}</div>
              <h2 className="obs-focus-title">{viewerRoles.map((role) => dutyLabel(role, t)).join(t('common.listSeparator'))}</h2>
              <p className="obs-focus-copy" data-testid="settings-duty-note">{t('settings.dutyNote')}</p>
            </section>
          ) : <div className="settings-pnote" data-testid="settings-duty-note">{t('settings.dutyNote')}</div>}
          <div className="settings-duty-table" data-testid="settings-duty-table">
            {compact ? dutyState ?? <dl className="settings-duty-list">
              {dutyRoles.map((role) => {
                const ceiling = parsedDuties.ceilings.get(role);
                const abilities = DUTY_ABILITY_ROWS.filter((row) => row.actions.every((action) => ceiling?.has(action)));
                return <div key={role}>
                  <dt data-viewer={viewerRoles.includes(role) || undefined}>{dutyLabel(role, t)}</dt>
                  <dd>{!ceiling ? t('settings.duties.cellUnknown') : abilities.length
                    ? <ul>{abilities.map(({ key }) => <li key={key}>{t(`settings.duties.abilities.${key}`)}</li>)}</ul>
                    : t('settings.duties.notIncluded')}</dd>
                </div>;
              })}
            </dl> : <DataTable columns={dutyColumns} rows={dutyRows} empty={dutyState} />}
          </div>
        </Section>
        <Section title={t('settings.organizationTitle')} className="settings-organization">
          {directoryQuery.isPending ? (
            <div className="settings-org-state" data-testid="settings-loading">{t('settings.loading')}</div>
          ) : organizationFailed || !directory ? (
            <div className="settings-org-state" data-testid="settings-organization-read-failed">
              <Notice tone="warning" extra={<Button onClick={() => void directoryQuery.refetch()}>{t('settings.retry')}</Button>}>
                {t('settings.organizationReadFailed')}
              </Notice>
            </div>
          ) : !directory.configured ? (
            <div className="settings-org-state" data-testid="settings-organization-empty">{t('settings.organizationEmpty')}</div>
          ) : (
            <div className="settings-org" data-testid="settings-organization-tree" data-hierarchy={departmentTree.hasHierarchy}>
              <ul>
                <li>
                  <span className="nd settings-org-node">
                    <DisplayIcon icon={BuildingIcon} />
                    <span className="settings-org-node-label">{organizationName}</span>
                  </span>
                  {renderDepartmentNodes(departmentTree.roots)}
                </li>
              </ul>
            </div>
          )}
        </Section>
      </div>
    </div>
  );
}
