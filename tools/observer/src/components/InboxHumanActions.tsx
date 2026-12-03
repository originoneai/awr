import { useState } from 'react';
import { Check, ShieldAlert, Unlock, X } from 'lucide-react';
import { motion } from 'motion/react';
import { MOTION } from '../design/motion';
import { ApiError, apiPost } from '../lib/api';
import type { InboxEntry } from '../lib/inbox-model';

type HumanActionEntry = Pick<InboxEntry, 'key' | 'kind' | 'projectKey' | 'taskId'>;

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
): { op: string; label: string; wireDecision: string } {
  if (decision === 'reconcile') {
    return { op: 'execution.reconcile', label: '已解除异常锁定并释放 Claim', wireDecision: 'reconcile' };
  }
  if (entry.kind === 'plan-approval') {
    return decision === 'approve'
      ? { op: 'planning.approve', label: '已批准规划建议', wireDecision: 'accept' }
      : { op: 'planning.reject', label: '已退回规划建议', wireDecision: 'return' };
  }
  if (entry.kind === 'decision') {
    return decision === 'approve'
      ? { op: 'review.decide', label: '已通过评审 / 拍板确认', wireDecision: 'accept' }
      : { op: 'review.decide', label: '已退回修改', wireDecision: 'return' };
  }
  return decision === 'approve'
    ? { op: 'decision.respond', label: '已确认答复并推进', wireDecision: 'accept' }
    : { op: 'decision.respond', label: '已打回补充信息', wireDecision: 'return' };
}

export function InboxHumanActions({ entry }: InboxHumanActionsProps) {
  const [note, setNote] = useState('');
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<ActionResult | null>(null);
  const [errorText, setErrorText] = useState<string | null>(null);

  const submit = async (decision: 'approve' | 'return' | 'reconcile') => {
    setBusy(true);
    setErrorText(null);
    const { op, label, wireDecision } = mapActionToOp(entry, decision);
    const requestId = `tga004-${entry.key}-${Date.now()}`;
    const trimmed = note.trim();
    try {
      await apiPost('/api/team/action', {
        project: entry.projectKey,
        action: decision,
        request_id: requestId,
        work_key: entry.taskId ?? entry.key,
        command: {
          protocol_version: 1,
          request_id: requestId,
          op,
          work_id: entry.taskId ?? entry.key,
          decision: wireDecision,
          note: trimmed || label,
        },
      });
      setResult({ mode: 'live', label, op, note: trimmed });
      setNote('');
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
      className="mt-4 rounded-xl border border-[var(--lm-hairline)] bg-[var(--craft-color-surface-subtle,rgba(15,23,42,0.03))] p-3.5"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-[12px] font-semibold text-[var(--craft-color-ink)]">
          直接处理（AWR-TGA-004 人类写闭环）
        </span>
        <span className="text-[11px] text-[var(--craft-color-ink-muted)]">
          通过权限校验并写入 Team 审计记录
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
            className="w-full rounded-lg border border-[var(--lm-hairline)] bg-[var(--craft-color-surface,#fff)] px-3 py-1.5 text-[13px] text-[var(--craft-color-ink)] focus:border-[var(--lm-accent)] focus:outline-none"
          />
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              disabled={busy}
              data-testid="tga004-approve"
              onClick={() => void submit('approve')}
              className="lm-press inline-flex items-center gap-1.5 rounded-lg bg-[var(--lm-accent)] px-3 py-1.5 text-[12px] font-semibold text-white disabled:opacity-50"
            >
              <Check size={13} aria-hidden="true" />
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
              className="lm-press inline-flex items-center gap-1.5 rounded-lg border border-[var(--lm-hairline)] bg-[var(--craft-color-surface,#fff)] px-3 py-1.5 text-[12px] font-medium text-[var(--craft-color-ink)] disabled:opacity-50"
            >
              <X size={13} aria-hidden="true" />
              <span>退回修改</span>
            </button>
            <button
              type="button"
              disabled={busy}
              data-testid="tga004-rescue"
              onClick={() => void submit('reconcile')}
              className="lm-press inline-flex items-center gap-1.5 rounded-lg border border-red-500/30 bg-red-500/10 px-3 py-1.5 text-[12px] font-medium text-red-600 dark:text-red-400 disabled:opacity-50"
            >
              <Unlock size={13} aria-hidden="true" />
              <span>解除异常锁定</span>
            </button>
          </div>
          {errorText && (
            <div role="alert" className="inline-flex items-center gap-1.5 text-[12px] text-red-600 dark:text-red-400">
              <ShieldAlert size={13} aria-hidden="true" />
              <span>{errorText}</span>
            </div>
          )}
        </div>
      )}
    </motion.div>
  );
}
