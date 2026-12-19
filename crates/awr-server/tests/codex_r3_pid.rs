#![cfg(unix)]
use awr_server::delivery_adapter::LocalGitError;
#[allow(dead_code)]
mod exact_source {
    include!("../src/delivery_adapter/git_process.rs");
    #[test]
    fn r3_aborted_owner_disarms_pid_even_with_queued_waiter() {
        use std::os::unix::fs::PermissionsExt;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let root = std::env::temp_dir().join(format!("r3-pid-{}", awr_core::Id::new()));
            std::fs::create_dir_all(&root).unwrap();
            let script = root.join("child");
            std::fs::write(
                &script,
                "#!/bin/sh\nexec >/dev/null 2>&1\necho $$ > started\nexec /bin/sleep 20\n",
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
            let (ready, started) = tokio::sync::oneshot::channel();
            let (release, blocked) = std::sync::mpsc::channel();
            let worker = tokio::task::spawn_blocking(move || {
                ready.send(()).unwrap();
                let _ = blocked.recv_timeout(Duration::from_secs(15));
            });
            started.await.unwrap();
            let git = GitProcess {
                executable: script,
                repository: root.clone(),
                timeout_ms: 10000,
            };
            let handle = GitCancelHandle::new();
            let running = Arc::clone(&handle);
            let owner = tokio::spawn(async move {
                git.run_cancellable(&["update-ref"], 4096, &running)
                    .await
                    .map(|o| o.code)
            });
            let pid = tokio::time::timeout(Duration::from_secs(8), async {
                loop {
                    if let Ok(s) = std::fs::read_to_string(root.join("started"))
                        && let Ok(p) = s.trim().parse::<u32>()
                    {
                        break p;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(*handle.live_pid.lock().unwrap(), Some(pid));
            owner.abort();
            assert!(owner.await.unwrap_err().is_cancelled());
            // Give Tokio opportunities to reap its dropped child while the blocking waiter is queued.
            // Signal zero only observes process existence. Never signal a potentially recycled PID.
            for _ in 0..50 {
                if unsafe { libc::kill(pid as i32, 0) } < 0 {
                    break;
                }
                let _ = tokio::process::Command::new("/usr/bin/true")
                    .status()
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let gone = unsafe { libc::kill(pid as i32, 0) } < 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            let armed = *handle.live_pid.lock().unwrap();
            eprintln!("owner aborted child={pid} gone={gone} live_pid={armed:?}");
            release.send(()).unwrap();
            worker.await.unwrap();
            std::fs::remove_dir_all(root).unwrap();
            assert!(gone);
            assert!(armed.is_none(), "reaped PID still registered for SIGKILL");
        });
    }
}
