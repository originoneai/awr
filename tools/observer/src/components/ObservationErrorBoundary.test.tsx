import { act, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe } from 'jest-axe';
import { useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import i18n from '../i18n';
import { findHumanLanguageViolations } from '../lib/human-language-guard';
import { ObservationErrorBoundary } from './ObservationErrorBoundary';

const TRUSTED_AT = 1_795_089_600_000;

function BrokenObservationPanel({ shouldThrow }: { shouldThrow: boolean }) {
  if (shouldThrow) {
    throw new Error('Synthetic TypeError in progress_json_ulid_01ARZ3NDEKTSV4RRFFQ69G5FAV');
  }
  return <div data-testid="recovered-observation">Progress restored cleanly</div>;
}

function RecoveryHarness({ onRetry }: { onRetry: () => void }) {
  const [shouldThrow, setShouldThrow] = useState(true);
  return (
    <ObservationErrorBoundary
      serverReceived
      lastTrustedAtUnixMs={TRUSTED_AT}
      diagnosticContext={{ projectKey: 'P-001', workId: '01ARZ3NDEKTSV4RRFFQ69G5FAV' }}
      onRetry={() => {
        setShouldThrow(false);
        onRetry();
      }}
    >
      <BrokenObservationPanel shouldThrow={shouldThrow} />
    </ObservationErrorBoundary>
  );
}

afterEach(async () => {
  vi.restoreAllMocks();
  await act(async () => { await i18n.changeLanguage('zh-CN'); });
});

describe('ObservationErrorBoundary (render-failure fault injection & recovery)', () => {
  it.each(['zh-CN', 'en-US'] as const)(
    'catches render defects with server-confirmed progress in %s, logs diagnostics to console.error only, never leaks internals into DOM, and recovers on Retry',
    async (language) => {
      await act(async () => { await i18n.changeLanguage(language); });
      const consoleErrorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
      const onRetry = vi.fn();

      const { container } = render(<RecoveryHarness onRetry={onRetry} />);

      const alert = screen.getByTestId('observation-display-defect');
      expect(alert.getAttribute('role')).toBe('alert');
      expect(alert.getAttribute('data-diagnostic-state')).toBe('display_defect');
      expect(alert.textContent).toContain(
        language === 'zh-CN' ? '最新进展展示异常' : 'Display issue while showing latest progress',
      );
      expect(screen.getByTestId('feedback-last-trusted-at')).toBeTruthy();

      // Raw stack traces, internal ULIDs, and error messages must never appear in DOM.
      expect(container.textContent).not.toContain('progress_json');
      expect(container.textContent).not.toContain('01ARZ3NDEKTSV4RRFFQ69G5FAV');
      expect(container.textContent).not.toContain('TypeError');
      expect(findHumanLanguageViolations(container)).toEqual([]);

      // Structured diagnostic must be recorded in console.error.
      const loggedDiagnostic = consoleErrorSpy.mock.calls.some(
        (call) => call[0] === '[observation-display-defect]'
          && typeof call[1] === 'object'
          && call[1] !== null
          && (call[1] as Record<string, unknown>).state === 'display_defect'
          && (call[1] as Record<string, unknown>).serverReceived === true,
      );
      expect(loggedDiagnostic).toBe(true);

      // Accessible recovery notice with zero axe violations.
      const a11y = await axe(container);
      expect(a11y.violations).toEqual([]);

      // Clicking Retry triggers recovery callback and re-renders children cleanly.
      const user = userEvent.setup();
      await user.click(screen.getByTestId('feedback-retry-button'));
      expect(onRetry).toHaveBeenCalledTimes(1);
      expect(await screen.findByTestId('recovered-observation')).toBeTruthy();
    },
  );

  it('maps render failure without server-confirmed progress to cannot_confirm_progress', () => {
    vi.spyOn(console, 'error').mockImplementation(() => {});
    render(
      <ObservationErrorBoundary serverReceived={false} lastTrustedAtUnixMs={TRUSTED_AT}>
        <BrokenObservationPanel shouldThrow />
      </ObservationErrorBoundary>,
    );
    const alert = screen.getByTestId('observation-display-defect');
    expect(alert.getAttribute('data-diagnostic-state')).toBe('cannot_confirm_progress');
    expect(alert.textContent).toContain('暂时无法确认进展');
  });
});
