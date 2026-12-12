use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
struct Project(PathBuf);
impl Project {
    fn new() -> Self {
        let p = Self(std::env::temp_dir().join(format!("awr execution {}", awr_core::Id::new())));
        fs::create_dir(&p.0).unwrap();
        p.ok(&["init", "--goal", "Export a reviewed report", "--accept"]);
        p
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_awr"))
            .args(["--project", self.0.to_str().unwrap(), "--json"])
            .args(args)
            .env("AWR_EXECUTION_TEST_ROOT", &self.0)
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) -> Value {
        decode(self.run(args))
    }
    fn hook(&self, external: &str, event: &str) -> Value {
        let mut child = Command::new(env!("CARGO_BIN_EXE_awr"))
            .args([
                "--project",
                self.0.to_str().unwrap(),
                "--json",
                "client",
                "hook",
                "--client",
                "generic",
                "--work",
                "INTAKE-001",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&serde_json::to_vec(&serde_json::json!({"session_id":external,"hook_event_name":event,"cwd":self.0,"turn_id":"work-progress"})).unwrap()).unwrap();
        decode(child.wait_with_output().unwrap())
    }
    fn bind(&self, name: &str) -> String {
        let session = self.ok(&[
            "client",
            "bind",
            "--client",
            "generic",
            "--external-session",
            name,
            "--work",
            "INTAKE-001",
        ])["binding"]["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        self.ok(&[
            "work",
            "claim",
            "INTAKE-001",
            "--session",
            &session,
            "--expected-revision",
            &self.ok(&["status"])["project_revision"].to_string(),
        ]);
        session
    }
    fn launch(&self, session: &str, key: &str, helper: &str) -> Value {
        self.ok(&[
            "execution",
            "run",
            "--session",
            session,
            "--key",
            key,
            "--purpose",
            "Build the report",
            "--",
            std::env::current_exe().unwrap().to_str().unwrap(),
            "--ignored",
            "--exact",
            helper,
            "--nocapture",
        ])
    }
    fn wait(&self, id: &str, states: &[&str]) -> Value {
        let start = Instant::now();
        loop {
            let e = self.ok(&["execution", "show", id])["execution"].clone();
            if states.contains(&e["state"].as_str().unwrap()) {
                return e;
            }
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "execution timed out: {e}"
            );
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        // Release an owned controlled fixture even if its parent's assertion failed.
        if self.0.join("child-waiting").exists() {
            let _ = fs::write(self.0.join("release-child"), "release");
            let start = Instant::now();
            while !self.0.join("controlled-child-finished").exists()
                && start.elapsed() < Duration::from_secs(3)
            {
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn decode(o: Output) -> Value {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

fn contains_recorded_text(value: &Value, text: &str) -> bool {
    match value {
        Value::String(value) => value.contains(text),
        Value::Array(values) => values
            .iter()
            .any(|value| contains_recorded_text(value, text)),
        Value::Object(values) => values
            .values()
            .any(|value| contains_recorded_text(value, text)),
        _ => false,
    }
}

#[test]
fn recorded_environment_check_detects_windows_paths_after_json_round_trip() {
    let path = r"C:\synthetic\public-bin";
    for intent in [
        serde_json::json!({"command": ["public-build", path]}),
        serde_json::json!({"command": ["public-build"], "environment": {"PATH": path}}),
    ] {
        let encoded = serde_json::to_string(&intent).unwrap();
        let decoded: Value = serde_json::from_str(&encoded).unwrap();
        assert!(
            contains_recorded_text(&decoded, path),
            "a recorded environment path must be detected after JSON decoding"
        );
    }
    let public = serde_json::json!({"command": ["public-build", "--offline"]});
    assert!(!contains_recorded_text(&public, path));
}

#[test]
#[ignore = "owned child process fixture, launched explicitly by integration checks"]
fn successful_child() {
    let root = PathBuf::from(std::env::var_os("AWR_EXECUTION_TEST_ROOT").unwrap());
    let mut count = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("launches.txt"))
        .unwrap();
    writeln!(count, "one launch").unwrap();
    println!("report started");
    std::thread::sleep(Duration::from_millis(1500));
    fs::write(root.join("report.txt"), "Reviewed report artifact").unwrap();
    println!("report complete");
}

#[test]
#[ignore = "owned child process fixture for inherited environment checks"]
fn inherited_environment_child() {
    let root = PathBuf::from(std::env::var_os("AWR_EXECUTION_TEST_ROOT").unwrap());
    let path = std::env::var_os("PATH").unwrap();
    assert_eq!(
        std::env::split_paths(&path).next().unwrap(),
        root.join("public-bin")
    );
    let mut count = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("environment-launches.txt"))
        .unwrap();
    writeln!(count, "one launch").unwrap();
    println!("inherited environment verified");
}

#[test]
#[ignore = "owned child process fixture, launched explicitly by integration checks"]
fn failed_child() {
    eprintln!("report input rejected");
    std::process::exit(7);
}

#[test]
#[ignore = "owned child process fixture for recovery while work remains running"]
fn slow_child() {
    let root = PathBuf::from(std::env::var_os("AWR_EXECUTION_TEST_ROOT").unwrap());
    fs::write(root.join("child-waiting"), "waiting for the test parent").unwrap();
    let start = Instant::now();
    while !root.join("release-child").exists() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "launcher did not return while its managed command was running"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    successful_child();
    fs::write(root.join("controlled-child-finished"), "finished").unwrap();
}

#[test]
fn resume_and_client_context_include_live_work_and_completed_results() {
    let p = Project::new();
    let s = p.bind("recovery-source");
    let live = p.launch(&s, "live-report", "slow_child");
    let live_id = live["execution"]["id"].as_str().unwrap();
    p.wait(live_id, &["running"]);
    let failed = p.launch(&s, "failed-report", "failed_child");
    let failed_id = failed["execution"]["id"].as_str().unwrap();
    p.wait(failed_id, &["failed"]);
    p.ok(&[
        "client",
        "progress",
        "--client",
        "generic",
        "--external-session",
        "recovery-source",
        "--next-action",
        "Collect the report then review the failed import",
        "--open-loop",
        "Independent report review remains",
    ]);
    let cp = p.hook("recovery-source", "Stop");
    assert_eq!(cp["awr"]["checkpoint_saved"], true);
    let revision = p.ok(&["status"])["project_revision"].to_string();
    let inspection = p.ok(&["recovery", "inspect", "--session", &s]);
    assert_eq!(inspection["side_effects_performed"], false);
    assert_eq!(p.ok(&["status"])["project_revision"].to_string(), revision);
    let observations = inspection["executions"].as_array().unwrap();
    assert!(
        observations.iter().any(|o| o["execution_id"] == live_id
            && o["state"] == "running"
            && o["verified"] == true)
    );
    assert!(
        observations.iter().any(|o| o["execution_id"] == failed_id
            && o["state"] == "failed"
            && o["exit_code"] == 7)
    );
    let resumed = p.ok(&[
        "session",
        "resume",
        "--from-session",
        &s,
        "--agent",
        "successor",
        "--provider",
        "generic",
        "--model",
        "fixture",
        "--no-claim",
        "--expected-revision",
        &revision,
        "--budget",
        "12000",
    ]);
    assert_eq!(resumed["context_ready"], true);
    assert!(
        resumed["executions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["execution_id"] == live_id && o["state"] == "running")
    );
    let context = resumed["context"].to_string();
    assert!(context.contains(live_id));
    assert!(context.contains(failed_id));
    assert!(context.contains("Independent report review remains"));
    let successor = resumed["resumed"]["session"]["id"].as_str().unwrap();
    let bound = p.ok(&[
        "client",
        "bind",
        "--client",
        "generic",
        "--external-session",
        "recovery-successor",
        "--work",
        "INTAKE-001",
        "--session",
        successor,
    ]);
    assert_eq!(
        bound["context"]["context"]["executions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let native = p.hook("recovery-successor", "SessionStart");
    let text = native["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(text.contains("owned_supervisor_identity_and_live_child_probe"));
    assert!(text.contains(failed_id));
    fs::write(p.0.join("release-child"), "release").unwrap();
    p.wait(live_id, &["succeeded"]);
    let completed = p.ok(&["execution", "inspect", live_id]);
    assert_eq!(completed["observation"]["state"], "succeeded");
    assert_eq!(completed["observation"]["verified"], true);
    assert_eq!(completed["observation"]["exit_code"], 0);
}

#[test]
fn a_result_receipt_survives_a_failed_final_journal_write_and_rejects_wrong_identity() {
    let p = Project::new();
    let s = p.bind("receipt-recovery");
    let launched = p.launch(&s, "receipt-gap", "slow_child");
    let id = launched["execution"]["id"].as_str().unwrap();
    let running = p.wait(id, &["running"]);
    let conn = rusqlite::Connection::open(p.0.join(".awr/state.db")).unwrap();
    conn.execute_batch("CREATE TRIGGER fixture_fail_finish BEFORE INSERT ON events WHEN NEW.event_type='execution.finished' BEGIN SELECT RAISE(ABORT,'injected final journal write failure'); END;").unwrap();
    drop(conn);
    fs::write(p.0.join("release-child"), "release").unwrap();
    let path = p.0.join(running["receipt"].as_str().unwrap());
    let start = Instant::now();
    while !path.is_file() {
        assert!(start.elapsed() < Duration::from_secs(15));
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        p.ok(&["execution", "show", id])["execution"]["state"],
        "running"
    );
    let observed = p.ok(&["execution", "inspect", id]);
    assert_eq!(observed["observation"]["state"], "succeeded");
    assert_eq!(
        observed["observation"]["basis"],
        "supervisor_result_receipt"
    );
    let mut receipt: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    receipt["nonce"] = serde_json::json!(awr_core::Id::new());
    fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let bad = p.ok(&["execution", "inspect", id]);
    assert_eq!(bad["observation"]["state"], "unknown");
    assert_eq!(bad["observation"]["verified"], false);
    assert_eq!(
        bad["observation"]["basis"],
        "invalid_or_unreadable_completion_receipt"
    );
}

#[cfg(unix)]
#[test]
fn missing_supervisor_is_unknown_and_inspection_neither_restarts_nor_kills_child() {
    let p = Project::new();
    let s = p.bind("interrupted-supervisor");
    let launched = p.launch(&s, "interrupted-report", "slow_child");
    let id = launched["execution"]["id"].as_str().unwrap();
    let running = p.wait(id, &["running"]);
    assert_eq!(
        p.ok(&["execution", "inspect", id])["observation"]["state"],
        "running"
    );
    // Terminate only the fixture supervisor whose execution identity was just verified.
    let killed = Command::new("kill")
        .args(["-KILL", &running["worker"]["pid"].to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let begin = Instant::now();
    let unknown = loop {
        let o = p.ok(&["execution", "inspect", id]);
        if o["observation"]["state"] == "unknown" {
            break o;
        }
        assert!(begin.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(unknown["observation"]["verified"], false);
    assert_eq!(
        unknown["observation"]["basis"],
        "supervisor_unreachable_without_completion_receipt"
    );
    let duplicate = p.launch(&s, "interrupted-report", "slow_child");
    assert_eq!(duplicate["created"], false);
    fs::write(p.0.join("release-child"), "release").unwrap();
    let begin = Instant::now();
    while !p.0.join("report.txt").exists() {
        assert!(begin.elapsed() < Duration::from_secs(15));
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        fs::read_to_string(p.0.join("launches.txt"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    // The artifact's existence alone is not a supervisor completion receipt.
    assert_eq!(
        p.ok(&["execution", "inspect", id])["observation"]["state"],
        "unknown"
    );
}

#[test]
fn managed_command_outlives_calling_session_and_keeps_result_logs() {
    let p = Project::new();
    let s = p.bind("first");
    let launched = p.launch(&s, "report-one", "slow_child");
    let id = launched["execution"]["id"].as_str().unwrap();
    assert_eq!(launched["execution"]["state"], "registered");
    assert_eq!(launched["created"], true);
    p.wait(id, &["running"]);
    let rev = p.ok(&["status"])["project_revision"].to_string();
    p.ok(&[
        "session",
        "end",
        "--session",
        &s,
        "--expected-revision",
        &rev,
    ]);
    fs::write(p.0.join("release-child"), "release").unwrap();
    let finished = p.wait(id, &["succeeded", "failed"]);
    assert_eq!(finished["state"], "succeeded");
    assert_eq!(finished["exit_code"], 0);
    assert!(p.0.join("report.txt").is_file());
    assert!(
        fs::read_to_string(p.0.join(finished["stdout"].as_str().unwrap()))
            .unwrap()
            .contains("report complete")
    );
    let receipt: Value =
        serde_json::from_slice(&fs::read(p.0.join(finished["receipt"].as_str().unwrap())).unwrap())
            .unwrap();
    assert_eq!(receipt["execution_id"], id);
    assert_eq!(receipt["success"], true);
    let next = p.bind("next");
    let duplicate = p.launch(&next, "report-one", "slow_child");
    assert_eq!(duplicate["created"], false);
    assert_eq!(duplicate["execution"]["id"], id);
    assert_eq!(
        fs::read_to_string(p.0.join("launches.txt"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(
        p.ok(&["execution", "list", "--work", "INTAKE-001"])["executions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn managed_child_inherits_process_environment_without_recording_or_replaying_it() {
    let p = Project::new();
    let session = p.bind("inherited-environment");
    let public_bin = p.0.join("public-bin");
    fs::create_dir(&public_bin).unwrap();
    let original_path = std::env::var_os("PATH").unwrap_or_default();
    let inherited_path = std::env::join_paths(
        std::iter::once(public_bin.clone()).chain(std::env::split_paths(&original_path)),
    )
    .unwrap();
    let child = std::env::current_exe().unwrap();
    let args = [
        "execution",
        "run",
        "--session",
        &session,
        "--key",
        "inherited-report",
        "--purpose",
        "Build the report",
        "--",
        child.to_str().unwrap(),
        "--ignored",
        "--exact",
        "inherited_environment_child",
        "--nocapture",
    ];
    let launch = |path: &std::ffi::OsStr| {
        decode(
            Command::new(env!("CARGO_BIN_EXE_awr"))
                .args(["--project", p.0.to_str().unwrap(), "--json"])
                .args(args)
                .env("PATH", path)
                .env("AWR_EXECUTION_TEST_ROOT", &p.0)
                .output()
                .unwrap(),
        )
    };
    let launched = launch(&inherited_path);
    assert_eq!(launched["created"], true);
    let id = launched["execution"]["id"].as_str().unwrap();
    let finished = p.wait(id, &["succeeded", "failed"]);
    assert_eq!(finished["state"], "succeeded");
    assert_eq!(finished["exit_code"], 0);
    assert!(!contains_recorded_text(
        &finished["intent"],
        public_bin.to_str().unwrap()
    ));
    let inspection = p.ok(&["execution", "inspect", id]);
    assert_eq!(inspection["observation"]["verified"], true);
    assert_eq!(inspection["observation"]["state"], "succeeded");
    let stdout = fs::read_to_string(p.0.join(finished["stdout"].as_str().unwrap())).unwrap();
    assert!(stdout.contains("inherited environment verified"));

    // An environment change is not part of the immutable intent and never replays the key.
    let duplicate = launch(&original_path);
    assert_eq!(duplicate["created"], false);
    assert_eq!(duplicate["dispatch_requested"], false);
    assert_eq!(duplicate["execution"]["id"], id);
    assert_eq!(
        fs::read_to_string(p.0.join("environment-launches.txt"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    let rejected = p.run(&[
        "execution",
        "run",
        "--session",
        &session,
        "--key",
        "rejected-environment",
        "--purpose",
        "Build the report",
        "--",
        "env",
        "PATH=/synthetic/bin",
        child.to_str().unwrap(),
    ]);
    assert_eq!(rejected.status.code(), Some(1));
    assert!(rejected.stdout.is_empty());
    let report: Value = serde_json::from_slice(&rejected.stderr).unwrap();
    assert_eq!(report["code"], "RuleViolation");
    assert_eq!(report["details"]["category"], "environment_dump");
    assert_eq!(
        p.ok(&["execution", "list", "--work", "INTAKE-001"])["executions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn concurrent_registration_dispatches_only_one_child_and_rejects_changed_intent() {
    let p = Arc::new(Project::new());
    let s = p.bind("parallel");
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let p = p.clone();
            let s = s.clone();
            std::thread::spawn(move || p.launch(&s, "same-operation", "successful_child"))
        })
        .collect();
    let values: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(values.iter().filter(|v| v["created"] == true).count(), 1);
    assert!(
        values
            .iter()
            .all(|v| v["execution"]["id"] == values[0]["execution"]["id"])
    );
    p.wait(
        values[0]["execution"]["id"].as_str().unwrap(),
        &["succeeded"],
    );
    assert_eq!(
        fs::read_to_string(p.0.join("launches.txt"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let collision = p.run(&[
        "execution",
        "run",
        "--session",
        &s,
        "--key",
        "same-operation",
        "--purpose",
        "Different intent",
        "--",
        "different-command",
    ]);
    assert!(!collision.status.success());
    assert!(String::from_utf8_lossy(&collision.stderr).contains("SourceConflict"));
}
#[test]
fn failures_and_spawn_errors_have_durable_terminal_receipts() {
    let p = Project::new();
    let s = p.bind("failure");
    let e = p.launch(&s, "failed-report", "failed_child");
    let failed = p.wait(e["execution"]["id"].as_str().unwrap(), &["failed"]);
    assert_eq!(failed["exit_code"], 7);
    assert!(
        fs::read_to_string(p.0.join(failed["stderr"].as_str().unwrap()))
            .unwrap()
            .contains("input rejected")
    );
    let e = p.ok(&[
        "execution",
        "run",
        "--session",
        &s,
        "--key",
        "missing-tool",
        "--purpose",
        "Build report",
        "--",
        "awr-fixture-command-that-does-not-exist",
    ]);
    let failed = p.wait(e["execution"]["id"].as_str().unwrap(), &["failed"]);
    assert!(failed["exit_code"].is_null());
    assert!(failed["error"].as_str().unwrap().contains("spawn failed"));
}
#[test]
fn external_reference_is_not_a_completion_and_generic_events_cannot_forge_it() {
    let p = Project::new();
    let s = p.bind("external");
    let e = p.ok(&[
        "execution",
        "register",
        "--session",
        &s,
        "--key",
        "external-build",
        "--purpose",
        "Track build",
        "--reference",
        "ci://build/42",
    ]);
    assert_eq!(e["execution"]["state"], "registered");
    assert_eq!(e["outcome_verified"], false);
    assert!(e["execution"]["worker"].is_null());
    let rev = p.ok(&["status"])["project_revision"].to_string();
    let forged = p.run(&[
        "event",
        "append",
        "--type",
        "execution.finished",
        "--summary",
        "Pretend completed",
        "--expected-revision",
        &rev,
    ]);
    assert!(!forged.status.success());
    assert!(String::from_utf8_lossy(&forged.stderr).contains("reserved"));
    let inspected = p.ok(&[
        "execution",
        "inspect",
        e["execution"]["id"].as_str().unwrap(),
    ]);
    assert_eq!(inspected["observation"]["state"], "unknown");
    assert_eq!(
        inspected["observation"]["basis"],
        "external_reference_requires_executor_adapter"
    );
}

#[test]
fn execution_context_is_deterministic_and_never_silently_drops_registered_work() {
    let p = Project::new();
    let s = p.bind("context-budget");
    for i in 0..8 {
        p.ok(&[
            "execution",
            "register",
            "--session",
            &s,
            "--key",
            &format!("external-job-{i}"),
            "--purpose",
            "Track the independent report build",
            "--reference",
            &format!("ci://build/{i}"),
        ]);
    }
    let args = ["context", "compile", "--session", &s, "--budget", "12000"];
    let first = p.ok(&args);
    let inspected = p.ok(&["recovery", "inspect", "--session", &s]);
    assert_eq!(inspected["executions"].as_array().unwrap().len(), 8);
    let second = p.ok(&args);
    assert_eq!(
        first["work_context"]["context_hash"],
        second["work_context"]["context_hash"]
    );
    let text = first.to_string();
    for i in 0..8 {
        assert!(text.contains(&format!("external-job-{i}")));
    }
    let too_small = p.run(&["context", "compile", "--session", &s, "--budget", "500"]);
    assert!(!too_small.status.success());
    assert!(String::from_utf8_lossy(&too_small.stderr).contains("BudgetExceeded"));
}
