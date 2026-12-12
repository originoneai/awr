import { useQuery } from '@tanstack/react-query';
import { Button, Tabs, Typography } from 'antd';
import { useMemo } from 'react';
import { useTranslation } from 'react-i18next';
import { Navigate, useLocation, useNavigate, useParams, useSearchParams } from 'react-router';
import { DisplayIcon } from '../components/display/DisplayIcon';
import { HealthTag, StatusLamp } from '../components/display/StatusTag';
import { ArrowLeftIcon } from '../components/icons/prototype-icons';
import {
  mergePeriodUpdatesModel,
  type ProjectListEntry,
  type ProjectListModel,
} from '../components/projects/project-list-model';
import { deriveProjectOverview } from '../components/projects/project-overview-model';
import { projectGoalsQueryOptions } from '../components/projects/work-plan-model';
import { Notice } from '../components/display/Notice';
import { workLabel } from '../core/observation';
import { useProjectNavigation } from '../lib/project-navigation';
import { taskPath } from '../lib/task-path';
import { ObservationForbidden } from '../components/states';
import { isAuthError } from '../lib/api';
import { readClockOffsetUnixMs, referenceNowUnixMs, useDisplayTimeZone } from '../lib/display-clock';
import { projectLabel } from '../lib/project-label';
import {
  overviewModelQueryOptions,
  overviewQueryOptions,
  periodUpdatesQueryOptions,
  projectsQueryOptions,
} from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { PERSON_ROUTE_BASE } from './MembersPage';
import { ProjectAcceptance } from './ProjectAcceptance';
import { ProjectDependencies } from './ProjectDependencies';
import { ProjectKnowledge } from './ProjectKnowledge';
import { ProjectOverview } from './ProjectOverview';
import { WorkPlanPage } from './WorkPlanPage';
import './ProjectShell.css';

const TAB_KEYS = ['overview', 'acceptance', 'knowledge'] as const;
type ProjectTab = (typeof TAB_KEYS)[number];

function asTab(value: string | null): ProjectTab {
  return (TAB_KEYS as readonly string[]).includes(value ?? '') ? (value as ProjectTab) : 'overview';
}

/** Plan and dependency links open inside progress, including links shared before the change. */
export function ProjectShell() {
  const { project = '' } = useParams();
  const [params] = useSearchParams();
  const location = useLocation();
  const work = params.get('tab') === 'plan' ? params.get('work') : null;
  if (work) {
    const round = params.get('round') || params.get('review_round_id');
    const target = taskPath(project, work) + (round ? `&round=${encodeURIComponent(round)}` : '');
    return <Navigate replace to={target} state={location.state} />;
  }
  return <ProjectViews project={project} />;
}

function ProjectViews({ project }: { project: string }) {
  const { t, i18n } = useTranslation();
  const navigate = useNavigate();
  const [searchParams, setSearchParams] = useSearchParams();
  const location = useLocation();
  const { open } = useProjectNavigation(project);
  const { revoked } = useRevocation();
  const displayTimeZone = useDisplayTimeZone();

  const projects = useQuery(projectsQueryOptions(revoked));
  const overview = useQuery(overviewQueryOptions(project, revoked));
  const modelQuery = useQuery(overviewModelQueryOptions(project || null, revoked));

  const projectEntries = projects.data?.projects as ProjectListEntry[] | undefined;
  const metaIndex = projectEntries ? projectEntries.findIndex((item) => item.key === project) : -1;
  const meta = metaIndex >= 0 && projectEntries ? projectEntries[metaIndex] : undefined;
  const view = searchParams.get('tab');
  const activeTab = asTab(view);
  const drilldown = view === 'plan' || view === 'deps';
  const goals = useQuery(projectGoalsQueryOptions(project, revoked));
  const goalPage = goals.isSuccess ? goals.data.result?.data : undefined;
  const namedGoals = (goalPage?.items ?? []).filter((item) => item.kind !== 'orphan_work' && item.goal_id && item.title);
  const singleGoal = namedGoals.length === 1 && !goalPage?.next_cursor && !goalPage?.truncated ? namedGoals[0] : null;
  const listState = location.state?.projectList;
  const fromList = listState?.first === true && !location.search;
  const listSearch = typeof listState?.search === 'string' ? listState.search : '';
  const tabState = { projectList: { ...listState, first: false } };
  function showView(key: ProjectTab) {
    const next = new URLSearchParams();
    next.set('tab', key);
    if (searchParams.get('scope') === project) next.set('scope', project);
    setSearchParams(next, { state: tabState });
  }

  const rawModelData = modelQuery.data?.project === project && modelQuery.data.input && modelQuery.data.input.options
    ? (modelQuery.data as ProjectListModel)
    : undefined;
  const periodUpdatesBase = periodUpdatesQueryOptions(project || null, null, revoked);
  const periodUpdatesQuery = useQuery({
    ...periodUpdatesBase,
    enabled: periodUpdatesBase.enabled && rawModelData !== undefined && rawModelData.periodUpdates === undefined,
  });
  const modelData = useMemo(
    () => mergePeriodUpdatesModel(rawModelData, periodUpdatesQuery.data),
    [rawModelData, periodUpdatesQuery.data],
  );
  const referenceUnixMs = referenceNowUnixMs(readClockOffsetUnixMs(modelData));
  const headerFacts = useMemo(() => deriveProjectOverview({
    projectKey: project,
    projectEntry: meta,
    overview: overview.data,
    model: modelData,
    timeZone: displayTimeZone,
    referenceUnixMs,
  }), [project, meta, overview.data, modelData, displayTimeZone, referenceUnixMs]);

  if (
    revoked
    || isAuthError(projects.error)
    || isAuthError(overview.error)
    || isAuthError(modelQuery.error)
    || isAuthError(periodUpdatesQuery.error)
    || (projects.isSuccess && !meta)
  ) {
    return <ObservationForbidden />;
  }

  if (projects.isError && !meta) {
    return <Notice tone="warning" extra={<Button onClick={() => void projects.refetch()}>{t('projects.retry')}</Button>}>
      {t('projects.readFailed')}
    </Notice>;
  }

  const title = meta
    ? projectLabel(meta, metaIndex + 1)
    : projects.isPending
      ? t('common.loading')
      : t('shell.unnamedProject', { number: 1 });

  const leadName = headerFacts.lead.name;
  const leadHref = leadName
    ? `/${PERSON_ROUTE_BASE}/${encodeURIComponent(headerFacts.lead.id ?? leadName)}?scope=${encodeURIComponent(project)}`
    : null;
  const goalLabel = singleGoal && singleGoal.goal_id !== singleGoal.title
    ? workLabel(singleGoal.title, { language: i18n.language, recordedTitle: true, fallback: t('projectViews.goalUnknown') }).text
    : null;
  const statusTag = headerFacts.health !== 'unknown' && headerFacts.health !== 'none'
    ? <HealthTag status={headerFacts.health} />
    : <span className="obs-tag" data-testid="project-status-unknown"><StatusLamp lamp="none" />
        {t('projectViews.riskUnassessed')}
      </span>;

  return (
    <div className="project-shell" data-testid="page-project">
      <button
        type="button"
        className="project-back"
        data-testid="project-back"
        onClick={() => fromList ? navigate(-1) : navigate({ pathname: '/projects', search: listSearch }, { state: { projectSearch: listState?.projectSearch } })}
      >
        <DisplayIcon icon={ArrowLeftIcon} />
        {t('project.backToAll')}
      </button>

      <header className="project-hero" data-testid="project-header">
        <div className="project-hero-main">
          <Typography.Title level={1} className="project-title" data-testid="project-title">
            {title}
          </Typography.Title>
          <div className="project-meta" data-testid="project-meta">
            {activeTab !== 'overview' || drilldown ? statusTag : null}
            {singleGoal && goalLabel ? (
              <button type="button" className="project-lead-link" data-testid="project-goal-link"
                onClick={() => open(`/goals/${encodeURIComponent(singleGoal.goal_id)}?scope=${encodeURIComponent(project)}`)}>
                {t('projectViews.goal')} · {goalLabel}
              </button>
            ) : (
              <span data-testid="project-goal-summary">{goals.isPending ? t('common.loading')
                : goals.isError || !goalPage || goalPage.truncated || goalPage.next_cursor ? t('projectViews.goalUnknown')
                  : namedGoals.length ? t('projectViews.goalCount', { count: namedGoals.length }) : t('projectViews.goalMissing')}</span>
            )}
            <span>{t('projectViews.dueUnknown')}</span>
            {leadName ? (
              <>
                <span>{t('project.leadLabel')}</span>
                <button
                  type="button"
                  className="project-lead-link"
                  data-testid="project-lead-link"
                  onClick={() => { if (leadHref) open(leadHref); }}
                >
                  <span className="project-avatar" aria-hidden="true">{leadName.slice(0, 1)}</span>
                  {leadName}
                </button>
              </>
            ) : (
              <span data-testid="project-lead-unknown">{t('project.leadUnknown')}</span>
            )}
            {headerFacts.groupName ? <span data-testid="project-facts-meta">{headerFacts.groupName}</span> : null}
          </div>
        </div>
      </header>

      <Tabs
        className="project-tabs"
        activeKey={activeTab}
        animated={false}
        destroyOnHidden
        onChange={(key) => showView(asTab(key))}
        onTabClick={(key) => {
          if (key === 'overview' && drilldown) showView('overview');
        }}
        items={TAB_KEYS.map((key) => ({
          key,
          label: t(`projectViews.${key}`),
          children: key === 'knowledge'
            ? <ProjectKnowledge project={project} key={project} />
            : key === 'acceptance'
              ? <ProjectAcceptance project={project} key={project} />
              : drilldown ? (
                <>
                  <button type="button" className="project-back project-return" onClick={() => showView('overview')}>
                    <DisplayIcon icon={ArrowLeftIcon} />
                    {t('projectViews.summary')}
                  </button>
                  {view === 'plan' ? <WorkPlanPage key={project} project={project} /> : <ProjectDependencies key={project} project={project} />}
                </>
              ) : <ProjectOverview key={project} project={project} />,
        }))}
      />
    </div>
  );
}
