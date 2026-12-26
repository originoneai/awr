use super::binding::{TeamBinding, binding_file_path, validate_bearer_token};
use super::client::TeamClient;
use crate::cli_failure::CliResult;
use awr_core::Error;
use clap::Args;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use url::Url;

const DEFAULT_TOKEN_ENV: &str = "AWR_TEAM_TOKEN";
const TEAM_GITIGNORE_ENTRIES: &[&str] = &[
    ".awr/team/",
    ".awr/team-binding.json",
    ".awr/local-companion.db*",
];

#[derive(Debug, Args)]
pub struct JoinArgs {
    /// Team invite or endpoint URL (e.g. https://host/v1/projects/<key>/mcp or https://host/projects/<key>).
    pub url: String,
    /// Project key (inferred from URL when present).
    #[arg(long)]
    pub project_key: Option<String>,
    /// Optional Team project ULID (or `project_id` query parameter in the URL).
    #[arg(long)]
    pub project_id: Option<String>,
    /// Optional Team tenant identifier (or `tenant_id` query parameter in the URL).
    #[arg(long)]
    pub tenant_id: Option<String>,
    /// Expected member identifier. Verified joins check it against the signed-in account.
    #[arg(long)]
    pub actor: Option<String>,
    /// Expected client identifier. Verified joins check it against the signed-in client.
    #[arg(long)]
    pub client: Option<String>,
    /// Optional default workstream ULID (or `workstream_id` query parameter).
    #[arg(long)]
    pub workstream: Option<String>,
    /// Read the Bearer credential from a local file instead of the environment.
    #[arg(long, conflicts_with_all = ["token_stdin", "token_env"])]
    pub token_file: Option<PathBuf>,
    /// Read the Bearer credential from stdin (avoids command-line exposure).
    #[arg(long, conflicts_with_all = ["token_file", "token_env"])]
    pub token_stdin: bool,
    /// Environment variable containing the Bearer credential (default: AWR_TEAM_TOKEN).
    #[arg(long, conflicts_with_all = ["token_file", "token_stdin"])]
    pub token_env: Option<String>,
    /// Write binding without contacting the remote Team service to verify capabilities.
    #[arg(long)]
    pub skip_verify: bool,
    /// Overwrite an existing .awr/team-binding.json if present.
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedInvite {
    mcp_url: String,
    web_url: Option<String>,
    project_key: String,
    project_id: Option<String>,
    tenant_id: Option<String>,
    actor_id: Option<String>,
    client_id: Option<String>,
    workstream_id: Option<String>,
    query_token: Option<String>,
}

pub fn run(project: &Path, args: &JoinArgs, json_output: bool) -> CliResult<()> {
    let root = project
        .canonicalize()
        .unwrap_or_else(|_| project.to_path_buf());
    let binding_path = binding_file_path(&root);
    if binding_path.is_file() && !args.force {
        return Err(Error::InvalidInput(format!(
            "Team binding already exists at {}; pass --force to replace it",
            binding_path.display()
        ))
        .into());
    }

    let parsed = parse_invite_url(&args.url, args.project_key.as_deref())?;
    let token = resolve_token(args, parsed.query_token.as_deref())?;
    validate_bearer_token(&token)?;

    let actor_id = args.actor.clone().or(parsed.actor_id);
    let client_id = args.client.clone().or(parsed.client_id);
    let project_id = args.project_id.clone().or(parsed.project_id);
    let tenant_id = args.tenant_id.clone().or(parsed.tenant_id);
    let workstream_id = args.workstream.clone().or(parsed.workstream_id);

    let local_path = binding_path.strip_prefix(&root).unwrap_or(&binding_path);
    let mut binding = TeamBinding {
        version: Some(1),
        authority_mode: "team_server".into(),
        project_id,
        project_key: parsed.project_key,
        tenant_id,
        mcp_url: parsed.mcp_url,
        web_url: parsed.web_url,
        actor_id,
        client_id,
        credential_file: String::new(),
        workstream_id,
        personal_history_revision: None,
    };
    // An unverified join cannot safely reuse a previous account's local profile.
    binding.credential_file = format!(
        ".awr/team/offline-{}-{}.token",
        credential_profile_hash(local_path, &binding)?,
        awr_core::Id::new()
    );
    binding.validate()?;

    let verified_capabilities = if args.skip_verify {
        None
    } else {
        let query_url = binding.query_url()?;
        let command_url = binding.command_url()?;
        let planning_suggest_url = binding.planning_suggest_url()?;
        let client = TeamClient::with_urls_and_token(
            query_url,
            command_url,
            planning_suggest_url,
            token.clone(),
        )?;
        let caps = client.query_raw(&json!({"protocol_version": 1, "op": "capabilities"}))?;
        let actor = verified_id(&caps, "actor_id", binding.actor_id.as_deref())?;
        let client = verified_id(&caps, "client_id", binding.client_id.as_deref())?;
        if let Some(tenant) =
            verified_optional_id(&caps, "tenant_id", binding.tenant_id.as_deref())?
        {
            binding.tenant_id = Some(tenant);
        }
        if let Some(project) =
            verified_optional_id(&caps, "project_id", binding.project_id.as_deref())?
        {
            binding.project_id = Some(project);
        }
        binding.actor_id = Some(actor);
        binding.client_id = Some(client);
        binding.credential_file = credential_location(local_path, &binding)?;
        Some(caps)
    };

    let credential_rel = &binding.credential_file;
    write_credential_file(&root.join(credential_rel), &token)?;
    write_binding_file(&binding_path, &binding)?;
    let companion = super::binding::open_companion(&root, Some(&binding))?;
    let companion_summary = companion.summary()?;
    let gitignore_updated = ensure_gitignore_entries(&root)?;

    let value = json!({
        "ok": true,
        "mode": "team_connected",
        "verified": verified_capabilities.is_some(),
        "binding_path": binding_path.display().to_string(),
        "credential_file": credential_rel,
        "gitignore_updated": gitignore_updated,
        "binding": binding.summary_json(),
        "companion": {
            "path": awr_store::LocalCompanionStore::db_path(&root).display().to_string(),
            "open_notes": companion_summary.open_notes,
            "active_bindings": companion_summary.active_bindings,
        },
        "remote_protocol_version": verified_capabilities
            .as_ref()
            .and_then(|v| v.get("protocol_version").cloned())
            .unwrap_or(Value::Null),
    });

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&value).expect("join JSON serializes")
        );
    } else {
        println!(
            "Joined Team project '{}' ({})\nBinding: {}\nCredential: {} (0600)\nCompanion: {}\nVerified: {}\nNext: run `awr team status` or `awr team work next`",
            binding.project_key,
            binding.mcp_url,
            binding_path.display(),
            credential_rel,
            awr_store::LocalCompanionStore::db_path(&root).display(),
            if verified_capabilities.is_some() {
                "yes (capabilities checked)"
            } else {
                "skipped (--skip-verify)"
            }
        );
    }
    Ok(())
}

fn verified_id(caps: &Value, field: &str, expected: Option<&str>) -> Result<String, Error> {
    let id = caps["identity"][field]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
        .ok_or_else(|| {
            Error::InvalidInput(format!(
                "The Team service did not confirm {field}. Check the project URL and sign in again."
            ))
        })?;
    if expected.is_some_and(|value| value != id) {
        return Err(Error::InvalidInput(format!(
            "The signed-in {field} does not match the invitation. Check the account and credential."
        )));
    }
    Ok(id.to_owned())
}

fn verified_optional_id(
    caps: &Value,
    field: &str,
    expected: Option<&str>,
) -> Result<Option<String>, Error> {
    let Some(id) = caps
        .pointer(&format!("/identity/{field}"))
        .or_else(|| caps.get(field))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
    else {
        return Ok(None);
    };
    if expected.is_some_and(|value| value != id) {
        return Err(Error::InvalidInput(format!(
            "The signed-in {field} does not match the invitation. Check the account and credential."
        )));
    }
    Ok(Some(id.to_owned()))
}

pub(super) fn credential_profile_hash(path: &Path, binding: &TeamBinding) -> Result<String, Error> {
    // Bindings in one checkout can use different credentials even for the same account.
    let profile = serde_json::to_vec(&(
        path,
        &binding.mcp_url,
        &binding.tenant_id,
        &binding.project_id,
        &binding.actor_id,
        &binding.client_id,
    ))?;
    Ok(format!("{:x}", Sha256::digest(profile)))
}

pub(super) fn credential_location(path: &Path, binding: &TeamBinding) -> Result<String, Error> {
    Ok(format!(
        ".awr/team/join-{}.token",
        credential_profile_hash(path, binding)?
    ))
}

fn parse_invite_url(
    raw_url: &str,
    explicit_project_key: Option<&str>,
) -> Result<ParsedInvite, Error> {
    let mut url = Url::parse(raw_url.trim())
        .map_err(|_| Error::InvalidInput("invite URL must be a valid http(s) URL".into()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Error::InvalidInput(
            "invite URL must use http or https".into(),
        ));
    }

    let params: BTreeMap<String, String> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    url.set_query(None);
    url.set_fragment(None);

    let segments: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|seg| !seg.is_empty()).collect())
        .unwrap_or_default();

    let (derived_key, base_origin) = extract_origin_and_key(&url, &segments)?;
    let project_key = explicit_project_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| non_empty(&params, "project_key"))
        .or(derived_key)
        .ok_or_else(|| {
            Error::InvalidInput(
                "could not infer project_key from URL; pass --project-key <KEY>".into(),
            )
        })?;

    let mcp_url = format!("{base_origin}/v1/projects/{project_key}/mcp");
    let web_url = non_empty(&params, "web_url")
        .or_else(|| Some(format!("{base_origin}/projects/{project_key}")));

    Ok(ParsedInvite {
        mcp_url,
        web_url,
        project_key,
        project_id: non_empty(&params, "project_id"),
        tenant_id: non_empty(&params, "tenant_id"),
        actor_id: non_empty(&params, "actor_id").or_else(|| non_empty(&params, "actor")),
        client_id: non_empty(&params, "client_id").or_else(|| non_empty(&params, "client")),
        workstream_id: non_empty(&params, "workstream_id")
            .or_else(|| non_empty(&params, "workstream")),
        query_token: non_empty(&params, "token"),
    })
}

fn extract_origin_and_key(url: &Url, segments: &[&str]) -> Result<(Option<String>, String), Error> {
    let origin = url.origin().ascii_serialization();
    if origin == "null" {
        return Err(Error::InvalidInput(
            "invite URL must include a valid host authority".into(),
        ));
    }
    let derived_key = match segments {
        ["v1", "projects", key, ..] => Some((*key).to_owned()),
        ["projects", key, ..] => Some((*key).to_owned()),
        _ => None,
    };
    Ok((derived_key, origin))
}

fn non_empty(params: &BTreeMap<String, String>, key: &str) -> Option<String> {
    params
        .get(key)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn resolve_token(args: &JoinArgs, query_token: Option<&str>) -> Result<String, Error> {
    if let Some(path) = &args.token_file {
        let raw = fs::read_to_string(path).map_err(|_| {
            Error::InvalidInput(format!("could not read --token-file {}", path.display()))
        })?;
        return Ok(raw.trim_end_matches(&['\r', '\n'][..]).to_owned());
    }
    if args.token_stdin {
        let mut raw = String::new();
        std::io::stdin()
            .take(8192)
            .read_to_string(&mut raw)
            .map_err(|_| Error::InvalidInput("could not read token from stdin".into()))?;
        return Ok(raw.trim_end_matches(&['\r', '\n'][..]).to_owned());
    }
    if let Some(env_name) = &args.token_env {
        return std::env::var(env_name).map_err(|_| {
            Error::InvalidInput(format!(
                "environment variable {env_name} is not set for Team credential"
            ))
        });
    }
    if let Some(token) = query_token {
        return Ok(token.to_owned());
    }
    std::env::var(DEFAULT_TOKEN_ENV).map_err(|_| {
        Error::InvalidInput(format!(
            "missing Team credential: set {DEFAULT_TOKEN_ENV}, or pass --token-file / --token-stdin"
        ))
    })
}

pub(super) fn write_credential_file(path: &Path, token: &str) -> Result<(), Error> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(Error::InvalidInput("Invalid Team credential path".into()));
    };
    fs::create_dir_all(parent)?;
    let directory = awr_source::open_dir_exact(parent)?;
    // Start private and replace the directory entry without writing through a link.
    let stage = format!(".credential-{}.tmp", awr_core::Id::new());
    let mut options = cap_std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = directory.open_with(&stage, &options)?;
    let result = (|| {
        writeln!(file, "{token}")?;
        file.sync_all()?;
        drop(file);
        directory.rename(&stage, &directory, name)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = directory.remove_file(&stage);
    }
    result
}

pub(super) fn write_binding_file(path: &Path, binding: &TeamBinding) -> Result<(), Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            Error::InvalidInput(format!(
                "failed to create binding directory {}: {e}",
                parent.display()
            ))
        })?;
    }
    let body = serde_json::to_string_pretty(binding)
        .map_err(|e| Error::InvalidInput(format!("failed to serialize Team binding: {e}")))?;
    fs::write(path, format!("{body}\n")).map_err(|e| {
        Error::InvalidInput(format!(
            "failed to write Team binding {}: {e}",
            path.display()
        ))
    })?;
    Ok(())
}

pub(super) fn ensure_gitignore_entries(root: &Path) -> Result<bool, Error> {
    let gitignore_path = root.join(".gitignore");
    let existing = if gitignore_path.is_file() {
        fs::read_to_string(&gitignore_path).map_err(|e| {
            Error::InvalidInput(format!("failed to read {}: {e}", gitignore_path.display()))
        })?
    } else {
        String::new()
    };

    let present: std::collections::BTreeSet<&str> = existing.lines().map(str::trim).collect();
    let missing: Vec<&str> = TEAM_GITIGNORE_ENTRIES
        .iter()
        .copied()
        .filter(|entry| !present.contains(entry))
        .collect();
    if missing.is_empty() {
        return Ok(false);
    }

    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    for entry in missing {
        updated.push_str(entry);
        updated.push('\n');
    }
    fs::write(&gitignore_path, updated).map_err(|e| {
        Error::InvalidInput(format!(
            "failed to update {}: {e}",
            gitignore_path.display()
        ))
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn parse_invite_url_normalizes_mcp_and_strips_sensitive_query() {
        let parsed = parse_invite_url(
            "https://beta.awr.originoneai.com/projects/awr?actor_id=alice&workstream_id=WS1&token=secret123#frag",
            None,
        )
        .unwrap();
        assert_eq!(
            parsed.mcp_url,
            "https://beta.awr.originoneai.com/v1/projects/awr/mcp"
        );
        assert_eq!(
            parsed.web_url.as_deref(),
            Some("https://beta.awr.originoneai.com/projects/awr")
        );
        assert_eq!(parsed.project_key, "awr");
        assert_eq!(parsed.actor_id.as_deref(), Some("alice"));
        assert_eq!(parsed.workstream_id.as_deref(), Some("WS1"));
        assert_eq!(parsed.query_token.as_deref(), Some("secret123"));
        assert!(!parsed.mcp_url.contains("secret123"));
    }

    #[test]
    #[cfg(unix)]
    fn credential_writes_do_not_follow_redirected_directories_or_files() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("awr-join-test-{}", awr_core::Id::new()));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let target = root.join("other.token");
        fs::write(&target, "existing\n").unwrap();
        let directory = root.join("team");
        symlink(&root, &directory).unwrap();
        let path = directory.join("other.token");
        assert!(write_credential_file(&path, "replacement").is_err());
        fs::remove_file(&directory).unwrap();
        fs::create_dir(&directory).unwrap();
        symlink(&target, &path).unwrap();
        write_credential_file(&path, "new").unwrap();
        assert_eq!(fs::read_to_string(target).unwrap(), "existing\n");
        assert_eq!(fs::read_to_string(path).unwrap(), "new\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn offline_join_rotates_credentials_within_the_selected_profile() {
        let dir = std::env::temp_dir().join(format!("awr-join-offline-{}", awr_core::Id::new()));
        fs::create_dir_all(&dir).unwrap();
        let token = dir.join("incoming.token");
        let args = JoinArgs {
            url: "https://team.example/v1/projects/demo/mcp".into(),
            project_key: None,
            project_id: None,
            tenant_id: None,
            actor: Some("alice".into()),
            client: None,
            workstream: None,
            token_file: Some(token.clone()),
            token_stdin: false,
            token_env: None,
            skip_verify: true,
            force: true,
        };
        let join = |value: &str| {
            fs::write(&token, value).unwrap();
            run(&dir, &args, true).unwrap();
            super::super::binding::load_project_binding(&dir)
                .unwrap()
                .unwrap()
        };
        let first = join("offline-first");
        let second = join("offline-second");
        let profile =
            credential_profile_hash(&Path::new(".awr").join("team-binding.json"), &first).unwrap();
        for binding in [&first, &second] {
            let id = binding
                .credential_file
                .strip_prefix(&format!(".awr/team/offline-{profile}-"))
                .unwrap()
                .strip_suffix(".token")
                .unwrap();
            assert!(id.parse::<awr_core::Id>().is_ok());
        }
        assert_ne!(first.credential_file, second.credential_file);
        assert_eq!(first.read_bearer_token(&dir).unwrap(), "offline-first");
        assert_eq!(second.read_bearer_token(&dir).unwrap(), "offline-second");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn join_verifies_capabilities_writes_binding_companion_and_gitignore() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut auth_seen = false;
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let lower = line.to_ascii_lowercase();
                if lower.starts_with("authorization: bearer tok-test-123") {
                    auth_seen = true;
                } else if let Some(len) = lower.strip_prefix("content-length:") {
                    content_length = len.trim().parse().unwrap_or(0);
                }
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            if content_length > 0 {
                let mut req_body = vec![0u8; content_length];
                std::io::Read::read_exact(&mut reader, &mut req_body).unwrap();
            }
            assert!(auth_seen, "expected bearer authorization header");
            let body = r#"{"protocol_version":1,"identity":{"actor_id":"alice","client_id":"codex-alice"},"queries":["capabilities"]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        });

        let dir = std::env::temp_dir().join(format!("awr-team-join-{}", awr_core::Id::new()));
        fs::create_dir_all(&dir).unwrap();
        let token_src = dir.join("incoming.token");
        fs::write(&token_src, "tok-test-123\n").unwrap();

        let args = JoinArgs {
            url: format!("http://{addr}/v1/projects/demo/mcp?actor_id=alice&workstream_id=WS01"),
            project_key: None,
            project_id: Some("PRJ01".into()),
            tenant_id: Some("tenant-a".into()),
            actor: None,
            client: Some("codex-alice".into()),
            workstream: None,
            token_file: Some(token_src),
            token_stdin: false,
            token_env: None,
            skip_verify: false,
            force: false,
        };
        run(&dir, &args, true).unwrap();
        server.join().unwrap();

        let binding = super::super::binding::load_project_binding(&dir)
            .unwrap()
            .expect("binding saved");
        assert_eq!(binding.project_key, "demo");
        assert_eq!(binding.actor_id.as_deref(), Some("alice"));
        assert_eq!(binding.read_bearer_token(&dir).unwrap(), "tok-test-123");
        assert!(awr_store::LocalCompanionStore::db_path(&dir).is_file());

        let gitignore = fs::read_to_string(dir.join(".gitignore")).unwrap();
        for entry in TEAM_GITIGNORE_ENTRIES {
            assert!(gitignore.lines().any(|l| l.trim() == *entry));
        }
        // Idempotent second check does not duplicate entries.
        assert!(!ensure_gitignore_entries(&dir).unwrap());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join(&binding.credential_file))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
