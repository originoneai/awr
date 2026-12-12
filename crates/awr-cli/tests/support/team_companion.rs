//! Use the same profile derivation as the CLI with the test's own binding.
use std::path::Path;

#[allow(dead_code)]
#[path = "../../src/team/binding.rs"]
mod binding;

pub fn open_team_companion(root: &Path) -> awr_store::LocalCompanionStore {
    let file = std::fs::read(root.join(".awr/team-binding.json")).unwrap();
    let team = serde_json::from_slice(&file).unwrap();
    binding::open_companion(root, Some(&team)).unwrap()
}
