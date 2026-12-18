import { describe, expect, it } from 'vitest';
import {
  classifyFeedbackState,
  extractFeedbackDimensions,
  FEEDBACK_STATE_I18N_KEY,
} from './feedback-diagnostic';

const TRUSTED_AT = 1_795_089_600_000;

describe('classifyFeedbackState (6-dimension feedback-missing classifier)', () => {
  it('returns no_new_report only when client supports reporting, session is active, read is authoritative, and server has no report yet', () => {
    const result = classifyFeedbackState({
      observation: {
        session: { id: 'sess-1', state: 'active' },
        client: { capabilities: { progress: 'supported' } },
        missing: { progress: 'not_reported_by_client' },
        progress: null,
        observed_at_unix_ms: TRUSTED_AT,
      },
      lastTrustedAtUnixMs: TRUSTED_AT,
    });

    expect(result.state).toBe('no_new_report');
    expect(result.canRetry).toBe(false);
    expect(result.dimensions).toEqual({
      clientCapability: 'supported',
      reported: false,
      serverReceived: false,
      callerVisibility: 'visible',
      versionRead: 'authoritative',
      uiRendered: true,
    });
    expect(FEEDBACK_STATE_I18N_KEY[result.state]).toBe('plan.detail.feedback.noNewReport');
  });

  it('fault mode 1 (missing data / unsupported or unknown client capability / no active session) -> cannot_confirm_progress', () => {
    const unsupported = classifyFeedbackState({
      observation: {
        session: { id: 'sess-1', state: 'active' },
        client: { capabilities: { progress: 'unsupported' } },
        missing: { progress: 'client_collection_unsupported' },
        progress: null,
      },
      lastTrustedAtUnixMs: TRUSTED_AT,
    });
    expect(unsupported.state).toBe('cannot_confirm_progress');
    expect(unsupported.dimensions.clientCapability).toBe('unsupported');
    expect(unsupported.canRetry).toBe(true);
    expect(unsupported.lastTrustedAtUnixMs).toBe(TRUSTED_AT);

    const unknownCapability = classifyFeedbackState({
      observation: {
        session: { id: 'sess-1', state: 'active' },
        client: null,
        missing: { progress: 'client_capability_unknown' },
        progress: null,
      },
      lastTrustedAtUnixMs: TRUSTED_AT,
    });
    expect(unknownCapability.state).toBe('cannot_confirm_progress');
    expect(unknownCapability.dimensions.clientCapability).toBe('unknown');

    const noSession = classifyFeedbackState({
      observation: {
        session: null,
        client: { capabilities: { progress: 'supported' } },
        missing: { progress: 'no_session' },
        progress: null,
      },
    });
    expect(noSession.state).toBe('cannot_confirm_progress');

    const unreadObservation = classifyFeedbackState({
      observation: null,
      lastTrustedAtUnixMs: TRUSTED_AT,
    });
    expect(unreadObservation.state).toBe('cannot_confirm_progress');
    expect(unreadObservation.dimensions.versionRead).toBe('unread');
    expect(unreadObservation.dimensions.callerVisibility).toBe('unknown');
    expect(unreadObservation.lastTrustedAtUnixMs).toBe(TRUSTED_AT);
  });

  it('fault mode 2 (delay / stale / offline / version conflict) -> cannot_confirm_progress with last trusted timestamp and retry', () => {
    const baseObservation = {
      session: { id: 'sess-1', state: 'active' },
      client: { capabilities: { progress: 'supported' } },
      missing: { progress: 'not_reported_by_client' },
      progress: null,
    };

    const conflict = classifyFeedbackState({
      observation: baseObservation,
      revisionConflict: true,
      lastTrustedAtUnixMs: TRUSTED_AT,
    });
    expect(conflict.state).toBe('cannot_confirm_progress');
    expect(conflict.dimensions.versionRead).toBe('conflict');
    expect(conflict.canRetry).toBe(true);
    expect(conflict.lastTrustedAtUnixMs).toBe(TRUSTED_AT);

    const stale = classifyFeedbackState({
      observation: baseObservation,
      stale: true,
      lastTrustedAtUnixMs: TRUSTED_AT,
    });
    expect(stale.state).toBe('cannot_confirm_progress');
    expect(stale.dimensions.versionRead).toBe('stale');

    const delayedInTransit = classifyFeedbackState({
      observation: baseObservation,
      reported: true,
      lastTrustedAtUnixMs: TRUSTED_AT,
    });
    expect(delayedInTransit.state).toBe('cannot_confirm_progress');
    expect(delayedInTransit.dimensions.reported).toBe(true);
    expect(delayedInTransit.dimensions.serverReceived).toBe(false);

    const offline = classifyFeedbackState({
      observation: baseObservation,
      offlineOrDelayed: true,
      lastTrustedAtUnixMs: TRUSTED_AT,
    });
    expect(offline.state).toBe('cannot_confirm_progress');
    expect(offline.dimensions.versionRead).toBe('unread');
  });

  it('fault mode 3 (permission restriction / revocation) -> permission_restricted and clears trusted timestamp', () => {
    const restrictedViaMissing = classifyFeedbackState({
      observation: {
        session: { id: 'sess-1', state: 'active' },
        client: { capabilities: { progress: 'supported' } },
        missing: { progress: 'permission_restricted' },
        progress: null,
      },
      lastTrustedAtUnixMs: TRUSTED_AT,
    });
    expect(restrictedViaMissing.state).toBe('permission_restricted');
    expect(restrictedViaMissing.dimensions.callerVisibility).toBe('permission_restricted');
    expect(restrictedViaMissing.canRetry).toBe(false);
    expect(restrictedViaMissing.lastTrustedAtUnixMs).toBeNull();

    // Even if revisionConflict or renderFailed is also set, permission_restricted takes precedence.
    const restrictedOverride = classifyFeedbackState({
      observation: { progress: { phase: 'blocked', reported_at_unix_ms: TRUSTED_AT } },
      permissionRestricted: true,
      revisionConflict: true,
      renderFailed: true,
      lastTrustedAtUnixMs: TRUSTED_AT,
    });
    expect(restrictedOverride.state).toBe('permission_restricted');
    expect(restrictedOverride.lastTrustedAtUnixMs).toBeNull();
  });

  it('fault mode 4 (render failure with server-confirmed progress) -> display_defect with retry and last trusted timestamp', () => {
    const defect = classifyFeedbackState({
      observation: {
        session: { id: 'sess-1', state: 'active' },
        client: { capabilities: { progress: 'supported' } },
        progress: { phase: 'blocked', summary: 'Waiting on review', reported_at_unix_ms: TRUSTED_AT },
      },
      renderFailed: true,
      lastTrustedAtUnixMs: TRUSTED_AT,
    });
    expect(defect.state).toBe('display_defect');
    expect(defect.dimensions.serverReceived).toBe(true);
    expect(defect.dimensions.uiRendered).toBe(false);
    expect(defect.canRetry).toBe(true);
    expect(defect.lastTrustedAtUnixMs).toBe(TRUSTED_AT);
  });

  it('treats render failure without server-received progress as cannot_confirm_progress rather than display_defect', () => {
    const result = classifyFeedbackState({
      observation: {
        session: { id: 'sess-1', state: 'active' },
        client: { capabilities: { progress: 'supported' } },
        progress: null,
      },
      renderFailed: true,
      lastTrustedAtUnixMs: TRUSTED_AT,
    });
    expect(result.state).toBe('cannot_confirm_progress');
    expect(result.dimensions.serverReceived).toBe(false);
    expect(result.dimensions.uiRendered).toBe(false);
    expect(result.canRetry).toBe(true);
  });

  it('extracts supported capability from missing.progress=not_reported_by_client even if client block was omitted', () => {
    const { dimensions, sessionActive } = extractFeedbackDimensions({
      observation: {
        missing: { progress: 'not_reported_by_client' },
        progress: null,
      },
    });
    expect(dimensions.clientCapability).toBe('supported');
    expect(sessionActive).toBe(true);
  });
});
