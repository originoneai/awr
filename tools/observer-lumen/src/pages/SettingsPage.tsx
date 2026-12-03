import { useState } from "react";
import { Check, Copy, Monitor, Moon, Plus, ShieldOff, Sun, UserPlus } from "lucide-react";
import type { TeamMember } from "../api/teamClient";
import { LightDismissDialog } from "../components/LightDismissDialog";
import type { ThemePreference } from "../lib/theme";

interface SettingsPageProps {
  projectKey: string;
  serverUrl: string;
  mode: "demo" | "live";
  theme: ThemePreference;
  members: TeamMember[];
  onThemeChange: (pref: ThemePreference) => void;
  onModeToggle: (mode: "demo" | "live") => void;
  onInviteMember: (name: string, role: TeamMember["role"]) => string;
  onRevokeMember: (memberId: string) => void;
}

export function SettingsPage({
  projectKey,
  serverUrl,
  mode,
  theme,
  members,
  onThemeChange,
  onModeToggle,
  onInviteMember,
  onRevokeMember,
}: SettingsPageProps) {
  const [inviteOpen, setInviteOpen] = useState(false);
  const [inviteName, setInviteName] = useState("");
  const [inviteRole, setInviteRole] = useState<TeamMember["role"]>("developer");
  const [generatedCmd, setGeneratedCmd] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const handleCreateInvite = (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = inviteName.trim();
    if (!trimmed) return;
    const cmd = onInviteMember(trimmed, inviteRole);
    setGeneratedCmd(cmd);
    setInviteName("");
    setCopied(false);
  };

  const handleCopy = async () => {
    if (!generatedCmd) return;
    try {
      await navigator.clipboard.writeText(generatedCmd);
      setCopied(true);
      setTimeout(() => setCopied(false), 1800);
    } catch {
      // Clipboard may be unavailable in restricted contexts.
    }
  };

  return (
    <div className="mx-auto max-w-[680px] space-y-6">
      <div>
        <h1 className="text-[20px] font-semibold tracking-tight text-[var(--lm-text)]">
          成员、凭据与偏好设置
        </h1>
        <p className="mt-1 text-[13px] text-[var(--lm-text-2)]">
          签发一次性 <code className="font-mono text-[12px]">awr team join</code> 入组命令、管理角色与吊销凭据（AWR-TGA-004）。
        </p>
      </div>

      <section className="rounded-2xl border border-[var(--lm-border)] bg-[var(--lm-surface)] p-5">
        <div className="flex items-center justify-between gap-3">
          <div>
            <h2 className="text-[14px] font-semibold text-[var(--lm-text)]">成员与 Agent 凭据</h2>
            <p className="mt-0.5 text-[12px] text-[var(--lm-text-2)]">
              每个成员使用独立凭据接入，Agent 仅获得明确委托，不自动继承管理员权限。
            </p>
          </div>
          <button
            type="button"
            onClick={() => {
              setGeneratedCmd(null);
              setInviteOpen(true);
            }}
            className="lm-press inline-flex shrink-0 items-center gap-1.5 rounded-xl bg-[var(--lm-accent)] px-3 py-1.5 text-[12px] font-semibold text-white"
          >
            <UserPlus size={13} />
            <span>邀请成员</span>
          </button>
        </div>

        <div className="mt-4 divide-y divide-[var(--lm-border)] rounded-xl border border-[var(--lm-border)]">
          {members.map((m) => (
            <div key={m.id} className="flex items-center justify-between gap-3 px-3.5 py-2.5">
              <div className="min-w-0">
                <div className="flex items-center gap-2">
                  <span className="text-[13px] font-medium text-[var(--lm-text)]">{m.name}</span>
                  <span className="rounded bg-[var(--lm-surface-2)] px-1.5 py-0.5 text-[11px] font-medium text-[var(--lm-text-2)]">
                    {m.role}
                  </span>
                  {m.status === "revoked" && (
                    <span className="rounded bg-[var(--lm-danger-soft)] px-1.5 py-0.5 text-[11px] font-semibold text-[var(--lm-danger)]">
                      已吊销
                    </span>
                  )}
                </div>
                <div className="mt-0.5 truncate text-[11px] text-[var(--lm-text-3)]">
                  客户端：{m.agentClients.length > 0 ? m.agentClients.join(", ") : "待通过 awr team join 绑定"}
                </div>
              </div>

              {m.status === "active" && m.role !== "administrator" && (
                <button
                  type="button"
                  onClick={() => onRevokeMember(m.id)}
                  className="lm-press inline-flex shrink-0 items-center gap-1 rounded-lg border border-[var(--lm-border)] px-2.5 py-1 text-[11px] font-medium text-[var(--lm-danger)] hover:bg-[var(--lm-danger-soft)]"
                >
                  <ShieldOff size={12} />
                  <span>吊销凭据</span>
                </button>
              )}
            </div>
          ))}
        </div>
      </section>

      <section className="rounded-2xl border border-[var(--lm-border)] bg-[var(--lm-surface)] p-5 space-y-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 className="text-[14px] font-semibold text-[var(--lm-text)]">外观主题</h2>
            <p className="mt-0.5 text-[12px] text-[var(--lm-text-2)]">
              默认跟随操作系统，支持手动固定浅色或深色。
            </p>
          </div>
          <div className="inline-flex rounded-xl bg-[var(--lm-surface-2)] p-0.5 ring-1 ring-[var(--lm-border)]">
            {(
              [
                { id: "system", label: "跟随系统", icon: Monitor },
                { id: "light", label: "浅色", icon: Sun },
                { id: "dark", label: "深色", icon: Moon },
              ] as const
            ).map(({ id, label, icon: Icon }) => (
              <button
                key={id}
                type="button"
                aria-pressed={theme === id}
                onClick={() => onThemeChange(id)}
                className={`lm-press inline-flex items-center gap-1.5 rounded-[10px] px-2.5 py-1.5 text-[12px] font-medium ${
                  theme === id
                    ? "bg-[var(--lm-surface)] text-[var(--lm-text)] shadow-2xs ring-1 ring-[var(--lm-border-strong)]"
                    : "text-[var(--lm-text-2)]"
                }`}
              >
                <Icon size={13} />
                <span>{label}</span>
              </button>
            ))}
          </div>
        </div>

        <div className="flex flex-wrap items-center justify-between gap-3 border-t border-[var(--lm-border)] pt-4">
          <div>
            <h2 className="text-[14px] font-semibold text-[var(--lm-text)]">数据源模式</h2>
            <p className="mt-0.5 text-[12px] text-[var(--lm-text-2)]">
              当前项目：<code className="font-mono">{projectKey}</code> · {serverUrl}
            </p>
          </div>
          <div className="inline-flex rounded-xl bg-[var(--lm-surface-2)] p-0.5 ring-1 ring-[var(--lm-border)]">
            {(["demo", "live"] as const).map((m) => (
              <button
                key={m}
                type="button"
                aria-pressed={mode === m}
                onClick={() => onModeToggle(m)}
                className={`lm-press rounded-[10px] px-3 py-1.5 text-[12px] font-medium ${
                  mode === m
                    ? "bg-[var(--lm-surface)] text-[var(--lm-text)] shadow-2xs ring-1 ring-[var(--lm-border-strong)]"
                    : "text-[var(--lm-text-2)]"
                }`}
              >
                {m === "demo" ? "演示沙盒" : "同源 Live API"}
              </button>
            ))}
          </div>
        </div>
      </section>

      <LightDismissDialog
        open={inviteOpen}
        title="签发成员邀请与一键入组命令"
        description="新成员在本地项目根目录执行生成的命令即可完成凭据写入、team-binding.json 与本地伴生库初始化。"
        onClose={() => setInviteOpen(false)}
      >
        <form onSubmit={handleCreateInvite} className="space-y-4">
          <div className="space-y-1.5">
            <label className="block text-[12px] font-medium text-[var(--lm-text-2)]">
              成员名称 / Actor ID
            </label>
            <input
              type="text"
              required
              value={inviteName}
              onChange={(e) => setInviteName(e.target.value)}
              placeholder="例如：dave"
              className="w-full rounded-xl border border-[var(--lm-border)] bg-[var(--lm-bg)] px-3 py-2 text-[13px] text-[var(--lm-text)] focus:border-[var(--lm-accent)] focus:outline-none"
            />
          </div>

          <div className="space-y-1.5">
            <label className="block text-[12px] font-medium text-[var(--lm-text-2)]">
              角色预设
            </label>
            <select
              value={inviteRole}
              onChange={(e) => setInviteRole(e.target.value as TeamMember["role"])}
              className="w-full rounded-xl border border-[var(--lm-border)] bg-[var(--lm-bg)] px-3 py-2 text-[13px] text-[var(--lm-text)] focus:border-[var(--lm-accent)] focus:outline-none"
            >
              <option value="developer">developer（认领、开发、提交评审与规划建议）</option>
              <option value="reviewer">reviewer（独立评审裁决）</option>
              <option value="supervisor">supervisor（调度与异常处理）</option>
              <option value="observer">observer（只读观察）</option>
            </select>
          </div>

          <button
            type="submit"
            className="lm-press inline-flex w-full items-center justify-center gap-1.5 rounded-xl bg-[var(--lm-accent)] px-4 py-2 text-[13px] font-semibold text-white"
          >
            <Plus size={14} />
            <span>生成 awr team join 命令</span>
          </button>

          {generatedCmd && (
            <div className="rounded-xl border border-[var(--lm-border-strong)] bg-[var(--lm-bg)] p-3">
              <div className="flex items-center justify-between text-[11px] font-medium text-[var(--lm-text-3)]">
                <span>发给成员的一次性入组命令</span>
                <button
                  type="button"
                  onClick={() => void handleCopy()}
                  className="lm-press inline-flex items-center gap-1 text-[var(--lm-accent)]"
                >
                  {copied ? <Check size={12} /> : <Copy size={12} />}
                  <span>{copied ? "已复制" : "复制"}</span>
                </button>
              </div>
              <pre className="mt-1.5 whitespace-pre-wrap break-all font-mono text-[11.5px] leading-5 text-[var(--lm-text)]">
                {generatedCmd}
              </pre>
            </div>
          )}
        </form>
      </LightDismissDialog>
    </div>
  );
}
