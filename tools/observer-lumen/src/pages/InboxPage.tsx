import { useState } from "react";
import {
  AlertTriangle,
  Check,
  ExternalLink,
  FileDiff,
  GitPullRequest,
  ShieldCheck,
  Unlock,
  X,
} from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import type { InboxItem } from "../api/teamClient";
import { MOTION } from "../design/motion";

interface InboxPageProps {
  items: InboxItem[];
  onResolve: (item: InboxItem, decision: "approve" | "return" | "reconcile", note: string) => void;
}

const KIND_META: Record<
  InboxItem["kind"],
  { label: string; colorClass: string; icon: typeof GitPullRequest }
> = {
  review_decision: {
    label: "独立评审",
    colorClass: "bg-[var(--lm-accent-soft)] text-[var(--lm-accent)]",
    icon: GitPullRequest,
  },
  planning_approval: {
    label: "规划建议",
    colorClass: "bg-[var(--lm-success-soft)] text-[var(--lm-success)]",
    icon: FileDiff,
  },
  execution_rescue: {
    label: "异常救火",
    colorClass: "bg-[var(--lm-danger-soft)] text-[var(--lm-danger)]",
    icon: AlertTriangle,
  },
  reconcile_publish: {
    label: "对账导入",
    colorClass: "bg-[var(--lm-warning-soft)] text-[var(--lm-warning)]",
    icon: ShieldCheck,
  },
};

export function InboxPage({ items, onResolve }: InboxPageProps) {
  const [notes, setNotes] = useState<Record<string, string>>({});
  const [filter, setFilter] = useState<"pending" | "all">("pending");

  const visible = items.filter((item) => (filter === "pending" ? !item.resolved : true));
  const pendingCount = items.filter((i) => !i.resolved).length;

  return (
    <div className="mx-auto max-w-4xl space-y-6">
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div>
          <h1 className="text-[20px] font-semibold tracking-tight text-[var(--lm-text)]">
            需要你处理
          </h1>
          <p className="mt-1 text-[13px] text-[var(--lm-text-2)]">
            人类决策与异常救火闭环（AWR-TGA-004）：所有操作直通 Team 权限校验并记入不可变审计日志。
          </p>
        </div>

        <div className="inline-flex rounded-xl bg-[var(--lm-surface-2)] p-0.5 ring-1 ring-[var(--lm-border)]">
          {(["pending", "all"] as const).map((tab) => {
            const active = filter === tab;
            return (
              <button
                key={tab}
                type="button"
                onClick={() => setFilter(tab)}
                className={`lm-press relative z-10 rounded-[10px] px-3 py-1.5 text-[12px] font-medium ${
                  active ? "text-[var(--lm-text)]" : "text-[var(--lm-text-2)]"
                }`}
              >
                {active && (
                  <motion.span
                    layoutId="inbox-filter-pill"
                    transition={MOTION.spring.snappy}
                    className="absolute inset-0 -z-10 rounded-[10px] bg-[var(--lm-surface)] shadow-2xs ring-1 ring-[var(--lm-border-strong)]"
                  />
                )}
                {tab === "pending" ? `待处理 (${pendingCount})` : `全部 (${items.length})`}
              </button>
            );
          })}
        </div>
      </div>

      {visible.length === 0 ? (
        <div className="rounded-2xl border border-[var(--lm-border)] bg-[var(--lm-surface)] px-6 py-12 text-center">
          <div className="mx-auto flex h-10 w-10 items-center justify-center rounded-xl bg-[var(--lm-success-soft)] text-[var(--lm-success)]">
            <Check size={18} />
          </div>
          <p className="mt-3 text-[14px] font-medium text-[var(--lm-text)]">
            当前没有阻塞在你这里的审批或异常项
          </p>
          <p className="mt-1 text-[12px] text-[var(--lm-text-2)]">
            团队 Agent 正在按既定台账自主推进；需要你拍板时会通过 Event Outbox 与 Tellme 实时通知。
          </p>
        </div>
      ) : (
        <div className="space-y-3">
          <AnimatePresence initial={false}>
            {visible.map((item) => {
              const meta = KIND_META[item.kind];
              const Icon = meta.icon;
              const note = notes[item.id] ?? "";
              return (
                <motion.article
                  key={item.id}
                  layout="position"
                  initial={{ opacity: 0, y: 6 }}
                  animate={{ opacity: 1, y: 0 }}
                  exit={{ opacity: 0, y: -4, transition: { duration: 0.14 } }}
                  transition={{ duration: MOTION.duration.base, ease: MOTION.ease.appleOut }}
                  className="rounded-2xl border border-[var(--lm-border)] bg-[var(--lm-surface)] p-4 sm:p-5"
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-center gap-2">
                      <span
                        className={`inline-flex items-center gap-1.5 rounded-md px-2 py-0.5 text-[11px] font-semibold ${meta.colorClass}`}
                      >
                        <Icon size={12} aria-hidden="true" />
                        {meta.label}
                      </span>
                      <span className="tabular-nums rounded bg-[var(--lm-surface-2)] px-2 py-0.5 font-mono text-[11px] text-[var(--lm-text-2)]">
                        {item.workId}
                      </span>
                      <span className="text-[12px] text-[var(--lm-text-3)]">
                        {item.requestedBy}
                      </span>
                    </div>
                    <span className="tabular-nums text-[12px] text-[var(--lm-text-3)]">
                      {item.createdAt}
                    </span>
                  </div>

                  <h2 className="mt-2.5 text-[15px] font-semibold text-[var(--lm-text)]">
                    {item.title}
                  </h2>
                  <p className="mt-1 text-[13px] leading-relaxed text-[var(--lm-text-2)]">
                    {item.summary}
                  </p>

                  {item.diffPreview && item.diffPreview.length > 0 && (
                    <pre className="mt-3 whitespace-pre-wrap break-words rounded-xl border border-[var(--lm-border)] bg-[var(--lm-bg)] px-3.5 py-2.5 font-mono text-[12px] leading-5 text-[var(--lm-text-2)]">
                      {item.diffPreview.join("\n")}
                    </pre>
                  )}

                  {item.prUrl && (
                    <a
                      href={item.prUrl}
                      target="_blank"
                      rel="noreferrer"
                      className="mt-2.5 inline-flex items-center gap-1 text-[12px] font-medium text-[var(--lm-accent)] hover:underline"
                    >
                      <span>查看关联 PR</span>
                      <ExternalLink size={12} aria-hidden="true" />
                    </a>
                  )}

                  {item.resolved ? (
                    <div className="mt-4 flex items-center justify-between rounded-xl bg-[var(--lm-surface-2)] px-3.5 py-2 text-[12px] text-[var(--lm-text-2)]">
                      <span>
                        已处理：<strong className="text-[var(--lm-text)]">{item.resolved.decision}</strong>
                        {item.resolved.note ? ` · ${item.resolved.note}` : ""}
                      </span>
                      <span className="tabular-nums text-[var(--lm-text-3)]">{item.resolved.at}</span>
                    </div>
                  ) : (
                    <div className="mt-4 flex flex-col gap-2.5 border-t border-[var(--lm-border)] pt-3.5 sm:flex-row sm:items-center">
                      <input
                        type="text"
                        value={note}
                        onChange={(e) =>
                          setNotes((prev) => ({ ...prev, [item.id]: e.target.value }))
                        }
                        placeholder={
                          item.kind === "execution_rescue"
                            ? "可选：填写核查原因（如：已确认远端进程已终止）"
                            : "可选：填写评审意见或批准说明…"
                        }
                        className="min-w-0 flex-1 rounded-xl border border-[var(--lm-border)] bg-[var(--lm-bg)] px-3 py-1.5 text-[13px] text-[var(--lm-text)] placeholder:text-[var(--lm-text-3)] focus:border-[var(--lm-accent)] focus:outline-none"
                      />
                      <div className="flex shrink-0 items-center gap-2">
                        {item.kind === "execution_rescue" ? (
                          <button
                            type="button"
                            onClick={() => onResolve(item, "reconcile", note)}
                            className="lm-press inline-flex items-center gap-1.5 rounded-xl bg-[var(--lm-danger)] px-3.5 py-1.5 text-[12px] font-semibold text-white"
                          >
                            <Unlock size={13} aria-hidden="true" />
                            <span>解除锁定并释放 Claim</span>
                          </button>
                        ) : (
                          <>
                            <button
                              type="button"
                              onClick={() => onResolve(item, "approve", note)}
                              className="lm-press inline-flex items-center gap-1.5 rounded-xl bg-[var(--lm-accent)] px-3.5 py-1.5 text-[12px] font-semibold text-white"
                            >
                              <Check size={13} aria-hidden="true" />
                              <span>
                                {item.kind === "reconcile_publish"
                                  ? "确认发布台账"
                                  : item.kind === "planning_approval"
                                    ? "批准规划"
                                    : "通过评审"}
                              </span>
                            </button>
                            <button
                              type="button"
                              onClick={() => onResolve(item, "return", note)}
                              className="lm-press inline-flex items-center gap-1.5 rounded-xl border border-[var(--lm-border-strong)] bg-[var(--lm-surface-2)] px-3 py-1.5 text-[12px] font-medium text-[var(--lm-text)] hover:bg-[var(--lm-surface-hover)]"
                            >
                              <X size={13} aria-hidden="true" />
                              <span>退回修改</span>
                            </button>
                          </>
                        )}
                      </div>
                    </div>
                  )}
                </motion.article>
              );
            })}
          </AnimatePresence>
        </div>
      )}
    </div>
  );
}
