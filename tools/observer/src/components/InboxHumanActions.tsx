import { useQueryClient } from '@tanstack/react-query';
import type { TFunction } from 'i18next';
import { motion } from 'motion/react';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { MOTION } from '../design/motion';
import { ApiError, apiPost } from '../lib/api';
import type { InboxEntry } from '../lib/inbox-model';
import { CheckIcon, CircleXIcon, LockOpenIcon, TriangleAlertIcon } from './icons/prototype-icons';
import './InboxHumanActions.css';

export type HumanActionKind = 'plan-approval' | 'decision' | 'answer' | 'assignment' | 'lesson' | 'review';

export type HumanActionEntry = Pick<InboxEntry, 'key' | 'kind' | 'projectKey' | 'taskId' | 'sourceId'> & {
  /** Override intent kind (e.g. 'review' when acting on a task's open review round). */
  actionKind?: HumanActionKind;
};

export interface InboxHumanActionsProps {
  entry: HumanActionEntry;
  /** Render primary approve/return controls (default true). */
  allowDecision?: boolean;
  /** Render secondary collapsed stale-lock recovery (default false). */
  allowReconcile?: boolean;
  /** Optional contextual heading override. */
  heading?: string;
  /** Optional 1-line contextual prompt describing the pending question or decision. */
  prompt?: string | null;
  /** Remove default top margin when mounted inside a flex stack with explicit gap. */
  standalone?: boolean;
}

interface ActionResult {
  mode: 'live' | 'demo_simulated';
  label: string;
  op: string;
  note: string;
}

function mapActionToOp(
  entry: HumanActionEntry,
  decision: 'approve' | 'return' | 'reconcile',
  t: TFunction,
): { op: string; label: string; intentKind: HumanActionKind } {
  const intentKind: HumanActionKind = entry.actionKind ?? entry.kind;
  if (decision === 'reconcile') {
    return { op: 'execution.reconcile', label: t('humanActions.result.reconcile'), intentKind };
  }
  if (intentKind === 'plan-approval') {
    return decision === 'approve'
      ? { op: 'planning.approve', label: t('humanActions.result.planApprove'), intentKind }
      : { op: 'planning.reject', label: t('humanActions.result.planReturn'), intentKind };
  }
  if (intentKind === 'review') {
    return decision === 'approve'
      ? { op: 'review.decide', label: t('humanActions.result.reviewApprove'), intentKind }
      : { op: 'review.decide', label: t('humanActions.result.reviewReturn'), intentKind };
  }
  if (intentKind === 'lesson') {
    return decision === 'approve'
      ? { op: 'lesson.confirm', label: t('humanActions.result.lessonConfirm'), intentKind }
      : { op: 'lesson.revoke', label: t('humanActions.result.lessonRevoke'), intentKind };
  }
  if (intentKind === 'decision') {
    return decision === 'approve'
      ? { op: 'decision.respond', label: t('humanActions.result.decisionApprove'), intentKind }
      : { op: 'decision.respond', label: t('humanActions.result.decisionReturn'), intentKind };
  }
  return decision === 'approve'
    ? { op: 'decision.respond', label: t('humanActions.result.defaultApprove'), intentKind }
    : { op: 'decision.respond', label: t('humanActions.result.defaultReturn'), intentKind };
}

function approveButtonLabel(intentKind: HumanActionKind, t: TFunction): string {
  switch (intentKind) {
    case 'plan-approval': return t('humanActions.approve.planApproval');
    case 'review': return t('humanActions.approve.review');
    case 'decision': return t('humanActions.approve.decision');
    case 'lesson': return t('humanActions.approve.lesson');
    default: return t('humanActions.approve.default');
  }
}

export function InboxHumanActions({
  entry,
  allowDecision = true,
  allowReconcile = false,
  heading,
  prompt,
  standalone = false,
}: InboxHumanActionsProps) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [note, setNote] = useState('');
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<ActionResult | null>(null);
  const [errorText, setErrorText] = useState<string | null>(null);

  if (!allowDecision && !allowReconcile) return null;

  const intentKind: HumanActionKind = entry.actionKind ?? entry.kind;

  const submit = async (decision: 'approve' | 'return' | 'reconcile') => {
    setBusy(true);
    setErrorText(null);
    const { op, label, intentKind: resolvedIntent } = mapActionToOp(entry, decision, t);
    const nonce =
      typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
        ? crypto.randomUUID()
        : Math.random().toString(36).slice(2, 10);
    const requestId = `tga004-${entry.key}-${nonce}`.slice(0, 128);
    const trimmed = note.trim();
    try {
      const response = await apiPost<{ server_op?: string }>('/api/team/action', {
        project: entry.projectKey,
        action: decision,
        request_id: requestId,
        work_key: entry.taskId ?? entry.key,
        intent: {
          kind: resolvedIntent,
          decision,
          work_id: entry.taskId ?? null,
          source_id: entry.sourceId ?? null,
          note: trimmed || label,
        },
      });
      setResult({ mode: 'live', label, op: response?.server_op || op, note: trimmed });
      setNote('');
      void queryClient.invalidateQueries({ queryKey: ['team'] });
    } catch (err) {
      if (err instanceof ApiError && (err.code === 'Unsupported' || err.code === 'DemoDisabled')) {
        setResult({ mode: 'demo_simulated', label, op, note: trimmed });
        setNote('');
      } else {
        setErrorText(err instanceof Error ? err.message : t('humanActions.submitError'));
      }
    } finally {
      setBusy(false);
    }
  };

  return (
    <motion.div
      initial={{ opacity: 0, y: 4 }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ duration: MOTION.duration.fast, ease: MOTION.ease.appleOut }}
      data-testid="inbox-tga004-actions"
      className={`human-actions${standalone ? ' human-actions--standalone' : ''}`}
    >
      {allowDecision ? (
        <div className="human-actions-head">
          <span className="human-actions-title">{heading ?? t('humanActions.title')}</span>
          <span className="human-actions-hint">{t('humanActions.hint')}</span>
        </div>
      ) : null}
      {allowDecision && prompt ? (
        <p className="human-actions-prompt" data-testid="human-actions-prompt">{prompt}</p>
      ) : null}

      {result ? (
        <div
          role="status"
          data-testid="inbox-tga004-result"
          className="human-actions-result"
        >
          <span className="human-actions-result-text">
            {result.label}
            {result.note ? ` · ${result.note}` : ''}
            {result.mode === 'demo_simulated' ? t('humanActions.demoSuffix') : ''}
          </span>
          <button
            type="button"
            onClick={() => setResult(null)}
            className="human-actions-retry"
          >
            {t('humanActions.retry')}
          </button>
        </div>
      ) : (
        <>
          {allowDecision ? (
            <div className="human-actions-body">
              <input
                type="text"
                value={note}
                disabled={busy}
                onChange={(e) => setNote(e.target.value)}
                placeholder={t('humanActions.notePlaceholder')}
                aria-label={t('humanActions.noteLabel')}
                className="human-actions-input"
              />
              <div className="human-actions-buttons">
                <button
                  type="button"
                  disabled={busy}
                  data-testid="tga004-approve"
                  onClick={() => void submit('approve')}
                  className="human-actions-btn human-actions-btn--primary"
                >
                  <CheckIcon size={13} strokeWidth={1.8} aria-hidden="true" />
                  <span>{approveButtonLabel(intentKind, t)}</span>
                </button>
                <button
                  type="button"
                  disabled={busy}
                  data-testid="tga004-return"
                  onClick={() => void submit('return')}
                  className="human-actions-btn human-actions-btn--secondary"
                >
                  <CircleXIcon size={13} strokeWidth={1.6} aria-hidden="true" />
                  <span>{intentKind === 'lesson' ? t('humanActions.revoke') : t('humanActions.return')}</span>
                </button>
              </div>
            </div>
          ) : null}

          {allowReconcile ? (
            <details
              className={`human-actions-danger${allowDecision ? '' : ' human-actions-danger--only'}`}
              data-testid="human-actions-danger-disclosure"
            >
              <summary className="human-actions-danger-summary">
                <LockOpenIcon size={13} strokeWidth={1.6} aria-hidden="true" />
                <span>{t('humanActions.dangerSummary')}</span>
              </summary>
              <div className="human-actions-danger-body">
                <p className="human-actions-danger-hint">{t('humanActions.dangerHint')}</p>
                {!allowDecision ? (
                  <input
                    type="text"
                    value={note}
                    disabled={busy}
                    onChange={(e) => setNote(e.target.value)}
                    placeholder={t('humanActions.notePlaceholder')}
                    aria-label={t('humanActions.noteLabel')}
                    className="human-actions-input"
                  />
                ) : null}
                <div className="human-actions-buttons">
                  <button
                    type="button"
                    disabled={busy}
                    data-testid="tga004-rescue"
                    onClick={() => void submit('reconcile')}
                    className="human-actions-btn human-actions-btn--danger"
                  >
                    <LockOpenIcon size={13} strokeWidth={1.6} aria-hidden="true" />
                    <span>{t('humanActions.reconcile')}</span>
                  </button>
                </div>
              </div>
            </details>
          ) : null}

          {errorText ? (
            <div role="alert" className="human-actions-error">
              <TriangleAlertIcon size={13} strokeWidth={1.6} aria-hidden="true" />
              <span>{errorText}</span>
            </div>
          ) : null}
        </>
      )}
    </motion.div>
  );
}
