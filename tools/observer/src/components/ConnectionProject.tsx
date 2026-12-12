import { useQuery } from '@tanstack/react-query';
import { Alert, Button, Card, Flex, Typography } from 'antd';
import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { useSearchParams } from 'react-router';
import { projectLabel } from '../lib/project-label';
import { projectsQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import type { TeamProject } from '../lib/types';
import { useCompactViewport } from '../lib/viewport';

/** A stale link must not select a different project, even when only one remains. */
export function selectedConnectionProject(items: TeamProject[], params: URLSearchParams) {
  const scope = params.getAll('scope');
  const legacy = params.getAll('project');
  const ambiguous = scope.length > 1 || legacy.length > 1
    || (scope.length === 1 && legacy.length === 1 && scope[0] !== legacy[0]);
  const requested = scope[0] ?? legacy[0];
  const matches = requested === undefined ? items : items.filter((item) => item.key === requested);
  return !ambiguous && matches.length === 1 && matches[0].key ? matches[0] : null;
}

export function ConnectionProject({ children }: { children: (key: string, name: string, browserAccess: boolean) => ReactNode }) {
  const { t } = useTranslation();
  const [params, setParams] = useSearchParams();
  const { revoked } = useRevocation();
  const compact = useCompactViewport();
  const projects = useQuery(projectsQueryOptions(revoked));
  if (revoked) return null;
  if (projects.isPending) return <div role="status">{t('common.loading')}</div>;
  const items = projects.data?.projects;
  if (projects.isError || !Array.isArray(items)) {
    return <Alert type="warning" title={t('members.projectsFailed')}
      action={<Button onClick={() => void projects.refetch()}>{t('members.retry')}</Button>} />;
  }
  const selected = selectedConnectionProject(items, params);
  if (selected) {
    const content = children(selected.key, projectLabel(selected, items.indexOf(selected) + 1), projects.data?.browser_access !== false);
    // The compact shell hides its project switcher on account and connection pages.
    return compact && items.length > 1 ? <>
      <Button onClick={() => setParams({})}>{t('agentConnect.switchProject')}</Button>
      {content}
    </> : content;
  }

  return <Card data-testid="connection-project">
    <Flex vertical gap={16}>
      {(params.has('scope') || params.has('project')) && <Alert type="warning" showIcon title={t('agentConnect.lostAccess')} />}
      <Typography.Text>{t(items.length ? 'agentConnect.chooseProject' : 'agentConnect.noProjects')}</Typography.Text>
      {items.map((item, index) => <Button key={item.key} onClick={() => setParams({ scope: item.key })}>
        {projectLabel(item, index + 1)}
      </Button>)}
    </Flex>
  </Card>;
}
