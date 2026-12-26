#![cfg(unix)]
use awr_server::delivery_adapter::LocalGitError;
#[path = "fixtures/executable.rs"]
mod executable;
#[allow(dead_code)]
mod process {
    include!("../src/delivery_adapter/git_process.rs");
    use std::fs;
    use tokio::time::{sleep, timeout};
    async fn probe(mode: &'static str, plain: bool) {
        let root = std::env::temp_dir().join(format!("r5-stderr-{}", awr_core::Id::new()));
        fs::create_dir(&root).unwrap();
        let exe = root.join("test-launcher");
        let redir = if mode == "exit" { "2>/dev/null" } else { "" };
        let writer = if mode == "limit" {
            "printf '1234567890'"
        } else {
            "printf 'stdout'"
        };
        super::executable::write_executable(
            &exe,
            &format!(
                r#"#!/bin/sh
[ "$1" = --version ] && exit 0
echo $$ > launcher.pid
(
    printf 'stderr only' >&2
    : > ready
    i=0
    while ! test -f release; do
        i=$((i+1))
        test "$i" -lt 500 || exit 2
        /bin/sleep 0.02
    done
    : > written
) >/dev/null {redir} &
# Publish the PID only after the whole value is visible to the Rust reader.
worker=$!
printf '%s\n' "$worker" > worker.pid.tmp && mv worker.pid.tmp worker.pid || exit 2
while ! test -f ready; do /bin/sleep 0.01; done
{writer}
exit 37
"#
            ),
        );
        let proc = GitProcess {
            executable: exe,
            repository: root.clone(),
            timeout_ms: if mode == "timeout" { 2000 } else { 9000 },
        };
        let signal = GitCancelHandle::new();
        let inside = signal.clone();
        let limit = if mode == "limit" { 6 } else { 1024 };
        let owner = tokio::spawn(async move {
            let res = if plain {
                proc.run(&["fixture"], limit).await
            } else {
                proc.run_cancellable(&["fixture"], limit, &inside).await
            };
            res.map(|out| (out.code, out.bytes))
        });
        timeout(Duration::from_secs(5), async {
            while !root.join("ready").exists() || !root.join("worker.pid").exists() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        if matches!(mode, "cancel" | "abort" | "timeout") {
            let pid = fs::read_to_string(root.join("launcher.pid")).unwrap();
            let worker: i32 = fs::read_to_string(root.join("worker.pid"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            timeout(Duration::from_secs(4), async {
                loop {
                    let state = std::process::Command::new("ps")
                        .args(["-o", "state=", "-p", pid.trim()])
                        .output()
                        .unwrap();
                    if String::from_utf8_lossy(&state.stdout)
                        .trim()
                        .starts_with('Z')
                    {
                        break;
                    }
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(
                unsafe { libc::getpgid(worker) },
                pid.trim().parse::<i32>().unwrap()
            );
            assert!(!owner.is_finished());
        }
        if mode == "cancel" {
            signal.cancel();
        }
        if mode == "abort" {
            owner.abort();
        }
        let ended = owner.await;
        match mode {
            "exit" => assert_eq!(ended.unwrap().unwrap(), (37, b"stdout".to_vec())),
            "abort" => assert!(ended.unwrap_err().is_cancelled()),
            "cancel" => assert_eq!(ended.unwrap(), Err(LocalGitError::AuthorizationUnavailable)),
            "timeout" => assert_eq!(ended.unwrap(), Err(LocalGitError::TimedOut)),
            "limit" => assert_eq!(ended.unwrap(), Err(LocalGitError::OutputLimit)),
            _ => unreachable!(),
        }
        assert_eq!(*signal.live_pid.lock().unwrap(), None);
        fs::write(root.join("release"), "").unwrap();
        sleep(Duration::from_millis(350)).await;
        let wrote = root.join("written").exists();
        eprintln!("plain={plain} mode={mode} launcher_exit=37 after_return_write={wrote}");
        fs::remove_dir_all(root).unwrap();
        assert!(!wrote);
    }
    #[tokio::test]
    async fn r5_cancel_stderr_only() {
        probe("cancel", false).await;
    }
    #[tokio::test]
    async fn r5_plain_abort_stderr_only() {
        probe("abort", true).await;
    }
    #[tokio::test]
    async fn r5_plain_timeout_stderr_only() {
        probe("timeout", true).await;
    }
    #[tokio::test]
    async fn r5_plain_nonzero_closed_pipes() {
        probe("exit", true).await;
    }
    #[tokio::test]
    async fn r5_cancellable_nonzero_closed_pipes() {
        probe("exit", false).await;
    }
    #[tokio::test]
    async fn r5_cancellable_output_limit() {
        probe("limit", false).await;
    }
}
