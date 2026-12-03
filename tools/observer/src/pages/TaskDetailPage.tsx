import { useQuery } from '@tanstack/react-query';
import { Button, Spin } from 'antd';
import { ArrowLeft } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { Link, useNavigate, useParams, useSearchParams } from 'react-router';
import { Notice } from '../components/display';
import { InboxHumanActions } from '../components/InboxHumanActions';
import { ObservationForbidden } from '../components/states';
import { WorkDetailPanel } from '../components/WorkDetailPanel';
import { isAuthError } from '../lib/api';
import { overviewQueryOptions, projectsQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import type { TeamWork } from '../lib/types';

export function TaskDetailPage() {
  const { t, i18n } = useTranslation();
  const navigate = useNavigate();
  const { task } = useParams();
  const [searchParams] = useSearchParams();
  const { projectKey } = useScope();
  const { revoked } = useRevocation();
  const projects = useQuery(projectsQueryOptions(revoked));
  const onlyProject = projects.data?.projects.length === 1 ? projects.data.projects[0].key : null;
  const project = projectKey || searchParams.get('scope') || onlyProject || '';
  const reviewRoundId = searchParams.get('round');

  const overview = useQuery({
    ...overviewQueryOptions(project, revoked),
    enabled: Boolean(project) && !revoked,
  });

  if (revoked || isAuthError(projects.error) || isAuthError(overview.error)) {
    return <ObservationForbidden />;
  }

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

  const backHref = project ? `/projects/${encodeURIComponent(project)}?tab=plan` : '/projects';

  return (
    <div className="task-detail-page" data-testid="page-task-detail" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
        <Button
          type="text"
          icon={<ArrowLeft size={14} />}
          style={{ paddingInline: 4 }}
          onClick={() => {
            if (window.history.length > 1) navigate(-1);
            else navigate(backHref);
          }}
        >
          {i18n.language.startsWith('zh') ? '返回' : 'Back'}
        </Button>
        <Link to={backHref}>
          <Button type="link" size="small">{t('project.tabs.plan')}</Button>
        </Link>
      </div>
      {!project || (overview.isPending && !matchedWork) ? (
        <div style={{ padding: 32, textAlign: 'center' }}><Spin /></div>
      ) : overview.isError && !fallbackWork ? (
        <Notice tone="warning">{t('workPlan.partialDescription')}</Notice>
      ) : (
        <>
          <WorkDetailPanel project={project} work={fallbackWork} reviewRoundId={reviewRoundId} />
          {fallbackWork && project ? (
            <InboxHumanActions
              entry={{
                key: fallbackWork.key,
                kind: 'decision',
                projectKey: project,
                taskId: fallbackWork.key,
              }}
            />
          ) : null}
        </>
      )}
    </div>
  );
}
