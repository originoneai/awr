/// Write an executable script and return once it can be executed.
///
/// On Linux, executing a file that a concurrent `fork` still holds open for writing fails with ETXTBSY ("Text file
/// busy"). The tests of this binary run on parallel threads that fork git all the time, so a script that is run the
/// instant it was written intermittently could not be started, and the adapter reports every spawn failure as
/// `RepositoryUnavailable` (AWR-TFQ-017). Returns how many times the script was busy.
#[cfg(unix)]
pub(super) fn write_executable(path: &std::path::Path, script: &str) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    wait_until_executable(path)
}

/// Probe with `--version` before the real operation. This path must have no fixture side effects.
#[cfg(unix)]
pub(super) fn wait_until_executable(path: &std::path::Path) -> u32 {
    let mut busy = 0;
    loop {
        match std::process::Command::new(path).arg("--version").output() {
            Ok(output) => {
                assert!(
                    output.status.success(),
                    "{} failed its startup check: {:?}",
                    path.display(),
                    output.status
                );
                return busy;
            }
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                busy += 1;
                assert!(
                    busy <= 500,
                    "{} stayed busy for five seconds: {error}",
                    path.display()
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => panic!("{} cannot be executed: {error}", path.display()),
        }
    }
}
