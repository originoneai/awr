use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
    time::Duration,
};

struct Fixture {
    root: PathBuf,
    default_scope: bool,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("awr-hub-cli-{}", awr_core::Id::new()));
        std::fs::create_dir(&root).unwrap();
        Self {
            root,
            default_scope: false,
        }
    }
    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_awr"));
        c.env("AWR_LOCAL_WEB", "0");
        if self.default_scope {
            c.env_remove("AWR_LOCAL_HOME")
                .env_remove("XDG_STATE_HOME")
                .env("HOME", &self.root)
                .env("USERPROFILE", &self.root)
                .env("LOCALAPPDATA", self.root.join("AppData"));
        } else {
            c.env("AWR_LOCAL_HOME", self.root.join("user-state"));
        }
        c
    }
    fn run(&self, args: &[&str]) -> Value {
        let output = self.command().args(args).output().unwrap();
        success(&output);
        serde_json::from_slice(&output.stdout).unwrap()
    }
    fn project(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        std::fs::create_dir(&path).unwrap();
        let output = self
            .command()
            .arg("--project")
            .arg(&path)
            .args([
                "init",
                "--goal",
                "Deliver a synthetic application with verifiable progress",
                "--accept",
                "--json",
            ])
            .output()
            .unwrap();
        success(&output);
        path
    }
    fn register(&self, path: &Path) -> Value {
        let output = self
            .command()
            .args(["overview", "register"])
            .arg(path)
            .arg("--json")
            .output()
            .unwrap();
        success(&output);
        serde_json::from_slice(&output.stdout).unwrap()
    }
    fn get(&self, url: &str) -> Value {
        let mut response = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(10)))
            .build()
            .new_agent()
            .get(url)
            .call()
            .unwrap();
        serde_json::from_str(&response.body_mut().read_to_string().unwrap()).unwrap()
    }
    fn enroll(&self, root: &Path) -> Value {
        let base = self.run(&["overview", "start", "--json"])["service"]["url"]
            .as_str()
            .unwrap()
            .to_owned();
        let body = serde_json::json!({"root":root}).to_string();
        let mut response = ureq::post(format!("{base}/api/projects/intake"))
            .header("content-type", "application/json")
            .header("x-awr-project-hub", "1")
            .send(body.as_bytes())
            .unwrap();
        serde_json::from_str(&response.body_mut().read_to_string().unwrap()).unwrap()
    }
    fn refresh(&self) -> Value {
        let base = self.run(&["overview", "status", "--json"])["service"]["url"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut response = ureq::post(format!("{base}/api/projects/refresh"))
            .header("x-awr-project-hub", "1")
            .send_empty()
            .unwrap();
        serde_json::from_str(&response.body_mut().read_to_string().unwrap()).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.command().args(["overview", "stop"]).output();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
fn success(output: &Output) {
    assert!(
        output.status.success(),
        "command failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn set_prior_service_address(fixture: &Fixture, mut status: Value, address: &str) {
    status["url"] = Value::String(address.to_owned());
    std::fs::write(
        fixture.root.join("user-state/service.json"),
        serde_json::to_vec(&status).unwrap(),
    )
    .unwrap();
}

#[test]
fn ordinary_calls_do_not_register_projects_and_concurrent_startup_reuses_one_service() {
    let f = Fixture::new();
    let a = f.project("alpha");
    let jobs: Vec<_> = (0..12)
        .map(|_| {
            let mut command = f.command();
            command.env("AWR_LOCAL_WEB", "1").args(["--version"]);
            std::thread::spawn(move || command.output().unwrap())
        })
        .collect();
    for job in jobs {
        let output = job.join().unwrap();
        success(&output);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            format!("awr {}", env!("AWR_BUILD_VERSION"))
        );
    }
    let first = f.run(&["overview", "status", "--json"])["service"].clone();
    assert!(first["pid"].as_u64().is_some());
    let output = f
        .command()
        .env("AWR_LOCAL_WEB", "1")
        .arg("--project")
        .arg(&a)
        .args(["status", "--cached", "--json"])
        .output()
        .unwrap();
    success(&output);
    // Registration is explicit: an ordinary call must not add the project it touched.
    let entries = f.run(&["overview", "projects", "--json"]);
    assert!(entries["projects"].as_array().unwrap().is_empty());
    let second = f.run(&["overview", "start", "--json"])["service"].clone();
    assert_eq!(first["pid"], second["pid"]);
    assert_eq!(first["instance"], second["instance"]);
    let duplicate = f.command().args(["overview", "serve"]).output().unwrap();
    assert!(!duplicate.status.success());
    assert_eq!(
        f.run(&["overview", "status", "--json"])["service"]["pid"],
        first["pid"]
    );
}

fn wait_for_projects(f: &Fixture, count: usize) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(12);
    loop {
        let value = f.run(&["overview", "projects", "--json"]);
        if value["projects"].as_array().unwrap().len() == count
            && value["discovery"]["state"] == "complete"
            && value["discovery"]["connected"].as_u64() == Some(count as u64)
        {
            return value;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "project discovery did not converge: {value}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn first_use_discovers_existing_projects_in_the_default_user_scope_without_registration() {
    let mut f = Fixture::new();
    std::fs::write(f.root.join("package.json"), "{}").unwrap();
    let existing = f.project("existing");
    let repository = f.root.join("repository");
    std::fs::create_dir_all(repository.join(".git")).unwrap();
    f.default_scope = true;
    let output = f
        .command()
        .env("AWR_LOCAL_WEB", "1")
        .args(["--version"])
        .output()
        .unwrap();
    success(&output);
    let projects = wait_for_projects(&f, 1);
    assert_eq!(projects["catalog_scope"], "user");
    let entries = projects["projects"].as_array().unwrap();
    assert!(entries.iter().any(|entry| entry["root"]
        == existing.canonicalize().unwrap().to_str().unwrap()
        && entry["state"] == "connected"));
    assert!(
        !entries
            .iter()
            .any(|entry| entry["root"] == repository.canonicalize().unwrap().to_str().unwrap())
    );
    assert!(!repository.join(".awr").exists());
}

#[test]
fn startup_discovery_stays_idle_until_a_manual_refresh_and_preserves_source_files() {
    let f = Fixture::new();
    let existing = f.project("existing");
    let source = existing.join(".awr/project.toml");
    let before = std::fs::read(&source).unwrap();
    let initial = f.run(&[
        "overview",
        "discover",
        "--root",
        f.root.to_str().unwrap(),
        "--interval-seconds",
        "1",
        "--json",
    ]);
    assert_eq!(initial["discovery"]["connected"], 1);
    let base = initial["service"]["url"].as_str().unwrap();
    let startup = f.get(&format!("{base}/api/projects"));
    let repository = f.project("new-repository");
    std::thread::sleep(Duration::from_millis(1300));
    let idle = f.run(&["overview", "projects", "--json"]);
    assert_eq!(idle["projects"].as_array().unwrap().len(), 1);
    assert_eq!(
        idle["discovery"]["completed_at"],
        startup["data"]["discovery"]["completed_at"]
    );
    assert_eq!(f.refresh()["data"]["projects"].as_array().unwrap().len(), 2);
    let observed = wait_for_projects(&f, 2);
    assert_eq!(observed["discovery"]["connected"], 2);
    assert_eq!(std::fs::read(source).unwrap(), before);
    assert!(repository.join(".awr/state.db").exists());
    let instance = initial["service"]["instance"].clone();
    assert_eq!(
        f.run(&["overview", "status", "--json"])["service"]["instance"],
        instance
    );
}

#[test]
fn ordinary_calls_and_explicit_intake_do_not_enroll_temporary_session_projects() {
    let f = Fixture::new();
    let parent = f.root.join("Codex/2026-09-29/chat/work");
    std::fs::create_dir_all(&parent).unwrap();
    let temporary = f.project("Codex/2026-09-29/chat/work/project");
    let output = f
        .command()
        .env("AWR_LOCAL_WEB", "1")
        .arg("--project")
        .arg(&temporary)
        .args(["status", "--cached", "--json"])
        .output()
        .unwrap();
    success(&output);
    let catalog = f.run(&["overview", "projects", "--json"]);
    assert!(catalog["projects"].as_array().unwrap().is_empty());
    let discovered = f.run(&[
        "overview",
        "discover",
        "--root",
        f.root.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(discovered["discovery"]["temporary_directories_skipped"], 1);
    let base = discovered["service"]["url"].as_str().unwrap();
    let body = serde_json::json!({"root":temporary}).to_string();
    let result = ureq::post(format!("{base}/api/projects/intake"))
        .header("content-type", "application/json")
        .header("x-awr-project-hub", "1")
        .send(body.as_bytes());
    assert!(matches!(result, Err(ureq::Error::StatusCode(400))));
    assert!(
        f.refresh()["data"]["projects"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(temporary.join(".awr/state.db").is_file());
}

#[test]
fn manual_refresh_adopts_updated_scan_roots_without_restarting_the_service() {
    let f = Fixture::new();
    let started = f.run(&["overview", "start", "--json"])["service"].clone();
    f.run(&[
        "overview",
        "discover",
        "--root",
        f.root.to_str().unwrap(),
        "--interval-seconds",
        "1",
        "--json",
    ]);
    f.get(&format!(
        "{}/api/projects",
        started["url"].as_str().unwrap()
    ));
    f.project("added");
    f.refresh();
    let observed = wait_for_projects(&f, 1);
    assert_eq!(observed["discovery"]["connected"], 1);
    let current = f.run(&["overview", "status", "--json"])["service"].clone();
    assert_eq!(current["instance"], started["instance"]);
}

#[test]
fn explicit_enrollment_creates_a_pending_card_and_initialization_promotes_the_same_identity() {
    let f = Fixture::new();
    let root = f.root.join("application");
    std::fs::create_dir(&root).unwrap();
    let output = f
        .command()
        .env("AWR_LOCAL_WEB", "1")
        .arg("--project")
        .arg(&root)
        .args(["status", "--cached", "--json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        f.run(&["overview", "projects", "--json"])["projects"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let pending = f.enroll(&root)["data"]["project"].clone();
    assert_eq!(pending["state"], "discovered");
    assert_eq!(pending["intake_requested"], true);
    assert!(!root.join(".awr").exists());
    let intake = f.run(&[
        "--project",
        root.to_str().unwrap(),
        "overview",
        "inspect",
        "--json",
    ]);
    assert_eq!(intake["project"]["state"], "discovered");
    assert_eq!(intake["guidance"]["basis"]["goal_inferred"], false);
    assert_eq!(intake["guidance"]["next_action"]["argv"][3], "init");
    let base = f.run(&["overview", "status", "--json"])["service"]["url"]
        .as_str()
        .unwrap()
        .to_owned();
    let url = format!(
        "{base}/api/projects/{}/intake",
        pending["key"].as_str().unwrap()
    );
    assert_eq!(f.get(&url)["data"]["project"]["key"], pending["key"]);
    assert!(!root.join(".awr").exists());
    let output = f
        .command()
        .env("AWR_LOCAL_WEB", "1")
        .arg("--project")
        .arg(&root)
        .args([
            "init",
            "--goal",
            "Deliver a documented application with current acceptance evidence",
            "--accept",
            "--json",
        ])
        .output()
        .unwrap();
    success(&output);
    let entries = f.run(&["overview", "projects", "--json"]);
    assert_eq!(entries["projects"].as_array().unwrap().len(), 1);
    assert_eq!(entries["projects"][0]["key"], pending["key"]);
    assert_eq!(entries["projects"][0]["state"], "connected");
    assert!(entries["projects"][0]["project_id"].as_str().is_some());
    let connected = f.get(&url);
    assert_eq!(connected["data"]["project"]["key"], pending["key"]);
    assert_eq!(connected["data"]["project"]["state"], "connected");
    assert_eq!(
        connected["data"]["guidance"]["next_action"]["argv"][3],
        "status"
    );
}

#[test]
fn explicit_registration_adds_a_project_and_later_ordinary_calls_only_refresh_its_usage_time() {
    let f = Fixture::new();
    let registered = f.project("alpha");
    let other = f.project("beta");
    f.register(&registered);
    let status = |path: &Path| {
        let output = f
            .command()
            .env("AWR_LOCAL_WEB", "1")
            .arg("--project")
            .arg(path)
            .args(["status", "--cached", "--json"])
            .output()
            .unwrap();
        success(&output);
    };
    let before = f.run(&["overview", "projects", "--json"]);
    let used_before = before["projects"][0]["last_used_at"].as_i64().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    status(&registered);
    status(&other);
    let after = f.run(&["overview", "projects", "--json"]);
    let projects = after["projects"].as_array().unwrap();
    assert_eq!(
        projects.len(),
        1,
        "an unregistered project stays out of the catalog"
    );
    assert_eq!(
        projects[0]["root"],
        registered.canonicalize().unwrap().to_str().unwrap()
    );
    assert!(
        projects[0]["last_used_at"].as_i64().unwrap() > used_before,
        "an ordinary call refreshes the usage time of a registered project"
    );
}

#[test]
fn the_auto_register_variable_restores_registration_on_ordinary_calls() {
    let f = Fixture::new();
    let a = f.project("alpha");
    let output = f
        .command()
        .env("AWR_LOCAL_WEB", "1")
        .env("AWR_LOCAL_AUTO_REGISTER", "1")
        .arg("--project")
        .arg(&a)
        .args(["status", "--cached", "--json"])
        .output()
        .unwrap();
    success(&output);
    let entries = f.run(&["overview", "projects", "--json"]);
    assert_eq!(entries["projects"].as_array().unwrap().len(), 1);
    assert_eq!(
        entries["projects"][0]["root"],
        a.canonicalize().unwrap().to_str().unwrap()
    );
}

#[test]
fn hidden_cards_stay_hidden_after_use_rescan_and_restart_until_explicitly_enrolled() {
    let f = Fixture::new();
    let root = f.project("managed");
    let registered = f.register(&root);
    f.run(&[
        "overview",
        "discover",
        "--root",
        f.root.to_str().unwrap(),
        "--json",
    ]);
    let key = registered["projects"][0]["key"].as_str().unwrap();
    let base = registered["service"]["url"].as_str().unwrap();
    let guarded = ureq::delete(format!("{base}/api/projects/{key}"))
        .header("x-awr-project-hub", "1")
        .call()
        .unwrap();
    assert_eq!(guarded.status(), 200);
    assert!(
        f.refresh()["data"]["projects"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    f.register(&root);
    assert!(
        f.run(&["overview", "projects", "--json"])["projects"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    f.run(&["overview", "stop", "--json"]);
    let restarted = f.run(&["overview", "start", "--json"]);
    let observed = f.get(&format!(
        "{}/api/projects",
        restarted["service"]["url"].as_str().unwrap()
    ));
    assert!(observed["data"]["projects"].as_array().unwrap().is_empty());
    let restored = f.enroll(&root);
    assert_eq!(restored["data"]["project"]["key"], key);
    assert_eq!(
        f.run(&["overview", "projects", "--json"])["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn deletion_and_manual_discovery_require_local_request_guards() {
    let f = Fixture::new();
    let root = f.project("managed");
    let registered = f.register(&root);
    let base = registered["service"]["url"].as_str().unwrap();
    let key = registered["projects"][0]["key"].as_str().unwrap();
    for guarded in [false, true] {
        let mut remove = ureq::delete(format!("{base}/api/projects/{key}"));
        let mut refresh = ureq::post(format!("{base}/api/projects/refresh"));
        if guarded {
            remove = remove
                .header("x-awr-project-hub", "1")
                .header("origin", "https://untrusted.example");
            refresh = refresh
                .header("x-awr-project-hub", "1")
                .header("origin", "https://untrusted.example");
        }
        assert!(matches!(remove.call(), Err(ureq::Error::StatusCode(403))));
        assert!(matches!(
            refresh.send_empty(),
            Err(ureq::Error::StatusCode(403))
        ));
    }
    assert_eq!(
        f.get(&format!("{base}/api/projects"))["data"]["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

fn bind_team(root: &Path, web_url: &str) {
    std::fs::create_dir_all(root.join(".awr")).unwrap();
    let binding = serde_json::json!({
        "authority_mode": "team_server",
        "project_key": "demo",
        "mcp_url": "https://team.example/v1/projects/demo/mcp",
        "web_url": web_url,
        "credential_file": "private-fixture-path",
        "actor_id": "private-fixture-actor"
    });
    std::fs::write(root.join(".awr/team-binding.json"), binding.to_string()).unwrap();
}

#[test]
fn team_only_projects_are_discovered_without_creating_a_personal_database() {
    let f = Fixture::new();
    let root = f.root.join("remote");
    let url = "https://team.example/workbench?scope=demo";
    bind_team(&root, url);
    let discovery = f.run(&[
        "overview",
        "discover",
        "--root",
        root.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(discovery["discovery"]["connected"], 1);
    let projects = f.run(&["overview", "projects", "--json"]);
    let entry = &projects["projects"][0];
    assert_eq!(entry["team"], true);
    assert_eq!(entry["team_web_url"], url);
    assert!(entry["project_id"].is_null());
    assert_eq!(f.register(&root)["projects"][0]["key"], entry["key"]);
    let intake = f.run(&[
        "--project",
        root.to_str().unwrap(),
        "overview",
        "inspect",
        "--json",
    ]);
    assert_eq!(intake["guidance"]["condition"], "team_project");
    assert_eq!(intake["guidance"]["next_action"]["argv"][3], "team");
    assert!(!intake.to_string().contains("private-fixture"));
    assert!(!root.join(".awr/state.db").exists());
}

#[test]
fn existing_personal_bookmarks_stop_serving_snapshots_as_soon_as_team_is_bound() {
    let f = Fixture::new();
    let root = f.project("migrated");
    let registered = f.register(&root);
    let base = registered["service"]["url"].as_str().unwrap();
    let key = registered["projects"][0]["key"].as_str().unwrap();
    let api = format!("{base}/api/projects/{key}");
    assert_eq!(f.get(&format!("{api}/map/snapshot"))["ok"], true);
    let original = std::fs::read(root.join(".awr/state.db")).unwrap();
    let url = "https://team.example/projects/demo";
    bind_team(&root, url);
    let list = f.get(&format!("{base}/api/projects"));
    let card = &list["data"]["projects"][0];
    assert_eq!(card["key"], key);
    assert_eq!(card["team_web_url"], url);
    assert!(card["project_id"].is_null());
    assert!(!list.to_string().contains("private-fixture"));
    assert_eq!(
        f.get(&format!("{api}/intake"))["data"]["project"]["team"],
        true
    );
    assert_eq!(
        f.get(&format!("{api}/map/config"))["data"]["work_status_edits"],
        false
    );
    for route in ["map/snapshot", "map/nav", "map/work-graph"] {
        assert!(matches!(
            ureq::get(format!("{api}/{route}")).call(),
            Err(ureq::Error::StatusCode(409))
        ));
    }
    assert!(matches!(
        ureq::post(format!("{api}/map/snapshot"))
            .header("x-awr-project-progress-overview", "1")
            .send_empty(),
        Err(ureq::Error::StatusCode(409))
    ));
    let cli = f
        .command()
        .arg("--project")
        .arg(&root)
        .args(["overview", "snapshot", "--refresh", "--json"])
        .output()
        .unwrap();
    assert!(!cli.status.success());
    assert!(String::from_utf8_lossy(&cli.stderr).contains("Team"));
    assert_eq!(std::fs::read(root.join(".awr/state.db")).unwrap(), original);

    let location = |suffix: &str| {
        let response = ureq::get(format!("{base}/?project={key}&lang=zh-CN{suffix}"))
            .config()
            .max_redirects(0)
            .build()
            .call()
            .unwrap();
        assert_eq!(response.status(), 307);
        assert_eq!(response.headers()["referrer-policy"], "no-referrer");
        response.headers()["location"].to_str().unwrap().to_owned()
    };
    let guidance = format!("/?project={key}&lang=zh-CN&intake=1");
    assert_eq!(location(""), guidance);
    assert_eq!(location("&team=1&url=https://other.example"), url);
    let again = f.register(&root);
    assert_eq!(again["projects"][0]["key"], key);
    bind_team(
        &root,
        "https://other.example/projects/demo?token=private-fixture",
    );
    assert_eq!(location("&team=1"), guidance);
    let list = f.get(&format!("{base}/api/projects"));
    assert_eq!(list["data"]["projects"].as_array().unwrap().len(), 1);
    assert_eq!(list["data"]["projects"][0]["available"], false);
    assert!(!list.to_string().contains("private-fixture"));
    assert!(!list.to_string().contains("other.example"));
}

#[test]
fn each_project_snapshot_reads_newly_committed_awr_state() {
    let f = Fixture::new();
    let root = f.project("managed");
    let registered = f.register(&root);
    let base = registered["service"]["url"].as_str().unwrap();
    let key = registered["projects"][0]["key"].as_str().unwrap();
    let url = format!("{base}/api/projects/{key}/map/snapshot");
    let before = f.get(&url);
    let mut store = awr_store::Store::open(&root.join(".awr/state.db")).unwrap();
    let project = store
        .project_by_root(&root.canonicalize().unwrap())
        .unwrap();
    let (started, _) = store
        .start_session(
            project.id,
            project.project_revision,
            awr_core::SessionDraft {
                work_item_key: None,
                agent_id: "freshness-fixture".into(),
                provider: "fixture".into(),
                model: "fixture".into(),
                branch_id: None,
                claim: false,
                claim_ttl_ms: None,
            },
        )
        .unwrap();
    drop(store);
    let after = f.get(&url);
    assert!(
        after["data"]["project_revision"].as_u64().unwrap()
            > before["data"]["project_revision"].as_u64().unwrap()
    );
    assert!(
        after["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["id"] == started.session.id.to_string())
    );
    assert_eq!(after["data"]["basis"]["source_refresh_performed"], false);
}

#[test]
fn intake_requests_require_absolute_paths_and_the_local_request_guard() {
    let f = Fixture::new();
    let root = f.root.join("pending");
    std::fs::create_dir(&root).unwrap();
    let base = f.run(&["overview", "start", "--json"])["service"]["url"]
        .as_str()
        .unwrap()
        .to_owned();
    for (path, guarded, origin, expected) in [
        (root.to_str().unwrap(), false, None, 403),
        (
            root.to_str().unwrap(),
            true,
            Some("https://untrusted.example"),
            403,
        ),
        ("relative/project", true, None, 400),
    ] {
        let mut request = ureq::post(format!("{base}/api/projects/intake"))
            .header("content-type", "application/json");
        if guarded {
            request = request.header("x-awr-project-hub", "1");
        }
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let body = serde_json::json!({"root":path}).to_string();
        assert!(
            matches!(request.send(body.as_bytes()), Err(ureq::Error::StatusCode(code)) if code == expected)
        );
    }
    assert!(
        f.run(&["overview", "projects", "--json"])["projects"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let first = f.enroll(&root);
    let again = f.enroll(&root.join("."));
    assert_eq!(
        first["data"]["project"]["key"],
        again["data"]["project"]["key"]
    );
    assert_eq!(
        f.run(&["overview", "projects", "--json"])["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(!root.join(".awr").exists());
}

#[test]
fn intake_rejects_an_identity_replaced_at_the_registered_path() {
    let f = Fixture::new();
    let original = f.project("original");
    let registered = f.register(&original);
    std::fs::rename(&original, f.root.join("previous")).unwrap();
    f.project("original");
    let base = registered["service"]["url"].as_str().unwrap();
    let key = registered["projects"][0]["key"].as_str().unwrap();
    let result = ureq::get(format!("{base}/api/projects/{key}/intake")).call();
    assert!(matches!(result, Err(ureq::Error::StatusCode(409))));
    std::fs::remove_dir_all(original.join(".awr")).unwrap();
    let repair = f.get(&format!("{base}/api/projects/{key}/intake"));
    assert_eq!(repair["data"]["project"]["state"], "attention");
    assert_eq!(
        repair["data"]["guidance"]["next_action"]["argv"][3],
        "doctor"
    );
}

#[test]
fn project_requests_are_isolated_and_static_assets_are_bundled() {
    let f = Fixture::new();
    let a = f.project("alpha");
    let b = f.project("beta");
    let ra = f.register(&a);
    let rb = f.register(&b);
    let base = ra["service"]["url"].as_str().unwrap();
    assert_eq!(ra["service"]["pid"], rb["service"]["pid"]);
    let entries = f.get(&format!("{base}/api/projects"));
    assert_eq!(entries["data"]["projects"].as_array().unwrap().len(), 2);
    assert_eq!(
        entries["data"]["projects"][0]["key"],
        rb["projects"][0]["key"]
    );
    for (selected, other) in [(&ra, &rb), (&rb, &ra)] {
        let key = selected["projects"][0]["key"].as_str().unwrap();
        let graph = f.get(&format!(
            "{base}/api/projects/{key}/map/work-graph?cached=1&limit=100"
        ));
        assert_eq!(graph["ok"], true);
        let nav = f.get(&format!("{base}/api/projects/{key}/map/nav"));
        assert_eq!(nav["ok"], true);
        let json = nav.to_string();
        assert!(json.contains(selected["projects"][0]["project_id"].as_str().unwrap()));
        assert!(!json.contains(other["projects"][0]["project_id"].as_str().unwrap()));
        let snapshot = f.get(&format!("{base}/api/projects/{key}/map/snapshot"));
        assert_eq!(snapshot["ok"], true);
        assert_eq!(snapshot["data"]["basis"]["coherent"], true);
        assert_eq!(snapshot["data"]["basis"]["source_refresh_performed"], false);
        assert_eq!(
            snapshot["data"]["nav"]["project"]["id"],
            selected["projects"][0]["project_id"]
        );
        let unguarded = ureq::post(format!("{base}/api/projects/{key}/map/snapshot")).send_empty();
        assert!(matches!(unguarded, Err(ureq::Error::StatusCode(403))));
    }
    let reads: Vec<_> = [&ra, &rb]
        .into_iter()
        .map(|entry| {
            let url = format!(
                "{base}/api/projects/{}/map/nav",
                entry["projects"][0]["key"].as_str().unwrap()
            );
            let expected = entry["projects"][0]["project_id"]
                .as_str()
                .unwrap()
                .to_owned();
            std::thread::spawn(move || {
                let mut response = ureq::get(&url).call().unwrap();
                let body = response.body_mut().read_to_string().unwrap();
                assert!(body.contains(&expected));
            })
        })
        .collect();
    for read in reads {
        read.join().unwrap();
    }
    for path in [
        "/?project=known",
        "/styles.css",
        "/app.js",
        "/locales/en.js",
        "/project-map/views.js",
    ] {
        let response = ureq::get(format!("{base}{path}")).call().unwrap();
        assert_eq!(response.status(), 200);
    }
    let blocked = ureq::get(format!("{base}/api/projects"))
        .header("Origin", "https://untrusted.example")
        .call();
    assert!(matches!(blocked, Err(ureq::Error::StatusCode(403))));
    let traversal = ureq::get(format!("{base}/api/projects/not-registered/map/work-graph")).call();
    assert!(matches!(traversal, Err(ureq::Error::StatusCode(404))));
}

#[test]
fn killing_the_owned_service_is_recovered_by_the_next_ordinary_call() {
    let f = Fixture::new();
    let previous = f.run(&["overview", "start", "--json"])["service"].clone();
    f.run(&["overview", "stop", "--json"]);
    // Let the OS assign this fixture's port instead of competing for the shared default.
    set_prior_service_address(&f, previous, "http://127.0.0.1:0");
    let before = f.run(&["overview", "start", "--json"])["service"].clone();
    let pid = before["pid"].as_u64().unwrap().to_string();
    assert_eq!(
        before["executable"],
        Path::new(env!("CARGO_BIN_EXE_awr"))
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
    #[cfg(unix)]
    let result = Command::new("kill").args(["-KILL", &pid]).output().unwrap();
    #[cfg(windows)]
    let result = Command::new("taskkill")
        .args(["/PID", &pid, "/F"])
        .output()
        .unwrap();
    success(&result);
    for _ in 0..100 {
        if f.run(&["overview", "status", "--json"])["service"].is_null() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = f
        .command()
        .env("AWR_LOCAL_WEB", "1")
        .arg("--version")
        .output()
        .unwrap();
    success(&output);
    let after = f.run(&["overview", "status", "--json"])["service"].clone();
    assert_ne!(before["instance"], after["instance"]);
    assert!(after["pid"].as_u64().is_some());
    assert_eq!(after["service"], "awr-project-hub");
    assert_eq!(
        before["url"], after["url"],
        "recovery retains the prior fallback address"
    );
}

#[test]
fn startup_recovers_to_an_available_address_when_the_prior_port_is_occupied() {
    let f = Fixture::new();
    let previous = f.run(&["overview", "start", "--json"])["service"].clone();
    f.run(&["overview", "stop", "--json"]);
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unavailable = format!("http://{}", occupied.local_addr().unwrap());
    set_prior_service_address(&f, previous, &unavailable);
    let current = f.run(&["overview", "start", "--json"])["service"].clone();
    assert_ne!(current["url"], unavailable);
    assert_eq!(
        f.get(&format!("{}/api/health", current["url"].as_str().unwrap()))["data"]["instance"],
        current["instance"]
    );
}

#[test]
fn status_and_stopped_service_leave_the_catalog_intact() {
    let f = Fixture::new();
    assert!(f.run(&["overview", "status", "--json"])["service"].is_null());
    assert!(!f.root.join("user-state").exists());
    let root = f.project("alpha");
    f.register(&root);
    f.run(&["overview", "stop", "--json"]);
    assert!(f.run(&["overview", "status", "--json"])["service"].is_null());
    assert_eq!(
        f.run(&["overview", "projects", "--json"])["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn background_startup_releases_captured_output_before_the_service_stops() {
    for args in [vec!["overview", "start", "--json"], vec!["--version"]] {
        let f = Fixture::new();
        let mut command = f.command();
        command.env("AWR_LOCAL_WEB", "1").args(&args);
        let (sender, receiver) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let _ = sender.send(command.output());
        });
        // Fixture teardown stops the service even if its inherited pipes prevent EOF.
        let output = receiver
            .recv_timeout(Duration::from_secs(15))
            .expect("background startup retained the calling client's output pipes")
            .unwrap();
        reader.join().unwrap();
        success(&output);
        let status = f.run(&["overview", "status", "--json"])["service"].clone();
        assert!(status["pid"].as_u64().is_some());
        assert_eq!(status["service"], "awr-project-hub");
        assert_eq!(
            f.get(&format!("{}/api/health", status["url"].as_str().unwrap()))["data"]["instance"],
            status["instance"]
        );
    }
}

#[test]
fn hub_status_edits_bind_the_source_and_preserve_completion_policy() {
    let f = Fixture::new();
    let root = f.root.join("status-project");
    std::fs::create_dir(&root).unwrap();
    let source = root.join("work.yaml");
    let original = concat!(
        "goals:\n- id: G\n  title: Prepare reading notes\n  status: active\n  summary: Record the article findings.\n",
        "work_items:\n- id: NOTES\n  title: Review notes\n  status: ready\n",
        "  goal: G\n  acceptance: [Notes cover the article]\n  next_action: Read the notes\n",
        "- id: BUILD\n  title: Build the tool\n  status: blocked\n  blocker: Awaiting design\n"
    );
    std::fs::write(&source, original).unwrap();
    std::fs::write(root.join("mapping.toml"), concat!(
        "[project]\nname='Status fixture'\ncontext_profile='minimal'\n",
        "[[sources]]\ndomain='ledger'\nrole='primary'\npath='work.yaml'\nadapter='yaml-ledger-v1'\n",
        "[sources.options.ordinary_work_policy]\nversion=1\npolicy_id='notes'\nauthorized_by='owner'\nauthorized_at=1\n",
        "reason='The owner can confirm the reading notes'\nwork_items=['NOTES']\n"
    )).unwrap();
    f.run(&[
        "--project",
        root.to_str().unwrap(),
        "init",
        "--manifest",
        "mapping.toml",
        "--accept",
        "--json",
    ]);
    let registered = f.register(&root);
    let base = registered["service"]["url"].as_str().unwrap();
    let key = registered["projects"][0]["key"].as_str().unwrap();
    let api = format!("{base}/api/projects/{key}/map");
    let request = |work: &str, status: &str| {
        let view = f.get(&format!("{api}/show?key={work}"))["data"].clone();
        serde_json::json!({
            "work":work,"status":status,"reason":"Owner reviewed the remaining work",
            "expected_revision":view["project_revision"],"source_fingerprint":view["source_ref"]["source_fingerprint"],
            "request_key":awr_core::Id::new().to_string(),"confirmed_at":awr_core::now_millis().unwrap()
        })
    };
    let post = |body: &Value, guarded: bool| {
        let mut req = ureq::post(format!("{api}/work-status"))
            .config()
            .http_status_as_error(false)
            .build()
            .header("content-type", "application/json");
        if guarded {
            req = req.header("x-awr-project-progress-overview", "1");
        }
        let mut res = req.send(body.to_string().as_bytes()).unwrap();
        (
            res.status().as_u16(),
            res.body_mut().read_to_string().unwrap(),
        )
    };
    assert_eq!(
        f.get(&format!("{api}/config"))["data"]["work_status_edits"],
        true
    );
    let cancel = request("BUILD", "cancelled");
    assert_eq!(post(&cancel, false).0, 403);
    let strict = request("BUILD", "completed");
    assert_eq!(post(&strict, true).0, 409);
    let mut stale = cancel.clone();
    stale["expected_revision"] = 0.into();
    assert!(post(&stale, true).1.contains("RevisionConflict"));
    std::fs::write(&source, format!("{original}# External edit\n")).unwrap();
    assert!(post(&cancel, true).1.contains("SourceConflict"));
    assert_eq!(
        std::fs::read_to_string(&source).unwrap(),
        format!("{original}# External edit\n")
    );
    std::fs::write(&source, original).unwrap();

    let applied = post(&cancel, true);
    assert_eq!(applied.0, 200, "{applied:?}");
    assert_eq!(post(&cancel, true), applied);
    let cancelled = f.get(&format!("{api}/show?key=BUILD"));
    assert_eq!(cancelled["data"]["work"]["status"], "cancelled");
    assert!(cancelled["data"]["work"]["blocker"].is_null());
    let root_arg = root.to_str().unwrap();
    let history = f.run(&[
        "--project",
        root_arg,
        "--json",
        "work",
        "history",
        "BUILD",
        "--event-type",
        "work.cancelled",
    ]);
    assert_eq!(history["events"].as_array().unwrap().len(), 1);
    let event = &history["events"][0];
    assert_eq!(event["type"], "work.cancelled");
    let revision = cancelled["data"]["project_revision"].to_string();
    let session = f.run(&[
        "--project",
        root_arg,
        "--json",
        "session",
        "start",
        "--work",
        "NOTES",
        "--agent",
        "reader",
        "--provider",
        "fixture",
        "--model",
        "local",
        "--claim",
        "--expected-revision",
        &revision,
    ]);
    let claimed = request("NOTES", "cancelled");
    assert!(post(&claimed, true).1.contains("ClaimConflict"));
    f.run(&[
        "--project",
        root_arg,
        "--json",
        "work",
        "release",
        "NOTES",
        "--session",
        session["session"]["id"].as_str().unwrap(),
        "--claim",
        session["claim"]["id"].as_str().unwrap(),
        "--expected-revision",
        &claimed["expected_revision"].to_string(),
    ]);
    let complete = request("NOTES", "completed");
    let applied = post(&complete, true);
    assert_eq!(applied.0, 200, "{applied:?}");
    let saved = f.get(&format!("{api}/show?key=NOTES"));
    assert_eq!(saved["data"]["work"]["status"], "completed");
    assert_eq!(
        saved["data"]["work"]["ordinary_completion"]["actor"]["origin"],
        "human"
    );
    let ledger: Value =
        serde_yaml_ng::from_str(&std::fs::read_to_string(&source).unwrap()).unwrap();
    let notes = &ledger["work_items"][0];
    assert_eq!(notes["status"], "completed");
    assert_eq!(notes["ordinary_completion"]["basis"], complete["reason"]);
    assert_eq!(ledger["work_items"][1]["status"], "cancelled");
    std::fs::write(root.join(".awr/team-binding.json"), "{}").unwrap();
    assert_eq!(
        f.get(&format!("{api}/config"))["data"]["work_status_edits"],
        false
    );
    assert_eq!(post(&complete, true).0, 409);
}
