import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, App, Button, Card, Col, Input, Row, Space, Typography } from 'antd';
import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link, useNavigate, useSearchParams } from 'react-router';
import { AccountConnections } from '../components/AccountConnections';
import { selectedConnectionProject } from '../components/ConnectionProject';
import { PageHeader } from '../components/display';
import { ObservationForbidden } from '../components/states';
import { readsAsName } from '../core/observation/owner';
import { humanText } from '../i18n/human-language';
import { apiGet, apiPost } from '../lib/api';
import { useAuthSession } from '../lib/auth-session';
import { connectionLinks } from '../lib/connection-links';
import { formatUnixMs } from '../lib/format';
import { capabilitiesQueryOptions, projectsQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import { useScope } from '../lib/scope';
import type { TeamAuthProvider, TeamAuthProvidersResponse, TeamProjectsResponse } from '../lib/types';
import './AccountPage.css';

function ActionError() {
  const { t } = useTranslation();
  return <Typography.Text>{t('account.failed')}</Typography.Text>;
}

function RevokeAllMineButton() {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const navigate = useNavigate();
  const { revoke } = useRevocation();
  const authSession = useAuthSession();
  const mutation = useMutation({
    mutationFn: () => apiPost('/api/team/session/revoke', { all_mine: true }),
    onSuccess: () => {
      revoke();
      message.success(t('account.done'));
      if (authSession.mode === 'live') {
        authSession.markUnauthenticated();
        navigate('/login', { replace: true });
      }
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

function BrowserSession({ project, session }: {
  project: string;
  session: TeamProjectsResponse['session'];
}) {
  const { t, i18n } = useTranslation();
  // Observe only the selected project's identity already read by the shell.
  const permissions = useQuery({ ...capabilitiesQueryOptions(project), enabled: false });
  const identity = project && permissions.isSuccess && !permissions.isFetching
    ? permissions.data.result?.identity : null;
  const name = identity?.person_id && typeof identity.person_display_name === 'string'
    && readsAsName(identity.person_display_name) ? identity.person_display_name : null;
  const times = [
    [t('account.sessionCreated'), session?.created_at_ms],
    [t('account.sessionExpires'), session?.expires_at_ms],
    [t('account.sessionLastSeen'), session?.last_seen_ms],
  ] as const;

  return (
    <section className="obs-focus" data-tone={name ? 'personal' : 'normal'} data-testid="account-session-card">
      {name && <div className="obs-focus-label">{t('accessFocus.browser')}</div>}
      <h2 className="obs-focus-title">{name ?? t('account.sessionTitle')}</h2>
      <dl className="account-session-times">
        {times.map(([label, time]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd>{time == null ? t('common.notProvided') : formatUnixMs(time, i18n.language)}</dd>
          </div>
        ))}
      </dl>
    </section>
  );
}

/** Account and connection entries stay separate from business observation pages. */
export function AccountPage() {
  const { t, i18n } = useTranslation();
  const { message } = App.useApp();
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const queryClient = useQueryClient();
  const { projectKey } = useScope();
  const { revoked, revoke, resume } = useRevocation();
  const projects = useQuery(projectsQueryOptions(revoked));
  const selected = projects.isSuccess && Array.isArray(projects.data.projects)
    ? selectedConnectionProject(projects.data.projects, searchParams) : null;
  // A legacy project link alone does not activate the shell's project on a multi-project account.
  const shellProject = projectKey || projects.data?.projects?.length === 1 ? selected?.key : undefined;
  const loading = !revoked && projects.isPending;
  const browserAccess = projects.data?.browser_access !== false;
  const authSession = useAuthSession();
  const [bearer, setBearer] = useState('');
  const [providers, setProviders] = useState<TeamAuthProvider[]>([]);

  // Public SSO providers are needed before sign-in and after sign-out, so keep
  // them outside the observation QueryClient that revocation clears.
  useEffect(() => {
    if (loading || !browserAccess) return;
    let active = true;
    apiGet<TeamAuthProvidersResponse>('/api/team/auth/providers')
      .then((res) => {
        if (!active) return;
        const next = Array.isArray(res?.providers) ? res.providers : [];
        if (next.length > 0) setProviders(next);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, [loading, browserAccess]);

  const ssoErrorCode = searchParams.get('sso_error');
  const ssoErrorMessage =
    ssoErrorCode === 'unmapped_account'
      ? t('account.ssoErrorUnmapped')
      : ssoErrorCode === 'provider_denied'
        ? t('account.ssoErrorDenied')
        : ssoErrorCode
          ? t('account.ssoErrorExpired')
          : null;

  function showError() {
    message.error({ content: <ActionError /> });
  }

  const login = useMutation({
    mutationFn: () => apiPost('/api/team/login', { bearer: bearer.trim() }),
    onSettled: () => setBearer(''),
    onSuccess: async () => {
      revoke();
      authSession.markAuthenticated();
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
      if (authSession.mode === 'live') {
        authSession.markUnauthenticated();
        navigate('/login', { replace: true });
      }
    },
    onError: showError,
  });

  const { connect: connectHref, returnTo } = connectionLinks(projectKey, searchParams.get('returnTo'));
  const workbenchHref = returnTo ?? (projectKey
    ? `/workbench?scope=${encodeURIComponent(projectKey)}`
    : '/workbench');

  return (
    <div className="account-page" data-testid="page-account">
      <PageHeader
        title={t('account.title')}
        actions={!revoked ? (
          <div className="account-header-actions">
            <Link to={workbenchHref} className="account-resume-link">
              {t(returnTo ? 'agentConnect.returnTo' : 'account.resumeEntry')}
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

      {loading ? <div role="status">{t('common.loading')}</div> : !browserAccess
        ? <Alert type="info" showIcon title={t('agentConnect.boundAccount')} /> : <>
      <Card className="account-access-card">
        {revoked ? <ObservationForbidden /> : (
          <BrowserSession project={shellProject ?? ''} session={projects.isSuccess ? projects.data.session : undefined} />
        )}
        <Row gutter={[16, 16]}>
          {!revoked && <Col xs={24} lg={14}>
            <div className="account-signout-block" data-testid="account-revoke-all-mine">
              <h3 className="account-block-label">{t('accessFocus.signOut')}</h3>
              <Typography.Text type="secondary">{humanText('revokeLocal', i18n.language)}</Typography.Text>
              <div className="account-signout-actions">
                <Button loading={logout.isPending} onClick={() => logout.mutate()}>
                  {t('account.logoutSubmit')}
                </Button>
                <RevokeAllMineButton />
              </div>
              <Typography.Text type="secondary" className="account-admin-note">
                {t('account.adminNote')}
              </Typography.Text>
            </div>
          </Col>}
          <Col xs={24} lg={10}>
            <div className="account-login-block" data-standalone={revoked || undefined}>
              <h3 className="account-block-label">
                {t(revoked ? 'account.login' : 'accessFocus.switchAccount')}
              </h3>
              {ssoErrorMessage ? (
                <Alert
                  type="error"
                  showIcon
                  title={ssoErrorMessage}
                  data-testid="account-sso-error"
                />
              ) : null}
              {providers.length > 0 ? (
                <>
                  <div className="account-sso-providers" data-testid="account-sso-providers">
                    {providers.map((provider) => {
                      const separator = provider.start_path.includes('?') ? '&' : '?';
                      const href = `${provider.start_path}${separator}return_to=${encodeURIComponent(returnTo ? connectHref : workbenchHref)}`;
                      return (
                        <Button
                          key={provider.id}
                          block
                          size="large"
                          href={href}
                          className="account-sso-button"
                          data-testid={`account-sso-provider-${provider.id}`}
                        >
                          {t('account.ssoLoginWith', { provider: provider.display_name })}
                        </Button>
                      );
                    })}
                  </div>
                  <div className="account-login-divider" role="separator">
                    <span>{t('account.ssoOrPassphrase')}</span>
                  </div>
                </>
              ) : null}
              <Typography.Paragraph type="secondary" className="account-login-hint">
                {t('account.loginHint')}
              </Typography.Paragraph>
              <Space.Compact className="account-login-input">
                <Input.Password
                  autoComplete="off"
                  spellCheck={false}
                  disabled={login.isPending}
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
                  disabled={!bearer.trim()}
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
      </>}
    </div>
  );
}
