import { useQuery } from '@tanstack/react-query';
import { Button, Spin } from 'antd';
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

function IconArrowLeft({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <line x1="19" y1="12" x2="5" y2="12" />
      <polyline points="12 19 5 12 12 5" />
    </svg>
  );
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
          icon={<IconArrowLeft size={14} />}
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
      {projects.isPending || (Boolean(project) && overview.isPending && !matchedWork) ? (
        <div style={{ padding: 32, textAlign: 'center' }}><Spin /></div>
      ) : !project || (overview.isError && !fallbackWork) ? (
        <Notice tone="warning">{t('workPlan.partialDescription')}</Notice>
      ) : (
        <>
          <WorkDetailPanel project={project} work={fallbackWork} reviewRoundId={reviewRoundId} />
          {fallbackWork && project ? (
            <InboxHumanActions
              entry={{
                key: fallbackWork.key,
                kind: 'decision',
                actionKind: reviewRoundId ? 'review' : 'decision',
                projectKey: project,
                taskId: fallbackWork.key,
                sourceId: reviewRoundId ?? null,
              }}
            />
          ) : null}
        </>
      )}
    </div>
  );
}
