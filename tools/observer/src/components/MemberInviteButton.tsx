import { useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { ApiError, apiPost } from '../lib/api';
import { overviewQueryOptions, queryKeys } from '../lib/queries';
import { useRevocation } from '../lib/revocation';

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

function IconAlert({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <circle cx="12" cy="12" r="10" />
      <line x1="12" y1="8" x2="12" y2="12" />
      <line x1="12" y1="16" x2="12.01" y2="16" />
    </svg>
  );
}

function IconCheck({ size = 12 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <polyline points="20 6 9 17 4 12" />
    </svg>
  );
}

function IconCopy({ size = 12 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <rect x="9" y="9" width="13" height="13" rx="2" ry="2" />
      <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
    </svg>
  );
}

function IconShield({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
    </svg>
  );
}

function IconUserPlus({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M16 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2" />
      <circle cx="8.5" cy="7" r="4" />
      <line x1="20" y1="8" x2="20" y2="14" />
      <line x1="23" y1="11" x2="17" y2="11" />
    </svg>
  );
}

function IconX({ size = 15 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <line x1="18" y1="6" x2="6" y2="18" />
      <line x1="6" y1="6" x2="18" y2="18" />
    </svg>
  );
}

function randomHex(byteCount: number): string {
  const bytes = new Uint8Array(byteCount);
  globalThis.crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

function sanitizeIdStem(raw: string): string {
  const cleaned = raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, '-')
    .replace(/^-+|-+$/g, '');
  return (cleaned || 'member').slice(0, 24);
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

function shortDigest(digest: string | undefined): string {
  if (!digest) return '—';
  return digest.length > 16 ? `${digest.slice(0, 8)}…${digest.slice(-8)}` : digest;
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
  const { i18n } = useTranslation();
  const isEn = i18n.language.toLowerCase().startsWith('en');
  const queryClient = useQueryClient();
  const { revoked } = useRevocation();
  const overview = useQuery({
    ...overviewQueryOptions(projectKey, revoked),
    enabled: Boolean(projectKey) && !revoked,
  });

  const headingId = useId();
  const actorFieldId = useId();
  const actorErrorId = useId();
  const displayNameFieldId = useId();
  const roleFieldId = useId();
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

  const [actorId, setActorId] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [role, setRole] = useState<InviteBusinessRole>('developer');
  const [clientId, setClientId] = useState('');
  const [touchedActor, setTouchedActor] = useState(false);
  const [touchedClient, setTouchedClient] = useState(false);
  const [attemptedSubmit, setAttemptedSubmit] = useState(false);

  // Sensitive one-time state: NEVER persisted outside React memory and always cleared on close/back/unmount.
  const [pendingBearer, setPendingBearer] = useState<string | null>(null);
  const [pendingPlan, setPendingPlan] = useState<AdminAccessPlan | null>(null);
  const [previewData, setPreviewData] = useState<AccessPreviewData | null>(null);
  const [requestId, setRequestId] = useState<string | null>(null);
  const [issuedCommand, setIssuedCommand] = useState<string | null>(null);
  const [applyReceipt, setApplyReceipt] = useState<AccessApplyReceipt | null>(null);
  const [replayedApply, setReplayedApply] = useState(false);
  const [copied, setCopied] = useState(false);

  const clearSecretAndPreview = useCallback(() => {
    setPendingBearer(null);
    setPendingPlan(null);
    setPreviewData(null);
    setRequestId(null);
    setIssuedCommand(null);
    setApplyReceipt(null);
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
    setActorId('');
    setDisplayName('');
    setRole('developer');
    setClientId('');
    setTouchedActor(false);
    setTouchedClient(false);
    setAttemptedSubmit(false);
  }, [clearSecretAndPreview]);

  // Clear plaintext token on unmount or session revocation.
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

  // Safari fallback for light-dismiss on steps 1 & 2 (disabled on step 3 when showing a live one-time token).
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
          setErrorMessage(
            isEn
              ? 'Your account lacks access.manage_project permission on this project.'
              : '当前账号缺少项目成员授权管理权限（access.manage_project），仅项目管理员可邀请成员。',
          );
        } else if (err.code === 'Unauthenticated' || err.code === 'SessionExpired') {
          setErrorCode(err.code);
          setErrorMessage(
            isEn
              ? 'Your session has expired. Sign in again before inviting members.'
              : '登录状态已失效，请重新登录后再邀请成员。',
          );
        } else {
          setErrorCode(err.code);
          setErrorMessage(err.message);
        }
      } else {
        setErrorCode('UnknownError');
        setErrorMessage(isEn ? 'Failed to load project access permissions.' : '无法读取项目授权上下文。');
      }
      return null;
    } finally {
      if (activeLoadRef.current === loadId) {
        setInspecting(false);
      }
    }
  }, [projectKey, overview.data?.workstreams, isEn]);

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

  const trimmedActorId = actorId.trim();
  const effectiveClientId = clientId.trim() || (trimmedActorId ? defaultClientIdFor(trimmedActorId) : '');

  const actorValidationError = useMemo(() => {
    if (!touchedActor && !attemptedSubmit) return null;
    if (!trimmedActorId) {
      return isEn ? 'Actor ID is required.' : '请输入成员 Actor ID。';
    }
    if (!isValidIdentifier(trimmedActorId)) {
      return isEn
        ? 'Actor ID must be 1–128 characters with no spaces or control characters.'
        : 'Actor ID 长度需为 1–128 个字符，且不能包含空白或控制字符。';
    }
    return null;
  }, [touchedActor, attemptedSubmit, trimmedActorId, isEn]);

  const clientValidationError = useMemo(() => {
    if (!touchedClient && !attemptedSubmit) return null;
    if (clientId.trim() && !isValidIdentifier(clientId)) {
      return isEn
        ? 'Client ID must be 1–128 characters with no spaces or control characters.'
        : 'Client ID 长度需为 1–128 个字符，且不能包含空白或控制字符。';
    }
    return null;
  }, [touchedClient, attemptedSubmit, clientId, isEn]);

  const workstreamsValidationError = useMemo(() => {
    if (!attemptedSubmit) return null;
    if (workstreams.length > 0 && selectedWorkstreamIds.length === 0) {
      return isEn ? 'Select at least one workstream.' : '请至少选择一个授权工作线。';
    }
    return null;
  }, [attemptedSubmit, workstreams.length, selectedWorkstreamIds.length, isEn]);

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
      const { credentialId, bearer, secretHash } = await generateBrowserCredential(trimmedActorId);
      const nextClientId = clientId.trim() || defaultClientIdFor(trimmedActorId);
      const plan = buildAdminAccessPlan({
        actorId: trimmedActorId,
        displayName: displayName.trim() || trimmedActorId,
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
        }
        setErrorCode(err.code);
        setErrorMessage(
          err.code === 'Forbidden'
            ? (isEn
                ? 'Your account lacks access.manage_project permission to preview or grant access.'
                : '当前账号缺少 access.manage_project 权限，无法预览或签发成员凭证。')
            : err.message,
        );
      } else {
        setErrorCode('UnknownError');
        setErrorMessage(isEn ? 'Failed to generate access preview.' : '生成变更预览失败，请稍后重试。');
      }
    } finally {
      setSubmitting(false);
    }
  }, [projectKey, trimmedActorId, clientId, displayName, role, selectedWorkstreams, isEn]);

  const handlePreviewSubmit = (event: React.FormEvent) => {
    event.preventDefault();
    setAttemptedSubmit(true);
    if (!projectKey || accessDenied || inspecting || submitting) return;
    if (!isValidIdentifier(trimmedActorId)) return;
    if (clientId.trim() && !isValidIdentifier(clientId)) return;
    if (workstreams.length > 0 && selectedWorkstreamIds.length === 0) return;
    void runPreview();
  };

  const finalizeIssuedCommand = useCallback((
    receipt: AccessApplyReceipt | null,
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
    setApplyReceipt(receipt);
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
      setErrorMessage(isEn ? 'Pending credential was cleared; regenerate preview.' : '待签发密钥已清空，请重新生成预览。');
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
      finalizeIssuedCommand(response.data?.receipt ?? null, response.data?.replayed === true, demo);
    } catch (err) {
      if (err instanceof ApiError) {
        if (err.code === 'Forbidden') {
          setAccessDenied(true);
        }
        setErrorCode(err.code);
        if (err.code === 'Forbidden') {
          setErrorMessage(
            isEn
              ? 'Your account lacks access.manage_project permission to apply this access plan.'
              : '当前账号缺少 access.manage_project 权限，无法提交成员授权变更。',
          );
        } else if (CONFLICT_CODES.has(err.code)) {
          setErrorMessage(
            isEn
              ? 'Project access state changed since preview. Regenerate preview before applying.'
              : '项目权限状态或工作线版本已变化，请重新生成预览后再确认下发。',
          );
        } else if (UNCERTAIN_CODES.has(err.code)) {
          setErrorMessage(
            isEn
              ? 'The apply request outcome is uncertain. Check the recorded outcome or safely retry with the same request.'
              : '提交结果暂不确定，可先核对服务端提交结果，或使用同一请求安全重试。',
          );
        } else {
          setErrorMessage(err.message);
        }
      } else {
        setErrorCode('UnknownError');
        setErrorMessage(isEn ? 'Failed to apply member access plan.' : '确认下发成员凭证失败。');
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
        finalizeIssuedCommand(response.data.receipt ?? null, true, demo);
      } else {
        setErrorCode('OutcomeUnknown');
        setErrorMessage(
          isEn
            ? 'No committed receipt was found for this request yet. You can safely retry confirmation.'
            : '服务端尚未记录该请求的提交结果，可以安全重试确认。',
        );
      }
    } catch (err) {
      if (err instanceof ApiError) {
        setErrorCode(err.code);
        setErrorMessage(err.message);
      } else {
        setErrorCode('UnknownError');
        setErrorMessage(isEn ? 'Could not check request outcome.' : '核对提交结果失败。');
      }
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
  const roleOptions: Array<{ value: InviteBusinessRole; label: string }> = [
    {
      value: 'developer',
      label: isEn
        ? 'developer (claim, build, submit review, propose plans)'
        : 'developer（开发：认领、开发、提交评审与规划建议）',
    },
    {
      value: 'reviewer',
      label: isEn
        ? 'reviewer (independent review decisions)'
        : 'reviewer（评审：独立评审裁决）',
    },
    {
      value: 'supervisor',
      label: isEn
        ? 'supervisor (assign work and approve plans)'
        : 'supervisor（主管：任务指派与计划审批）',
    },
    {
      value: 'observer',
      label: isEn
        ? 'observer (read-only observation)'
        : 'observer（观察者：只读观察）',
    },
  ];

  const dialogClosedBy = step === 'issued' && !isDemoMode ? 'closerequest' : 'any';

  return (
    <>
      <button
        type="button"
        data-testid="members-invite-btn"
        disabled={revoked}
        onClick={handleOpen}
        className="lm-press inline-flex h-[32px] items-center gap-1.5 rounded-lg bg-[var(--lm-accent)] px-3 text-[12.5px] font-semibold text-white disabled:opacity-50"
      >
        <IconUserPlus size={14} />
        <span>{isEn ? 'Invite member' : '邀请成员'}</span>
      </button>

      {open ? (
        <dialog
          ref={dialogRef}
          {...({ closedby: dialogClosedBy } as Record<string, string>)}
          aria-labelledby={headingId}
          onClose={() => {
            resetAllState();
            setOpen(false);
          }}
          className="lm-observer-dialog"
        >
          <div className="flex items-start justify-between gap-4 border-b border-[var(--lm-hairline)] px-5 py-4">
            <div>
              <h2 id={headingId} className="m-0 text-[15px] font-semibold">
                {isEn ? 'Invite member & issue access' : '邀请成员并签发访问凭证'}
              </h2>
              <p className="mt-1 mb-0 text-[12px] text-[var(--craft-color-ink-muted)]">
                {isEn
                  ? 'Preview access changes first, then confirm to issue a one-time awr team join command.'
                  : '先预览并校验权限变更，确认后再签发一次性 awr team join 入组命令。'}
              </p>
            </div>
            <button
              type="button"
              data-testid="members-invite-close-btn"
              onClick={handleClose}
              aria-label={isEn ? 'Close dialog' : '关闭弹窗'}
              className="lm-press inline-flex h-7 w-7 items-center justify-center rounded-lg text-[var(--craft-color-ink-muted)] hover:bg-black/5"
            >
              <IconX size={15} />
            </button>
          </div>

          <div className="border-b border-[var(--lm-hairline)] px-5 py-2.5">
            <ol className="m-0 flex list-none items-center gap-2 p-0 text-[11.5px]">
              {([
                { key: 'configure', label: isEn ? '1. Configure' : '1. 配置权限' },
                { key: 'preview', label: isEn ? '2. Review preview' : '2. 校验预览' },
                { key: 'issued', label: isEn ? '3. One-time command' : '3. 一次性命令' },
              ] as const).map((item) => {
                const active = step === item.key;
                return (
                  <li
                    key={item.key}
                    aria-current={active ? 'step' : undefined}
                    className={`rounded-full px-2.5 py-0.5 font-medium ${
                      active
                        ? 'bg-[var(--lm-accent)] text-white'
                        : 'bg-black/5 text-[var(--craft-color-ink-muted)] dark:bg-white/10'
                    }`}
                  >
                    {item.label}
                  </li>
                );
              })}
            </ol>
          </div>

          <div className="space-y-4 p-5">
            {!projectKey ? (
              <div
                role="alert"
                className="flex items-start gap-2 rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 text-[12.5px]"
              >
                <IconAlert size={15} />
                <span>
                  {isEn
                    ? 'Select a project before inviting members.'
                    : '请先选择一个项目，再邀请成员。'}
                </span>
              </div>
            ) : null}

            {isDemoMode ? (
              <div
                data-testid="members-invite-demo-banner"
                role="status"
                className="flex items-start gap-2 rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 text-[12px] leading-5"
              >
                <IconAlert size={15} />
                <div>
                  <div className="font-semibold">
                    {isEn ? 'Demo simulation mode — no real token will be issued' : '演示模式：不会签发真实访问令牌'}
                  </div>
                  <div className="mt-0.5 text-[var(--craft-color-ink-muted)]">
                    {isEn
                      ? 'This walkthrough runs against local demo fixtures only. No member, role, or credential is written to PostgreSQL.'
                      : '当前连接的是本地演示数据，以下预览与确认仅用于流程演示，不会生成真实凭证，也不会写入 PostgreSQL 数据库。'}
                  </div>
                </div>
              </div>
            ) : null}

            {accessDenied ? (
              <div
                data-testid="members-invite-forbidden"
                role="alert"
                className="flex items-start gap-2 rounded-xl border border-red-500/40 bg-red-500/10 p-3 text-[12.5px] leading-5"
              >
                <IconAlert size={15} />
                <div>
                  <div className="font-semibold">
                    {isEn ? 'Administrator permission required' : '缺少项目授权管理权限'}
                  </div>
                  <div className="mt-0.5">{errorMessage}</div>
                </div>
              </div>
            ) : null}

            {!accessDenied && errorMessage ? (
              <div
                data-testid={isConflict ? 'members-invite-conflict' : 'members-invite-error'}
                role="alert"
                className="space-y-2 rounded-xl border border-red-500/40 bg-red-500/10 p-3 text-[12.5px] leading-5"
              >
                <div className="flex items-start gap-2">
                  <IconAlert size={15} />
                  <span>{errorMessage}</span>
                </div>
                {isConflict && step === 'preview' ? (
                  <button
                    type="button"
                    data-testid="members-invite-repreview-btn"
                    disabled={submitting}
                    onClick={() => void handleRepreview()}
                    className="lm-press inline-flex items-center gap-1.5 rounded-lg border border-current px-3 py-1 text-[12px] font-medium"
                  >
                    {isEn ? 'Regenerate preview' : '重新生成预览'}
                  </button>
                ) : null}
                {isUncertain && step === 'preview' && requestId ? (
                  <div className="flex flex-wrap gap-2">
                    <button
                      type="button"
                      data-testid="members-invite-outcome-btn"
                      disabled={checkingOutcome || submitting}
                      onClick={() => void handleCheckOutcome()}
                      className="lm-press inline-flex items-center gap-1.5 rounded-lg border border-current px-3 py-1 text-[12px] font-medium"
                    >
                      {checkingOutcome
                        ? (isEn ? 'Checking outcome…' : '正在核对…')
                        : (isEn ? 'Check recorded outcome' : '核对提交结果')}
                    </button>
                  </div>
                ) : null}
                {step === 'configure' && !inspecting && !accessDenied ? (
                  <button
                    type="button"
                    onClick={() => void loadAccessContext()}
                    className="lm-press inline-flex items-center gap-1.5 rounded-lg border border-current px-3 py-1 text-[12px] font-medium"
                  >
                    {isEn ? 'Retry loading permissions' : '重试加载权限上下文'}
                  </button>
                ) : null}
              </div>
            ) : null}

            {step === 'configure' && projectKey && !accessDenied ? (
              <form onSubmit={handlePreviewSubmit} noValidate className="space-y-4">
                {inspecting ? (
                  <div
                    data-testid="members-invite-loading"
                    className="rounded-xl border border-[var(--lm-hairline)] bg-black/5 px-3 py-2.5 text-[12px] text-[var(--craft-color-ink-muted)] dark:bg-white/5"
                  >
                    {isEn ? 'Checking project access permissions and workstreams…' : '正在校验项目授权权限与可用工作线…'}
                  </div>
                ) : null}

                <div className="space-y-1.5">
                  <label htmlFor={actorFieldId} className="block text-[12px] font-medium text-[var(--craft-color-ink-muted)]">
                    {isEn ? 'Actor ID' : '成员 Actor ID'} <span aria-hidden="true">*</span>
                  </label>
                  <input
                    id={actorFieldId}
                    type="text"
                    required
                    autoFocus
                    value={actorId}
                    aria-invalid={actorValidationError ? true : undefined}
                    aria-describedby={actorValidationError ? actorErrorId : undefined}
                    onChange={(e) => setActorId(e.target.value)}
                    onBlur={() => setTouchedActor(true)}
                    placeholder={isEn ? 'e.g. dave' : '例如：dave'}
                    className="w-full rounded-lg border border-[var(--lm-hairline)] bg-transparent px-3 py-2 text-[13px] focus:border-[var(--lm-accent)] focus:outline-none"
                  />
                  {actorValidationError ? (
                    <p id={actorErrorId} className="m-0 text-[11.5px] text-red-600 dark:text-red-400">
                      {actorValidationError}
                    </p>
                  ) : null}
                </div>

                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="space-y-1.5">
                    <label htmlFor={displayNameFieldId} className="block text-[12px] font-medium text-[var(--craft-color-ink-muted)]">
                      {isEn ? 'Display name (optional)' : '显示名称（可选）'}
                    </label>
                    <input
                      id={displayNameFieldId}
                      type="text"
                      value={displayName}
                      onChange={(e) => setDisplayName(e.target.value)}
                      placeholder={trimmedActorId || (isEn ? 'Defaults to Actor ID' : '默认使用 Actor ID')}
                      className="w-full rounded-lg border border-[var(--lm-hairline)] bg-transparent px-3 py-2 text-[13px] focus:border-[var(--lm-accent)] focus:outline-none"
                    />
                  </div>

                  <div className="space-y-1.5">
                    <label htmlFor={clientFieldId} className="block text-[12px] font-medium text-[var(--craft-color-ink-muted)]">
                      {isEn ? 'Client ID (optional)' : '客户端标识 Client ID（可选）'}
                    </label>
                    <input
                      id={clientFieldId}
                      type="text"
                      value={clientId}
                      aria-invalid={clientValidationError ? true : undefined}
                      aria-describedby={clientValidationError ? clientErrorId : undefined}
                      onChange={(e) => setClientId(e.target.value)}
                      onBlur={() => setTouchedClient(true)}
                      placeholder={effectiveClientId || 'member-cli'}
                      className="w-full rounded-lg border border-[var(--lm-hairline)] bg-transparent px-3 py-2 text-[13px] focus:border-[var(--lm-accent)] focus:outline-none"
                    />
                    {clientValidationError ? (
                      <p id={clientErrorId} className="m-0 text-[11.5px] text-red-600 dark:text-red-400">
                        {clientValidationError}
                      </p>
                    ) : null}
                  </div>
                </div>

                <div className="space-y-1.5">
                  <label htmlFor={roleFieldId} className="block text-[12px] font-medium text-[var(--craft-color-ink-muted)]">
                    {isEn ? 'Business role' : '业务角色'}
                  </label>
                  <select
                    id={roleFieldId}
                    value={role}
                    onChange={(e) => setRole(e.target.value as InviteBusinessRole)}
                    className="w-full rounded-lg border border-[var(--lm-hairline)] bg-[var(--craft-color-surface)] px-3 py-2 text-[13px] focus:border-[var(--lm-accent)] focus:outline-none"
                  >
                    {roleOptions.map((opt) => (
                      <option key={opt.value} value={opt.value}>{opt.label}</option>
                    ))}
                  </select>
                </div>

                <fieldset
                  className="m-0 space-y-2 rounded-xl border border-[var(--lm-hairline)] p-3"
                  aria-describedby={workstreamsValidationError ? workstreamsErrorId : undefined}
                >
                  <legend className="px-1 text-[12px] font-medium text-[var(--craft-color-ink-muted)]">
                    {isEn ? 'Workstream grants' : '授权工作线'}
                  </legend>
                  {workstreams.length > 0 ? (
                    <div className="space-y-1.5">
                      {workstreams.map((ws) => {
                        const checked = selectedWorkstreamIds.includes(ws.id);
                        const grantWrite = role !== 'observer' && ws.write !== false;
                        return (
                          <label
                            key={ws.id}
                            className="flex cursor-pointer items-center justify-between gap-2 rounded-lg px-2 py-1.5 text-[12.5px] hover:bg-black/5 dark:hover:bg-white/5"
                          >
                            <span className="inline-flex items-center gap-2">
                              <input
                                type="checkbox"
                                checked={checked}
                                onChange={() => toggleWorkstream(ws.id)}
                              />
                              <span className="font-medium">{ws.title || ws.external_key}</span>
                              {ws.title && ws.title !== ws.external_key ? (
                                <span className="text-[11px] text-[var(--craft-color-ink-muted)]">
                                  ({ws.external_key})
                                </span>
                              ) : null}
                            </span>
                            <span className="text-[11px] text-[var(--craft-color-ink-muted)]">
                              {grantWrite ? (isEn ? 'read + write' : '读 + 写') : (isEn ? 'read only' : '只读')}
                            </span>
                          </label>
                        );
                      })}
                    </div>
                  ) : (
                    <p className="m-0 text-[12px] text-[var(--craft-color-ink-muted)]">
                      {inspecting
                        ? (isEn ? 'Loading workstreams…' : '正在加载工作线…')
                        : (isEn ? 'No manageable workstreams returned for this project.' : '当前项目暂无可分配的工作线。')}
                    </p>
                  )}
                  {workstreamsValidationError ? (
                    <p id={workstreamsErrorId} className="m-0 text-[11.5px] text-red-600 dark:text-red-400">
                      {workstreamsValidationError}
                    </p>
                  ) : null}
                </fieldset>

                <button
                  type="submit"
                  data-testid="members-invite-preview-btn"
                  disabled={inspecting || submitting || !projectKey}
                  className="lm-press inline-flex w-full items-center justify-center gap-1.5 rounded-lg bg-[var(--lm-accent)] px-4 py-2 text-[13px] font-semibold text-white disabled:opacity-50"
                >
                  <IconShield size={14} />
                  <span>
                    {submitting
                      ? (isEn ? 'Generating preview…' : '正在生成预览并校验…')
                      : (isEn ? 'Generate preview & validate' : '生成预览 / 校验变更')}
                  </span>
                </button>
              </form>
            ) : null}

            {step === 'preview' && previewData && pendingPlan ? (
              <div data-testid="members-invite-preview-summary" className="space-y-4">
                <div className="space-y-2.5 rounded-xl border border-[var(--lm-hairline)] bg-black/5 p-3.5 text-[12.5px] dark:bg-white/5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-semibold">
                      {previewData.current?.membership
                        ? (isEn ? 'Update existing member & issue credential' : '更新已有成员并签发新凭证')
                        : (isEn ? 'Add new member & issue credential' : '新增成员并签发凭证')}
                    </span>
                    <span className="rounded-full bg-black/10 px-2 py-0.5 text-[11px] font-medium dark:bg-white/10">
                      {pendingPlan.business_roles.join(', ')} ({pendingPlan.role})
                    </span>
                  </div>

                  <dl className="m-0 grid grid-cols-[auto_1fr] gap-x-3 gap-y-1.5 text-[12px]">
                    <dt className="text-[var(--craft-color-ink-muted)]">{isEn ? 'Actor' : '成员'}</dt>
                    <dd className="m-0 font-mono">
                      {pendingPlan.subject.display_name} ({pendingPlan.subject.id})
                    </dd>
                    <dt className="text-[var(--craft-color-ink-muted)]">{isEn ? 'Client' : '客户端'}</dt>
                    <dd className="m-0 font-mono">{pendingPlan.subject_client_id}</dd>
                    <dt className="text-[var(--craft-color-ink-muted)]">{isEn ? 'Credential ID' : '凭证 ID'}</dt>
                    <dd className="m-0 font-mono">
                      {pendingPlan.credential.id}
                      <span className="ml-1.5 text-[11px] text-[var(--craft-color-ink-muted)]">
                        ({isEn ? 'project-scoped' : '限本项目'})
                      </span>
                    </dd>
                    <dt className="text-[var(--craft-color-ink-muted)]">{isEn ? 'Workstreams' : '工作线授权'}</dt>
                    <dd className="m-0">
                      {pendingPlan.grants.length > 0 ? (
                        <ul className="m-0 list-none space-y-0.5 p-0">
                          {pendingPlan.grants.map((grant) => {
                            const ws = workstreams.find((item) => item.id === grant.workstream_id);
                            return (
                              <li key={grant.workstream_id} className="font-mono text-[11.5px]">
                                {ws?.title || ws?.external_key || grant.workstream_id} —{' '}
                                {grant.write ? (isEn ? 'read/write' : '读/写') : (isEn ? 'read-only' : '只读')}
                              </li>
                            );
                          })}
                        </ul>
                      ) : (
                        <span className="text-[var(--craft-color-ink-muted)]">
                          {isEn ? 'None' : '无'}
                        </span>
                      )}
                    </dd>
                    <dt className="text-[var(--craft-color-ink-muted)]">state_digest</dt>
                    <dd className="m-0 font-mono text-[11.5px]" title={previewData.state_digest}>
                      {shortDigest(previewData.state_digest)}
                    </dd>
                    <dt className="text-[var(--craft-color-ink-muted)]">plan_digest</dt>
                    <dd className="m-0 font-mono text-[11.5px]" title={previewData.plan_digest}>
                      {shortDigest(previewData.plan_digest)}
                    </dd>
                  </dl>
                </div>

                <p className="m-0 text-[11.5px] leading-5 text-[var(--craft-color-ink-muted)]">
                  {isEn
                    ? 'The bearer secret was generated locally in your browser; only its SHA-256 hash was sent to the server.'
                    : '访问令牌仅在当前浏览器本地随机生成，服务端预览与提交全程只接收 SHA-256 哈希，从不传输明文密钥。'}
                </p>

                <div className="flex items-center justify-end gap-2">
                  <button
                    type="button"
                    data-testid="members-invite-back-btn"
                    disabled={submitting}
                    onClick={handleBackToConfigure}
                    className="lm-press inline-flex items-center rounded-lg border border-[var(--lm-hairline)] px-3.5 py-2 text-[12.5px] font-medium"
                  >
                    {isEn ? 'Back to edit' : '返回修改'}
                  </button>
                  <button
                    type="button"
                    data-testid="members-invite-confirm-btn"
                    disabled={submitting || accessDenied}
                    onClick={() => void handleConfirmApply()}
                    className="lm-press inline-flex items-center gap-1.5 rounded-lg bg-[var(--lm-accent)] px-4 py-2 text-[12.5px] font-semibold text-white disabled:opacity-50"
                  >
                    <IconCheck size={13} />
                    <span>
                      {submitting
                        ? (isEn ? 'Applying…' : '正在提交确认…')
                        : isDemoMode
                          ? (isEn ? 'Run demo simulation' : '运行演示模拟')
                          : (isEn ? 'Confirm & issue token' : '确认变更并签发凭证')}
                    </span>
                  </button>
                </div>
              </div>
            ) : null}

            {step === 'issued' && issuedCommand ? (
              <div className="space-y-4">
                {!isDemoMode ? (
                  <div
                    data-testid="members-invite-onetime-warning"
                    role="alert"
                    className="flex items-start gap-2 rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 text-[12px] leading-5"
                  >
                    <IconAlert size={15} />
                    <div>
                      <div className="font-semibold">
                        {isEn ? 'Shown once only — copy before closing' : '此令牌仅显示一次，无法再次找回'}
                      </div>
                      <div className="mt-0.5 text-[var(--craft-color-ink-muted)]">
                        {isEn
                          ? 'Closing this dialog immediately wipes the plaintext token from browser memory.'
                          : '关闭本弹窗后，明文令牌将立即从浏览器内存清除；请现在复制并通过安全渠道发给成员。'}
                      </div>
                    </div>
                  </div>
                ) : null}

                <div className="rounded-xl border border-[var(--lm-hairline)] bg-black/5 p-3 dark:bg-white/5">
                  <div className="flex items-center justify-between text-[11px] font-medium text-[var(--craft-color-ink-muted)]">
                    <span>
                      {isDemoMode
                        ? (isEn ? 'Simulated command format (no token issued)' : '演示命令示例（未签发真实令牌）')
                        : (isEn ? 'Send to the member to run in project root' : '发给成员在项目根目录执行')}
                    </span>
                    <button
                      type="button"
                      data-testid="members-invite-copy-btn"
                      onClick={() => void handleCopy()}
                      className="lm-press inline-flex items-center gap-1 text-[var(--lm-accent)]"
                    >
                      {copied ? <IconCheck size={12} /> : <IconCopy size={12} />}
                      <span>{copied ? (isEn ? 'Copied' : '已复制') : (isEn ? 'Copy' : '复制')}</span>
                    </button>
                  </div>
                  <pre
                    data-testid="members-invite-command"
                    className="mt-1.5 mb-0 whitespace-pre-wrap break-all font-mono text-[11.5px] leading-5"
                  >
                    {issuedCommand}
                  </pre>
                </div>

                {applyReceipt ? (
                  <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-[11.5px] text-[var(--craft-color-ink-muted)]">
                    {applyReceipt.project_revision ? (
                      <span>
                        {isEn ? `Project revision: ${applyReceipt.project_revision}` : `项目版本：${applyReceipt.project_revision}`}
                      </span>
                    ) : null}
                    {replayedApply ? (
                      <span>
                        {isEn ? 'Idempotent replay confirmed' : '已确认幂等重放结果'}
                      </span>
                    ) : null}
                  </div>
                ) : null}

                <div className="flex justify-end">
                  <button
                    type="button"
                    data-testid="members-invite-done-btn"
                    onClick={handleClose}
                    className="lm-press inline-flex items-center rounded-lg bg-[var(--lm-accent)] px-4 py-2 text-[12.5px] font-semibold text-white"
                  >
                    {isDemoMode
                      ? (isEn ? 'Close' : '关闭')
                      : (isEn ? 'I copied it — close & clear token' : '我已复制，关闭并清除令牌')}
                  </button>
                </div>
              </div>
            ) : null}
          </div>
        </dialog>
      ) : null}
    </>
  );
}
