<div align="center">

<img src="docs/assets/awr-logo.png" alt="AWR 标志" width="88" />

# AWR

**让你的 AI 团队，把复杂项目持续做完。**

人与 AI 协作的开源项目交付平台。

[English](README.md) · [简体中文](README.zh-CN.md)

[![许可证：Apache 2.0](https://img.shields.io/badge/license-Apache%202.0-2563eb)](LICENSE) [![GitHub 发布版](https://img.shields.io/github/v/release/originoneai/awr?color=2563eb)](https://github.com/originoneai/awr/releases) [![npm](https://img.shields.io/npm/v/%40originoneai%2Fawr?label=npm&color=2563eb)](https://www.npmjs.com/package/@originoneai/awr) [![PyPI](https://img.shields.io/pypi/v/originoneai-awr?color=2563eb)](https://pypi.org/project/originoneai-awr/)

[![访问官网](https://img.shields.io/badge/%E8%AE%BF%E9%97%AE%E5%AE%98%E7%BD%91_%E2%86%92-145dff?style=for-the-badge)](https://awr.originoneai.com/) [![快速开始](https://img.shields.io/badge/%E5%BF%AB%E9%80%9F%E5%BC%80%E5%A7%8B_%E2%86%92-e8f0ff?style=for-the-badge&logoColor=145dff)](#quickstart)

[使用文档](docs/dev/TAKEOVER.md) · [版本发布](https://github.com/originoneai/awr/releases) · [问题反馈](https://github.com/originoneai/awr/issues) · [参与贡献](CONTRIBUTING.md)

</div>

---

AWR 围绕同一个项目目标，把**任务与工作线、交叉依赖、上下文和验收**组织到一条交付链路中。
它面向**一个人带多个 Agent，也面向多人共同交付一个项目**，首先聚焦复杂软件项目。

换了会话、模型或协作者，项目最初的目标、约束和已验证进度仍然有据可循；
多条工作线并行时，各自职责与交接条件保持明确。你始终应该能够看清：
**哪些能继续、哪些还在等待、哪些结果已经核验，以及投入花在了哪里。**

人决定方向并复核结果，Agent 执行工作。AWR 通过 **CLI/MCP** 把这些工作接入同一个项目，
并在此基础上推进 Team 协作。下方逐项标明已发布能力与 `main` 中的开发能力。

## 为什么使用 AWR

| 核心亮点 | 对项目的实际作用 | 当前状态 |
| --- | --- | --- |
| **一个入口，看清本机项目进度** | 搜索 AWR 已管理的项目卡片，进入内置 Project Progress Overview 查看项目节点、主线依赖和协作泳道。 | **0.7.0** · [本地项目工作台](docs/dev/reference/local-project-hub.md) |
| **换会话、换 Agent，项目目标持续有效** | 目标、共享规则、决策和未完成事项保持关联。接手者获得当前任务必需的上下文与检查点，沿着同一个项目继续推进。 | **0.6.0 已发布** · [工作接续](docs/dev/integrations/context-continuity.md) |
| **多条工作线独立推进，共同交付** | 前端、后端、测试分别维护任务、上下文与归属，同时遵守共享约束；支持任务归属、会话归属和按工作线组织上下文；带身份鉴权的通道隔离与资源调度仍在开发中。 | **0.6.0 提供基础能力** · [工作线机制](docs/dev/reference/workstreams.md) |
| **依赖的是已验证交付物与具体版本** | 下游采用的是经过验收的产物和合同版本。依赖发生变化时，按照采用策略重新检查受影响的下游。 | **开发中** · [交叉依赖](docs/dev/reference/workstreams.md#cross-workstream-dependencies) |
| **“完成”有可核对的交付依据** | 完成声明关联版本与证据，分清已实现、已验证、已合并、已发布；Team 复核进一步记录实际复核者与批准结果。 | **0.6.0 已有证据基础**；[Team 交付复核](https://github.com/originoneai/awr/blob/main/docs/dev/integrations/pr-delivery-review.md)**开发中** |
| **每一份投入，都能对应到工作与结果** | 将已采集的用量和时间归属到任务与工作线；区分实际费用、API 等价估算、未知项和采集覆盖率，共享投入只核算一次。 | **开发中** · [用量与时间](https://github.com/originoneai/awr/blob/main/docs/dev/reference/usage-time-observation.md) |

这些能力围绕同一个项目模型组织。一个人协调多个 Agent，同样需要清晰的依赖、复核和核算。
工作线隔离覆盖项目状态与已支持的操作；进程层面的物理隔离由执行宿主提供。

## 看一个项目怎样协作交付

**协作流程示意 · 高级工作线能力开发中。** 以下用客户门户项目解释协作方式，属于示意案例。

<p align="center">
  <img src="docs/assets/awr-delivery-workflow.zh-CN.png" alt="客户门户的共同目标连接前端、后端和测试三条工作线。前端先并行开发界面，再采用已验证的后端 API v1 联调；测试核验组合结果后进入复核。依赖变化时检查受影响的下游，换会话仍接续同一个项目；实现、验证、合并、发布，以及证据、成本与时间分别记录。" width="960" />
</p>

1. **先对齐要交付什么。** 明确客户门户的需求、共享约束与验收标准，再拆分工作。
2. **能够并行的先推进。** 一个 Agent 开发界面，一个实现 API，另一个准备验收检查；
   每条工作线维护各自的相关上下文与归属。
3. **在具体交付版本上衔接。** 界面开发先行，联调明确等待已验收的 API，
   再采用这一版本及其验证证据。
4. **换人、换会话、改接口，都有接续依据。** 接手者读取当前检查点与依赖记录；
   合同变化时检查受影响的下游，固定采用的已验收版本在未撤销时继续保留绑定。
5. **对照验收标准复核结果。** 检查组合后的实际产物，分别记录实现、验证、合并和发布事实。
6. **核对投入与产出。** 已观测到的用量和时间关联到任务及结果；宿主没有提供完整数据时，明确展示缺口。

## 现在可以使用什么

**0.8.1** CLI/MCP 安装包提供有来源的目标与任务、依赖导航、聚焦上下文、
会话认领与检查点、绑定版本的证据，以及支持多个客户端和项目的
[共享 HTTP MCP 服务](docs/dev/reference/mcp-service.md)与 Personal Workspace 文件交换。

这一版新增**内置的本地项目工作台与 Project Progress Overview**：可搜索的项目卡片、三种进度视图、表格筛选排序、离线导出，以及可自动恢复的单实例后台服务。可选的任务定义与治理让拆解、准入和返工持续关联项目目标。
Team 功能已编译在内但**默认关闭**，见 [Team 运行时开关](docs/dev/reference/team-switch.md)。安装包不提供带身份鉴权的 Team 服务。详见 [0.8.1 变更说明](docs/dev/release/0.8.1.md)。

npm 和 PyPI 安装包均内置 [Project Hub](docs/dev/reference/local-project-hub.md) 服务与页面资源，
执行 `awr overview` 即可打开；首次 CLI/MCP 使用启动服务后，也可直接访问本地地址。
面向团队的 [Observer 观测工作区](tools/observer/README.md)仍从源码启动。

**`main` 中的 `1.0.0-rc.1` 源码能力：** npm 与 PyPI 已发布安装包保持在 **0.8.1**
（以 [0.8.1 发布说明](https://github.com/originoneai/awr/releases/tag/v0.8.1) 为准）。
当前 `1.0.0-rc.1` 源码已实现以下开箱能力，由自动化与 PostgreSQL 17 集成测试验证，
并与真实人类原生客户端盲测验收清晰分层（详见 [1.0-rc 能力与验证边界矩阵](docs/dev/reference/v1-capability-matrix.md)）：

- **8 大主流宿主开箱接入：** 支持 `Claude Code`、`Codex`、`Grok`、`ZCode`、`Kimi`、`Cursor`、`Trae`、`WorkBuddy`，提供 `awr client detect`、`awr client install --detected` / `--all` 与 `awr client mcp-config`。
- **个人 ↔ 团队全生命周期：** 提供 `awr team push`、`awr team migrate`、`awr team join`、`awr team leave`（默认预览、离线 outbox 安全门禁、默认保留私人笔记、远端数据保持原样）与 `awr team export-personal`（防脑裂审计导出，附 SHA-256 `provenance.json`），配套本地私人笔记 `awr personal` 与显式提议 `awr team promote`。
- **一键自托管团队服务：** 通过 [`scripts/team-deploy/quickstart.sh`](scripts/team-deploy/quickstart.sh) 与 [`docker/team-local-quickstart.yml`](docker/team-local-quickstart.yml) 自动生成 `0600` 权限 `.env.local` 随机密钥，拉起 PostgreSQL、执行迁移、启动 `awr-server` 与 Observer 单端口代理并输出可直接复制的 `awr team join` 命令（见[自托管团队服务快速上手](docs/dev/reference/team-self-host-quickstart.md)）。
- **多 Agent 并行协调、五事实交付与可撤销经验：** 涵盖 Local Git、GitHub、GitLab 与 Gitea（Forgejo）交付适配器，并附带可复跑的 20 对 PostgreSQL 17 经验复用对照基准（[`lessons-ab.md`](docs/dev/benchmarks/lessons-ab.md)）。

<a id="quickstart"></a>

## 快速开始

### 1. 安装 AWR

任选一种包管理器，两者都会安装原生的 `awr` 和 `awr-mcp` 命令。

```sh
npm install -g @originoneai/awr@0.8.1
```

或者，在 Python 虚拟环境中安装：

```sh
python -m pip install originoneai-awr==0.8.1
```

```sh
awr --version
```

**已安装过 AWR？** 安装包现统一为 `@originoneai/awr` 和 `originoneai-awr`。
请先卸载旧包，再安装新包；`awr` / `awr-mcp` 命令与现有项目数据保持不变。
完整步骤见[包名迁移说明](docs/dev/release/DISTRIBUTIONS.md#migrate-from-the-previous-package-names)。

预编译包支持 **macOS 15+（Apple Silicon 与 Intel）**、
**Linux x64/arm64（glibc 2.39+）**、**Windows x64**。
启动器需要 Node 22.14+ 或 Python 3.9+。详见
[0.8.1 安装与升级指南](https://github.com/originoneai/awr/blob/v0.8.1/docs/dev/release/DISTRIBUTIONS.md)。

**首次使用自动启动本地工作台。** 安装后，首次执行普通 AWR 命令（包括 `awr --version`），
或让 Agent 通过本机 `awr-mcp` 连接，即会自动拉起后台 Web 服务。此后可直接打开
**<http://127.0.0.1:7381>**，不必先执行 `awr overview`；这个命令只是打开浏览器的快捷入口。
仅安装包不会启动进程。若 7381 已被占用，AWR 自动选择空闲本地端口，
执行 `awr overview status --json` 可查看实际地址。服务被终止后，下次 CLI/MCP 使用会自动恢复，
并发调用也不会重复启动多个实例。

**从 0.6.0 升级：** 项目数据库仍为 schema 14。升级前保留项目状态和本机用户 Hub 目录的匹配备份，
升级后重新索引一次来源以更新投影；回退使用对应备份。详见[升级清单](docs/dev/release/DISTRIBUTIONS.md#upgrading-from-060)。

**从 0.5.x 升级：** 先停止现有写入方，用 SQLite 备份 API 备份 `.awr/state.db`，并保留源文件和旧程序。
显式刷新来源时，SQLite schema 将从 7 升至 14，新增的表均为附加表。旧程序不能读取 schema 14，
回退需要恢复匹配的升级前快照。详见[升级与回退指南](https://github.com/originoneai/awr/blob/v0.8.1/docs/dev/release/DISTRIBUTIONS.md#upgrading-from-05x-schema-7--14)。

### 2. 接入你的项目

在项目目录中运行，把示例目标替换成你实际希望交付的结果：

```sh
awr init --goal "Deliver a customer portal with verified sign-in"
```

检查预览中的来源和字段映射，再以相同目标确认：

```sh
awr init --goal "Deliver a customer portal with verified sign-in" --accept
awr status
awr intake inspect
```

初始化会保留已有项目来源，并为缺失的组织信息提出草稿。
如果接入检查返回 `NeedsOrganization`，让 Agent 先补齐目标、任务和验收条件，再开始实施。
已有台账、自定义字段等接入方式见[项目接管指南](docs/dev/TAKEOVER.md)。

### 3. 安装 Agent 生命周期钩子

这一步使用[当前源码构建](CONTRIBUTING.md)（`1.0.0-rc.1`）。可先探测本机已安装的宿主，
按需批量预览钩子或生成 MCP 配置：

```sh
awr client detect
awr client install --detected
awr client mcp-config --client claude
```

如需单独配置某个宿主（以 Codex 为例），在已初始化的项目目录中先预览：

```sh
awr client install --client codex
```

检查 `configuration`、`path` 和 `preview_fingerprint`，将 `PREVIEW_SHA256`
替换为预览返回的指纹，再确认安装：

```sh
awr client install --client codex --accept --expected-preview PREVIEW_SHA256
awr client status --client codex
```

`--client` 支持 `claude`、`codex`、`grok`、`zcode`、`kimi`、`cursor`、`trae`、`workbuddy`
（亦可用 `--detected` 或 `--all` 批量操作）。安装后打开新的受信任宿主会话，
用 `awr client status` 查看接收记录，并用 `awr client probe` 核验宿主实际能力。
使用 0.8.1 安装包或其他宿主时，采用[手动工作约定](docs/series/agents.md#hosts-without-lifecycle-hooks)。

你可以随时用 `awr status` 查看进度。明确的“认领 → 获取上下文 → 保存检查点”步骤，
见[会话工作流程](docs/dev/integrations/session-workflow.md)。

<details>
<summary><strong>通过 MCP 接入</strong></summary>

初始化后，在客户端的 MCP 配置中添加类似下面的条目。
按该客户端的实际配置格式合并，并填写项目的绝对路径。

```json
{
  "mcpServers": {
    "awr": {
      "command": "awr-mcp",
      "args": ["--project", "/absolute/path/to/your/project"]
    }
  }
}
```

重新连接客户端，并在修改项目前确认项目身份。
多个客户端、多个项目共用服务时，使用[共享 HTTP MCP 服务](docs/dev/reference/mcp-service.md)。
配置和工具发现方式见 [MCP 参考](crates/awr-mcp/README.md)。

</details>

### 4. 打开本地项目工作台

```sh
awr overview
```

在卡片列表中搜索 AWR 已管理的项目，点击进入项目节点图、主线依赖图或协作泳道图，
通过“返回项目列表”切换项目。“接管项目”接受绝对目录路径，生成待接管卡片和 Agent 接入指引；
卡片“删除”会持久隐藏该项目。列表按需手动刷新，不会每分钟轮询。

打开个人项目会读取本机最新记录。源文件变化后，使用“同步项目来源”导入。
在 `main` 开发版中，点击任务当前状态旁的“更改任务状态”按钮，即可中止任务，或将项目已授权人工确认的普通任务标记为完成。

**团队项目（开发版）** 有可核对的网页地址时，点卡片就能查看团队进展。对已连接的助手说“继续我的工作，告诉我还有什么没确认”。私人笔记留在本机，其他人只能从团队已收到的进展接手。详见[多个助手如何协作](docs/dev/integrations/team-agent-workflow.md#one-outcome-several-assistants)。

## 工作架构

<p align="center">
  <img src="docs/assets/awr-architecture.zh-CN.png" alt="Markdown 和 YAML 项目文件保持权威。AWR 索引项目状态、编译聚焦上下文、保存检查点与证据。人和 AI Agent 通过 CLI 或 MCP 获取上下文并记录进度，经过复核的修改回到项目源文件。" width="960" />
</p>

1. **项目文件保存意图。** Markdown/YAML 记录目标、计划、任务、约束与决策，
   AWR 为它们建立索引，保留原始来源的权威性。
2. **AWR 维护工作接续。** 本地状态保存投影、会话、认领、检查点与证据。
   上下文在本地编译，无需调用模型；版本检查防止依据过期状态写入。
3. **人和 Agent 完成工作。** CLI/MCP 把项目事实接入所选宿主。
   Agent 使用自己的模型、工具与会话，复核后的修改与进度回到项目中。

AWR 支持的是**在有限上下文窗口之间持续接续项目**。
原生压缩和 Agent 的私有会话仍由宿主管理；检查点无法重建从未记录的历史。
详见[上下文接续](docs/dev/integrations/context-continuity.md)。

## Agent 生态

沿用你熟悉的 Agent，**通过 CLI/MCP 使用共同的项目状态**；
在宿主支持的范围内，可选生命周期适配器能进一步连接自动检查点等能力。

| 接入方式 | 文档入口 |
| --- | --- |
| Claude Code | [Hook 与 MCP 接入](docs/dev/integrations/claude-code.md) · [通用会话流程](docs/dev/integrations/session-workflow.md) |
| Codex | [L1 宿主说明和可选 L2 适配器](docs/dev/integrations/codex.md) |
| Grok | [宿主接入说明](docs/dev/integrations/grok.md) |
| ZCode | [宿主接入说明](docs/dev/integrations/zcode.md) |
| Kimi Code | [宿主接入说明](docs/dev/integrations/kimi.md) |
| Cursor | [客户端配置](docs/dev/integrations/cursor.md) |
| Trae | [宿主接入说明](docs/dev/integrations/trae.md) |
| WorkBuddy | [宿主接入说明](docs/dev/integrations/workbuddy.md) |
| DeepSeek Harness | [宿主接入说明](docs/dev/integrations/deepseek-harness.md) |
| 应用或自定义 Harness | [宿主接入合同](docs/dev/reference/host-contract.md) · [1.0-rc 能力矩阵](docs/dev/reference/v1-capability-matrix.md) |

Hook 能力与是否激活取决于宿主。配置文件存在，不代表自动检查点或交接已经发生。
详见[接入层级与边界](docs/dev/integrations/README.md)。

## 把上下文预算用在当前任务上

AWR 在本地编译聚焦项目上下文，无需为这一步额外调用模型。
在预算内提供相关目标、规则、依赖和证据，减少交接时逐份重读全部项目资料的需要。

[公开、可复跑的上下文基准](docs/dev/benchmarks/README.md)：

| 输入资料 | Token 数 | 相比全文读取减少 |
| --- | ---: | ---: |
| 全部 Markdown/YAML 来源 | 18,955 | — |
| 最大的渲染后任务上下文 | 4,998 | **73.6%** |
| 最大的完整 CLI JSON 响应 | 12,748 | **32.7%** |

样本包含 **150 个合成任务**，检查了全部 **39 个活动任务**，
保留 **676/676 项必需事实**。使用 `o200k_base` 计数，上下文预算为 5,000 Token。
对照为逐份全文读取，不是优化检索；完整 JSON 含额外元数据。
这些数据衡量输入资料量，**不等于模型总账单降幅，也不证明回答质量**，
未计入聊天历史、模型输出与 MCP 封装。

独立的 [30 次完整流程对照](docs/dev/benchmarks/workflow.md)在保持同等完成合同的条件下，
工具调用减少 **18–27%**，返回文本减少 **3.4–4.7%**，未测量真实模型 Token 或费用节省。
上下文编译在一台 Apple M3 Max/macOS 上测得 **p95 为 108 毫秒**
（预热后连续调用 30 次），不代表并发容量承诺。

## 项目动态

| 入口 | 可以了解什么 |
| --- | --- |
| [版本发布](https://github.com/originoneai/awr/releases) | 已发布变更、安装制品与升级说明。 |
| [Issues](https://github.com/originoneai/awr/issues) | 缺陷反馈、需求与方案讨论。 |
| [Pull Requests](https://github.com/originoneai/awr/pulls) | 开发与评审进展；源码合并可能早于软件包发布。 |
| [官方网站](https://awr.originoneai.com/) | 产品介绍和使用入口。 |

## 贡献者

感谢每一位通过代码、文档、问题反馈与真实项目使用帮助 AWR 改进的贡献者。
欢迎从[贡献指南](CONTRIBUTING.md)开始参与。

[![AWR 贡献者](https://contrib.rocks/image?repo=originoneai/awr)](https://github.com/originoneai/awr/graphs/contributors)

## 社区与支持

- [提交缺陷或功能建议](https://github.com/originoneai/awr/issues/new/choose)。
- [参与代码贡献与评审](https://github.com/originoneai/awr/pulls)。
- [从源码构建与运行检查](CONTRIBUTING.md)。

反馈问题时请附上 AWR 版本、操作系统、复现步骤与脱敏后的输出。
凭据和私有项目来源请保留在本地，不要放入公开报告。

## 许可证

AWR 使用 [Apache License 2.0](LICENSE) 协议。
