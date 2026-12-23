use awr_core::{Error, Id, Result};
use awr_runtime::host_adapter::installation::{self, ADAPTER_VERSION, CLAUDE_WRITE_MATCHER};
use awr_source::{GatePolicy, WriteGate};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

struct Configuration {
    path: PathBuf,
    original: Option<Vec<u8>>,
    value: Value,
}

fn remove_managed(config: &mut Value, client: &str) {
    let Some(hooks) = config.get_mut("hooks").and_then(Value::as_object_mut) else {
        return;
    };
    let mut changed = false;
    hooks.retain(|_, groups| {
        let groups = groups.as_array_mut().unwrap();
        let before_groups = groups.len();
        groups.retain_mut(|group| {
            let Some(hooks) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let before = hooks.len();
            hooks.retain(|hook| installation::managed_hook(hook, client).is_none());
            changed |= before != hooks.len();
            // Retain pre-existing empty user groups; remove only groups emptied by us.
            before == hooks.len() || !hooks.is_empty()
        });
        before_groups == groups.len() || !groups.is_empty()
    });
    if changed && hooks.is_empty() {
        config.as_object_mut().unwrap().remove("hooks");
    }
}

fn quote(value: &str, powershell: bool) -> String {
    format!(
        "'{}'",
        if powershell {
            value.replace('\'', "''")
        } else {
            value.replace('\'', "'\"'\"'")
        }
    )
}

fn add_managed(root: &Path, config: &mut Value, client: &str, shared: bool) -> Result<()> {
    let powershell = cfg!(windows) && client == "codex";
    let command = if shared {
        format!(
            "awr --project \"$CLAUDE_PROJECT_DIR\" client hook --client {client} --adapter-version {ADAPTER_VERSION}"
        )
    } else {
        let exe = std::env::current_exe()?.canonicalize()?;
        format!(
            "{}{} --project {} client hook --client {client} --adapter-version {ADAPTER_VERSION}",
            if powershell { "& " } else { "" },
            quote(&exe.to_string_lossy(), powershell),
            quote(&root.to_string_lossy(), powershell)
        )
    };
    let policy = GatePolicy::load(root)?;
    if client == "cursor" {
        let obj = config.as_object_mut().unwrap();
        obj.entry("version").or_insert_with(|| json!(1));
    }
    let hooks = config
        .as_object_mut()
        .unwrap()
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap();
    let mut events: Vec<&'static str> = if client == "cursor" {
        vec!["sessionStart", "preCompact", "stop", "sessionEnd"]
    } else {
        vec!["SessionStart", "PreCompact", "Stop", "SessionEnd"]
    };
    if matches!(client, "codex" | "grok" | "zcode") {
        events.extend(["PostCompact", "Interrupt"]);
    } else if matches!(client, "kimi" | "trae" | "workbuddy") {
        events.push("PostCompact");
    }
    if policy.hooks.write_gate != WriteGate::Off {
        events.push(if client == "cursor" {
            "preToolUse"
        } else {
            "PreToolUse"
        });
    }
    for event in events {
        let is_short_timeout = matches!(event, "SessionEnd" | "sessionEnd" | "Interrupt");
        let mut group = json!({"hooks":[{"type":"command","command":command,"timeout":if is_short_timeout {3} else {15},"statusMessage":"AWR work continuity"}]});
        if matches!(event, "PreToolUse" | "preToolUse") {
            group["matcher"] = json!(if client == "claude" {
                CLAUDE_WRITE_MATCHER
            } else {
                "Edit|Write|MultiEdit|NotebookEdit|apply_patch"
            });
        }
        hooks
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .unwrap()
            .push(group);
    }
    Ok(())
}

fn require_initialized_or_team_project(root: &Path) -> Result<()> {
    if crate::team::binding::load_project_binding(root)?.is_some() {
        return Ok(());
    }
    // Keep the existing initialized-project boundary without refreshing sources.
    awr_store::Store::open_readonly(&crate::source::runtime_dir(root, false)?.join("state.db"))?
        .project_by_root(root)?;
    Ok(())
}

pub fn change(
    root: &Path,
    client: &str,
    shared: bool,
    uninstall: bool,
    accept: bool,
    expected: Option<&str>,
    work_ignored: bool,
) -> Result<Value> {
    let paths = installation::configuration_paths(client)?;
    require_initialized_or_team_project(root)?;
    if shared && client != "claude" {
        return Err(Error::InvalidInput(
            "--shared applies to the claude project adapter".into(),
        ));
    }
    if expected.is_some_and(|value| !awr_core::is_sha256_hash(value)) {
        return Err(Error::InvalidInput(
            "--expected-preview requires 64 hexadecimal characters".into(),
        ));
    }
    let target = if shared { 1 } else { 0 };
    let selected = if uninstall {
        paths.to_vec()
    } else {
        vec![paths[target]]
    };
    let mut configurations = vec![];
    let preview_error = |error| {
        if expected.is_some() {
            Error::SourceConflict(
                "hook configuration cannot reproduce the reviewed preview; preview again".into(),
            )
        } else {
            error
        }
    };
    for relative in selected {
        let path = root.join(relative);
        let original = installation::read_configuration(&path).map_err(preview_error)?;
        let mut value =
            installation::parse_configuration(original.as_deref()).map_err(preview_error)?;
        remove_managed(&mut value, client);
        if !uninstall {
            add_managed(root, &mut value, client, shared)?;
        }
        configurations.push(Configuration {
            path,
            original,
            value,
        });
    }
    // Bind the exact source bytes (including absence), operation, destination and
    // proposed output, so changes in settings, policy or executable invalidate review.
    let basis = configurations
        .iter()
        .map(|c| json!({"path":c.path,"original":c.original,"configuration":c.value}))
        .collect::<Vec<_>>();
    let fingerprint = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(
            &json!({"client":client,"uninstall":uninstall,"files":basis})
        )?)
    );
    if expected.is_some_and(|expected| expected != fingerprint) {
        return Err(Error::SourceConflict(
            "hook configuration or proposed adapter changed since preview; preview again".into(),
        ));
    }
    if accept {
        let _lock = crate::client::lock(root, "clients", "hook-install")?;
        for config in &configurations {
            if installation::read_configuration(&config.path)? != config.original {
                return Err(Error::SourceConflict(
                    "hook configuration changed during installation".into(),
                ));
            }
        }
        for config in &configurations {
            // Uninstalling an absent adapter leaves absent settings absent.
            if uninstall && config.original.is_none() {
                continue;
            }
            if config
                .original
                .as_ref()
                .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                .as_ref()
                == Some(&config.value)
            {
                continue;
            }
            let parent = config.path.parent().unwrap();
            let root_dir = awr_source::open_dir_exact(root)?;
            if let Err(e) = root_dir.create_dir(parent.file_name().unwrap()) {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(e.into());
                }
            }
            let dir = awr_source::open_dir_exact(parent)?;
            let temporary = format!("awr-hooks-{}.json", Id::new());
            let mut options = cap_std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            let mut file = dir.open_with(&temporary, &options)?;
            let result = (|| -> Result<()> {
                file.write_all(&serde_json::to_vec_pretty(&config.value)?)?;
                file.sync_all()?;
                if installation::read_configuration(&config.path)? != config.original {
                    return Err(Error::SourceConflict(
                        "hook configuration changed during installation".into(),
                    ));
                }
                dir.rename(&temporary, &dir, config.path.file_name().unwrap())?;
                Ok(())
            })();
            if result.is_err() {
                let _ = dir.remove_file(&temporary);
            }
            result?;
        }
    }
    Ok(
        json!({"installed":accept && !uninstall,"uninstalled":accept && uninstall,"path":configurations[0].path,"configuration":configurations[0].value,
        "configurations":configurations.iter().map(|c|json!({"path":c.path,"configuration":c.value})).collect::<Vec<_>>(),
        "preview_fingerprint":fingerprint,"work_ignored":work_ignored,"activation_verified":false,
        "next_action":"Inspect client status, then review hooks in a fresh trusted client session. Receiver observations and native client acceptance are separate."}),
    )
}

pub fn change_many(
    root: &Path,
    clients: &[String],
    shared: bool,
    uninstall: bool,
    accept: bool,
    expected: Option<&str>,
    work_ignored: bool,
) -> Result<Value> {
    if clients.is_empty() {
        return Err(Error::InvalidInput(
            "no target clients matched; pass --client <HOST> or --all".into(),
        ));
    }
    if expected.is_some_and(|value| !awr_core::is_sha256_hash(value)) {
        return Err(Error::InvalidInput(
            "--expected-preview requires 64 hexadecimal characters".into(),
        ));
    }
    let mut previews = Vec::with_capacity(clients.len());
    for client in clients {
        let preview = change(
            root,
            client,
            shared && client == "claude",
            uninstall,
            false,
            None,
            work_ignored,
        )?;
        previews.push(json!({
            "client": client,
            "preview_fingerprint": preview["preview_fingerprint"],
            "path": preview["path"],
            "configuration": preview["configuration"],
        }));
    }
    let batch_fingerprint = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&json!({
            "uninstall": uninstall,
            "clients": previews,
        }))?)
    );
    if expected.is_some_and(|exp| exp != batch_fingerprint) {
        return Err(Error::SourceConflict(
            "batch hook configuration changed since preview; preview again".into(),
        ));
    }
    let mut results = Vec::with_capacity(clients.len());
    if accept {
        for (idx, client) in clients.iter().enumerate() {
            let item_fp = previews[idx]["preview_fingerprint"]
                .as_str()
                .ok_or_else(|| Error::Storage("missing preview fingerprint".into()))?;
            let applied = change(
                root,
                client,
                shared && client == "claude",
                uninstall,
                true,
                Some(item_fp),
                work_ignored,
            )?;
            results.push(json!({
                "client": client,
                "installed": applied["installed"],
                "uninstalled": applied["uninstalled"],
                "path": applied["path"],
                "preview_fingerprint": applied["preview_fingerprint"],
            }));
        }
    } else {
        results = previews;
    }
    Ok(json!({
        "installed": accept && !uninstall,
        "uninstalled": accept && uninstall,
        "clients": clients,
        "results": results,
        "preview_fingerprint": batch_fingerprint,
        "activation_verified": false,
        "next_action": if accept {
            "Inspect awr client status and start a fresh trusted session in each host to observe activation."
        } else {
            "Review proposed configurations, then re-run with --accept --expected-preview <preview_fingerprint>."
        }
    }))
}

fn resolve_awr_mcp_binary() -> String {
    if let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) {
        if let Some(dir) = exe.parent() {
            let sibling_name = if cfg!(windows) {
                "awr-mcp.exe"
            } else {
                "awr-mcp"
            };
            let sibling = dir.join(sibling_name);
            if sibling.is_file() {
                return sibling.to_string_lossy().into_owned();
            }
        }
    }
    "awr-mcp".to_owned()
}

pub fn mcp_config(
    root: &Path,
    client: &str,
    prefer_team: bool,
    accept: bool,
    expected: Option<&str>,
) -> Result<Value> {
    installation::configuration_paths(client)?;
    require_initialized_or_team_project(root)?;
    if expected.is_some_and(|value| !awr_core::is_sha256_hash(value)) {
        return Err(Error::InvalidInput(
            "--expected-preview requires 64 hexadecimal characters".into(),
        ));
    }
    let team_binding = crate::team::binding::load_project_binding(root)?;
    let use_team = match (prefer_team, &team_binding) {
        (true, Some(_)) => true,
        (true, None) => {
            return Err(Error::InvalidInput(
                "--team requested, but no .awr/team-binding.json exists in this project".into(),
            ));
        }
        (false, Some(_)) => true,
        (false, None) => false,
    };
    let mcp_bin = resolve_awr_mcp_binary();
    let root_str = root.to_string_lossy().into_owned();

    let (target_rel, format_kind, writable_project_json, entry_json, toml_snippet, host_note) =
        if use_team {
            let binding = team_binding.as_ref().unwrap();
            let mut url = binding.mcp_url.clone();
            if client == "kimi" && !url.contains("catalog=compact") {
                if url.contains('?') {
                    url.push_str("&catalog=compact");
                } else {
                    url.push_str("?catalog=compact");
                }
            }
            let server_name = format!("awr_{}", binding.project_key.replace('-', "_"));
            let entry = match client {
                "kimi" => json!({
                    "url": url,
                    "headers": { "Authorization": "Bearer ${AWR_TEAM_BEARER}" },
                    "enabled": true
                }),
                "cursor" | "workbuddy" => json!({
                    "type": "http",
                    "url": url,
                    "headers": { "Authorization": "Bearer ${env:AWR_TEAM_BEARER}" }
                }),
                _ => json!({
                    "type": "http",
                    "url": url,
                    "headers": { "Authorization": "Bearer ${AWR_TEAM_BEARER}" }
                }),
            };
            let toml = if matches!(client, "codex" | "grok") {
                Some(format!(
                    "[mcp_servers.{server_name}]\nurl = \"{url}\"\nbearer_token_env_var = \"AWR_TEAM_BEARER\"\n"
                ))
            } else {
                None
            };
            let (rel, fmt, writable, note) = match client {
                "claude" => (
                    ".mcp.json",
                    "json",
                    true,
                    "Set AWR_TEAM_BEARER before launching Claude Code.",
                ),
                "codex" => (
                    ".codex/config.toml",
                    "toml",
                    false,
                    "Merge the TOML block into .codex/config.toml and set AWR_TEAM_BEARER.",
                ),
                "grok" => (
                    ".grok/config.toml",
                    "toml",
                    false,
                    "Merge the TOML block into .grok/config.toml, trust the folder, and set AWR_TEAM_BEARER.",
                ),
                "zcode" => (
                    ".zcode/mcp.json",
                    "json",
                    true,
                    "Set AWR_TEAM_BEARER and verify the MCP server in ZCode.",
                ),
                "kimi" => (
                    ".kimi-code/mcp.json",
                    "json",
                    true,
                    "Includes ?catalog=compact for Moonshot schema size limits; trust the workspace and check /mcp.",
                ),
                "cursor" => (
                    ".cursor/mcp.json",
                    "json",
                    true,
                    "Reload Cursor MCP settings and set AWR_TEAM_BEARER.",
                ),
                "trae" => (
                    ".trae/mcp.json",
                    "json",
                    true,
                    "Enable 'Enable Project MCP' in Trae Settings > MCP and set AWR_TEAM_BEARER.",
                ),
                "workbuddy" => (
                    "~/.workbuddy/mcp.json",
                    "json",
                    false,
                    "Merge into ~/.workbuddy/mcp.json, then click Trust in WorkBuddy Connector Manager.",
                ),
                _ => unreachable!(),
            };
            (
                rel,
                fmt,
                writable,
                json!({ server_name: entry }),
                toml,
                note,
            )
        } else {
            let entry = match client {
                "cursor" | "workbuddy" => json!({
                    "type": "stdio",
                    "command": mcp_bin,
                    "args": ["--project", root_str]
                }),
                "kimi" => json!({
                    "command": mcp_bin,
                    "args": ["--project", root_str],
                    "cwd": root_str
                }),
                _ => json!({
                    "type": "stdio",
                    "command": mcp_bin,
                    "args": ["--project", root_str]
                }),
            };
            let toml = if matches!(client, "codex" | "grok") {
                Some(format!(
                    "[mcp_servers.awr]\ncommand = \"{}\"\nargs = [\"--project\", \"{}\"]\n",
                    mcp_bin.replace('\\', "\\\\").replace('"', "\\\""),
                    root_str.replace('\\', "\\\\").replace('"', "\\\""),
                ))
            } else {
                None
            };
            let (rel, fmt, writable, note) = match client {
                "claude" => (
                    ".mcp.json",
                    "json",
                    true,
                    "Confirm project identity via awr_query/awr_project_status in a fresh Claude Code session.",
                ),
                "codex" => (
                    ".codex/config.toml",
                    "toml",
                    false,
                    "Merge the TOML block into .codex/config.toml (or ~/.codex/config.toml).",
                ),
                "grok" => (
                    ".grok/config.toml",
                    "toml",
                    false,
                    "Run `grok mcp add --scope project awr -- ...` or merge into .grok/config.toml and trust the folder.",
                ),
                "zcode" => (
                    ".zcode/mcp.json",
                    "json",
                    true,
                    "Reload ZCode and confirm project identity before mutating.",
                ),
                "kimi" => (
                    ".kimi-code/mcp.json",
                    "json",
                    true,
                    "Trust the workspace in Kimi Code and inspect /mcp.",
                ),
                "cursor" => (
                    ".cursor/mcp.json",
                    "json",
                    true,
                    "Reload Cursor Customize/MCP and confirm project identity.",
                ),
                "trae" => (
                    ".trae/mcp.json",
                    "json",
                    true,
                    "Enable 'Enable Project MCP' in Trae Settings > MCP.",
                ),
                "workbuddy" => (
                    "~/.workbuddy/mcp.json",
                    "json",
                    false,
                    "Merge into ~/.workbuddy/mcp.json, then click Trust in WorkBuddy Connector Manager.",
                ),
                _ => unreachable!(),
            };
            (rel, fmt, writable, json!({ "awr": entry }), toml, note)
        };

    if !writable_project_json {
        if accept {
            return Err(Error::Unsupported(format!(
                "automatic --accept file merge is only supported for project-scoped JSON MCP configs; for {client} ({target_rel}), merge the previewed snippet manually"
            )));
        }
        let fp = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&json!({
                "client": client,
                "target": target_rel,
                "mcpServers": entry_json,
                "toml": toml_snippet,
            }))?)
        );
        return Ok(json!({
            "client": client,
            "mode": if use_team { "team" } else { "personal" },
            "format": format_kind,
            "path": target_rel,
            "writable": false,
            "written": false,
            "configuration": { "mcpServers": entry_json },
            "toml_snippet": toml_snippet,
            "preview_fingerprint": fp,
            "note": host_note,
        }));
    }

    let path = root.join(target_rel);
    let original = installation::read_configuration(&path)?;
    let mut merged: Value = match original.as_deref() {
        Some(bytes) => serde_json::from_slice(bytes).map_err(|_| {
            Error::InvalidInput("existing MCP configuration must be valid JSON".into())
        })?,
        None => json!({}),
    };
    if !merged.is_object() {
        return Err(Error::InvalidInput(
            "existing MCP configuration root must be a JSON object".into(),
        ));
    }
    let servers = merged
        .as_object_mut()
        .unwrap()
        .entry("mcpServers")
        .or_insert_with(|| json!({}));
    if !servers.is_object() {
        return Err(Error::InvalidInput(
            "existing MCP configuration mcpServers field must be a JSON object".into(),
        ));
    }
    for (k, v) in entry_json.as_object().unwrap() {
        servers
            .as_object_mut()
            .unwrap()
            .insert(k.clone(), v.clone());
    }
    let fingerprint = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&json!({
            "client": client,
            "path": path,
            "original": original,
            "configuration": merged,
        }))?)
    );
    if expected.is_some_and(|exp| exp != fingerprint) {
        return Err(Error::SourceConflict(
            "MCP configuration changed since preview; preview again".into(),
        ));
    }
    if accept {
        let _lock = crate::client::lock(root, "clients", "mcp-config-install")?;
        if installation::read_configuration(&path)? != original {
            return Err(Error::SourceConflict(
                "MCP configuration changed during write".into(),
            ));
        }
        let parent = path.parent().unwrap();
        let dir = if parent == root {
            awr_source::open_dir_exact(root)?
        } else {
            let root_dir = awr_source::open_dir_exact(root)?;
            if let Err(e) = root_dir.create_dir(parent.file_name().unwrap()) {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(e.into());
                }
            }
            awr_source::open_dir_exact(parent)?
        };
        let temporary = format!("awr-mcp-cfg-{}.json", Id::new());
        let mut options = cap_std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = dir.open_with(&temporary, &options)?;
        let result = (|| -> Result<()> {
            file.write_all(&serde_json::to_vec_pretty(&merged)?)?;
            file.sync_all()?;
            if installation::read_configuration(&path)? != original {
                return Err(Error::SourceConflict(
                    "MCP configuration changed during write".into(),
                ));
            }
            dir.rename(&temporary, &dir, path.file_name().unwrap())?;
            Ok(())
        })();
        if result.is_err() {
            let _ = dir.remove_file(&temporary);
        }
        result?;
    }
    Ok(json!({
        "client": client,
        "mode": if use_team { "team" } else { "personal" },
        "format": format_kind,
        "path": path,
        "writable": true,
        "written": accept,
        "configuration": merged,
        "preview_fingerprint": fingerprint,
        "note": host_note,
    }))
}

pub fn status(root: &Path, client: Option<&str>, json_output: bool) -> Result<()> {
    let adapters = installation::inspect_host_adapters(root, client)?;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({"adapters":adapters,"read_only":true,"source_refresh_performed":false})
            )?
        );
    } else {
        for adapter in adapters {
            println!(
                "{}: installed: {}; outdated: {}; paths: {}; adapter version: {}; program exists: {}; events: {}; gates consistent: {}; write gate: {}; completion reminder: {}; activation: {}{}; probe: {} (observe={}, block_pre_write={}, replay_recovery={})",
                adapter.client,
                adapter.installed,
                adapter.outdated,
                if adapter.paths.is_empty() {
                    "none".into()
                } else {
                    adapter
                        .paths
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                },
                adapter
                    .adapter_version
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "none".into()),
                adapter.program_exists,
                adapter.events.into_iter().collect::<Vec<_>>().join(", "),
                adapter.gates_consistent,
                adapter.write_gate,
                adapter.completion_reminder,
                adapter.activation,
                adapter
                    .observed_at
                    .map(|t| format!(" at {t} (Unix milliseconds)"))
                    .unwrap_or_default(),
                adapter.capability_probe.probe_status,
                adapter.capability_probe.can_observe,
                adapter.capability_probe.can_block_pre_write,
                adapter.capability_probe.can_replay_recovery,
            );
        }
    }
    Ok(())
}
