//! Git linked-worktree resolution so worktrees share their parent repository's AWR project.
//!
//! A Git linked worktree created via `git worktree add` has a regular `.git` file pointing at
//! `<main-repo>/.git/worktrees/<name>`, which contains a `commondir` file pointing back to
//! `<main-repo>/.git`. By contrast, a Git submodule's `.git` file points under `modules/<name>`
//! and represents an independent repository; bare repositories lack a main working tree.
//!
//! Set `AWR_WORKTREE_ISOLATED=1` to opt out and treat a linked worktree as a standalone project.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

/// Environment variable that disables automatic linked-worktree resolution to the main checkout.
pub const WORKTREE_ISOLATED_ENV: &str = "AWR_WORKTREE_ISOLATED";

const GIT_POINTER_CAP: u64 = 4096;

/// Resolved link between a Git linked worktree and its main repository checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitWorktreeResolution {
    pub worktree_root: PathBuf,
    pub main_root: PathBuf,
}

/// Returns true when the caller explicitly opted out of shared worktree resolution.
pub fn worktree_isolated_override() -> bool {
    let Some(raw) = std::env::var_os(WORKTREE_ISOLATED_ENV) else {
        return false;
    };
    matches!(
        raw.to_string_lossy().trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Returns true when `dir` already contains an initialized AWR runtime or Team binding.
pub fn has_awr_runtime(dir: &Path) -> bool {
    let awr = dir.join(".awr");
    awr.join("project.toml").is_file()
        || awr.join("state.db").is_file()
        || awr.join("team-binding.json").is_file()
}

fn read_small_text(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > GIT_POINTER_CAP {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(GIT_POINTER_CAP + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > GIT_POINTER_CAP {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Resolves a Git linked worktree directory to its parent repository's main working tree.
///
/// Returns `None` for normal repositories (`.git` directory), non-Git directories, Git
/// submodules (`.../modules/<name>`), bare repositories without a main working tree, or
/// malformed `.git` pointers.
pub fn resolve_git_main_worktree(dir: &Path) -> Option<GitWorktreeResolution> {
    let worktree_root = dir.canonicalize().ok()?;
    if !worktree_root.is_dir() {
        return None;
    }
    let dot_git = worktree_root.join(".git");
    let text = read_small_text(&dot_git)?;
    let first_line = text.lines().next()?.trim();
    let raw_gitdir = first_line.strip_prefix("gitdir:")?.trim();
    if raw_gitdir.is_empty() {
        return None;
    }
    let gitdir_path = Path::new(raw_gitdir);
    let resolved_gitdir = if gitdir_path.is_absolute() {
        gitdir_path.to_path_buf()
    } else {
        worktree_root.join(gitdir_path)
    }
    .canonicalize()
    .ok()?;
    if !resolved_gitdir.is_dir() {
        return None;
    }
    // Standard Git linked worktrees live under `<common-git-dir>/worktrees/<name>`.
    // Requiring the `worktrees` parent excludes submodules (`.../modules/<name>`).
    let parent_name = resolved_gitdir
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())?;
    if parent_name != "worktrees" {
        return None;
    }
    let commondir_text = read_small_text(&resolved_gitdir.join("commondir"))?;
    let raw_commondir = commondir_text.lines().next()?.trim();
    if raw_commondir.is_empty() {
        return None;
    }
    let commondir_path = Path::new(raw_commondir);
    let common_git_dir = if commondir_path.is_absolute() {
        commondir_path.to_path_buf()
    } else {
        resolved_gitdir.join(commondir_path)
    }
    .canonicalize()
    .ok()?;
    // Non-bare main working trees keep their Git metadata in `<main_root>/.git`.
    if !common_git_dir.is_dir()
        || common_git_dir.file_name().and_then(|n| n.to_str()) != Some(".git")
    {
        return None;
    }
    let main_root = common_git_dir.parent()?.canonicalize().ok()?;
    if main_root == worktree_root || !main_root.is_dir() {
        return None;
    }
    let main_dot_git = main_root.join(".git").canonicalize().ok()?;
    if main_dot_git != common_git_dir {
        return None;
    }
    Some(GitWorktreeResolution {
        worktree_root,
        main_root,
    })
}

/// Returns true when `dir` is a Git linked worktree that should defer to its main checkout
/// rather than acting as a separate AWR project.
///
/// A legacy linked worktree that already holds its own `.awr` runtime while the main checkout
/// has none is preserved rather than stranding existing local state.
pub fn is_redundant_linked_worktree(dir: &Path) -> bool {
    if worktree_isolated_override() {
        return false;
    }
    let Some(wt) = resolve_git_main_worktree(dir) else {
        return false;
    };
    has_awr_runtime(&wt.main_root) || !has_awr_runtime(&wt.worktree_root)
}

/// Resolves an input project path to its shared AWR project root.
///
/// For a Git linked worktree, this returns the parent repository's main working tree unless
/// `AWR_WORKTREE_ISOLATED=1` is set or the worktree holds a legacy standalone `.awr` runtime
/// while the main checkout has none.
pub fn resolve_project_root(dir: &Path) -> PathBuf {
    if worktree_isolated_override() {
        return dir.to_path_buf();
    }
    if let Some(wt) = resolve_git_main_worktree(dir)
        && (has_awr_runtime(&wt.main_root) || !has_awr_runtime(&wt.worktree_root))
    {
        return wt.main_root;
    }
    dir.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("awr-wt-{label}-{}", awr_core::Id::new()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git must be installed");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn resolves_real_git_linked_worktree_to_main_checkout() {
        let tmp = TempDir::new("resolve");
        let main = tmp.0.join("main-repo");
        let wt = tmp.0.join("wt-feature");
        fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        fs::write(main.join("README.md"), "# main\n").unwrap();
        git(&main, &["add", "README.md"]);
        git(
            &main,
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=Test",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                wt.to_str().unwrap(),
            ],
        );

        let main_canon = main.canonicalize().unwrap();
        let wt_canon = wt.canonicalize().unwrap();

        assert_eq!(resolve_git_main_worktree(&main), None);
        assert_eq!(
            resolve_git_main_worktree(&wt),
            Some(GitWorktreeResolution {
                worktree_root: wt_canon.clone(),
                main_root: main_canon.clone(),
            })
        );
        // Fresh worktree (neither initialized) resolves to main checkout.
        assert_eq!(resolve_project_root(&wt), main_canon);
        assert!(is_redundant_linked_worktree(&wt));

        // Legacy orphan worktree (only worktree has .awr) preserves access.
        fs::create_dir_all(wt.join(".awr")).unwrap();
        fs::write(wt.join(".awr/project.toml"), "[project]\nname = \"wt\"\n").unwrap();
        assert_eq!(resolve_project_root(&wt), wt);
        assert!(!is_redundant_linked_worktree(&wt));

        // Once main also has .awr, worktree converges back to main.
        fs::create_dir_all(main.join(".awr")).unwrap();
        fs::write(
            main.join(".awr/project.toml"),
            "[project]\nname = \"main\"\n",
        )
        .unwrap();
        assert_eq!(resolve_project_root(&wt), main_canon);
        assert!(is_redundant_linked_worktree(&wt));
    }

    #[test]
    fn submodule_git_pointer_is_not_treated_as_linked_worktree() {
        let tmp = TempDir::new("submodule");
        let parent = tmp.0.join("parent");
        let sub = parent.join("deps/sub");
        let module_gitdir = parent.join(".git/modules/sub");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&module_gitdir).unwrap();
        fs::write(
            sub.join(".git"),
            format!("gitdir: {}\n", module_gitdir.display()),
        )
        .unwrap();

        assert_eq!(resolve_git_main_worktree(&sub), None);
        assert!(!is_redundant_linked_worktree(&sub));
    }
}
