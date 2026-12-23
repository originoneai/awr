# AWR

The open-source project delivery platform for people and AI.

AWR 1.0.0-rc.1 (`1.0.0rc1` on PyPI) includes the native Rust `awr` CLI and `awr-mcp` server for stdio, shared Streamable HTTP, eight coding-agent host installers (`awr client detect`, `install`, `mcp-config`), and Team lifecycle workflows (`awr team push`, `migrate`, `join`, `leave`, `export-personal`, `status`).
It provides command-line tools; context compilation runs locally.

Project Hub and Project Progress Overview are bundled with the native payload.
Run `awr overview` to search local AWR-managed projects and inspect their progress.
The first ordinary AWR command or local Agent MCP connection starts one background
service automatically. After that, open **http://127.0.0.1:7381** directly; running
`awr overview` first is optional. Installation alone does not start a process.
If the port is occupied, `awr overview status --json` reports the actual URL.
The next CLI/MCP use recovers a terminated service without duplicate instances.
See the [local hub guide](https://github.com/originoneai/awr/blob/main/docs/dev/reference/local-project-hub.md).

```sh
python -m pip install --pre originoneai-awr==1.0.0rc1
awr --version
awr --help
awr-mcp --help
```

Deploying the shared Team server (`PostgreSQL` + `awr-server` + `observer`)? Start with the one-command [self-hosted quickstart](https://github.com/originoneai/awr/blob/main/docs/dev/reference/team-self-host-quickstart.md) or use the prebuilt multi-arch Docker Hub images `originoneai/awr-server:1.0.0-rc.1` and `originoneai/awr-observer:1.0.0-rc.1` with [Team Compose deployment](https://github.com/originoneai/awr/blob/main/docs/dev/reference/team-deploy-pack.md). See the [1.0-rc capability matrix](https://github.com/originoneai/awr/blob/main/docs/dev/reference/v1-capability-matrix.md).

Upgrading an existing installation? Uninstall `agent-work-runtime` with the same
package manager before installing `originoneai-awr`. Do not install both in the
same environment: they share Python files and command entry points. Commands and
project state keep their existing names. The bare PyPI package `awr` is unrelated.
See the [migration guide](https://github.com/originoneai/awr/blob/main/docs/dev/release/DISTRIBUTIONS.md#migrate-from-the-previous-package-names).

For an isolated application installation, use `pipx install --pip-args="--pre" originoneai-awr==1.0.0rc1` or `uv tool install --prerelease=allow originoneai-awr==1.0.0rc1`.

The project must be initialized before running
`awr-mcp --project /absolute/project`. Follow the
[project documentation](https://github.com/originoneai/awr).

The distribution targets macOS 15+ arm64 and Intel x64, Linux x64/arm64 with glibc 2.39+ (Ubuntu 24.04
baseline), and Windows x64. Python 3.9+ is required for the launcher. Git is required
for Git-bound work branch operations. SQLite is included in the binaries. Supported
platforms install a prebuilt wheel and do not need a Rust compiler.

The wheel includes source identity, binary checksums and third-party license
notices. The core program is licensed under Apache-2.0.

A single shared service can manage multiple initialized projects and clients:

```sh
awr-mcp --registry /etc/awr/service.toml --listen 127.0.0.1:8080
```

Configure project registrations and client credentials using the
[shared MCP service guide](https://github.com/originoneai/awr/blob/main/docs/dev/reference/mcp-service.md).
