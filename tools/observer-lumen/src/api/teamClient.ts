export type WorkStatus = "in_progress" | "review" | "blocked" | "ready" | "completed";
export type InboxActionKind =
  | "review_decision"
  | "planning_approval"
  | "execution_rescue"
  | "reconcile_publish";

export interface TeamWorkItem {
  id: string;
  title: string;
  track: string;
  status: WorkStatus;
  owner: string;
  agent?: string;
  prUrl?: string;
  summary: string;
  nextAction: string;
  updatedAt: string;
  hasUnknownOutcome?: boolean;
  staleClaimHolder?: string;
  evidenceCount: number;
}

export interface InboxItem {
  id: string;
  kind: InboxActionKind;
  workId: string;
  title: string;
  summary: string;
  requestedBy: string;
  createdAt: string;
  prUrl?: string;
  diffPreview?: string[];
  resolved?: { decision: string; note: string; at: string };
}

export interface TeamMember {
  id: string;
  name: string;
  role: "administrator" | "supervisor" | "reviewer" | "developer" | "observer";
  agentClients: string[];
  status: "active" | "revoked";
}

export interface TeamWorkspaceState {
  mode: "demo" | "live";
  projectKey: string;
  projectName: string;
  projectRevision: number;
  serverUrl: string;
  works: TeamWorkItem[];
  inbox: InboxItem[];
  members: TeamMember[];
  auditLog: Array<{ id: string; op: string; summary: string; actor: string; at: string }>;
}

export const INITIAL_DEMO_STATE: TeamWorkspaceState = {
  mode: "demo",
  projectKey: "awr",
  projectName: "Agent Work Runtime",
  projectRevision: 1832,
  serverUrl: "https://beta.awr.originoneai.com",
  works: [
    {
      id: "AWR-TGA-002",
      title: "单拓扑部署与 awr-server 同源静态托管",
      track: "Team GA",
      status: "review",
      owner: "Alice",
      agent: "Antigravity · Neon",
      prUrl: "https://github.com/originoneai/awr/pull/779",
      summary: "新增 --web-dist 静态托管与多阶段 Dockerfile.team，去除生产 Node 24 依赖。",
      nextAction: "独立评审确认路径安全测试通过后合并",
      updatedAt: "12 分钟前",
      evidenceCount: 4,
    },
    {
      id: "AWR-TGA-003",
      title: "awr team join 一键入组与凭据初始化",
      track: "Team GA",
      status: "review",
      owner: "Bob",
      agent: "Codex · Supervisor",
      prUrl: "https://github.com/originoneai/awr/pull/780",
      summary: "支持 URL 归一化、capabilities 连通校验、0600 凭据写入与 .gitignore 保护。",
      nextAction: "等待独立评审签核",
      updatedAt: "8 分钟前",
      evidenceCount: 3,
    },
    {
      id: "AWR-TGA-005",
      title: "6 个 Agent 意图级高层工作流门面命令",
      track: "Team GA",
      status: "in_progress",
      owner: "Alice",
      agent: "Antigravity · Neon",
      prUrl: "https://github.com/originoneai/awr/pull/781",
      summary: "封装 pickup / sync-checkpoint / submit-delivery / review / handoff / recover。",
      nextAction: "补充 MCP 侧同步暴露与多人演练",
      updatedAt: "5 分钟前",
      evidenceCount: 2,
    },
    {
      id: "AWR-PCT-004",
      title: "多子 Agent 并发模拟个人 + 团队双层协作",
      track: "Personal+Team",
      status: "blocked",
      owner: "Carol",
      agent: "Claude Code",
      summary: "一次中断的远端执行停留在 unknown_outcome，当前认领锁尚未释放。",
      nextAction: "管理员核查执行日志后解除 unknown_outcome 锁定并释放僵尸 claim",
      updatedAt: "26 分钟前",
      hasUnknownOutcome: true,
      staleClaimHolder: "claude-worker-03 (过期 18m)",
      evidenceCount: 1,
    },
    {
      id: "AWR-RCN-001",
      title: "对账：老项目事实底稿盘点与规划候选导入",
      track: "Reconcile",
      status: "ready",
      owner: "未分配",
      summary: "已自动扫描目标仓库并生成 6 条候选任务与 2 条脱敏敏感提示。",
      nextAction: "审阅对账差异后一键发布为团队规划台账",
      updatedAt: "1 小时前",
      evidenceCount: 2,
    },
  ],
  inbox: [
    {
      id: "INB-1",
      kind: "review_decision",
      workId: "AWR-TGA-002",
      title: "独立评审：PR #779 单拓扑 --web-dist 静态托管",
      summary: "154 项 awr-server 单元测试全绿（含路径穿越与符号链接逃逸拦截），请求通过评审。",
      requestedBy: "Alice (Antigravity)",
      createdAt: "12 分钟前",
      prUrl: "https://github.com/originoneai/awr/pull/779",
    },
    {
      id: "INB-2",
      kind: "execution_rescue",
      workId: "AWR-PCT-004",
      title: "异常救火：解除 unknown_outcome 执行锁定与僵尸 Claim",
      summary: "会话 claude-worker-03 在网络抖动中断，执行记录停在 unknown_outcome，阻塞后续认领。",
      requestedBy: "System Watchdog",
      createdAt: "26 分钟前",
    },
    {
      id: "INB-3",
      kind: "planning_approval",
      workId: "AWR-TGA-006",
      title: "规划建议审批：Event Outbox 与 Tellme 语音通道对接",
      summary: "Bob 从本地个人草稿 promote 的规划建议，新增 4 类高信噪比 Webhook 订阅与 HMAC 验签。",
      requestedBy: "Bob (Codex)",
      createdAt: "35 分钟前",
      diffPreview: [
        "+ work_item: AWR-TGA-006 (Event Outbox + HMAC-SHA256 Webhook)",
        "+ work_item: AWR-TGA-007 (Tellme 移动端语音回写适配)",
        "~ freeze: AWR-PPO-066..081 (延后至 GA 后)",
      ],
    },
    {
      id: "INB-4",
      kind: "reconcile_publish",
      workId: "AWR-RCN-001",
      title: "对账导入发布：Rider-sharing-calculation 仓库盘点结果",
      summary: "已自动遮蔽 2 处疑似密钥并抽取 6 项可执行任务，确认后发布到团队共享台账。",
      requestedBy: "AWR Reconcile",
      createdAt: "1 小时前",
      diffPreview: [
        "+ goal: G-MVP (顺风车少跑里程最小可用版)",
        "+ work_items: 6 items (status: planned, verified: false)",
        "! redacted: 2 sensitive fragments kept local",
      ],
    },
  ],
  members: [
    {
      id: "actor-alice",
      name: "Alice",
      role: "administrator",
      agentClients: ["antigravity-alice", "codex-alice"],
      status: "active",
    },
    {
      id: "actor-bob",
      name: "Bob",
      role: "reviewer",
      agentClients: ["codex-bob"],
      status: "active",
    },
    {
      id: "actor-carol",
      name: "Carol",
      role: "developer",
      agentClients: ["claude-carol"],
      status: "active",
    },
  ],
  auditLog: [
    {
      id: "AUD-1",
      op: "delivery.submit_and_request_review",
      summary: "AWR-TGA-002 提交 PR #779 并发起独立评审",
      actor: "Alice",
      at: "12 分钟前",
    },
    {
      id: "AUD-2",
      op: "planning.suggest",
      summary: "Bob 将个人草稿提升为 AWR-TGA-006 规划建议",
      actor: "Bob",
      at: "35 分钟前",
    },
  ],
};

export async function dispatchLiveTeamCommand(
  projectKey: string,
  payload: Record<string, unknown>,
): Promise<{ ok: boolean; error?: string }> {
  try {
    const res = await fetch(`/v1/projects/${encodeURIComponent(projectKey)}/command`, {
      method: "POST",
      credentials: "include",
      headers: { "Content-Type": "application/json", Accept: "application/json" },
      body: JSON.stringify({ protocol_version: 1, ...payload }),
    });
    if (!res.ok) {
      return { ok: false, error: `HTTP ${res.status}` };
    }
    return { ok: true };
  } catch (err) {
    return { ok: false, error: err instanceof Error ? err.message : "network error" };
  }
}
