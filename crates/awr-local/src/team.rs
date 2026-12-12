//! Project Hub reads only the navigation fields of a project's own Team binding.
use crate::{LocalProject, ProjectState};
use awr_core::{Error, Result};
use serde::Deserialize;
use std::path::Path;
use url::{Host, Url};

const BINDING: &str = ".awr/team-binding.json";

pub(crate) fn bound(root: &Path) -> bool {
    !matches!(root.join(BINDING).symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

pub(crate) fn personal_access_error() -> Error {
    Error::RuleViolation("Open this Team project from Project Hub to see current progress.".into())
}

pub fn require_personal_project(root: &Path) -> Result<()> {
    if bound(root) || awr_source::has_team_binding(root) {
        return Err(personal_access_error());
    }
    Ok(())
}

#[derive(Deserialize)]
struct Navigation {
    authority_mode: String,
    project_key: String,
    mcp_url: String,
    web_url: String,
}

fn destination(binding: Navigation) -> Option<String> {
    let key = binding.project_key;
    if binding.authority_mode != "team_server"
        || key.len() > 64
        || !key.as_bytes().first()?.is_ascii_alphanumeric()
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let endpoint = Url::parse(&binding.mcp_url).ok()?;
    let loopback = match endpoint.host()? {
        Host::Domain(host) => host == "localhost",
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    };
    if endpoint.scheme() != "https" && !(endpoint.scheme() == "http" && loopback) {
        return None;
    }
    // Match complete, project-specific routes. Never forward userinfo, tokens,
    // arbitrary paths, extra query parameters or a different service origin.
    let origin = endpoint.origin().ascii_serialization();
    if binding.mcp_url.trim_end_matches('/') != format!("{origin}/v1/projects/{key}/mcp") {
        return None;
    }
    [
        format!("{origin}/projects/{key}"),
        format!("{origin}/workbench?scope={key}"),
    ]
    .into_iter()
    .find(|url| *url == binding.web_url)
}

/// A broken binding still fences any historical personal database. Never use
/// a cached destination or a process-wide credential override for discovery.
pub(crate) fn refresh(entry: &mut LocalProject) -> bool {
    let path = entry.root.join(BINDING);
    let file = match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !entry.team => return false,
        metadata => metadata.is_ok_and(|m| m.is_file()),
    };
    entry.team = true;
    entry.project_id = None;
    entry.name = entry
        .root
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    entry.issue = None;
    entry.team_web_url = file
        .then(|| awr_source::read_source_for_review(&path, 64 * 1024).ok())
        .flatten()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .and_then(destination);
    entry.available = entry.team_web_url.is_some();
    entry.state = if entry.available {
        ProjectState::Connected
    } else {
        ProjectState::Attention
    };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_only_accepts_matching_team_routes_with_safe_transport() {
        let check = |origin: &str, web: &str| {
            destination(Navigation {
                authority_mode: "team_server".into(),
                project_key: "demo".into(),
                mcp_url: format!("{origin}/v1/projects/demo/mcp"),
                web_url: web.to_owned(),
            })
        };
        for origin in [
            "https://team.example",
            "http://localhost:8000",
            "http://127.0.0.1",
            "http://[::1]",
        ] {
            for route in ["/projects/demo", "/workbench?scope=demo"] {
                let web = format!("{origin}{route}");
                assert_eq!(check(origin, &web).as_ref(), Some(&web));
            }
        }
        for origin in [
            "http://team.example",
            "http://localhost.other",
            "ftp://team.example",
            "https://user:secret@team.example",
        ] {
            assert!(check(origin, &format!("{origin}/projects/demo")).is_none());
        }
        for web in [
            "javascript:alert(1)",
            "https://other.example/projects/demo",
            "https://team.example:8443/projects/demo",
            "https://team.example/projects/other",
            "https://team.example/projects/demo?token=private",
            "https://team.example/projects/demo#private",
            "https://team.example/workbench?scope=demo&next=elsewhere",
            "https://team.example/redirect",
            "https://secret@team.example/projects/demo",
            "https://team.example/projects/demo/../other",
        ] {
            assert!(check("https://team.example", web).is_none());
        }
    }
}
