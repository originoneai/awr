import { useEffect, useState } from "react";
import {
  CheckCircle2,
  Command,
  FolderKanban,
  Inbox,
  Layers,
  Settings,
  ShieldCheck,
} from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import {
  INITIAL_DEMO_STATE,
  dispatchLiveTeamCommand,
  type InboxItem,
  type TeamMember,
  type TeamWorkItem,
  type TeamWorkspaceState,
} from "./api/teamClient";
import { LightDismissDialog } from "./components/LightDismissDialog";
import { MOTION } from "./design/motion";
import { applyThemePreference, readThemePreference, type ThemePreference } from "./lib/theme";
import { InboxPage } from "./pages/InboxPage";
import { ProjectsPage } from "./pages/ProjectsPage";
import { SettingsPage } from "./pages/SettingsPage";

type NavPage = "inbox" | "projects" | "settings";

export function App() {
  const [state, setState] = useState<TeamWorkspaceState>(INITIAL_DEMO_STATE);
  const [page, setPage] = useState<NavPage>("inbox");
  const [theme, setTheme] = useState<ThemePreference>(() => readThemePreference());
  const [cmdOpen, setCmdOpen] = useState(false);
  const [toast, setToast] = useState<string | null>(null);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setCmdOpen((v) => !v);
      } else if (e.key === "Escape" && page === "settings" && !cmdOpen) {
        setPage("inbox");
      }
    };
    const onStorage = (e: StorageEvent) => {
      if (e.key === "color-scheme") {
        const next = readThemePreference();
        setTheme(next);
        applyThemePreference(next);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("storage", onStorage);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("storage", onStorage);
    };
  }, [page, cmdOpen]);

  const showToast = (msg: string) => {
    setToast(msg);
    setTimeout(() => {
      setToast((cur) => (cur === msg ? null : cur));
    }, 3200);
  };

  const handleThemeChange = (pref: ThemePreference) => {
    setTheme(pref);
    applyThemePreference(pref);
  };

  const handleResolveInbox = async (
    item: InboxItem,
    decision: "approve" | "return" | "reconcile",
    note: string,
  ) => {
    const op =
      item.kind === "review_decision"
        ? "review.decide"
        : item.kind === "execution_rescue"
          ? "execution.reconcile"
          : item.kind === "reconcile_publish"
            ? "planning.publish"
            : "planning.approve";

    if (state.mode === "live") {
      const res = await dispatchLiveTeamCommand(state.projectKey, {
        request_id: `obs-${item.id}-${Date.now()}`,
        op,
        work_id: item.workId,
        decision: decision === "approve" ? "accept" : decision,
        note,
      });
      if (!res.ok) {
        showToast(`远端提交失败（${res.error}），请确认已登录同源会话。`);
        return;
      }
    }

    const label =
      decision === "reconcile"
        ? "已解除锁定并释放 Claim"
        : decision === "approve"
          ? "已批准通过"
          : "已退回修改";

    setState((prev) => ({
      ...prev,
      projectRevision: prev.projectRevision + 1,
      inbox: prev.inbox.map((x) =>
        x.id === item.id ? { ...x, resolved: { decision: label, note, at: "刚刚" } } : x,
      ),
      works: prev.works.map((w) => {
        if (w.id !== item.workId) return w;
        if (decision === "reconcile") {
          return {
            ...w,
            status: "ready",
            hasUnknownOutcome: false,
            staleClaimHolder: undefined,
            nextAction: "执行锁已解除，可重新认领执行",
            updatedAt: "刚刚",
          };
        }
        if (decision === "approve" && item.kind === "review_decision") {
          return { ...w, status: "completed", nextAction: "已完成评审并留证", updatedAt: "刚刚" };
        }
        if (decision === "return") {
          return { ...w, status: "in_progress", nextAction: note || "按评审意见返工", updatedAt: "刚刚" };
        }
        return w;
      }),
      auditLog: [
        {
          id: `AUD-${Date.now()}`,
          op,
          summary: `${item.workId} · ${label}${note ? `（${note}）` : ""}`,
          actor: "Alice (Web)",
          at: "刚刚",
        },
        ...prev.auditLog,
      ],
    }));
    showToast(`${item.workId}：${label}`);
  };

  const handleQuickRescue = (work: TeamWorkItem) => {
    const matching = state.inbox.find(
      (i) => i.workId === work.id && i.kind === "execution_rescue" && !i.resolved,
    );
    if (matching) {
      void handleResolveInbox(matching, "reconcile", "从任务详情抽屉快捷解除锁定");
      return;
    }
    setState((prev) => ({
      ...prev,
      projectRevision: prev.projectRevision + 1,
      works: prev.works.map((w) =>
        w.id === work.id
          ? {
              ...w,
              status: "ready",
              hasUnknownOutcome: false,
              staleClaimHolder: undefined,
              updatedAt: "刚刚",
            }
          : w,
      ),
    }));
    showToast(`${work.id}：已解除锁定并释放 Claim`);
  };

  const handleInviteMember = (name: string, role: TeamMember["role"]): string => {
    const actor = name.toLowerCase().replace(/[^a-z0-9_-]/g, "-") || "member";
    const newMember: TeamMember = {
      id: `actor-${actor}-${Date.now()}`,
      name,
      role,
      agentClients: [],
      status: "active",
    };
    setState((prev) => ({
      ...prev,
      members: [...prev.members, newMember],
      auditLog: [
        {
          id: `AUD-${Date.now()}`,
          op: "access.invite",
          summary: `为 ${name} (${role}) 签发一次性入组凭据`,
          actor: "Alice (Web)",
          at: "刚刚",
        },
        ...prev.auditLog,
      ],
    }));
    showToast(`已为 ${name} 生成一次性入组命令`);
    return `AWR_TEAM_TOKEN=<ONE_TIME_TOKEN> awr team join "${state.serverUrl}/v1/projects/${state.projectKey}/mcp?actor_id=${actor}"`;
  };

  const handleRevokeMember = (memberId: string) => {
    const target = state.members.find((m) => m.id === memberId);
    setState((prev) => ({
      ...prev,
      members: prev.members.map((m) => (m.id === memberId ? { ...m, status: "revoked" } : m)),
    }));
    if (target) showToast(`已吊销 ${target.name} 的团队凭据`);
  };

  const pendingInboxCount = state.inbox.filter((i) => !i.resolved).length;
  const navItems: Array<{ id: NavPage; label: string; icon: typeof Inbox; badge?: number }> = [
    { id: "inbox", label: "待处理", icon: Inbox, badge: pendingInboxCount },
    { id: "projects", label: "项目与任务", icon: FolderKanban },
    { id: "settings", label: "成员与设置", icon: Settings },
  ];

  return (
    <div className="flex h-full min-h-0 bg-[var(--lm-bg)] text-[var(--lm-text)]">
      <aside className="hidden w-[228px] shrink-0 flex-col border-r border-[var(--lm-border)] bg-[var(--lm-sidebar)] p-3 md:flex">
        <div className="flex items-center justify-between px-2 py-1.5">
          <div className="flex items-center gap-2">
            <div className="flex h-7 w-7 items-center justify-center rounded-lg bg-[var(--lm-accent-soft)] text-[var(--lm-accent)]">
              <Layers size={15} />
            </div>
            <div>
              <div className="text-[13px] font-semibold leading-none text-[var(--lm-text)]">
                AWR Team
              </div>
              <div className="mt-0.5 text-[10px] text-[var(--lm-text-3)]">
                {state.mode === "demo" ? "Demo 沙盒" : "Live 同源"}
              </div>
            </div>
          </div>
          <button
            type="button"
            onClick={() => setCmdOpen(true)}
            aria-label="打开全局命令面板"
            className="lm-press inline-flex items-center gap-0.5 rounded-md border border-[var(--lm-border)] bg-[var(--lm-surface)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--lm-text-3)] hover:text-[var(--lm-text)]"
          >
            <Command size={10} />K
          </button>
        </div>

        <nav className="mt-4 flex-1 space-y-1" aria-label="主导航">
          {navItems.map(({ id, label, icon: Icon, badge }) => {
            const active = page === id;
            return (
              <button
                key={id}
                type="button"
                onClick={() => setPage(id)}
                className={`lm-press relative flex w-full items-center justify-between rounded-xl px-2.5 py-2 text-[13px] font-medium ${
                  active
                    ? "text-[var(--lm-text)]"
                    : "text-[var(--lm-text-2)] hover:bg-[var(--lm-surface-2)] hover:text-[var(--lm-text)]"
                }`}
              >
                {active && (
                  <motion.span
                    layoutId="obs-nav-active"
                    transition={MOTION.spring.snappy}
                    className="absolute inset-0 -z-0 rounded-xl bg-[var(--lm-surface)] shadow-2xs ring-1 ring-[var(--lm-border)]"
                  />
                )}
                <span className="relative z-10 inline-flex items-center gap-2">
                  <Icon size={15} aria-hidden="true" />
                  <span>{label}</span>
                </span>
                {badge !== undefined && badge > 0 && (
                  <span className="tabular-nums relative z-10 rounded-full bg-[var(--lm-accent)] px-1.5 py-0.5 text-[10px] font-semibold text-white">
                    {badge}
                  </span>
                )}
              </button>
            );
          })}
        </nav>

        <div className="mt-3 rounded-xl border border-[var(--lm-border)] bg-[var(--lm-surface)] p-3">
          <div className="flex items-center gap-1.5 text-[11px] font-semibold text-[var(--lm-text-2)]">
            <ShieldCheck size={13} className="text-[var(--lm-success)]" />
            <span>最近审计 ({state.auditLog.length})</span>
          </div>
          <div className="mt-2 space-y-1.5">
            {state.auditLog.slice(0, 2).map((a) => (
              <div key={a.id} className="truncate text-[11px] text-[var(--lm-text-3)]" title={a.summary}>
                {a.summary}
              </div>
            ))}
          </div>
        </div>
      </aside>

      <div className="flex min-w-0 flex-1 flex-col">
        <header className="flex items-center justify-between border-b border-[var(--lm-border)] bg-[var(--lm-surface)] px-4 py-2.5 md:hidden">
          <span className="text-[14px] font-semibold">AWR Team</span>
          <div className="flex items-center gap-1">
            {navItems.map(({ id, label }) => (
              <button
                key={id}
                type="button"
                onClick={() => setPage(id)}
                className={`rounded-lg px-2.5 py-1 text-[12px] font-medium ${
                  page === id
                    ? "bg-[var(--lm-accent-soft)] text-[var(--lm-accent)]"
                    : "text-[var(--lm-text-2)]"
                }`}
              >
                {label}
              </button>
            ))}
          </div>
        </header>

        <main className="min-h-0 flex-1 overflow-y-auto px-4 py-6 sm:px-8">
          <AnimatePresence mode="wait">
            <motion.div
              key={page}
              initial={{ opacity: 0, y: 4 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -3, transition: { duration: 0.1 } }}
              transition={{ duration: MOTION.duration.fast, ease: MOTION.ease.appleOut }}
              className="h-full"
            >
              {page === "inbox" && (
                <InboxPage items={state.inbox} onResolve={handleResolveInbox} />
              )}
              {page === "projects" && (
                <ProjectsPage
                  projectName={state.projectName}
                  projectRevision={state.projectRevision}
                  works={state.works}
                  onQuickRescue={handleQuickRescue}
                />
              )}
              {page === "settings" && (
                <SettingsPage
                  projectKey={state.projectKey}
                  serverUrl={state.serverUrl}
                  mode={state.mode}
                  theme={theme}
                  members={state.members}
                  onThemeChange={handleThemeChange}
                  onModeToggle={(m) => {
                    setState((prev) => ({ ...prev, mode: m }));
                    showToast(m === "live" ? "已切换为同源 Live API 模式" : "已切换为演示沙盒模式");
                  }}
                  onInviteMember={handleInviteMember}
                  onRevokeMember={handleRevokeMember}
                />
              )}
            </motion.div>
          </AnimatePresence>
        </main>
      </div>

      <AnimatePresence>
        {toast && (
          <motion.div
            role="status"
            initial={{ opacity: 0, y: 12, scale: 0.97 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 8, scale: 0.97, transition: { duration: 0.14 } }}
            transition={MOTION.spring.snappy}
            className="fixed right-5 bottom-5 z-50 inline-flex items-center gap-2 rounded-xl border border-[var(--lm-border-strong)] bg-[var(--lm-surface)] px-4 py-2.5 text-[12.5px] font-medium text-[var(--lm-text)] shadow-lg"
          >
            <CheckCircle2 size={14} className="text-[var(--lm-success)]" />
            <span>{toast}</span>
          </motion.div>
        )}
      </AnimatePresence>

      <LightDismissDialog
        open={cmdOpen}
        title="快捷跳转 (⌘K)"
        description="按 Esc 或点击遮罩任意处关闭"
        onClose={() => setCmdOpen(false)}
      >
        <div className="space-y-1.5">
          {navItems.map(({ id, label, icon: Icon }) => (
            <button
              key={id}
              type="button"
              onClick={() => {
                setPage(id);
                setCmdOpen(false);
              }}
              className="lm-press flex w-full items-center gap-2.5 rounded-xl px-3 py-2 text-left text-[13px] font-medium text-[var(--lm-text)] hover:bg-[var(--lm-surface-2)]"
            >
              <Icon size={15} className="text-[var(--lm-text-2)]" />
              <span>跳转到「{label}」</span>
            </button>
          ))}
        </div>
      </LightDismissDialog>
    </div>
  );
}
export default App;
