import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, App, Button, Card, Col, Descriptions, Input, Row, Space, Typography } from 'antd';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useNavigate } from 'react-router';
import { AccountConnections } from '../components/AccountConnections';
import { PageHeader } from '../components/display';
import { ObservationForbidden } from '../components/states';
import { humanText } from '../i18n/human-language';
import { apiPost } from '../lib/api';
import { formatUnixMs } from '../lib/format';
import { projectsQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import './AccountPage.css';

function ActionError() {
  const { t } = useTranslation();
  return <Typography.Text>{t('account.failed')}</Typography.Text>;
}

function RevokeAllMineButton() {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const { revoke } = useRevocation();
  const mutation = useMutation({
    mutationFn: () => apiPost('/api/team/session/revoke', { all_mine: true }),
    onSuccess: () => {
      revoke();
      message.success(t('account.done'));
    },
    onError: () => {
      message.error({ content: <ActionError /> });
    },
  });
  return (
    <Button danger loading={mutation.isPending} onClick={() => mutation.mutate()}>
      {t('account.revokeAllMine')}
    </Button>
  );
}

/** Read-only sign-in observation and sign-out actions (AWR-OBS-008). */
function AccountSessionColumn({ onLogout, loggingOut }: { onLogout: () => void; loggingOut: boolean }) {
  const { t, i18n } = useTranslation();
  const { revoked } = useRevocation();
  const projects = useQuery(projectsQueryOptions(revoked));
  const session = projects.data?.session;

  if (revoked) {
    // A revoked session clears observation details while keeping the sign-in
    // form beside it available for signing in again (AWR-OBS-008).
    return <ObservationForbidden />;
  }

  return (
    <div className="account-session-column">
      <div className="account-session-block" data-testid="account-session-card">
        <Typography.Text strong className="account-block-label">
          {t('account.sessionTitle')}
        </Typography.Text>
        <Descriptions
          size="small"
          column={1}
          items={[
            {
              key: 'created',
              label: t('account.sessionCreated'),
              children: session?.created_at_ms != null
                ? formatUnixMs(session.created_at_ms, i18n.language)
                : t('common.notProvided'),
            },
            {
              key: 'expires',
              label: t('account.sessionExpires'),
              children: session?.expires_at_ms != null
                ? formatUnixMs(session.expires_at_ms, i18n.language)
                : t('common.notProvided'),
            },
            {
              key: 'lastSeen',
              label: t('account.sessionLastSeen'),
              children: session?.last_seen_ms != null
                ? formatUnixMs(session.last_seen_ms, i18n.language)
                : t('common.notProvided'),
            },
          ]}
        />
      </div>

      <div className="account-signout-block" data-testid="account-revoke-all-mine">
        <div className="account-signout-actions">
          <Button loading={loggingOut} onClick={onLogout}>
            {t('account.logoutSubmit')}
          </Button>
          <RevokeAllMineButton />
        </div>
        <Alert type="info" showIcon title={humanText('revokeLocal', i18n.language)} />
        <Typography.Text type="secondary" className="account-admin-note">
          {t('account.adminNote')}
        </Typography.Text>
      </div>
    </div>
  );
}

/** Account and connection entries stay separate from business observation pages. */
export function AccountPage() {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { projectKey } = useScope();
  const { revoked, revoke, resume } = useRevocation();
  const [bearer, setBearer] = useState('');

  function showError() {
    message.error({ content: <ActionError /> });
  }

  const login = useMutation({
    mutationFn: () => apiPost('/api/team/login', { bearer }),
    onSuccess: async () => {
      setBearer('');
      revoke();
      resume();
      await queryClient.invalidateQueries();
      message.success(t('account.done'));
    },
    onError: showError,
  });
  const logout = useMutation({
    mutationFn: () => apiPost('/api/team/logout', {}),
    onSuccess: () => {
      revoke();
      message.success(t('account.done'));
    },
    onError: showError,
  });

  const connectHref = projectKey
    ? `/agent-connect?scope=${encodeURIComponent(projectKey)}`
    : '/agent-connect';
  const workbenchHref = projectKey
    ? `/workbench?scope=${encodeURIComponent(projectKey)}`
    : '/workbench';

  return (
    <div className="account-page" data-testid="page-account">
      <PageHeader
        title={t('account.title')}
        actions={!revoked ? (
          <div className="account-header-actions">
            <Link to={workbenchHref} className="account-resume-link">
              {t('account.resumeEntry')}
            </Link>
            <Button
              type="primary"
              href={connectHref}
              onClick={(event) => {
                if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
                event.preventDefault();
                navigate(connectHref);
              }}
            >
              {t('account.connectSubmit')}
            </Button>
          </div>
        ) : undefined}
      />

      <Card title={t('account.accessSectionTitle')} className="account-access-card">
        <Row gutter={[16, 16]}>
          <Col xs={24} lg={14}>
            <AccountSessionColumn onLogout={() => logout.mutate()} loggingOut={logout.isPending} />
          </Col>
          <Col xs={24} lg={10}>
            <div className="account-login-block">
              <Typography.Text strong className="account-block-label">
                {t('account.login')}
              </Typography.Text>
              <Typography.Paragraph type="secondary" className="account-login-hint">
                {t('account.loginHint')}
              </Typography.Paragraph>
              <Space.Compact className="account-login-input">
                <Input.Password
                  placeholder={t('account.loginBearer')}
                  value={bearer}
                  onChange={(e) => setBearer(e.target.value)}
                  onPressEnter={() => {
                    if (bearer.trim() && !login.isPending) login.mutate();
                  }}
                  aria-label={t('account.loginBearer')}
                />
                <Button
                  type="primary"
                  loading={login.isPending}
                  onClick={() => login.mutate()}
                >
                  {t('account.loginSubmit')}
                </Button>
              </Space.Compact>
            </div>
          </Col>
        </Row>
      </Card>

      <AccountConnections />
    </div>
  );
}
