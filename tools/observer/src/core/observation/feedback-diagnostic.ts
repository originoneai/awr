/**
 * Pure six-dimension classifier for missing or unconfirmed task feedback.
 *
 * Separates six independent failure/absence planes:
 * 1. clientCapability  — whether the connected host/client supports progress reporting
 * 2. reported          — whether the session/client has reported progress
 * 3. serverReceived    — whether the authoritative server holds a progress record
 * 4. callerVisibility  — whether the current caller has disclosure permission
 * 5. versionRead       — whether the read is authoritative, stale, conflicting, or unread
 * 6. uiRendered        — whether the UI rendered the received progress without throwing
 *
 * Maps deterministically to four plain-language user states so the interface never
 * conflates a missing report with a permission restriction, stale read, or display defect.
 */

export type ClientProgressCapability = 'supported' | 'unsupported' | 'unknown';
export type CallerVisibility = 'visible' | 'permission_restricted' | 'unknown';
export type VersionReadState = 'authoritative' | 'stale' | 'conflict' | 'unread';

export type FeedbackUserState =
  | 'no_new_report'
  | 'cannot_confirm_progress'
  | 'permission_restricted'
  | 'display_defect';

export interface FeedbackDiagnosticDimensions {
  clientCapability: ClientProgressCapability;
  reported: boolean;
  serverReceived: boolean;
  callerVisibility: CallerVisibility;
  versionRead: VersionReadState;
  uiRendered: boolean;
}

export interface FeedbackDiagnosticInput {
  observation?: Record<string, unknown> | null;
  revisionConflict?: boolean;
  stale?: boolean;
  readFailed?: boolean;
  offlineOrDelayed?: boolean;
  permissionRestricted?: boolean;
  renderFailed?: boolean;
  /** Optional explicit override for testing or pre-derived signals. */
  reported?: boolean;
  /** Optional explicit override for active session detection. */
  sessionActive?: boolean;
  lastTrustedAtUnixMs?: number | null;
}

export interface FeedbackDiagnosticResult {
  state: FeedbackUserState;
  dimensions: FeedbackDiagnosticDimensions;
  canRetry: boolean;
  lastTrustedAtUnixMs: number | null;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function finiteTimestamp(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : null;
}

function isSessionActive(observation: Record<string, unknown> | null, override?: boolean): boolean {
  if (typeof override === 'boolean') return override;
  if (!observation) return false;
  const missing = asRecord(observation.missing);
  if (missing?.progress === 'no_session') return false;
  const session = asRecord(observation.session);
  if (session) {
    const state = typeof session.state === 'string' ? session.state.trim().toLowerCase() : '';
    if (state) return state === 'active';
    return true;
  }
  // Backend feedback::observe only emits `not_reported_by_client` when an active/selected session exists.
  if (missing?.progress === 'not_reported_by_client') return true;
  return false;
}

export function extractFeedbackDimensions(input: FeedbackDiagnosticInput): {
  dimensions: FeedbackDiagnosticDimensions;
  sessionActive: boolean;
  lastTrustedAtUnixMs: number | null;
} {
  const observation = asRecord(input.observation);
  const client = asRecord(observation?.client);
  const capabilities = asRecord(client?.capabilities);
  const missing = asRecord(observation?.missing);
  const progress = asRecord(observation?.progress);

  const rawCapability = typeof capabilities?.progress === 'string'
    ? capabilities.progress.trim().toLowerCase()
    : null;
  const missingProgress = typeof missing?.progress === 'string'
    ? missing.progress.trim().toLowerCase()
    : null;

  let clientCapability: ClientProgressCapability = 'unknown';
  if (rawCapability === 'supported' || missingProgress === 'not_reported_by_client') {
    clientCapability = 'supported';
  } else if (rawCapability === 'unsupported' || missingProgress === 'client_collection_unsupported') {
    clientCapability = 'unsupported';
  }

  const progressReportedAt = finiteTimestamp(progress?.reported_at_unix_ms);
  const serverReceived = Boolean(
    progress && (progressReportedAt !== null || Object.keys(progress).length > 0),
  );

  const reported = typeof input.reported === 'boolean' ? input.reported : serverReceived;

  const isRestricted = input.permissionRestricted === true
    || missingProgress === 'permission_restricted'
    || observation?.visibility === 'permission_restricted'
    || observation?.disclosure === 'permission_restricted';
  const callerVisibility: CallerVisibility = isRestricted
    ? 'permission_restricted'
    : observation !== null
      ? 'visible'
      : 'unknown';

  let versionRead: VersionReadState = 'authoritative';
  if (input.revisionConflict === true) {
    versionRead = 'conflict';
  } else if (input.readFailed === true || input.offlineOrDelayed === true || observation === null) {
    versionRead = 'unread';
  } else if (input.stale === true) {
    versionRead = 'stale';
  }

  const uiRendered = input.renderFailed !== true;
  const sessionActive = isSessionActive(observation, input.sessionActive);

  const derivedTrustedAt = finiteTimestamp(input.lastTrustedAtUnixMs)
    ?? finiteTimestamp(observation?.observed_at_unix_ms)
    ?? progressReportedAt;

  return {
    dimensions: {
      clientCapability,
      reported,
      serverReceived,
      callerVisibility,
      versionRead,
      uiRendered,
    },
    sessionActive,
    lastTrustedAtUnixMs: derivedTrustedAt,
  };
}

/**
 * Deterministically classify feedback absence / degradation across all six dimensions
 * into the four user-facing states.
 */
export function classifyFeedbackState(input: FeedbackDiagnosticInput): FeedbackDiagnosticResult {
  const { dimensions, sessionActive, lastTrustedAtUnixMs } = extractFeedbackDimensions(input);

  // 1. Permission restriction always takes precedence: never leak or imply hidden data.
  if (dimensions.callerVisibility === 'permission_restricted') {
    return {
      state: 'permission_restricted',
      dimensions,
      canRetry: false,
      lastTrustedAtUnixMs: null,
    };
  }

  // 2. Display defect: server confirmed progress exists, yet UI failed to render it.
  if (!dimensions.uiRendered && dimensions.serverReceived) {
    return {
      state: 'display_defect',
      dimensions,
      canRetry: true,
      lastTrustedAtUnixMs,
    };
  }

  // 3. Render failed without confirmed server progress, or version/freshness/connectivity/capability
  // cannot confirm progress cleanly -> cannot_confirm_progress with retry trigger.
  if (
    !dimensions.uiRendered
    || dimensions.versionRead !== 'authoritative'
    || dimensions.callerVisibility !== 'visible'
    || dimensions.clientCapability !== 'supported'
    || (!dimensions.serverReceived && !sessionActive)
    || (dimensions.reported && !dimensions.serverReceived)
  ) {
    return {
      state: 'cannot_confirm_progress',
      dimensions,
      canRetry: true,
      lastTrustedAtUnixMs,
    };
  }

  // 4. Client supports reporting, session is active, read is authoritative, caller can view,
  // and server simply has not received a report yet.
  return {
    state: 'no_new_report',
    dimensions,
    canRetry: false,
    lastTrustedAtUnixMs,
  };
}

/** Map each user-facing feedback state to its synchronized i18n message key. */
export const FEEDBACK_STATE_I18N_KEY: Record<FeedbackUserState, string> = {
  no_new_report: 'plan.detail.feedback.noNewReport',
  cannot_confirm_progress: 'plan.detail.feedback.cannotConfirmProgress',
  permission_restricted: 'plan.detail.feedback.permissionRestricted',
  display_defect: 'plan.detail.feedback.displayDefect',
};
