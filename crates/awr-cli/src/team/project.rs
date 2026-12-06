use std::path::Path;

use awr_core::Error;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use url::Url;

use super::binding::{self, validate_bearer_token};
use super::client::TeamClient;
use crate::cli_failure::CliResult;
use crate::remote::{load_profile, remote_name};

#[derive(Debug, Subcommand)]
pub enum ProjectCommand {
    /// Dynamically create a new Team project without editing service.toml or restarting awr-server.
    Create(CreateProjectArgs),
}

#[derive(Debug, Args)]
pub struct CreateProjectArgs {
    /// Unique project key slug (1..64 ASCII letters, digits, '-' or '_').
    #[arg(long)]
    pub key: String,
    /// Human-readable project title.
    #[arg(long)]
    pub title: String,
    /// Initial workstream external key (defaults to 'main').
    #[arg(long)]
    pub workstream_key: Option<String>,
    /// Initial workstream title (defaults to 'Main').
    #[arg(long)]
    pub workstream_title: Option<String>,
    /// Optional IANA time zone (e.g. 'Asia/Shanghai' or 'UTC').
    #[arg(long)]
    pub time_zone: Option<String>,
    /// Optional tenant ID when the Team server hosts multiple tenants.
    #[arg(long)]
    pub tenant_id: Option<String>,
    /// Team server base URL (e.g. 'https://team.example.com'); falls back to --remote or .awr/team-binding.json.
    #[arg(long)]
    pub team_url: Option<String>,
    /// Named remote profile to resolve server URL and credential env.
    #[arg(long, value_parser = remote_name)]
    pub remote: Option<String>,
    /// Environment variable holding a tenant-scoped admin Bearer token (used with --team-url).
    #[arg(long, default_value = "AWR_TEAM_TOKEN")]
    pub token_env: String,
}

pub fn run(project_root: &Path, command: &ProjectCommand, json_output: bool) -> CliResult<()> {
    match command {
        ProjectCommand::Create(args) => run_create(project_root, args, json_output),
    }
}

fn validate_slug(value: &str, label: &str) -> Result<String, Error> {
    let trimmed = value.trim();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 64
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_'))
    {
        return Err(Error::InvalidInput(format!(
            "{label} must be 1..64 ASCII letters, digits, '-' or '_' starting with a letter or digit"
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_title(value: &str, label: &str) -> Result<String, Error> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 120 || trimmed.chars().any(char::is_control) {
        return Err(Error::InvalidInput(format!(
            "{label} must be nonempty, <= 120 UTF-8 bytes, and contain no control characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn derive_service_base_url(url_str: &str) -> Result<Url, Error> {
    let parsed = Url::parse(url_str.trim())
        .map_err(|_| Error::InvalidInput("invalid Team server URL".into()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(Error::InvalidInput(
            "Team server URL must use http or https".into(),
        ));
    }
    let mut base = parsed;
    if let Some(idx) = base.path().find("/v1/projects/") {
        let prefix = base.path()[..idx].to_string();
        base.set_path(&prefix);
    }
    base.set_query(None);
    base.set_fragment(None);
    Ok(base)
}

fn create_projects_endpoint(base: &Url) -> Result<Url, Error> {
    let raw = format!("{}/v1/projects", base.as_str().trim_end_matches('/'));
    Url::parse(&raw).map_err(|_| Error::InvalidInput("invalid Team projects endpoint URL".into()))
}

fn resolve_endpoint_and_client(
    project_root: &Path,
    args: &CreateProjectArgs,
) -> CliResult<(Url, Url, TeamClient)> {
    if let Some(team_url) = args.team_url.as_deref() {
        let base = derive_service_base_url(team_url)?;
        let endpoint = create_projects_endpoint(&base)?;
        let token = std::env::var(&args.token_env).map_err(|_| {
            Error::InvalidInput(format!(
                "set {} to a nonempty valid tenant-scoped admin Bearer credential",
                args.token_env
            ))
        })?;
        validate_bearer_token(&token)?;
        let client = TeamClient::with_urls_and_token(
            endpoint.clone(),
            endpoint.clone(),
            endpoint.clone(),
            token,
        )?;
        return Ok((base, endpoint, client));
    }
    if let Some(remote) = args.remote.as_deref() {
        let profile = load_profile(project_root, remote)?;
        let base = derive_service_base_url(&profile.endpoint)?;
        let endpoint = create_projects_endpoint(&base)?;
        let client = TeamClient::new(&profile)?;
        return Ok((base, endpoint, client));
    }
    if let Some(binding) = binding::load_project_binding(project_root)? {
        let base = derive_service_base_url(&binding.mcp_url)?;
        let endpoint = create_projects_endpoint(&base)?;
        let client = TeamClient::from_binding(project_root, &binding)?;
        return Ok((base, endpoint, client));
    }
    Err(Error::InvalidInput(
        "pass --team-url, --remote <name>, or run inside a project with .awr/team-binding.json"
            .into(),
    )
    .into())
}

fn build_create_payload(args: &CreateProjectArgs) -> Result<Value, Error> {
    let key = validate_slug(&args.key, "--key")?;
    let title = validate_title(&args.title, "--title")?;
    let mut payload = serde_json::Map::new();
    payload.insert("protocol_version".into(), json!(1));
    payload.insert("key".into(), json!(key));
    payload.insert("title".into(), json!(title));
    if let Some(ws_key) = args.workstream_key.as_deref() {
        payload.insert(
            "workstream_key".into(),
            json!(validate_slug(ws_key, "--workstream-key")?),
        );
    }
    if let Some(ws_title) = args.workstream_title.as_deref() {
        payload.insert(
            "workstream_title".into(),
            json!(validate_title(ws_title, "--workstream-title")?),
        );
    }
    if let Some(tz) = args
        .time_zone
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if tz.len() > 64
            || !tz
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+' | b':'))
        {
            return Err(Error::InvalidInput("invalid --time-zone value".into()));
        }
        payload.insert("time_zone".into(), json!(tz));
    }
    if let Some(tenant) = args
        .tenant_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if tenant.len() > 128 || tenant.chars().any(char::is_control) {
            return Err(Error::InvalidInput("invalid --tenant-id value".into()));
        }
        payload.insert("tenant_id".into(), json!(tenant));
    }
    Ok(Value::Object(payload))
}

fn run_create(project_root: &Path, args: &CreateProjectArgs, json_output: bool) -> CliResult<()> {
    let payload = build_create_payload(args)?;
    let (base, endpoint, client) = resolve_endpoint_and_client(project_root, args)?;
    let response = client.post_raw_url(&endpoint, &payload)?;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&response).expect("create project response serializes")
        );
        return Ok(());
    }
    let key = response
        .pointer("/project/key")
        .and_then(Value::as_str)
        .unwrap_or(&args.key);
    let title = response
        .pointer("/project/title")
        .and_then(Value::as_str)
        .unwrap_or(&args.title);
    let ws_id = response
        .get("workstream_id")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    println!("Created Team project: {title} ({key})");
    println!("Default workstream: {ws_id}");
    println!(
        "Next step: awr team join --url {} --project {key}",
        base.as_str().trim_end_matches('/')
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_base_url_from_project_mcp_url_and_root_url() {
        let from_mcp =
            derive_service_base_url("https://team.example.com/v1/projects/alpha/mcp").unwrap();
        assert_eq!(
            create_projects_endpoint(&from_mcp).unwrap().as_str(),
            "https://team.example.com/v1/projects"
        );

        let from_root = derive_service_base_url("http://127.0.0.1:8080/").unwrap();
        assert_eq!(
            create_projects_endpoint(&from_root).unwrap().as_str(),
            "http://127.0.0.1:8080/v1/projects"
        );
    }

    #[test]
    fn builds_and_validates_create_payload() {
        let args = CreateProjectArgs {
            key: "payments-v2".into(),
            title: "Payments Platform".into(),
            workstream_key: Some("core".into()),
            workstream_title: Some("Core API".into()),
            time_zone: Some("Asia/Shanghai".into()),
            tenant_id: None,
            team_url: Some("http://127.0.0.1:8080".into()),
            remote: None,
            token_env: "AWR_TEAM_TOKEN".into(),
        };
        let body = build_create_payload(&args).unwrap();
        assert_eq!(body["protocol_version"], 1);
        assert_eq!(body["key"], "payments-v2");
        assert_eq!(body["title"], "Payments Platform");
        assert_eq!(body["workstream_key"], "core");
        assert_eq!(body["workstream_title"], "Core API");
        assert_eq!(body["time_zone"], "Asia/Shanghai");

        let invalid = CreateProjectArgs {
            key: "../bad".into(),
            ..args
        };
        assert!(build_create_payload(&invalid).is_err());
    }
}
