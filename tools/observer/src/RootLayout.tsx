import { App as AntdApp, Button, ConfigProvider, Result } from 'antd';
import enUS from 'antd/locale/en_US';
import zhCN from 'antd/locale/zh_CN';
import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Navigate, Outlet, ScrollRestoration, useLocation, useSearchParams } from 'react-router';
import { AppShell } from './components/AppShell';
import { CraftThemeProvider } from './components/CraftThemeProvider';
import { AuthSessionProvider, buildLoginPath, safeReturnTo, useAuthSession } from './lib/auth-session';
import { RevocationProvider, useRevocation } from './lib/revocation';
import { ScopeProvider } from './lib/scope';

function RootShellGate() {
  const location = useLocation();
  const [searchParams] = useSearchParams();
  const { revoked } = useRevocation();
  const auth = useAuthSession();
  const { t } = useTranslation();

  if (auth.status === 'checking') {
    return <div className="auth-checking-canvas" role="status" data-testid="auth-checking">{t('login.checking')}</div>;
  }
  if (auth.status === 'unavailable') {
    return <Result status="warning" title={t('login.unavailable')}
      subTitle={t('login.retryHint')} extra={<Button type="primary" onClick={auth.retry}>{t('login.retry')}</Button>} />;
  }

  if (location.pathname === '/login') {
    if (auth.status === 'authenticated' && !revoked) {
      return <Navigate to={safeReturnTo(searchParams.get('return_to'))} replace />;
    }
    return (
      <>
        <Outlet />
        <ScrollRestoration />
      </>
    );
  }

  if (auth.status === 'unauthenticated') {
    return <Navigate to={buildLoginPath(location.pathname, location.search)} replace />;
  }

  return (
    <>
      <AppShell>
        <Outlet />
      </AppShell>
      <ScrollRestoration />
    </>
  );
}

export function antdLocale(language: string) {
  return language === 'zh-CN' ? zhCN : enUS;
}

export function RootLayout() {
  const { i18n } = useTranslation();
  const [locale, setLocale] = useState(() => antdLocale(i18n.language));

  useEffect(() => {
    const onChanged = (language: string) => setLocale(antdLocale(language));
    i18n.on('languageChanged', onChanged);
    return () => {
      i18n.off('languageChanged', onChanged);
    };
  }, [i18n]);

  return (
    <ConfigProvider
      locale={locale}
      csp={{ nonce: typeof window !== 'undefined' ? window.__CSP_NONCE__ : undefined }}
      button={{ autoInsertSpace: false }}
    >
      <CraftThemeProvider>
        <AntdApp>
          <RevocationProvider>
            <AuthSessionProvider>
              <ScopeProvider>
                <RootShellGate />
              </ScopeProvider>
            </AuthSessionProvider>
          </RevocationProvider>
        </AntdApp>
      </CraftThemeProvider>
    </ConfigProvider>
  );
}
