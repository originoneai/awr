import { useQuery } from '@tanstack/react-query';
import { Button } from 'antd';
import type { TFunction } from 'i18next';
import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { useSearchParams } from 'react-router';

import { Notice } from '../components/display/Notice';
import { ObservationForbidden } from '../components/states';
import { isAuthError } from '../lib/api';
import { projectLabel } from '../lib/project-label';
import { capabilitiesQueryOptions, projectsQueryOptions, SHELL_POLL_INTERVAL_MS } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import type { TeamIdentity } from '../lib/types';

const DUTIES = ['observer', 'developer', 'reviewer', 'supervisor', 'deliverer', 'administrator'] as const;

export function dutyLabel(role: string, t: TFunction) {
  const known = DUTIES.find((name) => name === role);
  return known ? t(`settings.duties.roles.${known}`) : t('settings.dutyUnknown');
}

interface AdminProjectProps {
  permission: 'can_manage_members' | 'can_read_project_audit';
  children: (project: string, name: string, result: { identity?: TeamIdentity }) => ReactNode;
}

/** Authorize the exact project before mounting any administrative read. The shell
 * owns project switching, including selection when a bookmark has no scope. */
export function AdminProject({ permission, children }: AdminProjectProps) {
  const { t } = useTranslation();
  const { revoked } = useRevocation();
  const [params] = useSearchParams();
  const projects = useQuery(projectsQueryOptions(revoked));
  const items = projects.data?.projects ?? [];
  const scope = params.getAll('scope');
  const legacy = params.getAll('project');
  const requested = scope[0] ?? legacy[0];
  const ambiguous = scope.length > 1 || legacy.length > 1
    || (scope.length === 1 && legacy.length === 1 && scope[0] !== legacy[0]);
  const selected = ambiguous ? undefined : requested !== undefined
    ? items.find((item) => item.key === requested) : items.length === 1 ? items[0] : undefined;
  const project = selected?.key ?? '';
  const access = useQuery({
    ...capabilitiesQueryOptions(project, revoked || projects.isError),
    meta: { failureScope: 'object' },
    refetchOnMount: 'always',
    staleTime: 0,
    refetchOnWindowFocus: true,
    refetchInterval: SHELL_POLL_INTERVAL_MS,
  });

  if (revoked || isAuthError(projects.error) || isAuthError(access.error)) return <ObservationForbidden />;
  if (projects.isPending || (project && !access.isFetchedAfterMount && !access.isError)) {
    return <div role="status">{t('common.loading')}</div>;
  }
  if (projects.isError || access.isError) {
    return <Notice tone="warning" extra={<Button onClick={() => {
      if (projects.isError) void projects.refetch();
      else void access.refetch();
    }}>{t('members.retry')}</Button>}>{t(projects.isError ? 'members.projectsFailed' : 'activity.identityReadFailed')}</Notice>;
  }
  if (!selected || !project) {
    if (requested !== undefined) return <ObservationForbidden />;
    return <Notice>{t(items.length ? 'members.chooseProject' : 'members.noProjects')}</Notice>;
  }
  const result = access.data?.result;
  if (result?.identity?.[permission] !== true) return <ObservationForbidden />;
  return children(project, projectLabel(selected, items.indexOf(selected) + 1), result);
}
