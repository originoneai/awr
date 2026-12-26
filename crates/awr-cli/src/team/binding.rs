use awr_core::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use url::Url;

pub const BINDING_ENV_VAR: &str = "AWR_TEAM_BINDING_FILE";
pub const MODE_ENV_VAR: &str = "AWR_MODE";
pub const DEFAULT_BINDING_REL_PATH: &str = ".awr/team-binding.json";

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TeamBinding {
    #[serde(default)]
    pub version: Option<u32>,
    pub authority_mode: String,
    #[serde(default)]
    pub project_id: Option<String>,
    pub project_key: String,
    #[serde(default)]
    pub tenant_id: Option<String>,
    pub mcp_url: String,
    #[serde(default)]
    pub web_url: Option<String>,
    #[serde(default)]
    pub actor_id: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    pub credential_file: String,
    #[serde(default)]
    pub workstream_id: Option<String>,
    #[serde(default)]
    pub personal_history_revision: Option<u64>,
}

impl TeamBinding {
    pub fn validate(&self) -> Result<()> {
        if self.authority_mode != "team_server" {
            return Err(Error::InvalidInput(format!(
                "unsupported team binding authority_mode: {}",
                self.authority_mode
            )));
        }
        if self.project_key.trim().is_empty()
            || matches!(self.project_key.as_str(), "." | "..")
            || self.project_key.chars().any(char::is_control)
        {
            return Err(Error::InvalidInput(
                "team binding project_key must be a valid nonempty identifier".into(),
            ));
        }
        let parsed = Url::parse(&self.mcp_url)
            .map_err(|_| Error::InvalidInput("team binding mcp_url is not a valid URL".into()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(Error::InvalidInput(
                "team binding mcp_url must use http or https".into(),
            ));
        }
        if self.credential_file.trim().is_empty() {
            return Err(Error::InvalidInput(
                "team binding credential_file must be nonempty".into(),
            ));
        }
        Ok(())
    }

    pub fn endpoint_url(&self, suffix: &str) -> Result<Url> {
        self.validate()?;
        let base = self.mcp_url.trim_end_matches('/');
        let root = base.strip_suffix("/mcp").unwrap_or(base);
        let full = format!("{root}/{suffix}");
        Url::parse(&full).map_err(|_| {
            Error::InvalidInput(format!(
                "invalid Team {suffix} endpoint derived from mcp_url"
            ))
        })
    }

    pub fn query_url(&self) -> Result<Url> {
        self.endpoint_url("query")
    }

    pub fn command_url(&self) -> Result<Url> {
        self.endpoint_url("command")
    }

    pub fn planning_suggest_url(&self) -> Result<Url> {
        self.endpoint_url("planning/suggest")
    }

    pub fn read_bearer_token(&self, project_root: &Path) -> Result<String> {
        let raw_path = PathBuf::from(&self.credential_file);
        let path = if raw_path.is_absolute() {
            raw_path
        } else {
            project_root.join(raw_path)
        };
        let raw = fs::read_to_string(&path).map_err(|_| {
            Error::InvalidInput(format!(
                "could not read Team credential file: {}",
                path.display()
            ))
        })?;
        let token = raw.trim_end_matches(&['\r', '\n'][..]).to_owned();
        validate_bearer_token(&token)?;
        Ok(token)
    }

    pub fn summary_json(&self) -> Value {
        json!({
            "authority_mode": self.authority_mode,
            "project_id": self.project_id,
            "project_key": self.project_key,
            "tenant_id": self.tenant_id,
            "mcp_url": self.mcp_url,
            "web_url": self.web_url,
            "actor_id": self.actor_id,
            "client_id": self.client_id,
            "workstream_id": self.workstream_id,
            "personal_history_revision": self.personal_history_revision,
        })
    }
}

pub fn validate_bearer_token(token: &str) -> Result<()> {
    let data = token.trim_end_matches('=');
    if data.is_empty()
        || !data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
    {
        return Err(Error::InvalidInput(
            "Team Bearer credential must be a nonempty valid RFC 6750 token".into(),
        ));
    }
    Ok(())
}

pub fn binding_file_path(project: &Path) -> PathBuf {
    let selected = std::env::var(BINDING_ENV_VAR).ok();
    let path = selected
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_BINDING_REL_PATH);
    if Path::new(path).is_absolute() {
        return PathBuf::from(path);
    }
    // A canonical Windows root already converts joined separators to backslashes.
    // Match that spelling on ordinary roots too: the serialized path scopes local data.
    #[cfg(windows)]
    let path = path.replace('/', "\\");
    project.join(path)
}

pub fn load_project_binding(project: &Path) -> Result<Option<TeamBinding>> {
    if let Ok(mode) = std::env::var(MODE_ENV_VAR) {
        if mode.trim().eq_ignore_ascii_case("personal") {
            return Ok(None);
        }
    }
    let path = binding_file_path(project);
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path).map_err(|e| {
        Error::InvalidInput(format!(
            "failed to read Team binding file {}: {e}",
            path.display()
        ))
    })?;
    let binding: TeamBinding = serde_json::from_str(&raw).map_err(|e| {
        Error::InvalidInput(format!(
            "invalid Team binding JSON in {}: {e}",
            path.display()
        ))
    })?;
    binding.validate()?;
    Ok(Some(binding))
}

pub fn companion_profile_key(project: &Path, binding: &TeamBinding) -> Result<String> {
    // This separates local profiles offline. It does not authenticate the user or
    // protect the database from someone with filesystem access.
    let path = binding_file_path(project);
    let profile = serde_json::to_vec(&(
        binding.mcp_url.trim_end_matches('/'),
        &binding.tenant_id,
        &binding.project_id,
        &binding.project_key,
        &binding.actor_id,
        &binding.client_id,
        path.strip_prefix(project).unwrap_or(&path),
        &binding.credential_file,
    ))?;
    Ok(format!("{:x}", Sha256::digest(profile)))
}

/// Computes a stable, opaque workstation/checkout identifier from the host name and
/// canonical repository root. Raw hostnames and OS user paths are never exposed.
pub fn workstation_id(canonical_root: &Path) -> String {
    let host = std::env::var("AWR_WORKSTATION_HOST")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("HOSTNAME")
                .or_else(|_| std::env::var("COMPUTERNAME"))
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "unknown-host".into());
    let mut hasher = Sha256::new();
    hasher.update(b"awr-workstation-v1\0");
    hasher.update(host.as_bytes());
    hasher.update(b"\0");
    hasher.update(canonical_root.to_string_lossy().as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    format!("ws-{}", &hex[..16])
}

pub fn open_companion(
    project: &Path,
    binding: Option<&TeamBinding>,
) -> Result<awr_store::LocalCompanionStore> {
    let store = awr_store::LocalCompanionStore::open(project)?;
    let Some(binding) = binding else {
        return Ok(store);
    };
    Ok(store.with_team_scope(companion_profile_key(project, binding)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_derives_query_and_command_urls() {
        let binding = TeamBinding {
            version: Some(1),
            authority_mode: "team_server".into(),
            project_id: Some("01M1".into()),
            project_key: "awr".into(),
            tenant_id: Some("originone".into()),
            mcp_url: "https://beta.awr.example/v1/projects/awr/mcp".into(),
            web_url: Some("https://beta.awr.example/projects/awr".into()),
            actor_id: Some("dev-1".into()),
            client_id: Some("cli-1".into()),
            credential_file: "/tmp/token".into(),
            workstream_id: None,
            personal_history_revision: None,
        };
        assert_eq!(
            binding.query_url().unwrap().as_str(),
            "https://beta.awr.example/v1/projects/awr/query"
        );
        assert_eq!(
            binding.command_url().unwrap().as_str(),
            "https://beta.awr.example/v1/projects/awr/command"
        );
        assert_eq!(
            binding.planning_suggest_url().unwrap().as_str(),
            "https://beta.awr.example/v1/projects/awr/planning/suggest"
        );
    }

    #[test]
    fn binding_rejects_non_team_server_mode_and_bad_tokens() {
        let mut binding = TeamBinding {
            version: Some(1),
            authority_mode: "source_first".into(),
            project_id: None,
            project_key: "awr".into(),
            tenant_id: None,
            mcp_url: "https://beta.awr.example/v1/projects/awr/mcp".into(),
            web_url: None,
            actor_id: None,
            client_id: None,
            credential_file: "/tmp/token".into(),
            workstream_id: None,
            personal_history_revision: None,
        };
        assert!(binding.validate().is_err());
        binding.authority_mode = "team_server".into();
        assert!(binding.validate().is_ok());

        assert!(validate_bearer_token("valid_token-123.abc==").is_ok());
        assert!(validate_bearer_token("").is_err());
        assert!(validate_bearer_token("bad token with space").is_err());
    }
}
