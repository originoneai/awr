import { useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { motion } from 'motion/react';
import { MOTION } from '../design/motion';
import { ApiError, apiPost } from '../lib/api';
import type { InboxEntry } from '../lib/inbox-model';

function IconCheck({ size = 13 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <polyline points="20 6 9 17 4 12" />
    </svg>
  );
}
function IconX({ size = 13 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <line x1="18" y1="6" x2="6" y2="18" />
      <line x1="6" y1="6" x2="18" y2="18" />
    </svg>
  );
}
function IconUnlock({ size = 13 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <rect x="3" y="11" width="18" height="11" rx="2" ry="2" />
      <path d="M7 11V7a5 5 0 0 1 9.9-1" />
    </svg>
  );
}
function IconShieldAlert({ size = 13 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z" />
      <line x1="12" y1="8" x2="12" y2="12" />
      <line x1="12" y1="16" x2="12.01" y2="16" />
    </svg>
  );
}

type HumanActionEntry = Pick<InboxEntry, 'key' | 'kind' | 'projectKey' | 'taskId' | 'sourceId'> & {
  /** Override intent kind (e.g. 'review' when acting on a task's open review round). */
  actionKind?: 'plan-approval' | 'decision' | 'answer' | 'assignment' | 'lesson' | 'review';
};

interface InboxHumanActionsProps {
  entry: HumanActionEntry;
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
): { op: string; label: string; intentKind: string } {
  const intentKind = entry.actionKind ?? entry.kind;
  if (decision === 'reconcile') {
    return { op: 'execution.reconcile', label: '已解除异常锁定并释放 Claim', intentKind };
  }
  if (intentKind === 'plan-approval') {
    return decision === 'approve'
      ? { op: 'planning.approve', label: '已批准规划建议', intentKind }
      : { op: 'planning.reject', label: '已退回规划建议', intentKind };
  }
  if (intentKind === 'review') {
    return decision === 'approve'
      ? { op: 'review.decide', label: '已通过评审', intentKind }
      : { op: 'review.decide', label: '已退回修改', intentKind };
  }
  if (intentKind === 'lesson') {
    return decision === 'approve'
      ? { op: 'lesson.confirm', label: '已确认经验条目', intentKind }
      : { op: 'lesson.revoke', label: '已撤销经验条目', intentKind };
  }
  if (intentKind === 'decision') {
    return decision === 'approve'
      ? { op: 'decision.respond', label: '已通过评审 / 拍板确认', intentKind }
      : { op: 'decision.respond', label: '已退回修改', intentKind };
  }
  return decision === 'approve'
    ? { op: 'decision.respond', label: '已确认答复并推进', intentKind }
    : { op: 'decision.respond', label: '已打回补充信息', intentKind };
}

export function InboxHumanActions({ entry }: InboxHumanActionsProps) {
  const queryClient = useQueryClient();
  const [note, setNote] = useState('');
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<ActionResult | null>(null);
  const [errorText, setErrorText] = useState<string | null>(null);

  const submit = async (decision: 'approve' | 'return' | 'reconcile') => {
    setBusy(true);
    setErrorText(null);
    const { op, label, intentKind } = mapActionToOp(entry, decision);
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
          kind: intentKind,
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
        setErrorText(err instanceof Error ? err.message : '操作提交失败，请检查登录状态或权限。');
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
      className="mt-4 rounded-xl border border-[var(--lm-hairline)] bg-[var(--craft-color-surface-subtle)] p-3.5"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-[12px] font-semibold text-[var(--craft-color-ink)]">
          处理此事项
        </span>
        <span className="text-[11px] text-[var(--craft-color-ink-muted)]">
          提交后立即生效并同步到项目记录
        </span>
      </div>

      {result ? (
        <div
          role="status"
          data-testid="inbox-tga004-result"
          className="mt-2.5 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-emerald-500/30 bg-emerald-500/10 px-3 py-2 text-[12px]"
        >
          <span className="font-medium text-emerald-700 dark:text-emerald-300">
            {result.label}
            {result.note ? ` · ${result.note}` : ''}
            {result.mode === 'demo_simulated' ? '（当前为演示沙盒模拟，连接 --team-url 后直写服务端）' : ''}
          </span>
          <button
            type="button"
            onClick={() => setResult(null)}
            className="lm-press text-[11px] underline opacity-80 hover:opacity-100"
          >
            再次操作
          </button>
        </div>
      ) : (
        <div className="mt-2.5 flex flex-col gap-2">
          <input
            type="text"
            value={note}
            disabled={busy}
            onChange={(e) => setNote(e.target.value)}
            placeholder="可选：填写评审意见、批准说明或异常核查备注…"
            aria-label="处理意见或备注"
            className="w-full rounded-lg border border-[var(--lm-hairline)] bg-[var(--craft-color-surface)] px-3 py-1.5 text-[13px] text-[var(--craft-color-ink)] focus:border-[var(--lm-accent)] focus:outline-none"
          />
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              disabled={busy}
              data-testid="tga004-approve"
              onClick={() => void submit('approve')}
              className="lm-press inline-flex items-center gap-1.5 rounded-lg bg-[var(--lm-accent)] px-3 py-1.5 text-[12px] font-semibold text-white disabled:opacity-50"
            >
              <IconCheck size={13} />
              <span>
                {entry.kind === 'plan-approval'
                  ? '批准规划'
                  : entry.kind === 'decision'
                    ? '通过评审 / 确认拍板'
                    : '确认并推进'}
              </span>
            </button>
            <button
              type="button"
              disabled={busy}
              data-testid="tga004-return"
              onClick={() => void submit('return')}
              className="lm-press inline-flex items-center gap-1.5 rounded-lg border border-[var(--lm-hairline)] bg-[var(--craft-color-surface)] px-3 py-1.5 text-[12px] font-medium text-[var(--craft-color-ink)] disabled:opacity-50"
            >
              <IconX size={13} />
              <span>退回修改</span>
            </button>
            <button
              type="button"
              disabled={busy}
              data-testid="tga004-rescue"
              onClick={() => void submit('reconcile')}
              className="lm-press inline-flex items-center gap-1.5 rounded-lg border border-red-500/30 bg-red-500/10 px-3 py-1.5 text-[12px] font-medium text-red-600 dark:text-red-400 disabled:opacity-50"
            >
              <IconUnlock size={13} />
              <span>解除异常锁定</span>
            </button>
          </div>
          {errorText && (
            <div role="alert" className="inline-flex items-center gap-1.5 text-[12px] text-red-600 dark:text-red-400">
              <IconShieldAlert size={13} />
              <span>{errorText}</span>
            </div>
          )}
        </div>
      )}
    </motion.div>
  );
}
