//! Runtime host capability prober for coding-agent CLIs (`codex`, `claude`, `grok`, `zcode`, `kimi`, `generic`).
//!
//! Unknown or unverified host capabilities always default to `unsupported` / `false`.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_VERSION_LEN: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityState {
    Supported,
    Unsupported,
    Unknown,
}

impl CapabilityState {
    /// Unknown always defaults to unsupported for enforcement and advertisement decisions.
    pub fn effective_supported(self) -> bool {
        matches!(self, Self::Supported)
    }

    /// Maps to Team `ClientInfo.capabilities` wire support strings.
    pub fn as_wire_support(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Unsupported | Self::Unknown => "unsupported",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCapabilityProbe {
    pub client: String,
    pub display_name: String,
    pub executable: Option<String>,
    pub binary_found: bool,
    pub detected_version: Option<String>,
    pub can_observe: bool,
    pub can_block_pre_write: bool,
    pub can_replay_recovery: bool,
    pub usage_visibility: CapabilityState,
    pub model_visibility: CapabilityState,
    pub progress_reporting: CapabilityState,
    pub probe_status: String,
}

impl HostCapabilityProbe {
    /// Formats a Team `session.start` / `session.checkpoint` `client_info` object strictly
    /// adhering to the server schema (`product`, `version`, `capabilities`).
    pub fn to_client_info(&self, fallback_version: &str) -> Value {
        let product = if self.display_name.trim().is_empty() {
            "AWR CLI"
        } else {
            self.display_name.as_str()
        };
        let version = self
            .detected_version
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(fallback_version);
        json!({
            "product": product,
            "version": sanitize_short(version, MAX_VERSION_LEN),
            "capabilities": {
                "model": self.model_visibility.as_wire_support(),
                "usage": self.usage_visibility.as_wire_support(),
                "progress": self.progress_reporting.as_wire_support(),
            }
        })
    }
}

struct HostDescriptor {
    client: &'static str,
    display_name: &'static str,
    binary: Option<&'static str>,
    dialect_can_observe: bool,
    dialect_can_block_pre_write: bool,
    dialect_can_replay_recovery: bool,
    dialect_usage_visibility: CapabilityState,
}

fn descriptor_for(client: &str) -> Option<HostDescriptor> {
    match client {
        "claude" => Some(HostDescriptor {
            client: "claude",
            display_name: "Claude Code",
            binary: Some("claude"),
            dialect_can_observe: true,
            dialect_can_block_pre_write: true,
            dialect_can_replay_recovery: true,
            dialect_usage_visibility: CapabilityState::Unsupported,
        }),
        "codex" => Some(HostDescriptor {
            client: "codex",
            display_name: "Codex CLI",
            binary: Some("codex"),
            dialect_can_observe: true,
            // Codex legacy hook dialect continues on Ask/Deny decisions rather than hard-blocking.
            dialect_can_block_pre_write: false,
            dialect_can_replay_recovery: true,
            dialect_usage_visibility: CapabilityState::Unsupported,
        }),
        "grok" => Some(HostDescriptor {
            client: "grok",
            display_name: "Grok CLI",
            binary: Some("grok"),
            dialect_can_observe: true,
            dialect_can_block_pre_write: true,
            dialect_can_replay_recovery: true,
            dialect_usage_visibility: CapabilityState::Unsupported,
        }),
        "zcode" => Some(HostDescriptor {
            client: "zcode",
            display_name: "ZCode CLI",
            binary: Some("zcode"),
            dialect_can_observe: true,
            dialect_can_block_pre_write: true,
            dialect_can_replay_recovery: true,
            dialect_usage_visibility: CapabilityState::Unsupported,
        }),
        "kimi" => Some(HostDescriptor {
            client: "kimi",
            display_name: "Kimi CLI",
            binary: Some("kimi"),
            dialect_can_observe: true,
            dialect_can_block_pre_write: false,
            dialect_can_replay_recovery: true,
            dialect_usage_visibility: CapabilityState::Unsupported,
        }),
        "generic" => Some(HostDescriptor {
            client: "generic",
            display_name: "AWR CLI",
            binary: None,
            dialect_can_observe: true,
            dialect_can_block_pre_write: true,
            dialect_can_replay_recovery: true,
            dialect_usage_visibility: CapabilityState::Unsupported,
        }),
        _ => None,
    }
}

/// Probes installed binary availability and `--version` for the given coding-agent host.
/// Never fails when a host binary is absent; unknown capabilities default to unsupported.
pub fn probe_host_capabilities(client: &str) -> HostCapabilityProbe {
    let path_env = std::env::var_os("PATH");
    probe_host_capabilities_with_path(client, path_env.as_deref())
}

pub fn probe_host_capabilities_with_path(
    client: &str,
    path_override: Option<&OsStr>,
) -> HostCapabilityProbe {
    let normalized = client.trim().to_ascii_lowercase();
    let Some(desc) = descriptor_for(&normalized) else {
        return HostCapabilityProbe {
            client: normalized,
            display_name: "Unknown Host".into(),
            executable: None,
            binary_found: false,
            detected_version: None,
            can_observe: false,
            can_block_pre_write: false,
            can_replay_recovery: false,
            usage_visibility: CapabilityState::Unsupported,
            model_visibility: CapabilityState::Unsupported,
            progress_reporting: CapabilityState::Unsupported,
            probe_status: "unknown_client".into(),
        };
    };

    let Some(bin_name) = desc.binary else {
        // Built-in generic receiver runs inside AWR CLI itself.
        return HostCapabilityProbe {
            client: desc.client.into(),
            display_name: desc.display_name.into(),
            executable: Some("awr".into()),
            binary_found: true,
            detected_version: Some(env!("CARGO_PKG_VERSION").into()),
            can_observe: desc.dialect_can_observe,
            can_block_pre_write: desc.dialect_can_block_pre_write,
            can_replay_recovery: desc.dialect_can_replay_recovery,
            usage_visibility: desc.dialect_usage_visibility,
            model_visibility: CapabilityState::Unsupported,
            progress_reporting: CapabilityState::Supported,
            probe_status: "builtin_generic".into(),
        };
    };

    let Some(bin_path) = find_executable(bin_name, path_override) else {
        return HostCapabilityProbe {
            client: desc.client.into(),
            display_name: desc.display_name.into(),
            executable: Some(bin_name.into()),
            binary_found: false,
            detected_version: None,
            // Without an installed executable, never claim verified runtime support.
            can_observe: false,
            can_block_pre_write: false,
            can_replay_recovery: false,
            usage_visibility: CapabilityState::Unsupported,
            model_visibility: CapabilityState::Unsupported,
            progress_reporting: CapabilityState::Supported,
            probe_status: "binary_absent".into(),
        };
    };

    let version = probe_binary_version(&bin_path);
    let verified = version.is_some();
    HostCapabilityProbe {
        client: desc.client.into(),
        display_name: desc.display_name.into(),
        executable: Some(bin_name.into()),
        binary_found: true,
        detected_version: version,
        can_observe: verified && desc.dialect_can_observe,
        can_block_pre_write: verified && desc.dialect_can_block_pre_write,
        can_replay_recovery: verified && desc.dialect_can_replay_recovery,
        usage_visibility: if verified {
            desc.dialect_usage_visibility
        } else {
            CapabilityState::Unsupported
        },
        model_visibility: CapabilityState::Unsupported,
        progress_reporting: CapabilityState::Supported,
        probe_status: if verified {
            "verified_installed".into()
        } else {
            "version_probe_failed".into()
        },
    }
}

pub fn probe_all_hosts() -> Vec<HostCapabilityProbe> {
    ["codex", "claude", "grok", "zcode", "kimi", "generic"]
        .into_iter()
        .map(probe_host_capabilities)
        .collect()
}

fn find_executable(program: &str, path_override: Option<&OsStr>) -> Option<PathBuf> {
    let path_var = path_override?;
    for dir in std::env::split_paths(path_var) {
        let candidate = dir.join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        if cfg!(windows) {
            for ext in ["exe", "cmd", "bat"] {
                let win = dir.join(format!("{program}.{ext}"));
                if win.is_file() {
                    return Some(win);
                }
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn probe_binary_version(binary: &Path) -> Option<String> {
    let mut child = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let output = child.wait_with_output().ok()?;
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let line = stdout
                    .lines()
                    .chain(stderr.lines())
                    .map(str::trim)
                    .find(|l| !l.is_empty())?;
                let clean = sanitize_short(line, MAX_VERSION_LEN);
                if clean.is_empty() || awr_core::ensure_public_text(&clean).is_err() {
                    return None;
                }
                return Some(clean);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn sanitize_short(raw: &str, max: usize) -> String {
    let trimmed = raw.trim();
    let mut end = trimmed.len().min(max);
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end]
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn unknown_and_absent_hosts_default_all_capabilities_to_unsupported() {
        let empty_path = OsStr::new("");
        for host in ["codex", "grok", "zcode", "claude", "kimi"] {
            let probe = probe_host_capabilities_with_path(host, Some(empty_path));
            assert!(!probe.binary_found, "{host}");
            assert_eq!(probe.probe_status, "binary_absent");
            assert!(!probe.can_observe);
            assert!(!probe.can_block_pre_write);
            assert!(!probe.can_replay_recovery);
            assert!(!probe.usage_visibility.effective_supported());
            assert_eq!(probe.usage_visibility, CapabilityState::Unsupported);
        }

        let unknown = probe_host_capabilities_with_path("mystery-agent", Some(empty_path));
        assert_eq!(unknown.probe_status, "unknown_client");
        assert!(!unknown.can_observe);
        assert!(!unknown.can_block_pre_write);
        assert!(!unknown.can_replay_recovery);
        assert_eq!(unknown.usage_visibility, CapabilityState::Unsupported);
        assert_eq!(
            CapabilityState::Unknown.effective_supported(),
            false,
            "unknown capability must always default to unsupported"
        );
    }

    #[cfg(unix)]
    #[test]
    fn probes_installed_codex_grok_and_zcode_binaries_on_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("awr-host-probe-{}", awr_core::Id::new()));
        fs::create_dir_all(&dir).unwrap();
        for (bin, ver) in [
            ("codex", "codex 0.42.0"),
            ("grok", "grok-cli 1.3.2"),
            ("zcode", "zcode 2.1.0"),
        ] {
            let path = dir.join(bin);
            fs::write(&path, format!("#!/bin/sh\necho '{ver}'\n")).unwrap();
            let mut perms = fs::metadata(&path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).unwrap();
        }

        let codex = probe_host_capabilities_with_path("codex", Some(dir.as_os_str()));
        assert!(codex.binary_found);
        assert_eq!(codex.detected_version.as_deref(), Some("codex 0.42.0"));
        assert!(codex.can_observe);
        assert!(!codex.can_block_pre_write);
        assert!(codex.can_replay_recovery);
        assert_eq!(codex.usage_visibility, CapabilityState::Unsupported);

        let grok = probe_host_capabilities_with_path("grok", Some(dir.as_os_str()));
        assert!(grok.binary_found);
        assert_eq!(grok.display_name, "Grok CLI");
        assert_eq!(grok.detected_version.as_deref(), Some("grok-cli 1.3.2"));
        assert!(grok.can_observe);
        assert!(grok.can_block_pre_write);
        assert!(grok.can_replay_recovery);
        assert_eq!(grok.usage_visibility, CapabilityState::Unsupported);

        let zcode = probe_host_capabilities_with_path("zcode", Some(dir.as_os_str()));
        assert!(zcode.binary_found);
        assert_eq!(zcode.display_name, "ZCode CLI");
        assert_eq!(zcode.detected_version.as_deref(), Some("zcode 2.1.0"));
        assert!(zcode.can_observe);
        assert!(zcode.can_block_pre_write);
        assert!(zcode.can_replay_recovery);
        assert_eq!(zcode.usage_visibility, CapabilityState::Unsupported);

        let client_info = grok.to_client_info("1.0.0");
        assert_eq!(client_info["product"], "Grok CLI");
        assert_eq!(client_info["version"], "grok-cli 1.3.2");
        assert_eq!(client_info["capabilities"]["progress"], "supported");
        assert_eq!(client_info["capabilities"]["usage"], "unsupported");

        fs::remove_dir_all(&dir).unwrap();
    }
}
