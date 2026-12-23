# AWR

The open-source project delivery platform for people and AI.

AWR 1.0.0-rc.1 installs the native Rust `awr` CLI and `awr-mcp` server for stdio, shared Streamable HTTP, eight coding-agent host installers (`awr client detect`, `install`, `mcp-config`), and Team lifecycle workflows (`awr team push`, `migrate`, `join`, `leave`, `export-personal`, `status`).
Context compilation runs locally without an AI model call.

Project Hub and Project Progress Overview are bundled with the native payload.
Run `awr overview` to search local AWR-managed projects and inspect their progress.
The first ordinary AWR command or local Agent MCP connection starts one background
service automatically. After that, open **http://127.0.0.1:7381** directly; running
`awr overview` first is optional. Installation alone does not start a process.
If the port is occupied, `awr overview status --json` reports the actual URL.
The next CLI/MCP use recovers a terminated service without duplicate instances.
See the [local hub guide](https://github.com/originoneai/awr/blob/main/docs/dev/reference/local-project-hub.md).

```sh
npm install -g @originoneai/awr@1.0.0-rc.1
# Or track the pre-release channel:
npm install -g @originoneai/awr@next
awr --version
awr --help
awr-mcp --help
```

Deploying the shared Team server (`PostgreSQL` + `awr-server` + `observer`)? Start with the one-command [self-hosted quickstart](https://github.com/originoneai/awr/blob/main/docs/dev/reference/team-self-host-quickstart.md) or use the prebuilt multi-arch Docker Hub images `originoneai/awr-server:1.0.0-rc.1` and `originoneai/awr-observer:1.0.0-rc.1` with [Team Compose deployment](https://github.com/originoneai/awr/blob/main/docs/dev/reference/team-deploy-pack.md). See the [1.0-rc capability matrix](https://github.com/originoneai/awr/blob/main/docs/dev/reference/v1-capability-matrix.md).

Upgrading an existing installation? Run
`npm uninstall -g @originoneai/agent-work-runtime` before installing
`@originoneai/awr`. Commands and project state keep their existing names.
Update absolute paths into the old npm package directory in Agent configurations.
See the [migration guide](https://github.com/originoneai/awr/blob/main/docs/dev/release/DISTRIBUTIONS.md#migrate-from-the-previous-package-names).

Without a global installation, select the command explicitly:

```sh
npx --package=@originoneai/awr@1.0.0-rc.1 awr --help
npx --package=@originoneai/awr@1.0.0-rc.1 awr-mcp --project /absolute/project
```

The project must be initialized before starting its MCP server. Follow the
[project documentation](https://github.com/originoneai/awr).

The distribution targets macOS 15+ arm64 and Intel x64, Linux x64/arm64 with glibc 2.39+ (Ubuntu 24.04
baseline), and Windows x64. Node.js 22.14+ is required for the npm launcher. Git is
required for Git-bound work branch operations. SQLite is included in the binaries.
Installation requires access to the npm registry; no Rust compiler or install-time
build is needed on a supported platform. Keep npm optional dependencies enabled.

The platform package contains the binaries, source identity, checksums and
third-party license notices. The core program is licensed under Apache-2.0.

A single shared service can manage multiple initialized projects and clients:

```sh
awr-mcp --registry /etc/awr/service.toml --listen 127.0.0.1:8080
```

Configure project registrations and client credentials using the
[shared MCP service guide](https://github.com/originoneai/awr/blob/main/docs/dev/reference/mcp-service.md).
