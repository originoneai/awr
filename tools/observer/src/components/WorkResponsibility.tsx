import { useQuery } from '@tanstack/react-query';
import { Alert, Button, Descriptions, Flex, List, Space, Spin, Typography } from 'antd';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { deriveOwner, ownerCellText, readsAsName } from '../core/observation';
import { humanText } from '../i18n/human-language';
import { hasObservationValue } from '../core/observation/values';
import { isAuthError } from '../lib/api';
import { handoffsQueryOptions } from '../lib/collaboration';
import { at } from '../lib/json';
import { useRevocation } from '../lib/revocation';
import type { WorkSnapshotData } from '../lib/types';
import { RecordedTime } from './RecordedTime';
import { ObservationForbidden } from './states';

const HANDOFF_STATUS = {
  proposed: 'proposed', inspected: 'inspected', accepted: 'accepted',
  rejected: 'rejected', cancelled: 'cancelled', expired: 'expired',
} as const;

export function WorkResponsibility({ project, workId, snapshot }: { project: string; workId: string; snapshot: WorkSnapshotData }) {
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const [cursors, setCursors] = useState<Array<string | null>>([null]);
  const handoffs = useQuery(handoffsQueryOptions(project, workId, cursors.at(-1) ?? null, revoked));
  const observation = snapshot.observation;
  const responsibility = observation?.responsibility;
  const claim = observation?.claim;
  // A reviewer checkpoint may be hidden from the executor's progress view.
  const missing = at(observation, ['missing', 'progress']);
  const noReport = observation?.progress === null && (missing === 'no_session' || missing === 'not_reported_by_client');
  function name(value: unknown) {
    if (!hasObservationValue(value)) return t('collaboration.nameMissing');
    return typeof value === 'string' && readsAsName(value.trim()) ? value.trim() : humanText('nameUnavailable', i18n.language);
  }
  const reservation = claim === null ? 'unreserved' : claim?.lease_live === true ? 'reserved'
    : claim?.lease_live === false ? 'reservationEnded' : 'unavailable';
  const retainedOwner = deriveOwner({ rowOwner: null, snapshot, readState: 'ready' });
  const owner = retainedOwner.source === 'historical' ? ownerCellText(retainedOwner, { language: i18n.language })
    : !responsibility ? t('collaboration.unavailable') : responsibility.owner === null
    ? t('collaboration.noOwner') : name(responsibility.owner_name);
  const executor = !responsibility ? t('collaboration.unavailable') : responsibility.current_executor === null
    ? t('collaboration.noExecutor') : name(responsibility.executor_person_name);
  const agent = !responsibility ? t('collaboration.unavailable') : responsibility.current_executor === null
    ? t('collaboration.noExecutor') : name(responsibility.executor_agent_name);
  const reportName = observation?.progress
    ? name(at(observation.progress, ['origin', 'actor_name']))
    : t(noReport ? 'collaboration.noReport' : 'collaboration.reportUnavailable');
  const data = handoffs.data?.result.data;
  const refresh = () => cursors.length > 1 ? setCursors([null]) : void handoffs.refetch();
  if (revoked) return <ObservationForbidden />;

  return <Flex vertical gap={16} data-testid="work-responsibility">
    <Descriptions size="small" column={1} items={[
      { key: 'owner', label: t('collaboration.owner'), children: owner },
      { key: 'pending', label: t('collaboration.pending'), children: !responsibility ? t('collaboration.unavailable') : responsibility.pending === null
        ? t('collaboration.noAssignment') : name(responsibility?.pending_name) },
      { key: 'person', label: t('collaboration.executor'), children: executor },
      { key: 'agent', label: t('collaboration.agent'), children: agent },
      { key: 'reservation', label: t('collaboration.reservation'), children: observation && 'claim' in observation
        ? t(`collaboration.${reservation}`) : t('collaboration.unavailable') },
      { key: 'reporter', label: t('collaboration.reporter'), children: reportName },
    ]} />
    <div>
      <Typography.Title level={5}>{t('collaboration.handoffs')}</Typography.Title>
      {handoffs.isPending ? <Spin /> : null}
      {handoffs.error ? isAuthError(handoffs.error) ? <ObservationForbidden />
        : <Alert type="warning" showIcon message={t('collaboration.handoffsFailed')} description={t('collaboration.recover')} /> : null}
      {!handoffs.error && data ? <>
        {data.total === 0 && !data.next_cursor ? <p>{t('collaboration.noHandoffs')}</p> : <List dataSource={data.items}
          rowKey="handoff_id" renderItem={(item) => <List.Item>
            <Flex vertical gap={4}>
              <Typography.Text>{t('collaboration.handoffPeople', { from: name(item.from_display_name), to: name(item.to_display_name) })}</Typography.Text>
              <Typography.Text type="secondary">{t(item.kind === 'responsibility' ? 'collaboration.responsibilityHandoff' : 'collaboration.executionHandoff')}
                {' · '}{t(`collaboration.handoffStatus.${Object.hasOwn(HANDOFF_STATUS, item.effective_status) ? HANDOFF_STATUS[item.effective_status as keyof typeof HANDOFF_STATUS] : 'unknown'}`)}
              </Typography.Text>
              <RecordedTime value={item.updated_at_unix_ms} />
              {item.pending && item.expires_at_unix_ms !== null ? <Typography.Text type="secondary">
                {t('collaboration.expires')} <RecordedTime value={item.expires_at_unix_ms} />
              </Typography.Text> : null}
            </Flex>
          </List.Item>} />}
        <Typography.Text type="secondary">{t('collaboration.readAt')} <RecordedTime value={data.as_of.at_unix_ms} /></Typography.Text>
      </> : null}
    </div>
    <Space wrap>
      {!isAuthError(handoffs.error) && cursors.length > 1 ? <Button size="small" onClick={() => setCursors(cursors.slice(0, -1))}>{t('plan.observation.previous')}</Button> : null}
      {!handoffs.error && data?.next_cursor ? <Button size="small" onClick={() => setCursors([...cursors, data.next_cursor])}>{t('plan.observation.next')}</Button> : null}
      {handoffs.isError && !isAuthError(handoffs.error) ? <Button loading={handoffs.isFetching} onClick={refresh}>{t('collaboration.refresh')}</Button> : null}
    </Space>
  </Flex>;
}
