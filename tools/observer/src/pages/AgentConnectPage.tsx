import { useQuery } from '@tanstack/react-query';
import { Alert, Button, Card, Col, Descriptions, Row, Typography } from 'antd';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useSearchParams } from 'react-router';
import { connectionExpired, useProjectConnections } from '../components/AccountConnections';
import { ConnectionProject } from '../components/ConnectionProject';
import { PageHeader } from '../components/display';
import { ObservationValue } from '../components/ObservationValue';
import { ObservationForbidden } from '../components/states';
import { actionWords } from '../core/observation';
import { readsAsName } from '../core/observation/owner';
import { humanText } from '../i18n/human-language';
import { connectionAddress, connectionLinks } from '../lib/connection-links';
import { overviewQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import type { TeamIdentity } from '../lib/types';
import './AgentConnectPage.css';

function projectPermissions(identity: TeamIdentity, language: string) {
  const actions = new Set<string>(Array.isArray(identity.project_actions) ? identity.project_actions : []);
  // Older versions confirm only two project permissions. A role ceiling cannot fill in the rest.
  const confirmed = {
    'access.manage_project': identity.can_manage_members,
    'audit.read_project': identity.can_read_project_audit,
  };
  for (const [name, flag] of Object.entries(confirmed)) {
    if (flag === true) actions.add(name);
    if (flag === false) actions.delete(name);
  }
  const { shown, other } = actionWords([...actions], { language });
  if (other) shown.push(humanText('actionsOther', language).replace('{{count}}', String(other)));
  return shown;
}

function ProjectGuide({ project, label, browserAccess }: { project: string; label: string; browserAccess: boolean }) {
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const [params] = useSearchParams();
  const { account, returnTo } = connectionLinks(project, params.get('returnTo'));
  const overview = useQuery(overviewQueryOptions(project, revoked));
  const connections = useProjectConnections(browserAccess ? project : '');
  const [copied, setCopied] = useState<string | null>(null);
  const identity = overview.data?.identity;
  if (overview.isPending) return <div role="status">{t('common.loading')}</div>;
  if (overview.isError || overview.data?.project !== project || !identity?.actor_id || !identity.client_id) {
    return <Alert type="warning" showIcon title={t('agentConnect.cannotVerify')}
      action={<Button onClick={() => void overview.refetch()}>{t('members.retry')}</Button>}
      description={<Link to={account}>{t('account.title')}</Link>} />;
  }

  const address = connectionAddress(overview.data.mcp_url, project);
  const member = identity.person_id && typeof identity.person_display_name === 'string'
    && readsAsName(identity.person_display_name) ? identity.person_display_name : null;
  const allowed = projectPermissions(identity, i18n.language);
  const duties = Array.isArray(identity.business_roles)
    ? [...new Set(identity.business_roles.filter((role) => role !== identity.role))] : [];
  const page = connections.isSuccess ? connections.data.data : undefined;
  const hasGrant = page?.items.some((item) => item.kind === 'agent' && item.state === 'active' && !connectionExpired(item));
  const accessMessage = !browserAccess ? 'agentConnect.unverified'
    : connections.isPending ? 'common.loading'
    : hasGrant ? 'agentConnect.hasGrant'
      : !page || page.next_cursor !== null ? 'agentConnect.unverified'
        : 'agentConnect.noGrant';

  const setup = <div className="agent-connect-instructions">
    {address ? <>
      <Typography.Text>{t('agentConnect.start')}</Typography.Text>
      <div className="agent-connect-address-row">
        <Typography.Text code className="agent-connect-address" data-agent-connection-address>
          {address}
        </Typography.Text>
        <Button onClick={async () => {
          try {
            await navigator.clipboard.writeText(address);
            setCopied(address);
          } catch {
            setCopied('');
          }
        }}>{copied === address ? t('account.copied') : t('account.copy')}</Button>
      </div>
      {copied === '' && <Typography.Text role="alert">{t('agentConnect.copyFailed')}</Typography.Text>}
      <Typography.Text data-testid="credential-row">{t('agentConnect.credentialRow')}</Typography.Text>
    </> : <Alert type="info" showIcon title={t('agentConnect.unavailable')} />}
    <Typography.Text type="secondary">{t('agentConnect.recovery')}</Typography.Text>
  </div>;

  return <Card className="agent-connect-guide" data-testid="connect-capabilities">
    <section className="obs-focus" data-tone={accessMessage === 'agentConnect.unverified' || !member
      ? 'attention' : connections.isPending ? 'normal' : 'personal'}>
      <div className="obs-focus-label">{t('agentConnect.instructions')}</div>
      <h2 className="obs-focus-title">{member && <>{member} · </>}<span>{label}</span></h2>
      {!member && <p className="obs-focus-copy">{t('agentConnect.unknownMember')}</p>}
      <p className="obs-focus-note" role="status">{t(accessMessage)}</p>
      {returnTo && <Link to={returnTo} className="agent-connect-account-link">{t('agentConnect.returnTo')}</Link>}
    </section>
    <Row gutter={[16, 16]}>
      <Col xs={24} lg={14}>
        <div className="agent-connect-instructions" data-testid="connect-instructions">
          {hasGrant ? <details><summary>{t('agentConnect.another')}</summary>{setup}</details> : setup}
          <div className="agent-connect-footer">
            <Typography.Text type="secondary" data-testid="connect-revocation-note">
              {t(browserAccess ? 'agentConnect.revocationNote' : 'agentConnect.boundAccount')}
            </Typography.Text>
            {browserAccess && <Link to={account} className="agent-connect-account-link">{t('account.title')}</Link>}
          </div>
        </div>
      </Col>
      <Col xs={24} lg={10}>
        <div className="agent-connect-permissions">
          <Descriptions size="small" column={1} items={[
            { key: 'role', label: t('account.role'), children: <ObservationValue value={identity.role} field="role" /> },
            ...(duties.length ? [{
              key: 'roles', label: t('agentConnect.businessRoles'),
              children: <ObservationValue value={duties} field="business_roles" />,
            }] : []),
            { key: 'allowed', label: t('agentConnect.allowedActions'), children: <span data-testid="connect-allowed">
              {allowed.join(t('common.listSeparator')) || t('agentConnect.noActions')}
            </span> },
          ]} />
          <Typography.Text type="secondary">{t('agentConnect.separate')}</Typography.Text>
        </div>
      </Col>
    </Row>
  </Card>;
}

export function AgentConnectPage() {
  const { t } = useTranslation();
  const { revoked } = useRevocation();
  if (revoked) return <ObservationForbidden />;
  return <div className="agent-connect-page" data-testid="page-agent-connect">
    <PageHeader title={t('nav.agentConnect')} />
    <ConnectionProject>{(project, label, browserAccess) =>
      <ProjectGuide key={project} project={project} label={label} browserAccess={browserAccess} />}</ConnectionProject>
  </div>;
}
