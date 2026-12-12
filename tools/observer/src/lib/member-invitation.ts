import { hashKey } from '@tanstack/react-query';
import { ApiError, apiPost } from './api';
import { referenceNowUnixMs } from './display-clock';
import type { ManagedWorkstream } from './managed-members';
import type { TeamIdentity } from './types';

const roles = { developer: 'developer', reviewer: 'reviewer', supervisor: 'maintainer', observer: 'reader' } as const;
export type InviteRole = keyof typeof roles;
export const inviteRoles = Object.keys(roles) as InviteRole[];
const temporaryAccessMs = 15 * 60_000;

function hex(bytes: Uint8Array) {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

function randomId() {
  return hex(crypto.getRandomValues(new Uint8Array(16)));
}

export function canOfferWrite(role: InviteRole, stream: ManagedWorkstream) {
  return (role === 'developer' || role === 'supervisor') && stream.write;
}

async function temporaryAccess() {
  if (!crypto?.subtle?.digest || !navigator.clipboard?.writeText) {
    throw new ApiError('DeliveryUnavailable', 'Protected delivery unavailable');
  }
  const id = 'inv_' + randomId();
  const secret = 'awr1.' + id + '.' + hex(crypto.getRandomValues(new Uint8Array(32)));
  const bytes = new TextEncoder().encode('awr-team-credential-v1:' + secret);
  const digest = await crypto.subtle.digest('SHA-256', bytes);
  const expires_at_unix_ms = referenceNowUnixMs(null) + temporaryAccessMs;
  return {
    secret,
    credential: { id, expires_at_unix_ms, secret_hash: 'sha256:' + hex(new Uint8Array(digest)) },
  };
}

interface PreviewResponse {
  data: {
    demo?: boolean;
    applied: boolean;
    desired: unknown;
    state_digest: string;
    plan_digest: string;
    current: { actor: unknown; membership: unknown; grants: unknown[]; project_id?: string };
  };
}

/** Keep temporary access outside the query cache. Never derive an existing account from a name. */
export async function previewInvitation(project: string, displayName: string, role: InviteRole,
  selected: ManagedWorkstream[], demo: boolean, signal: AbortSignal) {
  const access = demo ? null : await temporaryAccess();
  const plan = {
    protocol_version: 1,
    subject: { id: 'member-' + randomId(), kind: 'human', display_name: displayName },
    subject_client_id: 'member-' + randomId(),
    role: roles[role],
    business_roles: [role],
    ...(role === 'supervisor' ? { assignment_grant: true } : {}),
    grants: selected.map((stream) => ({
      workstream_id: stream.id,
      authority_version: stream.authority_version,
      read: true,
      write: canOfferWrite(role, stream),
      manage: false,
      attest_execution: false,
      reconcile_execution: false,
    })),
    independent_review: false,
    remove_membership: false,
    revoke_tenant_credentials: [],
    credential: access?.credential ?? null,
    ...(access ? { credential_project_scoped: true } : {}),
  };
  const { data } = await apiPost<PreviewResponse>('/api/team/access/preview', { project, protocol_version: 1, plan }, signal);
  const visiblePlan = { ...plan, credential: access ? {
    id: access.credential.id, expires_at_unix_ms: access.credential.expires_at_unix_ms,
  } : null };
  if (data?.applied !== false || (data.demo === true) !== demo
    || !/^[a-f0-9]{64}$/.test(data.state_digest) || !/^[a-f0-9]{64}$/.test(data.plan_digest)
    || hashKey([data.desired]) !== hashKey([visiblePlan]) || (!demo && !data.current?.project_id)) {
    throw new ApiError('InvalidResponse', 'Invitation preview mismatch');
  }
  if (data.current?.actor !== null || data.current.membership !== null || data.current.grants?.length !== 0) {
    throw new ApiError('AlreadyRegistered', 'Invitation would change existing access');
  }
  return {
    projectId: data.current.project_id,
    demo,
    expiresAt: access?.credential.expires_at_unix_ms,
    secret: access?.secret,
    request: {
      project,
      protocol_version: 1,
      request_id: 'inv_req_' + randomId(),
      expected_state: data.state_digest,
      expected_plan: data.plan_digest,
      plan,
    },
  };
}

export type Invitation = Awaited<ReturnType<typeof previewInvitation>>;

interface Receipt {
  request_id: string;
  subject_actor_id: string;
  subject_client_id: string;
  admin_actor_id?: string;
  admin_client_id?: string;
  project_id?: string;
  before_digest: string;
  plan_digest: string;
  state_basis: string;
}

interface ApplyResponse {
  data: { receipt?: Receipt; outcome?: string; demo?: boolean };
}

/** A timeout is reconciled by the original request. Never replay a write to check its result. */
export async function submitInvitation(invitation: Invitation, admin: TeamIdentity, checkOnly: boolean, signal: AbortSignal) {
  const { request, projectId, demo } = invitation;
  const { project, protocol_version, request_id, plan } = request;
  const { data } = checkOnly
    ? await apiPost<ApplyResponse>('/api/team/access/outcome', { project, protocol_version, request_id }, signal)
    : await apiPost<ApplyResponse>('/api/team/access/apply', request, signal);
  const receipt = data?.receipt;
  if (!receipt || (data.demo === true) !== demo || (checkOnly && data.outcome !== 'committed')
    || receipt.request_id !== request_id || receipt.subject_actor_id !== plan.subject.id
    || receipt.subject_client_id !== plan.subject_client_id || receipt.plan_digest !== request.expected_plan
    || receipt.before_digest !== request.expected_state
    || (demo ? receipt.state_basis !== 'demo_simulation_only'
      : receipt.state_basis !== 'at_commit' || receipt.project_id !== projectId
        || receipt.admin_actor_id !== admin.actor_id || receipt.admin_client_id !== admin.client_id)) {
    throw new ApiError('OutcomeUnknown', 'Invitation result not verified');
  }
}
