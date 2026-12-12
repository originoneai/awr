import { useInfiniteQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, Button, Checkbox, Flex, Input, Modal, Radio, Typography } from 'antd';
import { useEffect, useId, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { workLabel } from '../core/observation';
import { ApiError, isAuthError } from '../lib/api';
import { shareableProjectLink } from '../lib/connection-links';
import { referenceNowUnixMs } from '../lib/display-clock';
import { formatUnixMs } from '../lib/format';
import { managedMembersQueryOptions } from '../lib/managed-members';
import {
  canOfferWrite, inviteRoles, previewInvitation, submitInvitation,
  type Invitation, type InviteRole,
} from '../lib/member-invitation';
import { queryKeys } from '../lib/queries';
import { useRevocation } from '../lib/revocation';
import type { TeamIdentity, TeamOverviewResponse, TeamProjectsResponse } from '../lib/types';
import { UsersIcon } from './icons/prototype-icons';
import './MemberInviteButton.css';

type Step = 'configure' | 'preview' | 'uncertain' | 'issued';
type Issue = 'forbiddenBody' | 'loadFailed' | 'previewFailed' | 'deliveryUnavailable' | 'nameRequired'
  | 'alreadyMember' | 'conflictMessage' | 'uncertainMessage' | 'copyFailed' | 'scopeChanged';

function normalizedName(value: string) {
  return value.trim().normalize('NFKC').replace(/\s+/g, ' ').toLowerCase();
}

interface DialogProps {
  project: string;
  label: string;
  identity: TeamIdentity;
  onClose: () => void;
}

function InviteDialog({ project, label, identity, onClose }: DialogProps) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const { revoked } = useRevocation();
  const streams = queryClient.getQueryData<TeamOverviewResponse>(queryKeys.overview(project))?.workstreams ?? [];
  const members = useInfiniteQuery(managedMembersQueryOptions(project, revoked));
  const nameFieldId = useId();
  const [name, setName] = useState('');
  const [role, setRole] = useState<InviteRole>('observer');
  const [selected, setSelected] = useState<string[] | null>(null);
  const [step, setStep] = useState<Step>('configure');
  const [issue, setIssue] = useState<Issue | null>(null);
  const [busy, setBusy] = useState(false);
  const [expired, setExpired] = useState(false);
  const [copied, setCopied] = useState<'link' | 'passphrase' | null>(null);
  const [invitation, setInvitation] = useState<Invitation | null>(null);
  const active = useRef<AbortController | null>(null);
  const first = members.data?.pages[0];
  const demo = first?.demo === true;
  const workstreams = first?.workstreams ?? [];
  const chosen = selected ?? (workstreams.length === 1 ? [workstreams[0].id] : []);
  const displayName = name.trim();
  const match = (member: { display_name: string }) => normalizedName(member.display_name) === normalizedName(name);
  const existing = !!displayName && members.data?.pages.some((page) => page.items.some(match));
  const browserAccess = queryClient.getQueryData<TeamProjectsResponse>(queryKeys.projects)?.browser_access !== false;
  const link = browserAccess ? shareableProjectLink(window.location.origin, project) : null;
  const issueMessage = isAuthError(members.error) ? 'forbiddenBody' : members.isError ? 'loadFailed' : issue;
  const blocked = issueMessage === 'forbiddenBody' || issueMessage === 'loadFailed';
  const expiresAt = invitation?.expiresAt;
  const expiry = expiresAt ? formatUnixMs(expiresAt, i18n.language) : '';
  const pending = invitation?.request.plan;
  const names = new Map(workstreams.map((stream) => {
    const raw = stream.title ?? streams.find((item) => item.id === stream.id)?.title ?? stream.external_key;
    const label = workLabel(raw, { language: i18n.language });
    return [stream.id, label.kind === 'named' && raw !== stream.id ? label.text : null] as const;
  }));
  const counts = new Map<string, number>();
  for (const title of names.values()) {
    if (title) counts.set(normalizedName(title), (counts.get(normalizedName(title)) ?? 0) + 1);
  }
  const unclear = new Set(workstreams.filter((stream) => {
    const title = names.get(stream.id);
    return !title || counts.get(normalizedName(title)) !== 1;
  }).map((stream) => stream.id));
  const invalidScope = !chosen.length || chosen.some((id) => !names.has(id) || unclear.has(id));
  const conflict = issue === 'conflictMessage' || (step === 'preview' && pending?.grants.some((grant) => {
    const current = workstreams.find((stream) => stream.id === grant.workstream_id);
    return !current || unclear.has(current.id) || current.authority_version !== grant.authority_version
      || grant.write !== canOfferWrite(role, current);
  }));

  useEffect(() => () => active.current?.abort(), []);
  useEffect(() => {
    if (!expiresAt) return;
    const timer = setTimeout(() => {
      setExpired(true);
      setInvitation((current) => current && { ...current, secret: undefined });
    }, Math.max(0, expiresAt - referenceNowUnixMs(null)));
    return () => clearTimeout(timer);
  }, [expiresAt]);

  function streamName(id: string) {
    return names.get(id) ?? t('memberInvite.unnamedWorkstream');
  }

  async function prepare(refresh: boolean) {
    if (active.current || !first || blocked || (!refresh && invalidScope)) return;
    if (!displayName) { setIssue('nameRequired'); return; }
    const controller = new AbortController();
    active.current = controller;
    setBusy(true);
    setIssue(null);
    setInvitation(null);
    setStep('configure');
    setExpired(false);
    try {
      let current = refresh ? await members.refetch() : members;
      const cursors = new Set<string>();
      while (!controller.signal.aborted) {
        if (current.isError || !current.data) { setIssue('loadFailed'); return; }
        if (current.data.pages.some((page) => page.items.some(match))) { setIssue('alreadyMember'); return; }
        const cursor = current.data.pages.at(-1)?.next_cursor;
        if (!cursor) break;
        if (cursors.has(cursor)) { setIssue('loadFailed'); return; }
        cursors.add(cursor);
        current = await members.fetchNextPage();
      }
      if (controller.signal.aborted) return;
      const latest = current.data?.pages[0];
      const scope = latest?.workstreams.filter((item) => chosen.includes(item.id)) ?? [];
      if (!scope.length || scope.length !== chosen.length || (latest?.demo === true) !== demo) {
        setSelected(scope.map((stream) => stream.id));
        setIssue('scopeChanged');
        return;
      }
      const preview = await previewInvitation(project, displayName, role, scope, demo, controller.signal);
      if (controller.signal.aborted) return;
      setInvitation(preview);
      setStep('preview');
    } catch (error) {
      if (controller.signal.aborted) return;
      const code = error instanceof ApiError ? error.code : null;
      setIssue(isAuthError(error) ? 'forbiddenBody' : code === 'DeliveryUnavailable' ? 'deliveryUnavailable'
        : code === 'AlreadyRegistered' ? 'alreadyMember' : 'previewFailed');
    } finally {
      active.current = null;
      setBusy(false);
    }
  }

  async function confirm(checkOnly: boolean) {
    if (!invitation || blocked || active.current || (checkOnly ? step !== 'uncertain' : step !== 'preview' || conflict)) return;
    if (!checkOnly && expiresAt && referenceNowUnixMs(null) >= expiresAt) { setExpired(true); return; }
    const controller = new AbortController();
    active.current = controller;
    setBusy(true);
    setIssue(null);
    try {
      try {
        await submitInvitation(invitation, identity, checkOnly, controller.signal);
      } catch (error) {
        if (controller.signal.aborted || isAuthError(error) || checkOnly) throw error;
        if (error instanceof ApiError && ['StateMismatch', 'PreconditionsChanged', 'RevisionConflict', 'IdempotencyConflict'].includes(error.code)) {
          setIssue('conflictMessage');
          return;
        }
        setStep('uncertain');
        await submitInvitation(invitation, identity, true, controller.signal);
      }
      if (controller.signal.aborted) return;
      setStep('issued');
      if (!invitation.demo) {
        for (const queryKey of [['team', 'managed-members', project], ['team', 'directory', project],
          queryKeys.overview(project), queryKeys.overviewModel(project)]) {
          void queryClient.invalidateQueries({ queryKey });
        }
      }
    } catch (error) {
      if (controller.signal.aborted) return;
      if (isAuthError(error)) {
        setInvitation(null);
        setIssue('forbiddenBody');
      } else {
        setStep('uncertain');
        setIssue('uncertainMessage');
      }
    } finally {
      active.current = null;
      setBusy(false);
    }
  }

  async function copy(kind: 'link' | 'passphrase') {
    const value = kind === 'link' ? link : invitation?.secret;
    if (!value || (kind === 'passphrase' && (step !== 'issued' || !expiresAt || referenceNowUnixMs(null) >= expiresAt))) return;
    setCopied(null);
    try {
      await navigator.clipboard.writeText(value);
      setCopied(kind);
      setIssue(null);
    } catch {
      setIssue('copyFailed');
    }
  }

  const shareLink = link ? <Button onClick={() => void copy('link')} data-testid="members-invite-link">
    {t(copied === 'link' ? 'memberInvite.linkCopied' : 'memberInvite.copyLink')}
  </Button> : <Typography.Text>{t('memberInvite.openTeamPage', { project: label })}</Typography.Text>;
  const roleSummary = <Typography.Text type="secondary">{t(`memberInvite.roles.${role}.summary`)}</Typography.Text>;

  return <Modal open className="member-invite-dialog" title={t('memberInvite.dialogTitle')} footer={null}
    onCancel={onClose} closable={!busy} keyboard={!busy} mask={{ closable: !busy && step === 'configure' }}>
    <Flex vertical gap={16}>
      <Typography.Text strong>{label}</Typography.Text>
      {demo && <Alert type="info" showIcon data-testid="members-invite-demo-banner" title={t('memberInvite.demoTitle')} />}
      {issueMessage && <Alert type="warning" showIcon role="alert" title={t(`memberInvite.${issueMessage}`)}
        data-testid={blocked ? 'members-invite-forbidden' : conflict ? 'members-invite-conflict' : 'members-invite-error'}
        action={issueMessage === 'loadFailed' && <Button onClick={() => { setIssue(null); void members.refetch(); }}>{t('members.retry')}</Button>} />}
      {members.isPending && <div role="status">{t('memberInvite.checkingPermissions')}</div>}

      {!blocked && first && step === 'configure' && <form onSubmit={(e) => { e.preventDefault(); void prepare(false); }}>
        <Flex vertical gap={16}>
          <Flex vertical gap={8}>
            <label htmlFor={nameFieldId}>{t('memberInvite.nameLabel')}</label>
            <Input id={nameFieldId} value={name} maxLength={100} disabled={busy}
              onChange={(event) => { setIssue(null); setName(event.target.value); }} autoComplete="off" />
          </Flex>
          {existing || issue === 'alreadyMember' ? <>
            {!issue && <Typography.Text role="status">{t('memberInvite.alreadyMember')}</Typography.Text>}
            {!demo && shareLink}
          </> : <>
            <Radio.Group aria-label={t('memberInvite.roleLabel')} value={role} disabled={busy}
              onChange={(event) => setRole(event.target.value)}>
              {inviteRoles.map((value) => <Radio value={value} key={value} data-testid={`members-invite-role-${value}`}>
                {t(`memberInvite.roles.${value}.name`)}
              </Radio>)}
            </Radio.Group>
            {roleSummary}
            {unclear.size > 0 && <Alert type="warning" title={t('memberInvite.unclear')} />}
            {workstreams.length === 1 && chosen.includes(workstreams[0].id) ? <Typography.Text>{t('memberInvite.singleWorkstreamNote', {
              name: streamName(workstreams[0].id),
              access: t(canOfferWrite(role, workstreams[0]) ? 'memberInvite.accessReadWrite' : 'memberInvite.accessReadOnly'),
            })}</Typography.Text> : workstreams.length ? <fieldset>
              <legend>{t('memberInvite.workstreamsLabel')}</legend>
              {workstreams.map((stream) => <Checkbox key={stream.id} checked={chosen.includes(stream.id)} disabled={busy || unclear.has(stream.id)}
                onChange={(e) => setSelected(e.target.checked ? [...chosen, stream.id] : chosen.filter((id) => id !== stream.id))}>
                {streamName(stream.id)} · {t(canOfferWrite(role, stream) ? 'memberInvite.accessReadWrite' : 'memberInvite.accessReadOnly')}
              </Checkbox>)}
            </fieldset> : <Typography.Text>{t('memberInvite.workstreamsEmpty')}</Typography.Text>}
            <Button type="primary" htmlType="submit" data-testid="members-invite-preview-btn" disabled={invalidScope} loading={busy}>
              {t('memberInvite.nextPreview')}
            </Button>
          </>}
        </Flex>
      </form>}

      {!blocked && step === 'preview' && pending && <Flex vertical gap={16} data-testid="members-invite-preview-summary">
        <Typography.Text>{pending.subject.display_name} · {t(`memberInvite.roles.${role}.name`)}</Typography.Text>
        {roleSummary}
        <ul>{pending.grants.map((grant) => <li key={grant.workstream_id}>
          {streamName(grant.workstream_id)} · {t(grant.write ? 'memberInvite.accessReadWrite' : 'memberInvite.accessReadOnly')}
        </li>)}</ul>
        {!demo && <Typography.Text>{t('memberInvite.temporary', { time: expiry })}</Typography.Text>}
        <Flex justify="end" wrap gap={8}>
          <Button disabled={busy} onClick={() => { setInvitation(null); setIssue(null); setStep('configure'); }}>
            {t('memberInvite.backToEdit')}
          </Button>
          {conflict || expired ? <Button data-testid="members-invite-repreview-btn" type="primary" onClick={() => void prepare(true)}>
            {t('memberInvite.repreview')}
          </Button> : <Button data-testid="members-invite-confirm-btn" type="primary" loading={busy} onClick={() => void confirm(false)}>
            {t(demo ? 'memberInvite.confirmDemo' : 'memberInvite.confirmIssue')}
          </Button>}
        </Flex>
      </Flex>}
      {!blocked && step === 'uncertain' && <Button loading={busy} data-testid="members-invite-outcome-btn" onClick={() => void confirm(true)}>
        {t('memberInvite.checkOutcome')}
      </Button>}
      {!blocked && step === 'issued' && invitation && <>
        {invitation.demo ? <Typography.Text role="status">{t('memberInvite.demoDone')}</Typography.Text> : <>
          <Typography.Text role="status">{t('memberInvite.added', { name: displayName })}</Typography.Text>
          {expired ? <Alert type="warning" title={t('memberInvite.expired')} /> : <>
            {link && <Typography.Text>{t('memberInvite.onboardingHint')}</Typography.Text>}
            {shareLink}
            <Alert type="warning" showIcon title={t('memberInvite.protectedDelivery', { time: expiry })} />
            <Button data-testid="members-invite-access" onClick={() => void copy('passphrase')}>
              {t(copied === 'passphrase' ? 'memberInvite.passphraseCopied' : 'memberInvite.copyPassphrase')}
            </Button>
          </>}
        </>}
        <Button type="primary" data-testid="members-invite-done-btn" onClick={onClose}>{t('memberInvite.done')}</Button>
      </>}
    </Flex>
  </Modal>;
}

export interface MemberInviteButtonProps {
  projectKey: string;
  projectName: string;
  identity: TeamIdentity;
}

export function MemberInviteButton({ projectKey, projectName, identity }: MemberInviteButtonProps) {
  const { t } = useTranslation();
  const { revoked } = useRevocation();
  const [opened, setOpened] = useState<string | null>(null);
  const scope = JSON.stringify([projectKey, identity.actor_id, identity.client_id]);
  const enabled = !revoked && projectKey && identity.actor_id && identity.client_id && identity.can_manage_members === true;
  useEffect(() => { if (!enabled || opened !== scope) setOpened(null); }, [enabled, opened, scope]);
  if (!enabled) return null;
  return <>
    <Button type="primary" className="member-invite-trigger" data-testid="members-invite-btn" onClick={() => setOpened(scope)} icon={<UsersIcon size={16} />}>
      {t('memberInvite.trigger')}
    </Button>
    {opened === scope && <InviteDialog key={scope} project={projectKey} label={projectName}
      identity={identity} onClose={() => setOpened(null)} />}
  </>;
}
