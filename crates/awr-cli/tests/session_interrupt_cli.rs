use awr_core::Id;
use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

const WORK: &str = r#"work_items:
- id: W-P1
  title: Medium priority task
  status: ready
  priority: P1
  next_action: Implement medium feature
  acceptance: [Tests pass]
- id: W-P0
  title: High priority task
  status: ready
  priority: P0
  next_action: Fix critical path
  acceptance: [Critical check passes]
- id: W-LATER
  title: Rate limited task
  status: ready
  priority: P0
  next_action: Continue batch sync
  acceptance: [Batch sync finishes]
"#;

const RULES: &str =
    "# Common {#common severity=hard scope=project value=*}\n\nKeep exact ground truth.\n";

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("awr-interrupt-cli-{}", Id::new()));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("work.yaml"), WORK).unwrap();
        fs::write(root.join("rules.md"), RULES).unwrap();
        fs::write(
            root.join("goal.md"),
            "# Interrupt recovery\n\nKeep interrupted work discoverable.\n",
        )
        .unwrap();
        fs::write(
            root.join("sources.toml"),
            "[project]\nname='Interrupt recovery'\nexternal_key='interrupt-recovery'\n[[sources]]\ndomain='ledger'\nrole='primary'\npath='work.yaml'\nadapter='yaml-ledger-v1'\n[[sources]]\ndomain='rules'\nrole='primary'\npath='rules.md'\nadapter='markdown-rules-v1'\n[[sources]]\ndomain='goal'\nrole='primary'\npath='goal.md'\nadapter='markdown-heading-v1'\n[sources.options]\nstatus='active'\n",
        )
        .unwrap();
        let f = Self { root };
        f.ok(&["init", "--manifest", "sources.toml", "--accept"]);
        f
    }

    fn run(&self, args: &[&str], json: bool) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_awr"));
        cmd.env("AWR_LOCAL_WEB", "0")
            .arg("--project")
            .arg(&self.root);
        if json {
            cmd.arg("--json");
        }
        cmd.args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args, true);
        assert!(
            out.status.success(),
            "{args:?}: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn ok_text(&self, args: &[&str]) -> String {
        let out = self.run(args, false);
        assert!(
            out.status.success(),
            "{args:?}: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn revision(&self) -> String {
        self.ok(&["proposal", "list"])["project_revision"].to_string()
    }

    fn start(&self, work: &str, agent: &str) -> String {
        let rev = self.revision();
        let started = self.ok(&[
            "session",
            "start",
            "--work",
            work,
            "--agent",
            agent,
            "--provider",
            "fixture",
            "--model",
            "fixture-model",
            "--claim",
            "--expected-revision",
            &rev,
        ]);
        started["session"]["id"].as_str().unwrap().to_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn checkpoint_and_end_record_interrupt_metadata_and_surface_grouped_resumable_sessions() {
    let f = Fixture::new();
    let hash = "a".repeat(64);

    // 1. W-P1 records interrupt_reason + past resume_after on checkpoint, then ends interrupted.
    let s_p1 = f.start("W-P1", "agent-p1");
    let rev = f.revision();
    let cp_p1 = f.ok(&[
        "session",
        "checkpoint",
        "--session",
        &s_p1,
        "--context-hash",
        &hash,
        "--digest",
        "Hit quota while writing tests",
        "--next-action",
        "Finish remaining integration test",
        "--interrupt-reason",
        "usage_limit",
        "--resume-after",
        "2020-01-01T00:00:00Z",
        "--expected-project-revision",
        &rev,
    ]);
    assert_eq!(cp_p1["interrupt_reason"], "usage_limit", "{cp_p1}");
    assert_eq!(cp_p1["resume_after_utc"], "2020-01-01T00:00:00Z", "{cp_p1}");
    let rev = f.revision();
    f.ok(&[
        "session",
        "end",
        "--session",
        &s_p1,
        "--outcome",
        "interrupted",
        "--expected-revision",
        &rev,
    ]);

    // 2. W-P0 records interrupt_reason on session end (no resume_after -> resumable now, higher priority P0).
    let s_p0 = f.start("W-P0", "agent-p0");
    let rev = f.revision();
    f.ok(&[
        "session",
        "checkpoint",
        "--session",
        &s_p0,
        "--context-hash",
        &hash,
        "--digest",
        "Stopped for host reboot",
        "--next-action",
        "Re-run critical path check",
        "--expected-project-revision",
        &rev,
    ]);
    let rev = f.revision();
    let ended_p0 = f.ok(&[
        "session",
        "end",
        "--session",
        &s_p0,
        "--outcome",
        "interrupted",
        "--interrupt-reason",
        "host_restart",
        "--expected-revision",
        &rev,
    ]);
    assert_eq!(ended_p0["interrupt_reason"], "host_restart", "{ended_p0}");

    // 3. W-LATER records future resume_after on session end -> resumable_later.
    let s_later = f.start("W-LATER", "agent-later");
    let rev = f.revision();
    f.ok(&[
        "session",
        "checkpoint",
        "--session",
        &s_later,
        "--context-hash",
        &hash,
        "--digest",
        "Paused on upstream rate limit",
        "--next-action",
        "Resume after reset",
        "--expected-project-revision",
        &rev,
    ]);
    let rev = f.revision();
    let ended_later = f.ok(&[
        "session",
        "end",
        "--session",
        &s_later,
        "--outcome",
        "interrupted",
        "--interrupt-reason",
        "rate_limit",
        "--resume-after",
        "2099-04-12T18:00:00Z",
        "--expected-revision",
        &rev,
    ]);
    assert_eq!(ended_later["interrupt_reason"], "rate_limit");
    assert_eq!(ended_later["resume_after_utc"], "2099-04-12T18:00:00Z");

    // `session show` surfaces fallback metadata from checkpoint as well as end metadata.
    let show_p1 = f.ok(&["session", "show", &s_p1]);
    assert_eq!(show_p1["interrupt_reason"], "usage_limit", "{show_p1}");
    assert_eq!(
        show_p1["resume_after_utc"], "2020-01-01T00:00:00Z",
        "{show_p1}"
    );

    // `recovery inspect` without `--session` lists grouped interrupted sessions ordered by priority.
    let inspect = f.ok(&["recovery", "inspect"]);
    assert_eq!(inspect["total"], 3, "{inspect}");
    let now_list = inspect["resumable_now"].as_array().unwrap();
    let later_list = inspect["resumable_later"].as_array().unwrap();
    assert_eq!(now_list.len(), 2, "{inspect}");
    assert_eq!(now_list[0]["work_key"], "W-P0", "{inspect}");
    assert_eq!(now_list[0]["interrupt_reason"], "host_restart");
    assert_eq!(now_list[0]["next_action"], "Re-run critical path check");
    assert_eq!(now_list[1]["work_key"], "W-P1", "{inspect}");
    assert_eq!(now_list[1]["interrupt_reason"], "usage_limit");
    assert_eq!(now_list[1]["resume_after_utc"], "2020-01-01T00:00:00Z");
    assert_eq!(
        now_list[1]["next_action"],
        "Finish remaining integration test"
    );
    assert_eq!(later_list.len(), 1, "{inspect}");
    assert_eq!(later_list[0]["work_key"], "W-LATER");
    assert_eq!(later_list[0]["interrupt_reason"], "rate_limit");
    assert_eq!(later_list[0]["resume_after_utc"], "2099-04-12T18:00:00Z");
    assert_eq!(later_list[0]["resumable_now"], false);
    assert_eq!(later_list[0]["next_action"], "Resume after reset");

    let inspect_text = f.ok_text(&["recovery", "inspect"]);
    assert!(
        inspect_text.contains("Resumable now (2):")
            && inspect_text.contains("Resumable later (1):")
            && inspect_text.contains("rate_limit")
            && inspect_text.contains("2099-04-12T18:00:00Z"),
        "{inspect_text}"
    );

    // Single-session `recovery inspect --session <id>` preserves existing shape + interruption metadata.
    let inspect_one = f.ok(&["recovery", "inspect", "--session", &s_later]);
    assert_eq!(inspect_one["session"]["id"], s_later);
    assert_eq!(inspect_one["interrupt_reason"], "rate_limit");
    assert_eq!(inspect_one["resume_after_utc"], "2099-04-12T18:00:00Z");
    assert_eq!(inspect_one["resumable_now"], false);

    // `status` includes `interrupted_sessions` when present and respects `--work` scope.
    let status = f.ok(&["status"]);
    assert_eq!(status["interrupted_sessions"]["total"], 3, "{status}");
    assert_eq!(
        status["interrupted_sessions"]["resumable_now"][0]["work_key"],
        "W-P0"
    );
    let scoped_status = f.ok(&["status", "--work", "W-LATER"]);
    assert_eq!(scoped_status["interrupted_sessions"]["total"], 1);
    assert_eq!(
        scoped_status["interrupted_sessions"]["resumable_later"][0]["work_key"],
        "W-LATER"
    );
    let status_text = f.ok_text(&["status"]);
    assert!(
        status_text.contains("Interrupted (2 resumable now, 1 later)"),
        "{status_text}"
    );

    // `ready` omits resumable sessions by default and includes them with `--include-resumable`.
    let plain_ready = f.ok(&["ready"]);
    assert!(plain_ready.get("resumable_now").is_none(), "{plain_ready}");
    let resumable_ready = f.ok(&["ready", "--include-resumable"]);
    assert_eq!(resumable_ready["resumable_total"], 3, "{resumable_ready}");
    assert_eq!(resumable_ready["resumable_now"][0]["work_key"], "W-P0");
    assert_eq!(resumable_ready["resumable_later"][0]["work_key"], "W-LATER");
    let ready_text = f.ok_text(&["ready", "--include-resumable"]);
    assert!(
        ready_text.contains("Interrupted sessions: 3 (2 resumable now, 1 resumable later)"),
        "{ready_text}"
    );

    // Resuming W-P0 removes it from unresumed interrupted sessions.
    let rev = f.revision();
    f.ok(&[
        "session",
        "resume",
        "--from-session",
        &s_p0,
        "--agent",
        "agent-p0-next",
        "--provider",
        "fixture",
        "--model",
        "fixture-model",
        "--expected-revision",
        &rev,
    ]);
    let after_resume = f.ok(&["recovery", "inspect"]);
    assert_eq!(after_resume["total"], 2, "{after_resume}");
    assert_eq!(after_resume["resumable_now"].as_array().unwrap().len(), 1);
    assert_eq!(after_resume["resumable_now"][0]["work_key"], "W-P1");
}

#[test]
fn interrupt_flags_validate_outcome_timestamps_and_secrets() {
    let f = Fixture::new();
    let hash = "b".repeat(64);
    let sid = f.start("W-P0", "agent-val");
    let rev = f.revision();

    // Rejects invalid --resume-after without echoing raw input.
    let bad_ts = f.run(
        &[
            "session",
            "checkpoint",
            "--session",
            &sid,
            "--context-hash",
            &hash,
            "--digest",
            "Paused",
            "--next-action",
            "Retry",
            "--resume-after",
            "S3CRET-not-a-timestamp",
            "--expected-project-revision",
            &rev,
        ],
        true,
    );
    assert!(!bad_ts.status.success());
    let err: Value = serde_json::from_slice(&bad_ts.stderr).unwrap();
    assert_eq!(err["code"], "InvalidInput", "{err}");
    assert!(
        !err["message"].as_str().unwrap().contains("S3CRET"),
        "{err}"
    );

    // Rejects blank --interrupt-reason.
    let blank_reason = f.run(
        &[
            "session",
            "checkpoint",
            "--session",
            &sid,
            "--context-hash",
            &hash,
            "--digest",
            "Paused",
            "--next-action",
            "Retry",
            "--interrupt-reason",
            "   ",
            "--expected-project-revision",
            &rev,
        ],
        true,
    );
    assert!(!blank_reason.status.success());
    let err: Value = serde_json::from_slice(&blank_reason.stderr).unwrap();
    assert_eq!(err["code"], "InvalidInput", "{err}");

    // Rejects --interrupt-reason / --resume-after on `session end` unless `--outcome interrupted`.
    for (outcome, flag, val) in [
        ("ended", "--interrupt-reason", "usage_limit"),
        ("incomplete", "--resume-after", "2099-01-01T00:00:00Z"),
    ] {
        let out = f.run(
            &[
                "session",
                "end",
                "--session",
                &sid,
                "--outcome",
                outcome,
                flag,
                val,
                "--expected-revision",
                &rev,
            ],
            true,
        );
        assert!(!out.status.success());
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(err["code"], "InvalidInput", "{err}");
        assert!(
            err["message"]
                .as_str()
                .unwrap()
                .contains("--outcome interrupted"),
            "{err}"
        );
    }

    // Rejects secret-like values in --interrupt-reason without leaking them.
    let secret = "token=supersecretvalue12345";
    let secret_out = f.run(
        &[
            "session",
            "end",
            "--session",
            &sid,
            "--outcome",
            "interrupted",
            "--interrupt-reason",
            secret,
            "--expected-revision",
            &rev,
        ],
        true,
    );
    assert!(!secret_out.status.success());
    let stderr = String::from_utf8_lossy(&secret_out.stderr);
    assert!(!stderr.contains("supersecretvalue12345"), "{stderr}");
    let err: Value = serde_json::from_slice(&secret_out.stderr).unwrap();
    assert_eq!(err["code"], "RuleViolation", "{err}");
}
