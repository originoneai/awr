import { useEffect, useRef, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { overviewQueryOptions } from '../lib/queries';
import { useRevocation } from '../lib/revocation';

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
function IconPlus({ size = 14 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <line x1="12" y1="5" x2="12" y2="19" />
      <line x1="5" y1="12" x2="19" y2="12" />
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

interface MemberInviteButtonProps {
  projectKey: string | null;
}

export function MemberInviteButton({ projectKey }: MemberInviteButtonProps) {
  const { revoked } = useRevocation();
  const overview = useQuery({
    ...overviewQueryOptions(projectKey, revoked),
    enabled: Boolean(projectKey) && !revoked,
  });
  const [open, setOpen] = useState(false);
  const [actorName, setActorName] = useState('');
  const [role, setRole] = useState<'developer' | 'reviewer' | 'supervisor' | 'observer'>('developer');
  const [command, setCommand] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const dialogRef = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (open && !dialog.open) dialog.showModal();
    else if (!open && dialog.open) dialog.close();
  }, [open]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog || 'closedBy' in HTMLDialogElement.prototype) return;
    const onClick = (event: MouseEvent) => {
      if (event.target !== dialog) return;
      const rect = dialog.getBoundingClientRect();
      const inside =
        rect.top <= event.clientY &&
        event.clientY <= rect.top + rect.height &&
        rect.left <= event.clientX &&
        event.clientX <= rect.left + rect.width;
      if (!inside) dialog.close();
    };
    dialog.addEventListener('click', onClick);
    return () => dialog.removeEventListener('click', onClick);
  }, []);

  const handleGenerate = (e: React.FormEvent) => {
    e.preventDefault();
    const stem = actorName
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9_-]/g, '-') || 'member';
    const key = projectKey || 'awr';
    const remoteMcp = overview.data?.mcp_url;
    const origin = typeof window !== 'undefined' ? window.location.origin : 'https://team.awr.local';
    const baseMcp = typeof remoteMcp === 'string' && remoteMcp.startsWith('http')
      ? remoteMcp.replace(/\/$/, '')
      : `${origin}/v1/projects/${key}/mcp`;
    setCommand(
      `AWR_TEAM_TOKEN=<ONE_TIME_TOKEN> awr team join "${baseMcp}?actor_id=${stem}&role=${role}"`,
    );
    setCopied(false);
  };

  const handleCopy = async () => {
    if (!command) return;
    try {
      await navigator.clipboard.writeText(command);
      setCopied(true);
      setTimeout(() => setCopied(false), 1800);
    } catch {
      // Clipboard may be unavailable in restricted contexts.
    }
  };

  return (
    <>
      <button
        type="button"
        data-testid="members-invite-btn"
        onClick={() => {
          setCommand(null);
          setOpen(true);
        }}
        className="lm-press inline-flex h-[32px] items-center gap-1.5 rounded-lg bg-[var(--lm-accent)] px-3 text-[12.5px] font-semibold text-white"
      >
        <IconUserPlus size={14} />
        <span>邀请成员</span>
      </button>

      {open ? (
        <dialog
          ref={dialogRef}
          {...({ closedby: 'any' } as Record<string, string>)}
          aria-label="邀请成员并生成入组命令"
          onClose={() => setOpen(false)}
          className="lm-observer-dialog"
        >
        <div className="flex items-start justify-between gap-4 border-b border-[var(--lm-hairline)] px-5 py-4">
          <div>
            <h2 className="m-0 text-[15px] font-semibold">邀请成员（awr team join）</h2>
            <p className="mt-1 mb-0 text-[12px] text-[var(--craft-color-ink-muted)]">
              为新成员生成一次性入组命令，自动完成凭据写入、team-binding.json 与本地伴生库初始化。
            </p>
          </div>
          <button
            type="button"
            onClick={() => dialogRef.current?.close()}
            aria-label="关闭弹窗"
            className="lm-press inline-flex h-7 w-7 items-center justify-center rounded-lg text-[var(--craft-color-ink-muted)] hover:bg-black/5"
          >
            <IconX size={15} />
          </button>
        </div>

        <form onSubmit={handleGenerate} className="space-y-4 p-5">
          <div className="space-y-1.5">
            <label className="block text-[12px] font-medium text-[var(--craft-color-ink-muted)]">
              成员名称 / Actor ID
            </label>
            <input
              type="text"
              required
              value={actorName}
              onChange={(e) => setActorName(e.target.value)}
              placeholder="例如：dave"
              className="w-full rounded-lg border border-[var(--lm-hairline)] bg-transparent px-3 py-2 text-[13px] focus:border-[var(--lm-accent)] focus:outline-none"
            />
          </div>

          <div className="space-y-1.5">
            <label className="block text-[12px] font-medium text-[var(--craft-color-ink-muted)]">
              角色预设
            </label>
            <select
              value={role}
              onChange={(e) => setRole(e.target.value as typeof role)}
              className="w-full rounded-lg border border-[var(--lm-hairline)] bg-[var(--craft-color-surface,#fff)] px-3 py-2 text-[13px] focus:border-[var(--lm-accent)] focus:outline-none"
            >
              <option value="developer">developer（认领、开发、提交评审与规划建议）</option>
              <option value="reviewer">reviewer（独立评审裁决）</option>
              <option value="supervisor">supervisor（调度与异常处理）</option>
              <option value="observer">observer（只读观察）</option>
            </select>
          </div>

          <button
            type="submit"
            className="lm-press inline-flex w-full items-center justify-center gap-1.5 rounded-lg bg-[var(--lm-accent)] px-4 py-2 text-[13px] font-semibold text-white"
          >
            <IconPlus size={14} />
            <span>生成一次性入组命令</span>
          </button>

          {command && (
            <div className="rounded-xl border border-[var(--lm-hairline)] bg-black/5 p-3 dark:bg-white/5">
              <div className="flex items-center justify-between text-[11px] font-medium text-[var(--craft-color-ink-muted)]">
                <span>发给成员在项目根目录执行</span>
                <button
                  type="button"
                  onClick={() => void handleCopy()}
                  className="lm-press inline-flex items-center gap-1 text-[var(--lm-accent)]"
                >
                  {copied ? <IconCheck size={12} /> : <IconCopy size={12} />}
                  <span>{copied ? '已复制' : '复制'}</span>
                </button>
              </div>
              <pre
                data-testid="members-invite-command"
                className="mt-1.5 mb-0 whitespace-pre-wrap break-all font-mono text-[11.5px] leading-5"
              >
                {command}
              </pre>
            </div>
          )}
        </form>
        </dialog>
      ) : null}
    </>
  );
}
