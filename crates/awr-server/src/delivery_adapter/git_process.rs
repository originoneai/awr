use super::LocalGitError;
use std::{
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

pub(super) struct GitProcess {
    pub executable: PathBuf,
    pub repository: PathBuf,
    pub timeout_ms: u64,
}

/// Cross-platform cancellation handle for an in-flight `GitProcess` command.
/// Safe to trigger synchronously from another OS thread (e.g. a PostgreSQL
/// write-freeze listener or in-process freeze hook), even after the child closes
/// its stdout/stderr pipes.
pub(super) struct GitCancelHandle {
    cancelled: AtomicBool,
    #[cfg(unix)]
    live_pid: Mutex<Option<u32>>,
    notify: tokio::sync::Notify,
}

impl GitCancelHandle {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            cancelled: AtomicBool::new(false),
            #[cfg(unix)]
            live_pid: Mutex::new(None),
            notify: tokio::sync::Notify::new(),
        })
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        #[cfg(unix)]
        {
            let guard = self.live_pid.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pid) = *guard {
                // SAFETY: `live_pid` holds the PID/PGID of our newly spawned
                // child (started in its own process group via `process_group(0)`)
                // and is always cleared before `child` is dropped or reaped, so
                // neither the PID nor its PGID can have been recycled. Killing
                // the entire process group also terminates any forwarded
                // descendant executables launched by a wrapper script.
                unsafe {
                    let pgid = pid as libc::pid_t;
                    let _ = libc::kill(-pgid, libc::SIGKILL);
                    let _ = libc::kill(pgid, libc::SIGKILL);
                }
            }
        }
        self.notify.notify_waiters();
    }

    #[cfg(unix)]
    fn arm_pid(&self, pid: Option<u32>) -> bool {
        let mut guard = self.live_pid.lock().unwrap_or_else(|e| e.into_inner());
        if self.cancelled.load(Ordering::SeqCst) {
            return false;
        }
        *guard = pid;
        true
    }

    #[cfg(unix)]
    fn kill_and_clear_pid(&self) {
        let mut guard = self.live_pid.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pid) = guard.take() {
            // SAFETY: `pid` is still our un-reaped direct child and process
            // group leader; clearing it under the lock before `child` is
            // dropped or waited guarantees no PID/PGID reuse.
            unsafe {
                let pgid = pid as libc::pid_t;
                let _ = libc::kill(-pgid, libc::SIGKILL);
                let _ = libc::kill(pgid, libc::SIGKILL);
            }
        }
    }
}

/// Drop guard for non-cancellable `GitProcess::run` calls so process-group
/// descendants are also killed if the future times out or is dropped.
#[cfg(unix)]
struct ProcessGroupDropGuard {
    pgid: Option<u32>,
}

#[cfg(unix)]
impl ProcessGroupDropGuard {
    fn disarm_and_kill_stragglers(&mut self) {
        if let Some(pid) = self.pgid.take() {
            unsafe {
                let pgid = pid as libc::pid_t;
                let _ = libc::kill(-pgid, libc::SIGKILL);
                let _ = libc::kill(pgid, libc::SIGKILL);
            }
        }
    }
}

#[cfg(unix)]
impl Drop for ProcessGroupDropGuard {
    fn drop(&mut self) {
        self.disarm_and_kill_stragglers();
    }
}

#[cfg(unix)]
struct SimpleGuardedChild {
    pg_guard: ProcessGroupDropGuard,
    child: tokio::process::Child,
}

/// Struct field drop order in Rust is declaration order: `_pid_guard` ALWAYS
/// kills the child's process group and clears `live_pid` strictly BEFORE
/// `child` drops or can be reaped, even when the owning future is aborted
/// while `spawn_blocking` is queued.
#[cfg(unix)]
struct GuardedChild<'a> {
    _pid_guard: ArmedPidGuard<'a>,
    child: tokio::process::Child,
}

#[cfg(unix)]
struct ArmedPidGuard<'a> {
    cancel: &'a GitCancelHandle,
}

#[cfg(unix)]
impl Drop for ArmedPidGuard<'_> {
    fn drop(&mut self) {
        self.cancel.kill_and_clear_pid();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn output_reader_enforces_exact_byte_bound() {
        assert_eq!(
            read_limited(std::io::Cursor::new(b"abcd"), 4)
                .await
                .unwrap(),
            b"abcd"
        );
        assert!(matches!(
            read_limited(std::io::Cursor::new(b"abcde"), 4).await,
            Err(LocalGitError::OutputLimit)
        ));
        assert_eq!(
            read_limited(std::io::Cursor::new(b""), 0).await.unwrap(),
            b""
        );
    }

    /// Write a script and wait until it can be executed. On Linux, executing a file that a concurrent fork still holds
    /// open for writing fails with ETXTBSY ("Text file busy"), and a spawn failure reads as `RepositoryUnavailable`
    /// (AWR-TFQ-017). Every script returns at once when its first argument is `--probe`.
    #[cfg(unix)]
    fn write_script(path: &std::path::Path, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        for attempt in 0..=500 {
            match std::process::Command::new(path).arg("--probe").status() {
                Ok(_) => return,
                Err(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 500 =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("{} cannot be executed: {error}", path.display()),
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn configured_process_timeout_and_stderr_never_become_success_or_diagnostics() {
        let root = std::env::temp_dir().join(format!("awr-git-process-{}", awr_core::Id::new()));
        std::fs::create_dir(&root).unwrap();
        let executable = root.join("synthetic-git");
        write_script(
            &executable,
            "#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\nprintf 0123456789\n",
        );
        let mut git = GitProcess {
            executable: executable.clone(),
            repository: root.clone(),
            timeout_ms: 3000,
        };
        let result = git.run(&[], 4).await;
        assert!(
            matches!(result, Err(LocalGitError::OutputLimit)),
            "unexpected finite error: {:?}",
            result.err()
        );
        write_script(
            &executable,
            "#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\nprintf synthetic-private-stderr >&2\nexit 1\n",
        );
        assert_eq!(git.text(&[]).await.unwrap(), None);
        write_script(
            &executable,
            "#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\nexec sleep 2\n",
        );
        git.timeout_ms = 100;
        let started = std::time::Instant::now();
        assert!(matches!(git.text(&[]).await, Err(LocalGitError::TimedOut)));
        assert!(started.elapsed() < Duration::from_secs(1));
        std::fs::remove_dir_all(root).unwrap();
    }
}

pub(super) struct Output {
    pub code: i32,
    pub bytes: Vec<u8>,
}

async fn read_limited(
    pipe: impl tokio::io::AsyncRead + Unpin,
    limit: usize,
) -> Result<Vec<u8>, LocalGitError> {
    let mut bytes = Vec::new();
    pipe.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| LocalGitError::RepositoryUnavailable)?;
    if bytes.len() > limit {
        return Err(LocalGitError::OutputLimit);
    }
    Ok(bytes)
}

impl GitProcess {
    fn build_command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.executable);
        command
            .arg("--no-replace-objects")
            .arg("--literal-pathspecs")
            // The process cwd is the already canonicalized, operator-bound bare
            // repository. Windows canonical paths use a verbatim prefix that
            // Git refuses as an argument; a fixed relative Git directory keeps
            // the same scope without rewriting or weakening the validated path.
            .arg("--git-dir=.")
            .arg("-c")
            .arg(if cfg!(windows) {
                "core.hooksPath=NUL"
            } else {
                "core.hooksPath=/dev/null"
            })
            .arg("-c")
            .arg("core.fsync=reference")
            .arg("-c")
            .arg("core.fsyncMethod=fsync")
            .args(args)
            .current_dir(&self.repository)
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env(
                "GIT_GRAFT_FILE",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Git's platform launcher may require PATH, but none of the supported
        // commands dispatch helpers. All ambient GIT_* and credential values are cleared.
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        // Isolate the subprocess into its own process group on Unix so
        // cancellation can atomically stop any forwarding launcher and its
        // descendant Git process together.
        #[cfg(unix)]
        command.process_group(0);
        command
    }

    /// Only fixed Git subcommands with separately validated object/ref/path arguments.
    /// No shell, hooks, working-tree filters, replacement objects or lazy network fetches.
    pub async fn run(&self, args: &[&str], limit: usize) -> Result<Output, LocalGitError> {
        let mut child = self
            .build_command(args)
            .spawn()
            .map_err(|_| LocalGitError::RepositoryUnavailable)?;
        let stdout = child
            .stdout
            .take()
            .ok_or(LocalGitError::RepositoryUnavailable)?;
        let stderr = child
            .stderr
            .take()
            .ok_or(LocalGitError::RepositoryUnavailable)?;
        #[cfg(unix)]
        let mut guarded = SimpleGuardedChild {
            pg_guard: ProcessGroupDropGuard { pgid: child.id() },
            child,
        };
        let operation = async {
            let (bytes, _) =
                tokio::try_join!(read_limited(stdout, limit), read_limited(stderr, 16384))?;
            #[cfg(unix)]
            let status = {
                if let Some(pid) = guarded.pg_guard.pgid {
                    let _ = tokio::task::spawn_blocking(move || {
                        loop {
                            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                            let rc = unsafe {
                                libc::waitid(
                                    libc::P_PID,
                                    pid as libc::id_t,
                                    &mut info,
                                    libc::WEXITED | libc::WNOWAIT,
                                )
                            };
                            if rc == 0 {
                                break;
                            }
                            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                                continue;
                            }
                            break;
                        }
                    })
                    .await;
                }
                guarded.pg_guard.disarm_and_kill_stragglers();
                guarded
                    .child
                    .wait()
                    .await
                    .map_err(|_| LocalGitError::RepositoryUnavailable)?
            };
            #[cfg(not(unix))]
            let status = child
                .wait()
                .await
                .map_err(|_| LocalGitError::RepositoryUnavailable)?;
            Ok(Output {
                code: status.code().unwrap_or(-1),
                bytes,
            })
        };
        // Raw Git stderr is never emitted or included in an error/report.
        tokio::time::timeout(Duration::from_millis(self.timeout_ms), operation)
            .await
            .map_err(|_| LocalGitError::TimedOut)?
    }

    /// Execute a fixed Git command while honoring an external cancellation
    /// handle (such as an active write freeze or lost freeze listener arriving
    /// while the subprocess is pending — including after stdout/stderr close or
    /// after a forwarding launcher exits while a same-group descendant still
    /// holds output pipes). Terminates the full process group before reaping.
    pub async fn run_cancellable(
        &self,
        args: &[&str],
        limit: usize,
        cancel: &Arc<GitCancelHandle>,
    ) -> Result<Output, LocalGitError> {
        if cancel.is_cancelled() {
            return Err(LocalGitError::AuthorizationUnavailable);
        }
        let mut child = self
            .build_command(args)
            .spawn()
            .map_err(|_| LocalGitError::RepositoryUnavailable)?;
        let stdout = child
            .stdout
            .take()
            .ok_or(LocalGitError::RepositoryUnavailable)?;
        let stderr = child
            .stderr
            .take()
            .ok_or(LocalGitError::RepositoryUnavailable)?;

        #[cfg(unix)]
        let child_pid = child.id();
        #[cfg(unix)]
        if !cancel.arm_pid(child_pid) {
            if let Some(pid) = child_pid {
                unsafe {
                    let pgid = pid as libc::pid_t;
                    let _ = libc::kill(-pgid, libc::SIGKILL);
                    let _ = libc::kill(pgid, libc::SIGKILL);
                }
            }
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
            return Err(LocalGitError::AuthorizationUnavailable);
        }
        #[cfg(unix)]
        let mut guarded = GuardedChild {
            _pid_guard: ArmedPidGuard { cancel },
            child,
        };

        let operation = async {
            let notified = cancel.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if cancel.is_cancelled() {
                #[cfg(unix)]
                {
                    cancel.kill_and_clear_pid();
                    let _ = guarded.child.start_kill();
                    let _ = tokio::time::timeout(Duration::from_millis(500), guarded.child.wait())
                        .await;
                }
                #[cfg(not(unix))]
                {
                    let _ = child.start_kill();
                    let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
                }
                return Err(LocalGitError::AuthorizationUnavailable);
            }

            #[cfg(unix)]
            let run_all = async {
                // Phase 1: Drain stdout and stderr while keeping the direct leader
                // un-reaped and `live_pid` armed. Even if a forwarding launcher
                // exits early while a same-process-group descendant holds a pipe,
                // the unreaped zombie leader pins both PID and PGID so cancel,
                // abort, or timeout can SIGKILL `-pgid` without PID-reuse risk.
                let (bytes, _) =
                    tokio::try_join!(read_limited(stdout, limit), read_limited(stderr, 16384))?;

                // Phase 2: Wait for the leader to exit without reaping (`WNOWAIT`),
                // keeping `live_pid` armed if stdout/stderr closed early.
                if let Some(pid) = child_pid {
                    let _ = tokio::task::spawn_blocking(move || {
                        loop {
                            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                            let rc = unsafe {
                                libc::waitid(
                                    libc::P_PID,
                                    pid as libc::id_t,
                                    &mut info,
                                    libc::WEXITED | libc::WNOWAIT,
                                )
                            };
                            if rc == 0 {
                                break;
                            }
                            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                                continue;
                            }
                            break;
                        }
                    })
                    .await;
                }

                // Both pipes reached EOF and the leader has exited. Stop any
                // detached same-group stragglers and disarm `live_pid` strictly
                // BEFORE reaping the leader (SIGKILL to an exited zombie is a
                // no-op and preserves its exit status for `wait()`).
                cancel.kill_and_clear_pid();
                let status = guarded
                    .child
                    .wait()
                    .await
                    .map_err(|_| LocalGitError::RepositoryUnavailable)?;
                Ok::<(Vec<u8>, std::process::ExitStatus), LocalGitError>((bytes, status))
            };
            #[cfg(not(unix))]
            let run_all = async {
                let (bytes, _, status) = tokio::try_join!(
                    read_limited(stdout, limit),
                    read_limited(stderr, 16384),
                    async {
                        child
                            .wait()
                            .await
                            .map_err(|_| LocalGitError::RepositoryUnavailable)
                    }
                )?;
                Ok::<(Vec<u8>, std::process::ExitStatus), LocalGitError>((bytes, status))
            };

            tokio::select! {
                biased;
                _ = notified.as_mut() => {
                    #[cfg(unix)]
                    {
                        cancel.kill_and_clear_pid();
                        let _ = guarded.child.start_kill();
                        let _ = tokio::time::timeout(
                            Duration::from_millis(500),
                            guarded.child.wait(),
                        )
                        .await;
                    }
                    #[cfg(not(unix))]
                    {
                        let _ = child.start_kill();
                        let _ = tokio::time::timeout(Duration::from_millis(500), child.wait())
                            .await;
                    }
                    Err(LocalGitError::AuthorizationUnavailable)
                }
                res = run_all => {
                    match res {
                        Ok((bytes, status)) => {
                            if cancel.is_cancelled() {
                                return Err(LocalGitError::AuthorizationUnavailable);
                            }
                            Ok(Output {
                                code: status.code().unwrap_or(-1),
                                bytes,
                            })
                        }
                        Err(err) => {
                            #[cfg(unix)]
                            {
                                cancel.kill_and_clear_pid();
                                let _ = guarded.child.start_kill();
                                let _ = tokio::time::timeout(
                                    Duration::from_millis(500),
                                    guarded.child.wait(),
                                )
                                .await;
                            }
                            #[cfg(not(unix))]
                            {
                                let _ = child.start_kill();
                                let _ = tokio::time::timeout(
                                    Duration::from_millis(500),
                                    child.wait(),
                                )
                                .await;
                            }
                            Err(err)
                        }
                    }
                }
            }
        };

        match tokio::time::timeout(Duration::from_millis(self.timeout_ms), operation).await {
            Ok(res) => res,
            Err(_) => {
                #[cfg(unix)]
                {
                    cancel.kill_and_clear_pid();
                    let _ = guarded.child.start_kill();
                    let _ = tokio::time::timeout(Duration::from_millis(500), guarded.child.wait())
                        .await;
                }
                #[cfg(not(unix))]
                {
                    let _ = child.start_kill();
                    let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
                }
                Err(LocalGitError::TimedOut)
            }
        }
    }

    pub async fn text(&self, args: &[&str]) -> Result<Option<String>, LocalGitError> {
        let output = self.run(args, 4096).await?;
        if output.code != 0 {
            return Ok(None);
        }
        String::from_utf8(output.bytes)
            .map(|s| Some(s.trim_end().to_owned()))
            .map_err(|_| LocalGitError::RepositoryUnavailable)
    }
}
