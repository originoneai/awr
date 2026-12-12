import { useQuery } from '@tanstack/react-query';
import { Spin } from 'antd';
import { useTranslation } from 'react-i18next';
import { EmptyState, Notice, PageHeader } from '../components/display';
import { CreateProjectModal } from '../components/projects/CreateProjectModal';
import { ObservationForbidden } from '../components/states';
import { FreshnessBadge } from '../components/FreshnessBadge';
import { DepartmentWorkbench } from '../components/workbench/DepartmentWorkbench';
import {
  buildDepartmentWorkbenchModel,
  portfolioClockOffsetUnixMs,
  portfolioReadMomentUnixMs,
} from '../components/workbench/department-model';
import { WorkbenchFrame, type WorkbenchFrameState } from '../components/workbench/WorkbenchFrame';
import { useTodayReads } from '../components/workbench/today-queries';
import { isAuthError } from '../lib/api';
import { referenceNowUnixMs, useDisplayTimeZone } from '../lib/display-clock';
import { usePerspective } from '../lib/perspective/PerspectiveProvider';
import { projectLabel } from '../lib/project-label';
import { portfolioQueryOptions, projectsQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import type { TeamFreshness } from '../lib/types';

const FAILED_FRESHNESS: TeamFreshness = {
  report_received: { status: 'not_measured' },
  authoritative: { status: 'failed' },
  page_read: { status: 'failed' },
};

function StatePage({ children, testId, freshness, heading, summary, actions, showFreshness = true }: {
  children: React.ReactNode;
  testId: string;
  freshness?: TeamFreshness;
  heading?: string;
  summary?: React.ReactNode;
  actions?: React.ReactNode;
  showFreshness?: boolean;
}) {
  const { t } = useTranslation();
  return (
    <div className="obs-workbench" data-testid={testId}>
      <PageHeader
        title={heading ?? t('workbench.home.headingMe')}
        summary={summary}
        actions={actions}
      />
      {showFreshness ? <FreshnessBadge freshness={freshness} /> : null}
      {children}
    </div>
  );
}

/** Read-only panorama home: scope + composed model + one shared derivation, never page-owned facts. */
export function WorkbenchPage() {
  const { t, i18n } = useTranslation();
  const { projectKey } = useScope();
  const { selected } = usePerspective();
  const { revoked } = useRevocation();
  // Display clock (AWR-PPO-079): the deployment's pinned zone, and the model read's own
  // derivation clock walked forward with real time; the browser clock is only the
  // fallback while no model has answered.
  const displayTimeZone = useDisplayTimeZone();
  const isDepartment = selected === 'dept';
  const isMe = selected === 'me';

  const projects = useQuery({ ...projectsQueryOptions(revoked), enabled: !revoked && isMe });
  const allowed = projects.data?.projects;
  const visible = !isMe || revoked || projects.isError || !Array.isArray(allowed) ? []
    : allowed.filter((project) => projectKey === null || project.key === projectKey);
  const { reads, navigation } = useTodayReads(visible, revoked);
  const portfolioQuery = useQuery(portfolioQueryOptions(revoked, isDepartment));

  if (isDepartment) {
    const deptHeading = t('workbench.department.heading');
    if (revoked || isAuthError(portfolioQuery.error)) {
      return <ObservationForbidden />;
    }
    if (portfolioQuery.isPending) {
      return (
        <StatePage testId="workbench-loading" heading={deptHeading}>
          <Spin aria-label={t('workbench.department.loading')} />
        </StatePage>
      );
    }
    const portfolio = portfolioQuery.data;
    if (portfolioQuery.isError || !portfolio) {
      return (
        <StatePage testId="workbench-failed" heading={deptHeading} freshness={FAILED_FRESHNESS}>
          <Notice tone="warning" title={t('workbench.department.failedTitle')}>
            {t('workbench.department.failedDescription')}
          </Notice>
        </StatePage>
      );
    }
    const referenceUnixMs = referenceNowUnixMs(portfolioClockOffsetUnixMs(portfolio));
    const deptModel = buildDepartmentWorkbenchModel(portfolio, i18n.language, {
      readAtUnixMs: portfolioReadMomentUnixMs(portfolio),
      referenceUnixMs,
      timeZone: displayTimeZone,
    });
    const state: WorkbenchFrameState = portfolio.ordering === 'incomparable'
      || portfolio.freshness.authoritative.status === 'not_measured'
      ? 'unknown'
      : deptModel.coverage.totalProjects === 0 && deptModel.projects.length === 0
        ? 'empty'
        : !deptModel.coverage.complete ? 'partial' : 'data';
    return (
      <DepartmentWorkbench
        model={deptModel}
        freshness={portfolio.freshness}
        referenceUnixMs={referenceUnixMs}
        state={state}
      />
    );
  }

  if (revoked || isAuthError(projects.error) || reads.some((read) => isAuthError(read.error))
    || navigation.some((read) => isAuthError(read.error))) return <ObservationForbidden />;
  if (!isMe) {
    return (
      <StatePage testId="workbench-not-open" showFreshness={false}>
        <EmptyState title={t('workbench.home.notOpenTitle')} description={t('workbench.home.notOpenDescription')} />
      </StatePage>
    );
  }

  const confirmed = reads.flatMap(({ data, isError }, index) => {
    if (isError || !data?.ok) return [];
    const next = navigation[index];
    return [{
      name: projectLabel(visible[index], index + 1),
      read: data,
      suggestions: next.isError ? undefined : next.data,
    }];
  });
  const loading = projects.isPending || reads.some((read) => read.isPending);
  if (loading && !confirmed.length) {
    return (
      <StatePage testId="workbench-loading" showFreshness={false}>
        <div className="obs-today-loading" role="status"><Spin />{t('workbench.today.loading')}</div>
      </StatePage>
    );
  }
  const denied = reads.some(({ data }) => data?.ok === false && data.error.code === 'Forbidden');
  const unknown = reads.some(({ data }) => data?.ok === false && data.error.code === 'OrderingIncomparable');
  const failed = reads.filter(({ data, isError }) => isError || (data?.ok === false
    && !['Forbidden', 'OrderingIncomparable'].includes(data.error.code)));
  const failures = [...failed, ...navigation.filter((next) => next.isError)];
  const retry = () => {
    if (projects.isError || !Array.isArray(allowed)) void projects.refetch();
    else failures.forEach((read) => { void read.refetch(); });
  };
  if (projects.isError || !Array.isArray(allowed) || (failed.length > 0 && failed.length === reads.length)) {
    return (
      <StatePage testId="workbench-failed" showFreshness={false}>
        <Notice tone="warning" extra={<button type="button" className="obs-workbench-action" onClick={retry}>
          {t('workbench.today.retry')}
        </button>}>{t('workbench.today.failed')}</Notice>
      </StatePage>
    );
  }
  if ((projectKey !== null && !visible.length) || (denied && !confirmed.length)) return <ObservationForbidden />;
  if (!allowed.length) {
    return (
      <StatePage testId="workbench-no-projects" showFreshness={false}
        actions={projects.data?.can_create_project === true ? <CreateProjectModal /> : undefined}>
        <EmptyState title={t('workbench.today.noProjects')} description={t('workbench.today.join')} />
      </StatePage>
    );
  }
  return (
    <WorkbenchFrame projects={confirmed} loading={loading || navigation.some((next) => next.isLoading)}
      failed={failed.length > 0} denied={denied} unknown={unknown}
      scoped={projectKey !== null && allowed.length > 1} retry={failures.length > 0 ? retry : undefined} />
  );
}
