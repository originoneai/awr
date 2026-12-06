import { useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Button } from 'antd';
import { useTranslation } from 'react-i18next';
import { ApiError, apiPost } from '../lib/api';
import { overviewQueryOptions, queryKeys } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import {
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CircleXIcon,
  CopyIcon,
  TriangleAlertIcon,
  UsersIcon,
} from './icons/prototype-icons';
import './MemberInviteButton.css';

type InviteBusinessRole = 'developer' | 'reviewer' | 'supervisor' | 'observer';
type InviteStep = 'configure' | 'preview' | 'issued';

interface ManageableWorkstream {
  id: string;
  external_key: string;
  title?: string;
  authority_version: string;
  write: boolean;
}

interface AdminAccessGrant {
  workstream_id: string;
  authority_version: string;
  read: boolean;
  write: boolean;
  manage: boolean;
  attest_execution: boolean;
  reconcile_execution: boolean;
}

interface AdminAccessPlan {
  protocol_version: 1;
  subject: {
    id: string;
    kind: 'human';
    display_name: string;
  };
  subject_client_id: string;
  role: 'developer' | 'reviewer' | 'maintainer' | 'reader';
  business_roles: InviteBusinessRole[];
  assignment_grant?: boolean;
  grants: AdminAccessGrant[];
  credential: {
    id: string;
    secret_hash: string;
    expires_at_unix_ms: null;
  };
  independent_review: false;
  remove_membership: false;
  revoke_tenant_credentials: [];
  credential_project_scoped: true;
}

interface AccessInspectResponse {
  ok: true;
  demo?: boolean;
  persisted?: boolean;
  data?: {
    demo?: boolean;
    persisted?: boolean;
    workstreams?: Array<{
      id?: string;
      workstream_id?: string;
      external_key?: string;
      title?: string;
      authority_version?: string | number;
      write?: boolean;
    }>;
    notice?: string;
  };
}

interface WorkstreamsListResponse {
  ok: true;
  result?: {
    items?: Array<{
      id?: string;
      workstream_id?: string;
      external_key?: string;
      title?: string;
      authority_version?: string | number;
    }>;
  };
}

interface AccessPreviewData {
  applied?: boolean;
  demo?: boolean;
  persisted?: boolean;
  state_digest: string;
  plan_digest: string;
  current?: {
    actor?: { display_name?: string; kind?: string; status?: string } | null;
    membership?: { role?: string; business_roles?: string[] } | null;
    grants?: Array<{ workstream_id?: string; read?: boolean; write?: boolean; active?: boolean }>;
  };
  desired?: {
    subject?: { id?: string; display_name?: string; kind?: string };
    subject_client_id?: string;
    role?: string;
    business_roles?: string[];
    grants?: AdminAccessGrant[];
    credential?: { id?: string };
  };
  notice?: string;
}

interface AccessPreviewResponse {
  ok: true;
  demo?: boolean;
  persisted?: boolean;
  data: AccessPreviewData;
}

interface AccessApplyReceipt {
  request_id?: string;
  project_revision?: string;
  subject_actor_id?: string;
  subject_client_id?: string;
  state_basis?: string;
}

interface AccessApplyResponse {
  ok: true;
  demo?: boolean;
  persisted?: boolean;
  data?: {
    replayed?: boolean;
    demo?: boolean;
    persisted?: boolean;
    receipt?: AccessApplyReceipt;
    notice?: string;
  };
}

interface AccessOutcomeResponse {
  ok: true;
  demo?: boolean;
  persisted?: boolean;
  data?: {
    demo?: boolean;
    persisted?: boolean;
    outcome?: 'committed' | 'unknown';
    receipt?: AccessApplyReceipt;
  };
}

const ROLE_ORDER: readonly InviteBusinessRole[] = ['developer', 'reviewer', 'supervisor', 'observer'];

const CONFLICT_CODES = new Set([
  'PreconditionsChanged',
  'RevisionConflict',
  'StateMismatch',
  'IdempotencyConflict',
]);

const UNCERTAIN_CODES = new Set([
  'NetworkError',
  'BadGateway',
  'HttpError',
  'UpstreamError',
  'Busy',
]);

function randomHex(byteCount: number): string {
  const bytes = new Uint8Array(byteCount);
  globalThis.crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

function asciiStem(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 24);
}

function sanitizeIdStem(raw: string): string {
  return asciiStem(raw) || 'member';
}

function deriveActorId(displayName: string, customActorId: string, fallbackSeed: string): string {
  const explicit = customActorId.trim();
  if (explicit) return explicit;
  const stem = asciiStem(displayName);
  return stem || fallbackSeed;
}

function defaultClientIdFor(actorId: string): string {
  return `${sanitizeIdStem(actorId)}-cli`;
}

function isValidIdentifier(value: string): boolean {
  const trimmed = value.trim();
  return trimmed.length > 0 && trimmed.length <= 128 && !/[\x00-\x1f\x7f\s]/.test(trimmed);
}

async function generateBrowserCredential(actorId: string): Promise<{
  credentialId: string;
  bearer: string;
  secretHash: string;
}> {
  if (!globalThis.crypto?.getRandomValues || !globalThis.crypto?.subtle?.digest) {
    throw new ApiError('CryptoUnavailable', 'Web Crypto API is unavailable in this browser context');
  }
  const credentialId = `inv_${sanitizeIdStem(actorId)}_${randomHex(4)}`;
  const secretHex = randomHex(32);
  const bearer = `awr1.${credentialId}.${secretHex}`;
  const preimage = new TextEncoder().encode(`awr-team-credential-v1:${bearer}`);
  const digestBuffer = await globalThis.crypto.subtle.digest('SHA-256', preimage);
  const digestHex = Array.from(new Uint8Array(digestBuffer), (b) => b.toString(16).padStart(2, '0')).join('');
  return {
    credentialId,
    bearer,
    secretHash: `sha256:${digestHex}`,
  };
}

function buildAdminAccessPlan(params: {
  actorId: string;
  displayName: string;
  clientId: string;
  businessRole: InviteBusinessRole;
  workstreams: ManageableWorkstream[];
  credentialId: string;
  secretHash: string;
}): AdminAccessPlan {
  const { actorId, displayName, clientId, businessRole, workstreams, credentialId, secretHash } = params;
  const role: AdminAccessPlan['role'] =
    businessRole === 'developer'
      ? 'developer'
      : businessRole === 'reviewer'
        ? 'reviewer'
        : businessRole === 'supervisor'
          ? 'maintainer'
          : 'reader';
  const wantsWrite = businessRole !== 'observer';
  const grants: AdminAccessGrant[] = workstreams.map((ws) => ({
    workstream_id: ws.id,
    authority_version: ws.authority_version,
    read: true,
    write: wantsWrite && ws.write !== false,
    manage: false,
    attest_execution: false,
    reconcile_execution: false,
  }));
  const plan: AdminAccessPlan = {
    protocol_version: 1,
    subject: {
      id: actorId,
      kind: 'human',
      display_name: displayName || actorId,
    },
    subject_client_id: clientId,
    role,
    business_roles: [businessRole],
    grants,
    credential: {
      id: credentialId,
      secret_hash: secretHash,
      expires_at_unix_ms: null,
    },
    independent_review: false,
    remove_membership: false,
    revoke_tenant_credentials: [],
    credential_project_scoped: true,
  };
  if (businessRole === 'supervisor') {
    plan.assignment_grant = true;
  }
  return plan;
}

function buildJoinCommand(params: {
  bearerOrPlaceholder: string;
  mcpUrl: string;
  actorId: string;
  clientId: string;
  workstreamIds: string[];
}): string {
  const query = new URLSearchParams();
  query.set('actor_id', params.actorId);
  query.set('client_id', params.clientId);
  if (params.workstreamIds.length === 1) {
    query.set('workstream_id', params.workstreamIds[0]);
  }
  return `AWR_TEAM_TOKEN=${params.bearerOrPlaceholder} awr team join "${params.mcpUrl}?${query.toString()}"`;
}

function normalizeWorkstreams(
  raw: Array<{
    id?: string;
    workstream_id?: string;
    external_key?: string;
    title?: string;
    authority_version?: string | number;
    write?: boolean;
  }>,
  overviewStreams: Array<{ id: string; external_key?: string; title?: string }> | undefined,
): ManageableWorkstream[] {
  const byId = new Map<string, { external_key?: string; title?: string }>();
  for (const item of overviewStreams ?? []) {
    if (item?.id) byId.set(item.id, item);
  }
  const seen = new Set<string>();
  const out: ManageableWorkstream[] = [];
  for (const item of raw) {
    const id = typeof item.id === 'string' && item.id
      ? item.id
      : typeof item.workstream_id === 'string' && item.workstream_id
        ? item.workstream_id
        : '';
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const meta = byId.get(id);
    const externalKey = (typeof item.external_key === 'string' && item.external_key)
      || meta?.external_key
      || id;
    const title = (typeof item.title === 'string' && item.title) || meta?.title;
    const rawVersion = item.authority_version != null ? String(item.authority_version) : '1';
    const authorityVersion = /^[1-9]\d*$/.test(rawVersion) ? rawVersion : '1';
    out.push({
      id,
      external_key: externalKey,
      title,
      authority_version: authorityVersion,
      write: item.write !== false,
    });
  }
  return out;
}

export interface MemberInviteButtonProps {
  projectKey: string | null;
}

export function MemberInviteButton({ projectKey }: MemberInviteButtonProps) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const { revoked } = useRevocation();
  const overview = useQuery({
    ...overviewQueryOptions(projectKey, revoked),
    enabled: Boolean(projectKey) && !revoked,
  });

  const headingId = useId();
  const nameFieldId = useId();
  const nameErrorId = useId();
  const actorFieldId = useId();
  const actorErrorId = useId();
  const clientFieldId = useId();
  const clientErrorId = useId();
  const workstreamsErrorId = useId();

  const dialogRef = useRef<HTMLDialogElement>(null);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const activeLoadRef = useRef(0);

  const [open, setOpen] = useState(false);
  const [step, setStep] = useState<InviteStep>('configure');
  const [inspecting, setInspecting] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [checkingOutcome, setCheckingOutcome] = useState(false);
  const [isDemoMode, setIsDemoMode] = useState(false);
  const [accessDenied, setAccessDenied] = useState(false);
  const [errorCode, setErrorCode] = useState<string | null>(null);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);

  const [workstreams, setWorkstreams] = useState<ManageableWorkstream[]>([]);
  const [selectedWorkstreamIds, setSelectedWorkstreamIds] = useState<string[]>([]);

  const [displayName, setDisplayName] = useState('');
  const [customActorId, setCustomActorId] = useState('');
  const [customClientId, setCustomClientId] = useState('');
  const [fallbackActorSeed, setFallbackActorSeed] = useState('member-000000');
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [role, setRole] = useState<InviteBusinessRole>('developer');
  const [touchedName, setTouchedName] = useState(false);
  const [touchedActor, setTouchedActor] = useState(false);
  const [touchedClient, setTouchedClient] = useState(false);
  const [attemptedSubmit, setAttemptedSubmit] = useState(false);

  // Sensitive one-time state: NEVER persisted outside React memory and always cleared on close/back/unmount.
  const [pendingBearer, setPendingBearer] = useState<string | null>(null);
  const [pendingPlan, setPendingPlan] = useState<AdminAccessPlan | null>(null);
  const [previewData, setPreviewData] = useState<AccessPreviewData | null>(null);
  const [requestId, setRequestId] = useState<string | null>(null);
  const [issuedCommand, setIssuedCommand] = useState<string | null>(null);
  const [replayedApply, setReplayedApply] = useState(false);
  const [copied, setCopied] = useState(false);

  const clearSecretAndPreview = useCallback(() => {
    setPendingBearer(null);
    setPendingPlan(null);
    setPreviewData(null);
    setRequestId(null);
    setIssuedCommand(null);
    setReplayedApply(false);
    setCopied(false);
    if (copyTimerRef.current) {
      clearTimeout(copyTimerRef.current);
      copyTimerRef.current = null;
    }
  }, []);

  const resetAllState = useCallback(() => {
    activeLoadRef.current += 1;
    clearSecretAndPreview();
    setStep('configure');
    setInspecting(false);
    setSubmitting(false);
    setCheckingOutcome(false);
    setIsDemoMode(false);
    setAccessDenied(false);
    setErrorCode(null);
    setErrorMessage(null);
    setWorkstreams([]);
    setSelectedWorkstreamIds([]);
    setDisplayName('');
    setCustomActorId('');
    setCustomClientId('');
    setFallbackActorSeed(`member-${randomHex(3)}`);
    setAdvancedOpen(false);
    setRole('developer');
    setTouchedName(false);
    setTouchedActor(false);
    setTouchedClient(false);
    setAttemptedSubmit(false);
  }, [clearSecretAndPreview]);

  useEffect(() => () => {
    if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
  }, []);

  useEffect(() => {
    if (revoked && open) {
      const dialog = dialogRef.current;
      if (dialog?.open && typeof dialog.close === 'function') dialog.close();
      resetAllState();
      setOpen(false);
    }
  }, [revoked, open, resetAllState]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (open && !dialog.open) {
      if (typeof dialog.showModal === 'function') dialog.showModal();
      else dialog.setAttribute('open', '');
    } else if (!open && dialog.open) {
      if (typeof dialog.close === 'function') dialog.close();
      else dialog.removeAttribute('open');
    }
  }, [open]);

  // Safari fallback for light-dismiss on steps 1 & 2 (disabled on step 3 when showing a live one-time key).
  useEffect(() => {
    const dialog = dialogRef.current;
    const allowBackdropClose = step !== 'issued' || isDemoMode;
    if (!open || !dialog || !allowBackdropClose || 'closedBy' in HTMLDialogElement.prototype) return;
    let pressedOutside = false;
    const outside = (event: PointerEvent) => {
      const rect = dialog.getBoundingClientRect();
      return (
        event.clientX < rect.left
        || event.clientX > rect.right
        || event.clientY < rect.top
        || event.clientY > rect.bottom
      );
    };
    const onDown = (event: PointerEvent) => {
      pressedOutside = outside(event);
    };
    const onUp = (event: PointerEvent) => {
      if (pressedOutside && outside(event)) {
        if (typeof dialog.close === 'function') dialog.close();
        else {
          resetAllState();
          setOpen(false);
        }
      }
      pressedOutside = false;
    };
    dialog.addEventListener('pointerdown', onDown);
    dialog.addEventListener('pointerup', onUp);
    return () => {
      dialog.removeEventListener('pointerdown', onDown);
      dialog.removeEventListener('pointerup', onUp);
    };
  }, [open, step, isDemoMode, resetAllState]);

  const loadAccessContext = useCallback(async (preserveSelection = false): Promise<ManageableWorkstream[] | null> => {
    if (!projectKey) return null;
    const loadId = activeLoadRef.current + 1;
    activeLoadRef.current = loadId;
    setInspecting(true);
    setAccessDenied(false);
    setErrorCode(null);
    setErrorMessage(null);

    try {
      const inspected = await apiPost<AccessInspectResponse>('/api/team/access/inspect', {
        project: projectKey,
        protocol_version: 1,
        limit: 50,
      });
      if (activeLoadRef.current !== loadId) return null;
      const demo = inspected.demo === true || inspected.data?.demo === true;
      setIsDemoMode(demo);

      let normalized = normalizeWorkstreams(inspected.data?.workstreams ?? [], overview.data?.workstreams);
      if (normalized.length === 0) {
        try {
          const readRes = await apiPost<WorkstreamsListResponse>('/api/team/read', {
            project: projectKey,
            query: { protocol_version: 1, op: 'workstreams.list', limit: 50 },
          });
          if (activeLoadRef.current !== loadId) return null;
          normalized = normalizeWorkstreams(readRes.result?.items ?? [], overview.data?.workstreams);
        } catch {
          // Inspect succeeded; keep empty workstream list if optional catalog lookup is unavailable.
        }
      }
      setWorkstreams(normalized);
      if (preserveSelection) {
        setSelectedWorkstreamIds((prev) => {
          const valid = new Set(normalized.map((ws) => ws.id));
          const retained = prev.filter((id) => valid.has(id));
          return retained.length > 0 ? retained : normalized.map((ws) => ws.id);
        });
      } else {
        setSelectedWorkstreamIds(normalized.map((ws) => ws.id));
      }
      return normalized;
    } catch (err) {
      if (activeLoadRef.current !== loadId) return null;
      if (err instanceof ApiError) {
        if (err.code === 'Forbidden') {
          setAccessDenied(true);
          setErrorCode('Forbidden');
          setErrorMessage(t('memberInvite.forbiddenBody'));
        } else if (err.code === 'Unauthenticated' || err.code === 'SessionExpired') {
          setErrorCode(err.code);
          setErrorMessage(t('memberInvite.sessionExpired'));
        } else {
          setErrorCode(err.code);
          setErrorMessage(t('memberInvite.loadFailed'));
        }
      } else {
        setErrorCode('UnknownError');
        setErrorMessage(t('memberInvite.loadFailed'));
      }
      return null;
    } finally {
      if (activeLoadRef.current === loadId) {
        setInspecting(false);
      }
    }
  }, [projectKey, overview.data?.workstreams, t]);

  const handleOpen = () => {
    resetAllState();
    setOpen(true);
    if (projectKey && !revoked) {
      void loadAccessContext();
    }
  };

  const handleClose = () => {
    const dialog = dialogRef.current;
    if (dialog?.open && typeof dialog.close === 'function') {
      dialog.close();
    }
    resetAllState();
    setOpen(false);
  };

  const resolvedMcpUrl = useMemo(() => {
    const key = projectKey || 'awr';
    const remoteMcp = overview.data?.mcp_url;
    if (typeof remoteMcp === 'string' && /^https?:\/\/[^\s"'<>]+$/.test(remoteMcp)) {
      return remoteMcp.replace(/\/$/, '');
    }
    const origin = typeof window !== 'undefined' ? window.location.origin : 'https://team.awr.local';
    return `${origin}/v1/projects/${encodeURIComponent(key)}/mcp`;
  }, [overview.data?.mcp_url, projectKey]);

  const trimmedName = displayName.trim();
  const trimmedCustomActor = customActorId.trim();
  const effectiveActorId = deriveActorId(trimmedName, trimmedCustomActor, fallbackActorSeed);
  const effectiveClientId = customClientId.trim() || defaultClientIdFor(effectiveActorId);

  const nameValidationError = useMemo(() => {
    if (!touchedName && !attemptedSubmit) return null;
    if (!trimmedName && !trimmedCustomActor) {
      return t('memberInvite.nameRequired');
    }
    return null;
  }, [touchedName, attemptedSubmit, trimmedName, trimmedCustomActor, t]);

  const actorValidationError = useMemo(() => {
    if (!touchedActor && !attemptedSubmit) return null;
    if (trimmedCustomActor && !isValidIdentifier(trimmedCustomActor)) {
      return t('memberInvite.customActorInvalid');
    }
    return null;
  }, [touchedActor, attemptedSubmit, trimmedCustomActor, t]);

  const clientValidationError = useMemo(() => {
    if (!touchedClient && !attemptedSubmit) return null;
    if (customClientId.trim() && !isValidIdentifier(customClientId)) {
      return t('memberInvite.customClientInvalid');
    }
    return null;
  }, [touchedClient, attemptedSubmit, customClientId, t]);

  const workstreamsValidationError = useMemo(() => {
    if (!attemptedSubmit) return null;
    if (workstreams.length > 0 && selectedWorkstreamIds.length === 0) {
      return t('memberInvite.workstreamsRequired');
    }
    return null;
  }, [attemptedSubmit, workstreams.length, selectedWorkstreamIds.length, t]);

  const selectedWorkstreams = useMemo(
    () => workstreams.filter((ws) => selectedWorkstreamIds.includes(ws.id)),
    [workstreams, selectedWorkstreamIds],
  );

  const runPreview = useCallback(async (overrideWorkstreams?: ManageableWorkstream[]) => {
    if (!projectKey) return;
    setSubmitting(true);
    setErrorCode(null);
    setErrorMessage(null);

    try {
      const nextActorId = deriveActorId(trimmedName, trimmedCustomActor, fallbackActorSeed);
      const nextDisplayName = trimmedName || nextActorId;
      const nextClientId = customClientId.trim() || defaultClientIdFor(nextActorId);
      const { credentialId, bearer, secretHash } = await generateBrowserCredential(nextActorId);
      const plan = buildAdminAccessPlan({
        actorId: nextActorId,
        displayName: nextDisplayName,
        clientId: nextClientId,
        businessRole: role,
        workstreams: overrideWorkstreams ?? selectedWorkstreams,
        credentialId,
        secretHash,
      });

      const response = await apiPost<AccessPreviewResponse>('/api/team/access/preview', {
        project: projectKey,
        protocol_version: 1,
        plan,
      });

      const demo = response.demo === true || response.data?.demo === true;
      setIsDemoMode(demo);
      setPendingBearer(demo ? null : bearer);
      setPendingPlan(plan);
      setPreviewData(response.data);
      setRequestId(`inv_req_${randomHex(12)}`);
      setStep('preview');
    } catch (err) {
      setPendingBearer(null);
      if (err instanceof ApiError) {
        if (err.code === 'Forbidden') {
          setAccessDenied(true);
          setErrorCode('Forbidden');
          setErrorMessage(t('memberInvite.forbiddenBody'));
        } else if (err.code === 'Unauthenticated' || err.code === 'SessionExpired') {
          setErrorCode(err.code);
          setErrorMessage(t('memberInvite.sessionExpired'));
        } else {
          setErrorCode(err.code);
          setErrorMessage(t('memberInvite.previewFailed'));
        }
      } else {
        setErrorCode('UnknownError');
        setErrorMessage(t('memberInvite.previewFailed'));
      }
    } finally {
      setSubmitting(false);
    }
  }, [projectKey, trimmedName, trimmedCustomActor, fallbackActorSeed, customClientId, role, selectedWorkstreams, t]);

  const handlePreviewSubmit = (event: React.FormEvent) => {
    event.preventDefault();
    setAttemptedSubmit(true);
    if (!projectKey || accessDenied || inspecting || submitting) return;
    if (!trimmedName && !trimmedCustomActor) return;
    if (trimmedCustomActor && !isValidIdentifier(trimmedCustomActor)) {
      setAdvancedOpen(true);
      return;
    }
    if (customClientId.trim() && !isValidIdentifier(customClientId)) {
      setAdvancedOpen(true);
      return;
    }
    if (workstreams.length > 0 && selectedWorkstreamIds.length === 0) return;
    void runPreview();
  };

  const finalizeIssuedCommand = useCallback((
    replayed: boolean,
    demo: boolean,
  ) => {
    if (!pendingPlan) return;
    const tokenValue = demo ? '<DEMO_ONLY_NOT_ISSUED>' : (pendingBearer ?? '');
    const command = buildJoinCommand({
      bearerOrPlaceholder: tokenValue,
      mcpUrl: resolvedMcpUrl,
      actorId: pendingPlan.subject.id,
      clientId: pendingPlan.subject_client_id,
      workstreamIds: pendingPlan.grants.map((g) => g.workstream_id),
    });
    setIsDemoMode(demo);
    setReplayedApply(replayed);
    setPendingBearer(null);
    setIssuedCommand(command);
    setCopied(false);
    setStep('issued');
    if (!demo && projectKey) {
      void queryClient.invalidateQueries({ queryKey: ['team', 'directory', projectKey] });
      void queryClient.invalidateQueries({ queryKey: queryKeys.overview(projectKey) });
      void queryClient.invalidateQueries({ queryKey: queryKeys.overviewModel(projectKey) });
    }
  }, [pendingPlan, pendingBearer, resolvedMcpUrl, projectKey, queryClient]);

  const handleConfirmApply = async () => {
    if (!projectKey || !pendingPlan || !previewData || !requestId || submitting) return;
    if (!isDemoMode && !pendingBearer) {
      setErrorCode('InvalidState');
      setErrorMessage(t('memberInvite.stateCleared'));
      return;
    }
    setSubmitting(true);
    setErrorCode(null);
    setErrorMessage(null);

    try {
      const response = await apiPost<AccessApplyResponse>('/api/team/access/apply', {
        project: projectKey,
        protocol_version: 1,
        request_id: requestId,
        expected_state: previewData.state_digest,
        expected_plan: previewData.plan_digest,
        plan: pendingPlan,
      });
      const demo = response.demo === true || response.data?.demo === true;
      finalizeIssuedCommand(response.data?.replayed === true, demo);
    } catch (err) {
      if (err instanceof ApiError) {
        if (err.code === 'Forbidden') {
          setAccessDenied(true);
          setErrorCode('Forbidden');
          setErrorMessage(t('memberInvite.forbiddenBody'));
        } else if (err.code === 'Unauthenticated' || err.code === 'SessionExpired') {
          setErrorCode(err.code);
          setErrorMessage(t('memberInvite.sessionExpired'));
        } else if (CONFLICT_CODES.has(err.code)) {
          setErrorCode(err.code);
          setErrorMessage(t('memberInvite.conflictMessage'));
        } else if (UNCERTAIN_CODES.has(err.code)) {
          setErrorCode(err.code);
          setErrorMessage(t('memberInvite.uncertainMessage'));
        } else {
          setErrorCode(err.code);
          setErrorMessage(t('memberInvite.applyFailed'));
        }
      } else {
        setErrorCode('UnknownError');
        setErrorMessage(t('memberInvite.applyFailed'));
      }
    } finally {
      setSubmitting(false);
    }
  };

  const handleCheckOutcome = async () => {
    if (!projectKey || !requestId || checkingOutcome) return;
    setCheckingOutcome(true);
    setErrorCode(null);
    setErrorMessage(null);
    try {
      const response = await apiPost<AccessOutcomeResponse>('/api/team/access/outcome', {
        project: projectKey,
        protocol_version: 1,
        request_id: requestId,
      });
      const demo = response.demo === true || response.data?.demo === true;
      if (response.data?.outcome === 'committed') {
        finalizeIssuedCommand(true, demo);
      } else {
        setErrorCode('OutcomeUnknown');
        setErrorMessage(t('memberInvite.outcomeNotFound'));
      }
    } catch (err) {
      setErrorCode(err instanceof ApiError ? err.code : 'UnknownError');
      setErrorMessage(t('memberInvite.outcomeCheckFailed'));
    } finally {
      setCheckingOutcome(false);
    }
  };

  const handleRepreview = async () => {
    if (!projectKey || submitting) return;
    setPendingBearer(null);
    const freshWorkstreams = await loadAccessContext(true);
    if (!freshWorkstreams) return;
    const selectedSet = new Set(selectedWorkstreamIds);
    const refreshedSelection = freshWorkstreams.filter((ws) => selectedSet.has(ws.id));
    await runPreview(refreshedSelection.length > 0 ? refreshedSelection : freshWorkstreams);
  };

  const handleBackToConfigure = () => {
    clearSecretAndPreview();
    setErrorCode(null);
    setErrorMessage(null);
    setStep('configure');
  };

  const handleCopy = async () => {
    if (!issuedCommand) return;
    try {
      await navigator.clipboard.writeText(issuedCommand);
      setCopied(true);
      if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
      copyTimerRef.current = setTimeout(() => setCopied(false), 1800);
    } catch {
      // Clipboard may be unavailable in restricted contexts.
    }
  };

  const toggleWorkstream = (id: string) => {
    setSelectedWorkstreamIds((prev) =>
      prev.includes(id) ? prev.filter((item) => item !== id) : [...prev, id],
    );
  };

  const isConflict = errorCode !== null && CONFLICT_CODES.has(errorCode);
  const isUncertain = errorCode !== null && UNCERTAIN_CODES.has(errorCode);
  const stepNumber = step === 'configure' ? 1 : step === 'preview' ? 2 : 3;
  const dialogClosedBy = step === 'issued' && !isDemoMode ? 'closerequest' : 'any';

  const singleWorkstream = workstreams.length === 1 ? workstreams[0] : null;
  const pendingRoleKey: InviteBusinessRole = pendingPlan?.business_roles[0] ?? role;

  return (
    <>
      <Button
        type="primary"
        data-testid="members-invite-btn"
        disabled={revoked}
        onClick={handleOpen}
        className="member-invite-trigger"
        icon={<UsersIcon size={14} />}
      >
        {t('memberInvite.trigger')}
      </Button>

      {open ? (
        <dialog
          ref={dialogRef}
          {...({ closedby: dialogClosedBy } as Record<string, string>)}
          aria-labelledby={headingId}
          onClose={() => {
            resetAllState();
            setOpen(false);
          }}
          className="member-invite-dialog"
        >
          <div className="member-invite-head">
            <div className="member-invite-head-main">
              <h2 id={headingId} className="member-invite-title">
                {t('memberInvite.dialogTitle')}
              </h2>
              <span className="member-invite-step">
                {t('memberInvite.stepCounter', { current: stepNumber, total: 3 })}
              </span>
            </div>
            <button
              type="button"
              data-testid="members-invite-close-btn"
              onClick={handleClose}
              aria-label={t('memberInvite.closeAria')}
              className="member-invite-close"
            >
              <CircleXIcon size={16} />
            </button>
          </div>

          <div className="member-invite-body">
            {!projectKey ? (
              <div role="alert" className="member-invite-banner member-invite-banner--warning">
                <TriangleAlertIcon size={15} />
                <span>{t('memberInvite.selectProjectFirst')}</span>
              </div>
            ) : null}

            {isDemoMode ? (
              <div
                data-testid="members-invite-demo-banner"
                role="status"
                className="member-invite-banner member-invite-banner--warning"
              >
                <TriangleAlertIcon size={15} />
                <div>
                  <div className="member-invite-banner-title">{t('memberInvite.demoTitle')}</div>
                  <div className="member-invite-banner-desc">{t('memberInvite.demoBody')}</div>
                </div>
              </div>
            ) : null}

            {accessDenied ? (
              <div
                data-testid="members-invite-forbidden"
                role="alert"
                className="member-invite-banner member-invite-banner--error"
              >
                <TriangleAlertIcon size={15} />
                <div>
                  <div className="member-invite-banner-title">{t('memberInvite.forbiddenTitle')}</div>
                  <div className="member-invite-banner-desc">{errorMessage}</div>
                </div>
              </div>
            ) : null}

            {!accessDenied && errorMessage ? (
              <div
                data-testid={isConflict ? 'members-invite-conflict' : 'members-invite-error'}
                role="alert"
                className="member-invite-banner member-invite-banner--error"
              >
                <TriangleAlertIcon size={15} />
                <div>
                  <div>{errorMessage}</div>
                  <div className="member-invite-banner-actions">
                    {isConflict && step === 'preview' ? (
                      <Button
                        size="small"
                        data-testid="members-invite-repreview-btn"
                        disabled={submitting}
                        onClick={() => void handleRepreview()}
                      >
                        {t('memberInvite.repreview')}
                      </Button>
                    ) : null}
                    {isUncertain && step === 'preview' && requestId ? (
                      <Button
                        size="small"
                        data-testid="members-invite-outcome-btn"
                        disabled={checkingOutcome || submitting}
                        onClick={() => void handleCheckOutcome()}
                      >
                        {checkingOutcome ? t('memberInvite.checkingOutcome') : t('memberInvite.checkOutcome')}
                      </Button>
                    ) : null}
                    {step === 'configure' && !inspecting && !accessDenied ? (
                      <Button size="small" onClick={() => void loadAccessContext()}>
                        {t('memberInvite.retryLoad')}
                      </Button>
                    ) : null}
                  </div>
                </div>
              </div>
            ) : null}

            {step === 'configure' && projectKey && !accessDenied ? (
              <form onSubmit={handlePreviewSubmit} noValidate className="member-invite-form">
                {inspecting ? (
                  <div data-testid="members-invite-loading" className="member-invite-loading">
                    {t('memberInvite.checkingPermissions')}
                  </div>
                ) : null}

                <div className="member-invite-field">
                  <label htmlFor={nameFieldId} className="member-invite-label">
                    {t('memberInvite.nameLabel')}
                    <span className="member-invite-required" aria-hidden="true">*</span>
                  </label>
                  <input
                    id={nameFieldId}
                    type="text"
                    required
                    autoFocus
                    value={displayName}
                    aria-invalid={nameValidationError ? true : undefined}
                    aria-describedby={nameValidationError ? nameErrorId : undefined}
                    onChange={(e) => setDisplayName(e.target.value)}
                    onBlur={() => setTouchedName(true)}
                    placeholder={t('memberInvite.namePlaceholder')}
                    className="member-invite-input"
                  />
                  {nameValidationError ? (
                    <p id={nameErrorId} className="member-invite-error-text">{nameValidationError}</p>
                  ) : null}
                </div>

                <div className="member-invite-field">
                  <span className="member-invite-label">{t('memberInvite.roleLabel')}</span>
                  <div
                    role="radiogroup"
                    aria-label={t('memberInvite.roleLabel')}
                    className="member-invite-roles"
                  >
                    {ROLE_ORDER.map((value) => {
                      const active = role === value;
                      return (
                        <button
                          key={value}
                          type="button"
                          role="radio"
                          aria-checked={active}
                          data-testid={`members-invite-role-${value}`}
                          onClick={() => setRole(value)}
                          className="member-invite-role-option"
                        >
                          {t(`memberInvite.roles.${value}.name`)}
                        </button>
                      );
                    })}
                  </div>
                  <p className="member-invite-role-hint">{t(`memberInvite.roles.${role}.summary`)}</p>
                </div>

                {workstreams.length >= 2 ? (
                  <fieldset
                    className="member-invite-workstreams"
                    aria-describedby={workstreamsValidationError ? workstreamsErrorId : undefined}
                  >
                    <legend className="member-invite-workstreams-legend">
                      {t('memberInvite.workstreamsLabel')}
                    </legend>
                    {workstreams.map((ws) => {
                      const checked = selectedWorkstreamIds.includes(ws.id);
                      const grantWrite = role !== 'observer' && ws.write !== false;
                      return (
                        <label key={ws.id} className="member-invite-workstream-row">
                          <span className="member-invite-workstream-left">
                            <input
                              type="checkbox"
                              checked={checked}
                              onChange={() => toggleWorkstream(ws.id)}
                            />
                            <span>{ws.title || ws.external_key}</span>
                          </span>
                          <span className="member-invite-workstream-access">
                            {grantWrite ? t('memberInvite.accessReadWrite') : t('memberInvite.accessReadOnly')}
                          </span>
                        </label>
                      );
                    })}
                    {workstreamsValidationError ? (
                      <p id={workstreamsErrorId} className="member-invite-error-text">
                        {workstreamsValidationError}
                      </p>
                    ) : null}
                  </fieldset>
                ) : singleWorkstream ? (
                  <p className="member-invite-quiet-note">
                    {t('memberInvite.singleWorkstreamNote', {
                      name: singleWorkstream.title || singleWorkstream.external_key,
                      access: role !== 'observer' && singleWorkstream.write !== false
                        ? t('memberInvite.accessReadWrite')
                        : t('memberInvite.accessReadOnly'),
                    })}
                  </p>
                ) : !inspecting ? (
                  <p className="member-invite-quiet-note">{t('memberInvite.workstreamsEmpty')}</p>
                ) : null}

                <button
                  type="button"
                  data-testid="members-invite-advanced-toggle"
                  aria-expanded={advancedOpen}
                  onClick={() => setAdvancedOpen((prev) => !prev)}
                  className="member-invite-advanced-toggle"
                >
                  {advancedOpen ? <ChevronDownIcon size={14} /> : <ChevronRightIcon size={14} />}
                  <span>{t('memberInvite.advancedToggle')}</span>
                </button>

                {advancedOpen ? (
                  <div className="member-invite-advanced-panel">
                    <div className="member-invite-field">
                      <label htmlFor={actorFieldId} className="member-invite-label">
                        {t('memberInvite.customActorLabel')}
                      </label>
                      <input
                        id={actorFieldId}
                        type="text"
                        value={customActorId}
                        aria-invalid={actorValidationError ? true : undefined}
                        aria-describedby={actorValidationError ? actorErrorId : undefined}
                        onChange={(e) => setCustomActorId(e.target.value)}
                        onBlur={() => setTouchedActor(true)}
                        placeholder={t('memberInvite.customActorPlaceholder')}
                        className="member-invite-input"
                      />
                      {actorValidationError ? (
                        <p id={actorErrorId} className="member-invite-error-text">{actorValidationError}</p>
                      ) : null}
                    </div>

                    <div className="member-invite-field">
                      <label htmlFor={clientFieldId} className="member-invite-label">
                        {t('memberInvite.customClientLabel')}
                      </label>
                      <input
                        id={clientFieldId}
                        type="text"
                        value={customClientId}
                        aria-invalid={clientValidationError ? true : undefined}
                        aria-describedby={clientValidationError ? clientErrorId : undefined}
                        onChange={(e) => setCustomClientId(e.target.value)}
                        onBlur={() => setTouchedClient(true)}
                        placeholder={effectiveClientId || t('memberInvite.customClientPlaceholder')}
                        className="member-invite-input"
                      />
                      {clientValidationError ? (
                        <p id={clientErrorId} className="member-invite-error-text">{clientValidationError}</p>
                      ) : null}
                    </div>
                  </div>
                ) : null}

                <div className="member-invite-footer member-invite-footer--full">
                  <Button
                    type="primary"
                    htmlType="submit"
                    data-testid="members-invite-preview-btn"
                    disabled={inspecting || submitting || !projectKey}
                    loading={submitting}
                  >
                    {submitting ? t('memberInvite.generatingPreview') : t('memberInvite.nextPreview')}
                  </Button>
                </div>
              </form>
            ) : null}

            {step === 'preview' && previewData && pendingPlan ? (
              <div data-testid="members-invite-preview-summary" className="member-invite-form">
                <div className="member-invite-summary-card">
                  <p className="member-invite-summary-title">
                    {previewData.current?.membership
                      ? t('memberInvite.actionUpdate')
                      : t('memberInvite.actionAdd')}
                  </p>
                  <dl className="member-invite-summary-dl">
                    <dt>{t('memberInvite.summaryMember')}</dt>
                    <dd>{pendingPlan.subject.display_name}</dd>
                    <dt>{t('memberInvite.summaryRole')}</dt>
                    <dd>
                      {t(`memberInvite.roles.${pendingRoleKey}.name`)}
                      {' · '}
                      {t(`memberInvite.roles.${pendingRoleKey}.summary`)}
                    </dd>
                    <dt>{t('memberInvite.summaryWorkstreams')}</dt>
                    <dd>
                      {pendingPlan.grants.length > 0 ? (
                        <ul className="member-invite-summary-list">
                          {pendingPlan.grants.map((grant) => {
                            const ws = workstreams.find((item) => item.id === grant.workstream_id);
                            return (
                              <li key={grant.workstream_id}>
                                {ws?.title || ws?.external_key || grant.workstream_id}
                                {'（'}
                                {grant.write ? t('memberInvite.accessReadWrite') : t('memberInvite.accessReadOnly')}
                                {'）'}
                              </li>
                            );
                          })}
                        </ul>
                      ) : (
                        t('memberInvite.summaryNone')
                      )}
                    </dd>
                    <dt>{t('memberInvite.summaryScope')}</dt>
                    <dd>{t('memberInvite.scopeCurrentProject')}</dd>
                  </dl>
                </div>

                <p className="member-invite-quiet-note">{t('memberInvite.localKeyNote')}</p>

                <div className="member-invite-footer">
                  <Button
                    data-testid="members-invite-back-btn"
                    disabled={submitting}
                    onClick={handleBackToConfigure}
                  >
                    {t('memberInvite.backToEdit')}
                  </Button>
                  <Button
                    type="primary"
                    data-testid="members-invite-confirm-btn"
                    disabled={submitting || accessDenied}
                    loading={submitting}
                    onClick={() => void handleConfirmApply()}
                    icon={<CheckIcon size={14} />}
                  >
                    {submitting
                      ? t('memberInvite.applying')
                      : isDemoMode
                        ? t('memberInvite.confirmDemo')
                        : t('memberInvite.confirmIssue')}
                  </Button>
                </div>
              </div>
            ) : null}

            {step === 'issued' && issuedCommand ? (
              <div className="member-invite-form">
                {!isDemoMode ? (
                  <div
                    data-testid="members-invite-onetime-warning"
                    role="alert"
                    className="member-invite-banner member-invite-banner--warning"
                  >
                    <TriangleAlertIcon size={15} />
                    <div>
                      <div className="member-invite-banner-title">{t('memberInvite.oneTimeTitle')}</div>
                      <div className="member-invite-banner-desc">{t('memberInvite.oneTimeBody')}</div>
                    </div>
                  </div>
                ) : null}

                <div className="member-invite-command-card">
                  <div className="member-invite-command-bar">
                    <span>
                      {isDemoMode
                        ? t('memberInvite.commandHeadingDemo')
                        : t('memberInvite.commandHeadingLive')}
                    </span>
                    <button
                      type="button"
                      data-testid="members-invite-copy-btn"
                      onClick={() => void handleCopy()}
                      className="member-invite-copy-btn"
                    >
                      {copied ? <CheckIcon size={12} /> : <CopyIcon size={12} />}
                      <span>{copied ? t('memberInvite.copied') : t('memberInvite.copy')}</span>
                    </button>
                  </div>
                  <pre
                    data-testid="members-invite-command"
                    data-invite-command=""
                    className="member-invite-command-pre"
                  >
                    {issuedCommand}
                  </pre>
                </div>

                <p className="member-invite-quiet-note">{t('memberInvite.onboardingHint')}</p>

                {replayedApply ? (
                  <p className="member-invite-quiet-note">{t('memberInvite.replayedNote')}</p>
                ) : null}

                <div className="member-invite-footer">
                  <Button
                    type="primary"
                    data-testid="members-invite-done-btn"
                    onClick={handleClose}
                  >
                    {isDemoMode ? t('memberInvite.doneDemo') : t('memberInvite.doneLive')}
                  </Button>
                </div>
              </div>
            ) : null}
          </div>
        </dialog>
      ) : null}
    </>
  );
}
