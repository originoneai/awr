import { Button } from 'antd';
import { Component, type ErrorInfo, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Notice } from './display/Notice';

export interface ObservationErrorBoundaryProps {
  children: ReactNode;
  /** True when the server confirmed progress data exists (maps render failure to display_defect). */
  serverReceived?: boolean;
  /** Last confirmed authoritative timestamp (unix ms) shown during recovery. */
  lastTrustedAtUnixMs?: number | null;
  /** Non-visible diagnostic metadata written to console.error ONLY (never rendered into DOM). */
  diagnosticContext?: Record<string, unknown>;
  /** Optional refetch / recovery callback executed when the user clicks Retry. */
  onRetry?: () => void;
  /** Changing this key resets any caught render error (e.g. switching task or project). */
  resetKey?: string | number | null;
}

interface ObservationErrorBoundaryState {
  hasError: boolean;
  retryGeneration: number;
}

function formatTrustedTime(atUnixMs: number, language: string): string {
  return new Intl.DateTimeFormat(language, {
    dateStyle: 'medium',
    timeStyle: 'short',
  }).format(atUnixMs);
}

function ObservationErrorFallback({
  serverReceived,
  lastTrustedAtUnixMs,
  onRetry,
}: {
  serverReceived: boolean;
  lastTrustedAtUnixMs: number | null;
  onRetry: () => void;
}) {
  const { t, i18n } = useTranslation();
  const state = serverReceived ? 'display_defect' : 'cannot_confirm_progress';
  const headlineKey = serverReceived
    ? 'plan.detail.feedback.displayDefect'
    : 'plan.detail.feedback.cannotConfirmProgress';

  return (
    <div
      role="alert"
      data-testid="observation-display-defect"
      data-diagnostic-state={state}
    >
      <Notice
        tone="warning"
        title={t(headlineKey)}
        extra={(
          <Button
            size="small"
            onClick={onRetry}
            data-testid="feedback-retry-button"
          >
            {t('plan.detail.feedback.retry')}
          </Button>
        )}
      >
        {lastTrustedAtUnixMs != null ? (
          <span data-testid="feedback-last-trusted-at">
            {t('plan.detail.feedback.lastTrustedAt', {
              time: formatTrustedTime(lastTrustedAtUnixMs, i18n.language),
            })}
          </span>
        ) : null}
      </Notice>
    </div>
  );
}

/**
 * ErrorBoundary wrapping observation / task progress panels.
 *
 * Catches unexpected UI render defects, logs structured diagnostics strictly
 * to `console.error` (never leaking internal IDs or stack traces into DOM),
 * preserves the last confirmed server timestamp, and offers an accessible
 * Retry trigger.
 */
export class ObservationErrorBoundary extends Component<
  ObservationErrorBoundaryProps,
  ObservationErrorBoundaryState
> {
  override state: ObservationErrorBoundaryState = {
    hasError: false,
    retryGeneration: 0,
  };

  static getDerivedStateFromError(): Partial<ObservationErrorBoundaryState> {
    return { hasError: true };
  }

  override componentDidUpdate(prevProps: ObservationErrorBoundaryProps) {
    if (this.state.hasError && prevProps.resetKey !== this.props.resetKey) {
      this.setState({ hasError: false });
    }
  }

  override componentDidCatch(error: Error, errorInfo: ErrorInfo) {
    const serverReceived = this.props.serverReceived === true;
    // Diagnostics stay in protected console logs only — never rendered into DOM.
    console.error('[observation-display-defect]', {
      state: serverReceived ? 'display_defect' : 'cannot_confirm_progress',
      serverReceived,
      lastTrustedAtUnixMs: this.props.lastTrustedAtUnixMs ?? null,
      context: this.props.diagnosticContext ?? null,
      errorName: error?.name ?? 'Unknown',
      errorMessage: error?.message ?? '',
      componentStack: errorInfo?.componentStack ?? '',
    });
  }

  private handleRetry = () => {
    this.setState((prev) => ({
      hasError: false,
      retryGeneration: prev.retryGeneration + 1,
    }));
    this.props.onRetry?.();
  };

  override render() {
    if (this.state.hasError) {
      return (
        <ObservationErrorFallback
          serverReceived={this.props.serverReceived === true}
          lastTrustedAtUnixMs={this.props.lastTrustedAtUnixMs ?? null}
          onRetry={this.handleRetry}
        />
      );
    }
    return (
      <div key={this.state.retryGeneration} style={{ display: 'contents' }}>
        {this.props.children}
      </div>
    );
  }
}
