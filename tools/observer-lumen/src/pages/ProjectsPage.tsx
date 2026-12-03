import { useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  Clock,
  ExternalLink,
  FileCheck2,
  GitPullRequest,
  Unlock,
  X,
} from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import type { TeamWorkItem, WorkStatus } from "../api/teamClient";
import { LightDismissDialog } from "../components/LightDismissDialog";
import { MOTION } from "../design/motion";

interface ProjectsPageProps {
  projectName: string;
  projectRevision: number;
  works: TeamWorkItem[];
  onQuickRescue: (work: TeamWorkItem) => void;
}

const STATUS_BADGE: Record<WorkStatus, { label: string; cls: string }> = {
  in_progress: {
    label: "进行中",
    cls: "bg-[var(--lm-accent-soft)] text-[var(--lm-accent)]",
  },
  review: {
    label: "待评审",
    cls: "bg-[var(--lm-warning-soft)] text-[var(--lm-warning)]",
  },
  blocked: {
    label: "异常阻塞",
    cls: "bg-[var(--lm-danger-soft)] text-[var(--lm-danger)]",
  },
  ready: {
    label: "可执行",
    cls: "bg-[var(--lm-surface-2)] text-[var(--lm-text-2)]",
  },
  completed: {
    label: "已完成",
    cls: "bg-[var(--lm-success-soft)] text-[var(--lm-success)]",
  },
};

function WorkDetailBody({
  work,
  onQuickRescue,
}: {
  work: TeamWorkItem;
  onQuickRescue: (work: TeamWorkItem) => void;
}) {
  return (
    <>
      <p className="text-[13px] leading-relaxed text-[var(--lm-text-2)]">{work.summary}</p>

      <div className="mt-4 space-y-2.5 rounded-xl bg-[var(--lm-bg)] p-3.5 text-[12px]">
        <div className="flex items-center justify-between">
          <span className="text-[var(--lm-text-3)]">负责人</span>
          <span className="font-medium text-[var(--lm-text)]">{work.owner}</span>
        </div>
        {work.agent && (
          <div className="flex items-center justify-between">
            <span className="text-[var(--lm-text-3)]">协作 Agent</span>
            <span className="font-medium text-[var(--lm-text)]">{work.agent}</span>
          </div>
        )}
        <div className="flex items-center justify-between">
          <span className="text-[var(--lm-text-3)]">已登记证据</span>
          <span className="tabular-nums inline-flex items-center gap-1 font-medium text-[var(--lm-success)]">
            <FileCheck2 size={13} /> {work.evidenceCount} 条
          </span>
        </div>
        <div className="flex items-center justify-between">
          <span className="text-[var(--lm-text-3)]">最近更新</span>
          <span className="inline-flex items-center gap-1 text-[var(--lm-text-2)]">
            <Clock size={12} /> {work.updatedAt}
          </span>
        </div>
      </div>

      <div className="mt-4 rounded-xl border border-[var(--lm-border)] px-3.5 py-3">
        <div className="text-[11px] font-semibold uppercase tracking-wide text-[var(--lm-text-3)]">
          下一步
        </div>
        <p className="mt-1 text-[12px] text-[var(--lm-text)]">{work.nextAction}</p>
      </div>

      {work.prUrl && (
        <a
          href={work.prUrl}
          target="_blank"
          rel="noreferrer"
          className="lm-press mt-4 inline-flex w-full items-center justify-center gap-1.5 rounded-xl border border-[var(--lm-border-strong)] bg-[var(--lm-surface-2)] px-3 py-2 text-[12px] font-medium text-[var(--lm-text)] hover:bg-[var(--lm-surface-hover)]"
        >
          <GitPullRequest size={14} />
          <span>打开 GitHub PR</span>
          <ExternalLink size={12} />
        </a>
      )}

      {work.hasUnknownOutcome && (
        <div className="mt-4 rounded-xl border border-[var(--lm-danger)]/30 bg-[var(--lm-danger-soft)] p-3.5">
          <div className="flex items-center gap-1.5 text-[12px] font-semibold text-[var(--lm-danger)]">
            <AlertTriangle size={14} />
            <span>存在 unknown_outcome 执行锁定</span>
          </div>
          {work.staleClaimHolder && (
            <p className="mt-1 text-[11px] text-[var(--lm-text-2)]">
              占用者：{work.staleClaimHolder}
            </p>
          )}
          <button
            type="button"
            onClick={() => onQuickRescue(work)}
            className="lm-press mt-2.5 inline-flex w-full items-center justify-center gap-1.5 rounded-lg bg-[var(--lm-danger)] px-3 py-1.5 text-[12px] font-semibold text-white"
          >
            <Unlock size={13} />
            <span>一键解除锁定并释放 Claim</span>
          </button>
        </div>
      )}

      {work.status === "completed" && (
        <div className="mt-4 inline-flex items-center gap-1.5 text-[12px] font-medium text-[var(--lm-success)]">
          <CheckCircle2 size={14} />
          <span>已完成验收并留证</span>
        </div>
      )}
    </>
  );
}

export function ProjectsPage({
  projectName,
  projectRevision,
  works,
  onQuickRescue,
}: ProjectsPageProps) {
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [mobileModalOpen, setMobileModalOpen] = useState(false);
  const selected = works.find((w) => w.id === selectedId) ?? null;

  const stats = [
    { label: "进行中", value: works.filter((w) => w.status === "in_progress").length },
    { label: "待你评审", value: works.filter((w) => w.status === "review").length },
    { label: "异常阻塞", value: works.filter((w) => w.status === "blocked").length },
    { label: "已完成", value: works.filter((w) => w.status === "completed").length },
  ];

  const handleSelect = (id: string) => {
    const isDesktop = typeof window !== "undefined" && window.innerWidth >= 1024;
    if (selectedId === id && isDesktop) {
      setSelectedId(null);
      return;
    }
    setSelectedId(id);
    if (!isDesktop) {
      setMobileModalOpen(true);
    }
  };

  return (
    <div className="flex h-full min-h-0 gap-5">
      <div className="min-w-0 flex-1 space-y-5">
        <div className="flex flex-wrap items-end justify-between gap-3">
          <div>
            <div className="flex items-center gap-2">
              <h1 className="text-[20px] font-semibold tracking-tight text-[var(--lm-text)]">
                {projectName}
              </h1>
              <span className="tabular-nums rounded-md bg-[var(--lm-surface-2)] px-2 py-0.5 font-mono text-[11px] text-[var(--lm-text-2)] ring-1 ring-[var(--lm-border)]">
                rev {projectRevision}
              </span>
            </div>
            <p className="mt-1 text-[13px] text-[var(--lm-text-2)]">
              只展示当前 GA 活跃主线任务；点击任意行查看详情、证据与救火入口。
            </p>
          </div>
        </div>

        <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
          {stats.map((s) => (
            <div
              key={s.label}
              className="rounded-2xl border border-[var(--lm-border)] bg-[var(--lm-surface)] px-4 py-3"
            >
              <div className="text-[11px] font-medium text-[var(--lm-text-3)]">{s.label}</div>
              <div className="tabular-nums mt-1 text-[22px] font-semibold text-[var(--lm-text)]">
                {s.value}
              </div>
            </div>
          ))}
        </div>

        <div className="overflow-hidden rounded-2xl border border-[var(--lm-border)] bg-[var(--lm-surface)]">
          <div className="hidden grid-cols-[124px_1fr_92px_104px] items-center gap-3 border-b border-[var(--lm-border)] bg-[var(--lm-surface-2)]/60 px-4 py-2 text-[11px] font-medium text-[var(--lm-text-3)] sm:grid">
            <span>编号</span>
            <span>任务</span>
            <span>状态</span>
            <span className="text-right">负责人</span>
          </div>
          <div className="divide-y divide-[var(--lm-border)]">
            {works.map((work) => {
              const badge = STATUS_BADGE[work.status];
              const isSelected = work.id === selectedId;
              return (
                <button
                  key={work.id}
                  type="button"
                  onClick={() => handleSelect(work.id)}
                  className={`block w-full px-4 py-3 text-left transition-colors sm:grid sm:grid-cols-[124px_1fr_92px_104px] sm:items-center sm:gap-3 ${
                    isSelected
                      ? "bg-[var(--lm-accent-soft)]/50"
                      : "hover:bg-[var(--lm-surface-2)]/70"
                  }`}
                >
                  <div className="flex items-center justify-between gap-2 sm:contents">
                    <span className="tabular-nums truncate font-mono text-[12px] font-medium text-[var(--lm-text-2)]">
                      {work.id}
                    </span>
                    <div className="flex items-center gap-2 sm:hidden">
                      <span
                        className={`inline-flex items-center rounded-md px-2 py-0.5 text-[11px] font-semibold ${badge.cls}`}
                      >
                        {badge.label}
                      </span>
                      <span className="text-[11px] text-[var(--lm-text-3)]">{work.owner}</span>
                    </div>
                  </div>
                  <div className="mt-1 min-w-0 sm:mt-0">
                    <div className="text-[13px] font-medium text-[var(--lm-text)] sm:truncate">
                      {work.title}
                    </div>
                    <div className="mt-0.5 truncate text-[11px] text-[var(--lm-text-3)]">
                      {work.track} · {work.updatedAt}
                    </div>
                  </div>
                  <div className="hidden sm:block">
                    <span
                      className={`inline-flex items-center rounded-md px-2 py-0.5 text-[11px] font-semibold ${badge.cls}`}
                    >
                      {badge.label}
                    </span>
                  </div>
                  <div className="hidden truncate text-right text-[12px] text-[var(--lm-text-2)] sm:block">
                    {work.owner}
                  </div>
                </button>
              );
            })}
          </div>
        </div>
      </div>

      <AnimatePresence>
        {selected && (
          <motion.aside
            key={selected.id}
            initial={{ opacity: 0, x: 18 }}
            animate={{ opacity: 1, x: 0 }}
            exit={{ opacity: 0, x: 14, transition: { duration: 0.14 } }}
            transition={MOTION.spring.gentle}
            aria-label="任务详情抽屉"
            className="hidden w-[360px] shrink-0 flex-col rounded-2xl border border-[var(--lm-border)] bg-[var(--lm-surface)] p-5 lg:flex"
          >
            <div className="mb-3 flex items-start justify-between gap-3">
              <div>
                <span className="tabular-nums font-mono text-[11px] font-medium text-[var(--lm-text-3)]">
                  {selected.id} · {selected.track}
                </span>
                <h2 className="mt-1 text-[15px] font-semibold text-[var(--lm-text)]">
                  {selected.title}
                </h2>
              </div>
              <button
                type="button"
                onClick={() => setSelectedId(null)}
                aria-label="关闭详情"
                className="lm-press inline-flex h-7 w-7 items-center justify-center rounded-lg text-[var(--lm-text-2)] hover:bg-[var(--lm-surface-2)]"
              >
                <X size={15} />
              </button>
            </div>
            <WorkDetailBody work={selected} onQuickRescue={onQuickRescue} />
          </motion.aside>
        )}
      </AnimatePresence>

      <LightDismissDialog
        open={Boolean(selected && mobileModalOpen)}
        title={selected ? `${selected.id} · ${selected.title}` : "任务详情"}
        description={selected ? `${selected.track} · ${selected.updatedAt}` : undefined}
        onClose={() => setMobileModalOpen(false)}
      >
        {selected && <WorkDetailBody work={selected} onQuickRescue={onQuickRescue} />}
      </LightDismissDialog>
    </div>
  );
}
