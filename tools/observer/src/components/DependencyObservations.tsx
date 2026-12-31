import { useQuery } from '@tanstack/react-query';
import { Alert, Button, Card, Col, Descriptions, Flex, Row, Space, Spin, Tag, Typography } from 'antd';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router';
import { readsAsName, workLabel, type WorkStateSnapshot } from '../core/observation';
import type { OverviewInput } from '../core/overview';
import { isAuthError } from '../lib/api';
import { dependenciesQueryOptions } from '../lib/collaboration';
import { compareAuthoritative } from '../lib/contract';
import { useProjectNavigation } from '../lib/project-navigation';
import { useRevocation } from '../lib/revocation';
import { taskPath } from '../lib/task-path';
import type {
  DependencyObservation, DependencyVersion, PlaneFreshness, TeamOverviewModelResponse, TeamReadResponse, WorkSnapshotData,
} from '../lib/types';
import { RecordedTime } from './RecordedTime';
import { FreshnessBadge } from './FreshnessBadge';
import { ObservationForbidden } from './states';
import './DependencyObservations.css';

export function sameDelivery(left: DependencyVersion | null, right: DependencyVersion | null) {
  if (!left?.receipt_id || !right?.receipt_id || !left.contract_hash || !right.contract_hash) return null;
  return left.receipt_id === right.receipt_id && left.contract_hash === right.contract_hash;
}

interface DependencyProps {
  project: string;
  workId?: string | null;
  snapshot?: TeamReadResponse<WorkSnapshotData>;
  overview?: Pick<TeamOverviewModelResponse, 'project' | 'freshness' | 'input'>;
}

// A usable upstream result says nothing about whether its consumer is still open.
function consumerOpen(
  { project, workId, snapshot, overview }: DependencyProps,
  consumer: string,
  current?: PlaneFreshness,
) {
  const source = (workId ? snapshot : overview)?.freshness?.authoritative;
  if (!consumer || source?.status !== 'measured' || current?.status !== 'measured'
    || source.comparison === 'incomparable' || current.comparison === 'incomparable'
    || compareAuthoritative(current, source) !== 'replace') return false;

  if (workId) {
    const data = snapshot?.result.data;
    if (consumer !== workId || data?.work_id !== consumer
      || (data.observation?.work_id && data.observation.work_id !== consumer)) return false;
    const { runtime, observation }: WorkStateSnapshot = data;
    const observed = observation?.runtime;
    if (runtime === null || observed === null || runtime?.selected_completion_id != null
      || observed?.selected_completion_id != null || (runtime && observed && runtime.state !== observed.state)) return false;
    const state = (runtime ?? observed)?.state;
    return state === 'claimed' || state === 'unclaimed';
  }

  if (overview?.project !== project || overview.input.tasks.coverage !== 'complete') return false;
  const rows = overview.input.tasks.items.filter(task => task.id === consumer);
  const task = rows[0];
  return rows.length === 1 && task.projectId === project
    && (task.runtimeState === 'claimed' || task.runtimeState === 'unclaimed')
    && !task.completionVerified && !task.simulatedCompletion && !task.personalVerified;
}

/** Version relationships are product facts. Exact identities remain in service records. */
export function DependencyDetails({ item, project, open = false }: {
  item: DependencyObservation; project: string; open?: boolean;
}) {
  const { t, i18n } = useTranslation();
  const { detailState } = useProjectNavigation(project);
  function versionLabel(field: 'required_version' | 'available_version' | 'adopted_version' | 'consumed_version') {
    if (!item[field]) {
      if (item.missing[field] === 'permission_restricted') return t('collaboration.restricted');
      if (field === 'adopted_version') return t(item.missing[field] === 'adoption_unavailable' ? 'collaboration.adoptionUnavailable' : 'collaboration.notAdopted');
      if (field === 'consumed_version') return t('collaboration.notConsumed');
      return t('collaboration.unavailable');
    }
    if (field === 'required_version') return t(item.version_policy === 'fixed_delivery' ? 'collaboration.pinnedRequirement' : 'collaboration.currentRequirement');
    if (field === 'available_version') return t('collaboration.acceptedDelivery');
    if (field === 'adopted_version') {
      const matches = sameDelivery(item.adopted_version, item.available_version);
      return t(matches === null ? 'collaboration.adoptedUnavailable'
        : matches ? 'collaboration.matchesAvailable' : 'collaboration.otherDelivery');
    }
    const matches = sameDelivery(item.consumed_version, item.adopted_version);
    return t(matches === null ? 'collaboration.usedUnavailable'
      : matches ? 'collaboration.matchesAdopted' : 'collaboration.otherInput');
  }
  const reasons = {
    permission_restricted: 'restricted', completion_unavailable: 'awaitingDelivery',
    adoption_not_recorded: 'adoptionNeeded', adoption_invalid: 'adoptionCheck', adoption_unavailable: 'adoptionCheck',
    upstream_contract_changed: 'requirementsChanged', execution_inputs_changed: 'inputsChanged',
    dependency_binding_invalidated: 'dependencyChanged', dependency_policy_mismatch: 'agreementCheck',
  } as const;
  const reason = item.reason && Object.hasOwn(reasons, item.reason) ? reasons[item.reason as keyof typeof reasons] : null;
  const next = item.validity === 'valid' ? (open ? 'continueWork' : null)
    : item.reason === 'permission_restricted' ? 'checkAccess'
      : item.reason === 'completion_unavailable' ? 'waitForDelivery'
        : item.reason === 'adoption_not_recorded' ? 'askAdoption' : 'askRecheck';
  const assurance = typeof item.review_assurance === 'object' && item.review_assurance
    ? item.review_assurance.cross_workstream.review_assurance : item.review_assurance;
  const review = assurance === 'team_independent' ? 'teamReview'
    : assurance === 'simulated_member_independent' ? 'collaboratorReview'
      : assurance === 'agent_reviewed_caller_asserted_reconciled' ? 'agentReview' : 'unknownReview';
  const provider = item.provider_title ? workLabel(item.provider_title, { language: i18n.language, recordedTitle: true }).text : t('collaboration.restrictedWork');
  return <Card size="small" title={t('collaboration.dependencyDetail')} data-testid="dependency-detail">
    <Flex vertical gap={16}>
      <Descriptions size="small" column={1} items={[
        { key: 'provider', label: t('collaboration.provider'), children: item.provider_title
          ? <Link state={detailState} to={taskPath(project, item.provider_work_id)}>{provider}</Link> : provider },
        { key: 'consumer', label: t('collaboration.consumer'), children: <Link state={detailState} to={taskPath(project, item.work_id)}>{workLabel(item.work_title, { language: i18n.language, recordedTitle: true }).text}</Link> },
        { key: 'policy', label: t('collaboration.policy'), children: t(item.version_policy === 'fixed_delivery' ? 'collaboration.fixedPolicy' : 'collaboration.currentPolicy') },
        { key: 'review', label: t('collaboration.review'), children: t(`collaboration.${review}`) },
        { key: 'required', label: t('collaboration.required'), children: versionLabel('required_version') },
        { key: 'available', label: t('collaboration.available'), children: versionLabel('available_version') },
        { key: 'adopted', label: t('collaboration.adopted'), children: versionLabel('adopted_version') },
        { key: 'consumed', label: t('collaboration.consumed'), children: versionLabel('consumed_version') },
      ]} />
      <Alert showIcon type={item.validity === 'valid' ? 'success' : 'warning'}
        message={t(item.validity === 'valid' ? 'collaboration.deliveryAvailable' : 'collaboration.needsAttention')}
        description={reason ? t(`collaboration.${reason}`) : undefined} />
      {next ? <div>
        <Typography.Text strong>{t('collaboration.next')}</Typography.Text>
        <Typography.Paragraph style={{ marginBottom: 0 }}>{t(`collaboration.${next}`)}</Typography.Paragraph>
      </div> : null}
    </Flex>
  </Card>;
}

export function DependencyObservations(props: DependencyProps) {
  const { project, workId = null } = props;
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const [cursors, setCursors] = useState<Array<string | null>>([null]);
  const [selected, setSelected] = useState<string | null>(null);
  const query = useQuery(dependenciesQueryOptions(project, workId, cursors.at(-1) ?? null, revoked));
  const data = query.data?.result.data;
  const keyOf = (item: DependencyObservation) => JSON.stringify([item.work_id, item.provider_work_id]);
  const current = selected == null ? data?.items[0] : data?.items.find((item) => keyOf(item) === selected);
  const changePage = (next: Array<string | null>) => {
    setSelected(null);
    setCursors(next);
  };
  const refresh = () => cursors.length > 1 ? setCursors([null]) : void query.refetch();
  if (revoked || isAuthError(query.error)) return <ObservationForbidden />;

  return <Flex vertical gap={16} data-testid="dependency-observations">
    {query.isPending ? <Spin aria-label={t('common.loading')} /> : null}
    {query.error ? <Alert type="warning" showIcon message={t('collaboration.dependenciesFailed')} description={t('collaboration.recover')} /> : null}
    {!query.error && data ? <>
      {data.total > 0 ? <Typography.Text type="secondary">{t('collaboration.visibleDependencies', { count: data.total })}</Typography.Text> : null}
      {selected && !current ? <Typography.Text type="warning">{t('collaboration.selectionChanged')}</Typography.Text> : null}
      {data.total === 0 && !data.next_cursor ? <Typography.Text>{t('collaboration.noDependencies')}</Typography.Text> : <Row gutter={[16, 16]}>
        <Col xs={24} xl={12}>
          <div className="dep-obs-list" role="list">
            {data.items.map((item) => {
              const isSelected = current === item;
              const workTitle = workLabel(item.work_title, { language: i18n.language, recordedTitle: true }).text;
              const providerText = t('collaboration.dependsOn', {
                name: item.provider_title
                  ? workLabel(item.provider_title, { language: i18n.language, recordedTitle: true }).text
                  : t('collaboration.restrictedWork'),
              });
              return (
                <div key={keyOf(item)} role="listitem">
                  <button
                    type="button"
                    className={`dep-obs-card${isSelected ? ' is-selected' : ''}`}
                    aria-pressed={isSelected}
                    aria-label={`${workTitle} · ${providerText}`}
                    onClick={() => setSelected(keyOf(item))}
                  >
                    <div className="dep-obs-card-head">
                      <span className="dep-obs-card-title">{workTitle}</span>
                      <Tag className="dep-obs-card-tag" color={item.validity === 'valid' ? 'success' : 'warning'}>
                        {t(item.validity === 'valid' ? 'collaboration.deliveryAvailable' : 'collaboration.needsAttention')}
                      </Tag>
                    </div>
                    <span className="dep-obs-card-sub">{providerText}</span>
                  </button>
                </div>
              );
            })}
          </div>
        </Col>
        <Col xs={24} xl={12}>
          <div className="dep-obs-detail-sticky">
            {current ? <DependencyDetails item={current} project={project}
              open={consumerOpen(props, current.work_id, query.data?.freshness?.authoritative)} /> : null}
          </div>
        </Col>
      </Row>}
      <Typography.Text type="secondary">{t('collaboration.readAt')} <RecordedTime value={data.as_of.at_unix_ms} /></Typography.Text>
      {query.data?.freshness ? <FreshnessBadge freshness={query.data.freshness} /> : null}
    </> : null}
    <Space wrap>
      {cursors.length > 1 ? <Button onClick={() => changePage(cursors.slice(0, -1))}>{t('plan.observation.previous')}</Button> : null}
      {!query.error && data?.next_cursor ? <Button onClick={() => changePage([...cursors, data.next_cursor])}>{t('plan.observation.next')}</Button> : null}
      {query.isError ? <Button loading={query.isFetching} onClick={refresh}>{t('collaboration.refresh')}</Button> : null}
    </Space>
  </Flex>;
}

/** A work-scoped dependency read covers inputs only. Reverse the already-authorized project edges for consumers. */
export function DownstreamObservations({ project, workId, input }: {
  project: string;
  workId: string;
  input?: Pick<OverviewInput, 'tasks' | 'dependencies' | 'members'>;
}) {
  const { t, i18n } = useTranslation();
  const { detailState } = useProjectNavigation(project);
  const dependencies = input?.dependencies;
  const tasks = new Map(input?.tasks.coverage === 'unread' ? [] : input?.tasks.items
    .filter(task => !task.projectId || task.projectId === project).map(task => [task.id, task]));
  const people = new Map(input?.members.coverage === 'unread' ? [] : input?.members.items.map(person => [person.personId, person.displayName]));
  const consumers = dependencies && dependencies.coverage !== 'unread'
    ? dependencies.items.filter(edge => edge.providerTaskId === workId) : [];
  const partial = dependencies?.coverage !== 'complete' || consumers.some(edge => !edge.consumerTaskId || !tasks.has(edge.consumerTaskId));
  if (!partial && consumers.length === 0) return null;
  return <section className="work-detail-section" data-testid="work-downstream">
    <h2 className="work-detail-section-title">{t('acceptance.downstream')}</h2>
    {partial ? <Typography.Text type="secondary">{t('collaboration.downstreamPartial')}</Typography.Text> : null}
    <ul className="work-detail-list">
      {consumers.map((edge) => {
        const consumer = edge.consumerTaskId ? tasks.get(edge.consumerTaskId) : undefined;
        if (!consumer?.id) return null;
        const owner = consumer.ownerPersonId ? people.get(consumer.ownerPersonId) : null;
        const title = consumer.title && consumer.title !== consumer.id
          ? workLabel(consumer.title, { language: i18n.language, recordedTitle: true }).text : t('acceptance.relatedWork');
        return <li key={consumer.id} className="work-detail-list-item">
          <div className="work-detail-list-row">
            <Link state={detailState} to={taskPath(project, consumer.id)}>{title}</Link>
            <Typography.Text type={edge.satisfied === false ? 'warning' : 'secondary'}>
              {t(edge.satisfied === true ? 'collaboration.deliveryAvailable'
                : edge.satisfied === false ? 'collaboration.needsAttention' : 'collaboration.unavailable')}
            </Typography.Text>
          </div>
          {owner && readsAsName(owner) && owner !== consumer.ownerPersonId ? (
            <Typography.Text type="secondary">{t('acceptance.responsible', { name: owner })}</Typography.Text>
          ) : null}
        </li>;
      })}
    </ul>
  </section>;
}
