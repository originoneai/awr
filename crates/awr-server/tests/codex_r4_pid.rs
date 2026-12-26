#![cfg(unix)]
use awr_server::delivery_adapter::LocalGitError;
#[path = "fixtures/executable.rs"]
mod executable;
#[allow(dead_code)]
mod actual {
    include!("../src/delivery_adapter/git_process.rs");
    use std::fs;
    use tokio::time::{sleep, timeout};

    async fn exercise(action: &str, parent_exits: bool) {
        let root = std::env::temp_dir().join(format!("r4-owner-{}", awr_core::Id::new()));
        fs::create_dir(&root).unwrap();
        let bin = root.join("launcher");
        let ending = if parent_exits { "exit 0" } else { "wait $!" };
        super::executable::write_executable(
            &bin,
            &format!(
                r#"#!/bin/sh
[ "$1" = --version ] && exit 0
echo $$ > leader
(
  (
    : > ready
    i=0
    until test -f release; do
      i=$((i+1))
      test "$i" -lt 1500 || exit 1
      /bin/sleep 0.01
    done
    : > late_write
  ) &
  wait $!
) &
{ending}
"#
            ),
        );
        let proc = GitProcess {
            executable: bin,
            repository: root.clone(),
            timeout_ms: if action == "timeout" { 4500 } else { 12000 },
        };
        let signal = GitCancelHandle::new();
        let child_handle = signal.clone();
        let owner = tokio::spawn(async move {
            proc.run_cancellable(&["probe"], 1024, &child_handle)
                .await
                .map(|r| r.code)
        });
        timeout(Duration::from_secs(8), async {
            while !root.join("ready").exists() || !root.join("leader").exists() {
                assert!(
                    !owner.is_finished(),
                    "launcher stopped before the descendant was ready"
                );
                sleep(Duration::from_millis(5)).await
            }
            if parent_exits {
                let leader_pid = fs::read_to_string(root.join("leader"))
                    .unwrap()
                    .trim()
                    .to_owned();
                // Wait for the launcher to exit into zombie state while staying
                // un-reaped so its PID/PGID remain safely armed during pipe drainage.
                while !std::process::Command::new("ps")
                    .args(["-o", "state=", "-p", &leader_pid])
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().starts_with('Z'))
                    .unwrap_or(false)
                {
                    sleep(Duration::from_millis(5)).await
                }
            }
        })
        .await
        .unwrap();
        let pid: i32 = fs::read_to_string(root.join("leader"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let before = *signal.live_pid.lock().unwrap();
        assert!(!owner.is_finished());
        assert_eq!(before, Some(pid as u32));
        match action {
            "abort" => {
                owner.abort();
                assert!(owner.await.unwrap_err().is_cancelled());
            }
            "timeout" => assert_eq!(owner.await.unwrap(), Err(LocalGitError::TimedOut)),
            "cancel" => {
                signal.cancel();
                assert_eq!(
                    owner.await.unwrap(),
                    Err(LocalGitError::AuthorizationUnavailable)
                );
            }
            _ => unreachable!(),
        }
        let after = *signal.live_pid.lock().unwrap();
        assert!(after.is_none());
        fs::write(root.join("release"), "").unwrap();
        sleep(Duration::from_millis(700)).await;
        let late = root.join("late_write").exists();
        eprintln!(
            "action={action} parent_exits={parent_exits} live_before={before:?} live_after={after:?} late_write={late}"
        );
        fs::remove_dir_all(root).unwrap();
        assert!(!late, "grandchild ran after the owner stopped");
    }
    #[tokio::test]
    async fn r4_abort_during_wait() {
        exercise("abort", false).await
    }
    #[tokio::test]
    async fn r4_abort_during_pipe_drain() {
        exercise("abort", true).await
    }
    #[tokio::test]
    async fn r4_cancel_during_wait() {
        exercise("cancel", false).await
    }
    #[tokio::test]
    async fn r4_cancel_during_pipe_drain() {
        exercise("cancel", true).await
    }
    #[tokio::test]
    async fn r4_timeout_during_wait() {
        exercise("timeout", false).await
    }
    #[tokio::test]
    async fn r4_timeout_during_pipe_drain() {
        exercise("timeout", true).await
    }
    #[tokio::test]
    async fn r4_cancel_before_spawn() {
        let signal = GitCancelHandle::new();
        signal.cancel();
        let proc = GitProcess {
            executable: PathBuf::from("no-such-executable"),
            repository: std::env::temp_dir(),
            timeout_ms: 1000,
        };
        assert_eq!(
            proc.run_cancellable(&[], 1024, &signal)
                .await
                .map(|o| o.code),
            Err(LocalGitError::AuthorizationUnavailable)
        );
        assert!(signal.live_pid.lock().unwrap().is_none());
    }
}
