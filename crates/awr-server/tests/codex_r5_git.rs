#![cfg(unix)]
#[path = "fixtures/local_git.rs"]
mod git;
use awr_server::delivery_adapter::{
    LocalGitError, local_git_integration::verify_actual_diff_within_scope,
};
use git::GitFixture;
use std::fs;
fn index_link(repo: &GitFixture, path: &str, target: &str) {
    let data = repo.root.join("target.txt");
    fs::write(&data, target).unwrap();
    let oid = repo.git(&["hash-object", "-w", data.to_str().unwrap()]);
    repo.git(&[
        "-c",
        "core.ignorecase=false",
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("120000,{oid},{path}"),
    ]);
}
fn finish(repo: &GitFixture) -> String {
    repo.git(&["commit", "-m", "Boundary case"]);
    repo.git(&["rev-parse", "HEAD"])
}
async fn check(repo: &GitFixture, base: &str, tip: &str, accept: bool) {
    let changes = repo.git(&[
        "diff-tree",
        "--no-commit-id",
        "-r",
        "--name-only",
        "-z",
        base,
        tip,
    ]);
    let actual =
        verify_actual_diff_within_scope(&repo.work, Some(base), tip, &["src".to_owned()]).await;
    eprintln!("diff={changes:?} result={actual:?}");
    assert_eq!(
        actual,
        if accept {
            Ok(())
        } else {
            Err(LocalGitError::DomainRejected)
        }
    );
}
#[tokio::test]
async fn r5_existing_intermediate_parent() {
    let repo = GitFixture::integration(false);
    index_link(&repo, "src/api/prefix", "..");
    let base = finish(&repo);
    index_link(&repo, "src/api/latest", "prefix/../README.md");
    let tip = finish(&repo);
    assert_eq!(
        repo.git(&[
            "diff-tree",
            "--no-commit-id",
            "-r",
            "--name-only",
            &base,
            &tip
        ]),
        "src/api/latest"
    );
    check(&repo, &base, &tip, false).await;
}
#[tokio::test]
async fn r5_existing_intermediate_safe_sha256() {
    let repo = GitFixture::integration(true);
    index_link(&repo, "src/api/prefix", "..");
    let base = finish(&repo);
    index_link(&repo, "src/api/latest", "prefix/api/../api/result.json");
    check(&repo, &base, &finish(&repo), true).await;
}
#[tokio::test]
async fn r5_case_ambiguous_lookup() {
    let repo = GitFixture::integration(false);
    index_link(&repo, "src/api/Level", "..");
    index_link(&repo, "src/api/level", ".");
    let base = finish(&repo);
    let files = repo.git(&["ls-tree", "-r", "--name-only", &base]);
    assert!(
        files.lines().any(|p| p == "src/api/Level") && files.lines().any(|p| p == "src/api/level")
    );
    index_link(&repo, "src/api/ref", "level/result.json");
    check(&repo, &base, &finish(&repo), false).await;
}
#[tokio::test]
async fn r5_literal_backslash_add_remove() {
    let repo = GitFixture::integration(false);
    repo.commit(r"src\sibling.rs", b"unrelated");
    let tip = repo.git(&["rev-parse", "HEAD"]);
    check(&repo, &repo.source, &tip, false).await;
    repo.git(&["rm", "--", r"src\sibling.rs"]);
    check(&repo, &tip, &finish(&repo), false).await;
}
#[tokio::test]
async fn r5_link_depth_boundary() {
    let repo = GitFixture::integration(false);
    for i in 1..=7 {
        index_link(&repo, &format!("src/api/l{i}"), &format!("l{}", i + 1));
    }
    index_link(&repo, "src/api/l8", "result.json");
    let eight = finish(&repo);
    check(&repo, &repo.source, &eight, true).await;
    index_link(&repo, "src/api/l0", "l1");
    check(&repo, &eight, &finish(&repo), false).await;
}
