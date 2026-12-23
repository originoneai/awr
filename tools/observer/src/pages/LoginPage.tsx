import { useMutation, useQueryClient } from '@tanstack/react-query';
import { Alert, App } from 'antd';
import { useEffect, useRef, useState, type FormEvent, type KeyboardEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { useNavigate, useSearchParams } from 'react-router';
import { useCraftTheme } from '../components/CraftThemeProvider';
import { MoonIcon, SunIcon } from '../components/icons/prototype-icons';
import { ApiError, apiGet, apiPost } from '../lib/api';
import { safeReturnTo, useAuthSession } from '../lib/auth-session';
import { useRevocation } from '../lib/revocation';
import type { TeamAuthProvider, TeamAuthProvidersResponse } from '../lib/types';
import './LoginPage.css';

function GitHubBrandMark() {
  return (
    <svg
      className="login-sso-icon"
      viewBox="0 0 24 24"
      width="18"
      height="18"
      fill="currentColor"
      aria-hidden="true"
    >
      <path d="M12 2C6.48 2 2 6.58 2 12.23c0 4.52 2.87 8.35 6.84 9.7.5.1.68-.22.68-.49 0-.24-.01-.88-.01-1.73-2.78.62-3.37-1.37-3.37-1.37-.45-1.18-1.11-1.5-1.11-1.5-.91-.64.07-.63.07-.63 1 .07 1.53 1.05 1.53 1.05.9 1.57 2.35 1.12 2.92.86.09-.67.35-1.12.64-1.38-2.22-.26-4.56-1.14-4.56-5.06 0-1.12.39-2.03 1.03-2.75-.1-.26-.45-1.3.1-2.71 0 0 .84-.28 2.75 1.05A9.38 9.38 0 0 1 12 6.84c.85 0 1.71.12 2.51.35 1.91-1.33 2.75-1.05 2.75-1.05.55 1.41.2 2.45.1 2.71.64.72 1.03 1.63 1.03 2.75 0 3.93-2.34 4.8-4.57 5.05.36.32.68.94.68 1.9 0 1.37-.01 2.48-.01 2.82 0 .27.18.6.69.49A10.22 10.22 0 0 0 22 12.23C22 6.58 17.52 2 12 2Z" />
    </svg>
  );
}

/**
 * Dedicated standalone sign-in page rendered outside AppShell so unauthenticated
 * visitors never see an empty navigation chrome or repeated forbidden panels.
 */
export function LoginPage() {
  const { t, i18n } = useTranslation();
  const { message } = App.useApp();
  const { mode, toggle } = useCraftTheme();
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const queryClient = useQueryClient();
  const { resume } = useRevocation();
  const { markAuthenticated } = useAuthSession();

  const [bearer, setBearer] = useState('');
  const [showPassphrase, setShowPassphrase] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [providers, setProviders] = useState<TeamAuthProvider[]>([]);
  const inputRef = useRef<HTMLInputElement | null>(null);

  const returnTarget = safeReturnTo(searchParams.get('return_to'));

  useEffect(() => {
    let active = true;
    apiGet<TeamAuthProvidersResponse>('/api/team/auth/providers')
      .then((res) => {
        if (!active) return;
        const next = Array.isArray(res?.providers) ? res.providers : [];
        setProviders(next);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, []);

  const ssoErrorCode = searchParams.get('sso_error');
  const ssoErrorMessage =
    ssoErrorCode === 'unmapped_account'
      ? t('account.ssoErrorUnmapped')
      : ssoErrorCode === 'provider_denied'
        ? t('account.ssoErrorDenied')
        : ssoErrorCode
          ? t('account.ssoErrorExpired')
          : null;

  const login = useMutation({
    mutationFn: (value: string) => apiPost('/api/team/login', { bearer: value }),
    onSuccess: async () => {
      setBearer('');
      setFormError(null);
      markAuthenticated();
      resume();
      await queryClient.invalidateQueries();
      message.success(t('login.success'));
      navigate(returnTarget, { replace: true });
    },
    onError: (err: unknown) => {
      if (err instanceof ApiError && (err.code === 'Unsupported' || err.code === 'InactiveCandidate')) {
        setFormError(t('login.projectNotReady'));
      } else if (
        err instanceof ApiError
        && (err.code === 'NetworkError' || err.code === 'ServiceUnavailable' || err.code === 'Busy')
      ) {
        setFormError(t('login.serviceUnavailable'));
      } else {
        setFormError(t('login.invalidPassphrase'));
      }
      inputRef.current?.focus();
    },
  });

  function submitPassphrase() {
    const trimmed = bearer.trim();
    if (!trimmed) {
      setFormError(t('login.emptyPassphrase'));
      inputRef.current?.focus();
      return;
    }
    if (login.isPending) return;
    setFormError(null);
    login.mutate(trimmed);
  }

  function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    submitPassphrase();
  }

  function handleKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    if (event.key === 'Enter' && event.nativeEvent.isComposing) {
      event.preventDefault();
    }
  }

  const isChinese = i18n.language.startsWith('zh');
  const nextLanguage = isChinese ? 'en-US' : 'zh-CN';
  const themeLabel = mode === 'dark' ? t('shell.switchToLight') : t('shell.switchToDark');

  return (
    <div className="login-page" data-testid="page-login">
      <header className="login-topbar">
        <div className="login-topbar-actions">
          <button
            type="button"
            className="login-utility-btn"
            data-testid="login-language-toggle"
            onClick={() => void i18n.changeLanguage(nextLanguage)}
          >
            {isChinese ? 'EN' : '中文'}
          </button>
          <button
            type="button"
            className="login-utility-btn"
            data-testid="login-theme-toggle"
            aria-label={themeLabel}
            onClick={toggle}
          >
            {mode === 'dark' ? (
              <SunIcon size={16} strokeWidth={1.5} aria-hidden />
            ) : (
              <MoonIcon size={16} strokeWidth={1.5} aria-hidden />
            )}
            <span>{themeLabel}</span>
          </button>
        </div>
      </header>

      <main className="login-stage">
        <section className="login-card" aria-labelledby="login-heading">
          <div className="login-brand">
            <img
              className="login-brand-mark login-brand-mark-color"
              src="/awr-logo-color-72.png"
              srcSet="/awr-logo-color-72.png 1x, /awr-logo-color-144.png 2x, /awr-logo-color-288.png 4x"
              width={36}
              height={36}
              alt=""
              aria-hidden
            />
            <img
              className="login-brand-mark login-brand-mark-white"
              src="/awr-logo-white-72.png"
              srcSet="/awr-logo-white-72.png 1x, /awr-logo-white-144.png 2x, /awr-logo-white-288.png 4x"
              width={36}
              height={36}
              alt=""
              aria-hidden
            />
            <span className="login-brand-wordmark">AWR</span>
          </div>

          <h1 id="login-heading" className="login-title">
            {t('login.title')}
          </h1>
          <p className="login-subtitle">{t(returnTarget === '/workbench' ? 'login.subtitle' : 'login.passphraseHelp')}</p>

          {ssoErrorMessage ? (
            <Alert
              type="error"
              showIcon
              title={ssoErrorMessage}
              className="login-alert"
              data-testid="login-sso-error"
            />
          ) : null}

          {providers.length > 0 ? (
            <>
              <div className="login-sso-list" data-testid="login-sso-providers">
                {providers.map((provider) => {
                  const separator = provider.start_path.includes('?') ? '&' : '?';
                  const href = `${provider.start_path}${separator}return_to=${encodeURIComponent(returnTarget)}`;
                  return (
                    <a
                      key={provider.id}
                      href={href}
                      className={`login-sso-btn ${provider.kind === 'github' ? 'login-sso-btn-github' : ''}`}
                      data-testid={`login-sso-provider-${provider.id}`}
                    >
                      {provider.kind === 'github' ? <GitHubBrandMark /> : null}
                      <span>{t('account.ssoLoginWith', { provider: provider.display_name })}</span>
                    </a>
                  );
                })}
              </div>
              <div className="login-divider" role="separator">
                <span>{t('account.ssoOrPassphrase')}</span>
              </div>
            </>
          ) : null}

          <form
            className="login-form"
            method="post"
            action="/api/team/login"
            onSubmit={handleSubmit}
            noValidate
          >
            <div className="login-field">
              <label htmlFor="login-passphrase" className="login-label">
                {t('account.loginBearer')}
              </label>
              <div className={`login-input-wrap ${formError ? 'login-input-wrap-error' : ''}`}>
                <input
                  ref={inputRef}
                  id="login-passphrase"
                  name="passphrase"
                  type={showPassphrase ? 'text' : 'password'}
                  className="login-input"
                  value={bearer}
                  onChange={(event) => {
                    setBearer(event.target.value);
                    if (formError) setFormError(null);
                  }}
                  onKeyDown={handleKeyDown}
                  placeholder={t('login.passphrasePlaceholder')}
                  autoComplete="current-password"
                  autoCapitalize="none"
                  spellCheck={false}
                  enterKeyHint="done"
                  required
                  aria-invalid={formError ? 'true' : undefined}
                  aria-describedby={formError ? 'login-passphrase-error login-passphrase-help' : 'login-passphrase-help'}
                />
                <button
                  type="button"
                  className="login-toggle-visibility"
                  aria-pressed={showPassphrase}
                  aria-label={showPassphrase ? t('login.hidePassphrase') : t('login.showPassphrase')}
                  onClick={() => setShowPassphrase((prev) => !prev)}
                >
                  {showPassphrase ? t('login.hideLabel') : t('login.showLabel')}
                </button>
              </div>
              {formError ? (
                <p id="login-passphrase-error" className="login-error-text" role="alert" data-testid="login-form-error">
                  {formError}
                </p>
              ) : null}
              <p id="login-passphrase-help" className="login-help-text">
                {t('accessFocus.passphraseHelp')}
              </p>
            </div>

            <button
              type="submit"
              className="login-submit-btn"
              disabled={login.isPending}
              data-testid="login-submit-button"
            >
              {login.isPending ? t('login.submitting') : t('account.loginSubmit')}
            </button>
          </form>
        </section>
      </main>
    </div>
  );
}
