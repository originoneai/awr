//! Submit the exact primary artifact from an already published development
//! branch. Git is read-only here. The independent connector verifies the commit.
use super::*;
use awr_team::delivery::{ArtifactEntry, ArtifactManifest, CandidateBinding};
use sha2::{Digest, Sha256};
use std::process::Command;

#[derive(Debug, Args)]
pub struct SubmitGitArgs {
    /// Your active Team task.
    #[arg(long, value_parser=crate::team::selector)]
    work: String,
    /// Approved integration branch name on origin (for example main).
    #[arg(long)]
    target: String,
    /// Primary UTF-8 output from execution report. Its exact committed bytes go to Team.
    #[arg(long)]
    file: String,
    /// Inspect the proposed submission without writing to Team or printing file content.
    #[arg(long)]
    dry_run: bool,
}

fn invalid() -> Error {
    Error::SourceConflict("Cannot confirm the current task, settled output, or Git channel. Inspect the task and its current delivery before trying again.".into())
}

fn read_git(root: &Path, args: &[&str]) -> awr_core::Result<String> {
    let out = Command::new("git")
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .map_err(|_| invalid())?;
    if !out.status.success() {
        return Err(Error::InvalidInput("Check the local repository and origin. Confirm the exact target revision is available before submitting. Keep the current branch unchanged.".into()));
    }
    String::from_utf8(out.stdout).map_err(|_| invalid())
}

struct Published {
    branch: String,
    head: String,
    target: String,
    base: String,
    content: String,
}

fn advertised<'a>(refs: &'a str, name: &str) -> awr_core::Result<&'a str> {
    let mut rows = refs
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(_, r)| *r == name);
    let (sha, _) = rows.next().ok_or_else(|| {
        Error::InvalidInput(
            "Publish the current development branch to origin and check the integration branch name.".into(),
        )
    })?;
    if rows.next().is_some()
        || !matches!(sha.len(), 40 | 64)
        || !sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    Ok(sha)
}

fn published(root: &Path, args: &SubmitGitArgs) -> awr_core::Result<Published> {
    if !valid_execution_path(&args.file)
        || !valid_execution_path(&args.target)
        || !args
            .target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/+@".contains(&b))
        || !read_git(root, &["rev-parse", "--show-prefix"])?
            .trim()
            .is_empty()
        || !read_git(root, &["status", "--porcelain", "--untracked-files=normal"])?.is_empty()
    {
        return Err(Error::InvalidInput(
            "Use a clean Git project root, a branch name and a project-relative output file."
                .into(),
        ));
    }
    let target = format!("refs/heads/{}", args.target);
    let branch = read_git(root, &["symbolic-ref", "HEAD"])?.trim().to_owned();
    if !branch.starts_with("refs/heads/") || target == branch {
        return Err(invalid());
    }
    let head = read_git(root, &["rev-parse", "HEAD"])?.trim().to_owned();
    let refs = read_git(root, &["ls-remote", "--refs", "origin", &branch, &target])?;
    let base = advertised(&refs, &target)?.to_owned();
    if advertised(&refs, &branch)? != head {
        return Err(Error::SourceConflict("Publish a distinct development commit on origin. Its exact branch tip must match HEAD.".into()));
    }
    // A target that already includes this branch needs receipt inspection,
    // whereas a divergent branch needs a new, independently reviewed result.
    // Never pull into a workspace whose scope may exclude the upstream files.
    let common = read_git(root, &["merge-base", "--all", &base, &head])?;
    let mut ancestors = common.lines();
    let Some(ancestor) = ancestors.next().filter(|_| ancestors.next().is_none()) else {
        return Err(Error::SourceConflict(
            "Cannot determine a unique shared revision. Preserve both branches and confirm the integration plan.".into(),
        ));
    };
    if ancestor == head {
        return Err(Error::SourceConflict(
            "The target already includes this branch. Check the delivery receipt and review status before submitting again.".into(),
        ));
    }
    if ancestor != base {
        return Err(Error::SourceConflict(
            "The branches diverged. Preserve both commits and confirm the delivered target. If separate review is required or paths conflict, coordinate the update first. Otherwise, after settlement and fresh admission, replay only your changes in an authorized clean workspace already at the target, retest and seek fresh review.".into(),
        ));
    }
    let object = format!("{head}:{}", args.file);
    let size = read_git(root, &["cat-file", "-s", &object])?
        .trim()
        .parse::<usize>()
        .map_err(|_| invalid())?;
    if !(1..=65536).contains(&size) {
        return Err(Error::InvalidInput(
            "Use the full delivery protocol for an empty, binary or large primary artifact.".into(),
        ));
    }
    let content = read_git(root, &["cat-file", "blob", &object])?;
    if content.len() != size || content.contains('\0') {
        return Err(invalid());
    }
    Ok(Published {
        branch,
        head,
        target,
        base,
        content,
    })
}

fn measured(
    args: &SubmitGitArgs,
    git: &Published,
    desc: &Value,
    run: &Value,
) -> awr_core::Result<(Value, String)> {
    let connectors = desc["connectors"].as_array().ok_or_else(invalid)?;
    let mut eligible = connectors.iter().filter(|c| {
        c["provider"] == "local_git" && c["current_epoch"] == true && c["enabled"] == true
    });
    let resource = eligible
        .next()
        .and_then(|c| string_at(c, "/resource"))
        .ok_or_else(invalid)?;
    if eligible.next().is_some() || desc["connectors_truncated"] != false {
        return Err(invalid());
    }
    let output = format!("{:x}", Sha256::digest(git.content.as_bytes()));
    let payload = &run["latest_receipt"]["payload"];
    if payload["output_digest"] != output
        || !payload["observed_paths"]
            .as_array()
            .is_some_and(|paths| paths.iter().any(|p| p == &args.file))
    {
        return Err(Error::SourceConflict("The file does not match the reported output and paths. Check your last execution before submitting.".into()));
    }
    let manifest = ArtifactManifest {
        entries: vec![ArtifactEntry {
            artifact_id: "primary".into(),
            sha256: output,
            byte_length: git.content.len().to_string(),
            locator: format!("git-blob:{}", args.file),
        }],
    };
    let mut binding = desc["binding_values"].clone();
    if !binding.is_object()
        || binding["work_id"] != args.work
        || binding["contract_hash"] != run["contract_hash"]
    {
        return Err(invalid());
    }
    let revision = |sha: &str| json!({"resource":resource,"format":if sha.len()==40{"git_sha1"}else{"git_sha256"},"value":sha});
    let manifest_digest = manifest.digest().map_err(|_| invalid())?;
    let identity = json!([
        git.branch,
        git.head,
        git.target,
        git.base,
        manifest_digest,
        run["execution_id"]
    ]);
    binding["candidate_id"] = json!(format!("git-{:x}", Sha256::digest(identity.to_string())));
    binding["candidate_version"] = json!("1");
    binding["manifest_digest"] = json!(manifest_digest);
    binding["source_revision"] = revision(&git.head);
    binding["source_fetch_ref"] = json!(git.branch);
    binding["target"] = json!({"resource":resource,"reference":git.target,"precondition":{"kind":"exact","revision":revision(&git.base)}});
    let binding: CandidateBinding = serde_json::from_value(binding).map_err(|_| invalid())?;
    let digest = binding.digest().map_err(|_| invalid())?;
    Ok((json!({"binding":binding,"manifest":manifest}), digest))
}

fn submit(client: &TeamClient, work: &mut PreparedWork, op: &str, args: Value) -> CliResult<Value> {
    let id = format!("git-{}", Id::new());
    let command = work.build_command(op, &id, args);
    let result = client.command_raw(&command)?;
    let receipt = &result["receipt"];
    if result["ok"] == false
        || receipt["ok"] == false
        || receipt["request_id"] != id
        || receipt["op"] != op
        || receipt["work_id"] != work.work_id
        || receipt["workstream_id"] != work.workstream_id
        || if op == "delivery.candidate.select" {
            receipt["protocol"] != "awr-delivery-sync-v1"
                || receipt["source_snapshot_id"] != command["args"]["source_snapshot_id"]
        } else {
            receipt["contract_hash"] != work.contract_hash
        }
        || extract_revision(&result).is_none()
    {
        return Err(CliFailure::client(
            "SubmissionUnconfirmed",
            "Inspect the original request before continuing.",
            json!({"request_id":id,"operation":op}),
        ));
    }
    work.advance_revision(&result);
    Ok(receipt["data"].clone())
}

fn conflicting_selection() -> Error {
    Error::SourceConflict("A different version is already selected. Review the existing selection before replacing it.".into())
}

fn settled_for_claim(obs: &Value, session_id: &str, claim_id: &str) -> bool {
    let run = &obs["execution"];
    run["state"] == "succeeded"
        && run["effects_settled"] == true
        && run["owned_by_client"] == true
        && run["session_id"] == session_id
        && run["claim_id"] == claim_id
        && run["contract_matches_current"] == true
        && run["epoch_matches_current"] == true
        && run["recovery_blocked"] == false
        && obs["claim"]["lease_live"] == true
}

// A reopen retires one specific selection. A stale snapshot, expired claim or
// handoff alone never authorizes replacement. Once selected, the exact new
// binding can resume without selecting it again.
fn unreviewed_selection(
    obs: &Value,
    description: &Value,
    digest: &str,
) -> awr_core::Result<Option<String>> {
    let candidate = &obs["collaboration"]["candidate"];
    let prior = &description["data"]["stored_selection"];
    if candidate["retired_by_reopen"] != true {
        if candidate["current"] == false
            || (!prior.is_null() && (prior["binding_digest"] != digest || prior["current"] != true))
        {
            return Err(conflicting_selection());
        }
        return Ok(None);
    }
    let selected = string_at(prior, "/binding_digest").ok_or_else(conflicting_selection)?;
    let positive = |v: &Value| {
        v.as_str()
            .is_some_and(|s| s.parse::<i64>().is_ok_and(|n| n > 0 && n.to_string() == s))
    };
    let run = &obs["execution"];
    if candidate["current"] != false
        || prior["current"] != false
        || candidate["digest"] != selected
        || selected == digest
        || selected.len() != 64
        || !selected
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || !positive(&prior["selection_version"])
        || candidate["selection_version"] != prior["selection_version"]
        || !positive(&description["project_revision"])
        || description["data"]["project_revision"] != description["project_revision"]
        || string_at(obs, "/work_id").is_none()
        || description["data"]["work_id"] != obs["work_id"]
        || run["work_id"] != obs["work_id"]
        || string_at(run, "/execution_id").is_none()
        || run["lease_live"] != true
        || !positive(&run["fence"])
        || run["fence"] != obs["runtime"]["last_fence"]
    {
        return Err(conflicting_selection());
    }
    Ok(Some(selected))
}

// A returned submission can be superseded by a different settled run and
// commit. Never infer permission to overwrite an unrelated or accepted one.
fn replacement_digest(
    review: &Value,
    inspected: &Value,
    prior: &Value,
    run: &Value,
    head: &str,
    digest: &str,
) -> awr_core::Result<Option<String>> {
    let selected = string_at(prior, "/binding_digest").ok_or_else(invalid)?;
    let returned = string_at(review, "/candidate_digest").ok_or_else(invalid)?;
    let old = &inspected["submission"];
    // Selection can commit before evidence or review. On retry the last round
    // still names the returned candidate, but only the exact new binding may resume.
    let replacing = selected == returned;
    if !replacing && selected != digest {
        return Err(conflicting_selection());
    }
    if review["state"] != "rejected"
        || review["current_candidate"] != replacing
        || returned == digest
        || prior["current"] != true
        || inspected["state"] != "rejected"
        || string_at(inspected, "/round_id").is_none()
        || inspected["round_id"] != review["id"]
        || inspected["contract_hash"] != run["contract_hash"]
        || string_at(inspected, "/execution_id").is_none()
        || string_at(run, "/execution_id").is_none()
        || inspected["execution_id"] == run["execution_id"]
        || old["candidate_current"] != replacing
        || old["candidate_digest"] != returned
        || string_at(old, "/source_revision/value").is_none()
        || old["source_revision"]["value"] == head
    {
        return Err(Error::SourceConflict("Check the returned review and report a new execution with a new published commit before resubmitting.".into()));
    }
    Ok(replacing.then_some(returned))
}

pub fn run_submit_git(project: &Path, args: &SubmitGitArgs, json_output: bool) -> CliResult<()> {
    let root = canonical_root(project);
    let (client, _) = resolve_team_client(&root, None)?;
    let query =
        |op: &str| client.query_raw(&json!({"protocol_version":1,"op":op,"work_id":args.work}));
    let snapshot = query("work.snapshot")?;
    crate::team::output::validate("work.snapshot", &snapshot)?;
    let data = &snapshot["data"];
    let obs = &data["observation"];
    let run = &obs["execution"];
    let sid = string_at(obs, "/session/id").ok_or_else(invalid)?;
    let claim_id = string_at(obs, "/claim/id").ok_or_else(invalid)?;
    if run["state"] == "prepared" || run["state"] == "running" {
        return Err(Error::RuleViolation("Your latest execution is still open. Inspect it and finish the authorized work and its report before submitting a branch.".into()).into());
    }
    let review = &obs["collaboration"]["review"];
    if !review.is_null()
        && (review["state"] != "rejected"
            || obs["collaboration"]["candidate"]["retired_by_reopen"] == true)
    {
        return Err(Error::RuleViolation(
            "A review is already recorded. Inspect that review before submitting another version."
                .into(),
        )
        .into());
    }
    if data["context_complete"] != true
        || data["responsibility"]["current_executor_matches_client"] != true
        || !settled_for_claim(obs, &sid, &claim_id)
        || obs["collaboration"]["delivery_required"] != true
    {
        return Err(invalid().into());
    }
    let desc = query("delivery.submission.describe")?;
    let current = client.query_raw(
        &json!({"protocol_version":1,"op":"work.prepare","work_id":args.work,"session_id":sid}),
    )?;
    let mut work = PreparedWork::from_prepare_response(&current, &args.work, None)?;
    let inspected = client.query_raw(&json!({
        "protocol_version":1,"op":"claim.inspect","work_id":args.work,"session_id":sid,"claim_id":claim_id
    }))?;
    let claim = &inspected["data"];
    for read in [&snapshot, &desc, &inspected] {
        if [
            "workstream_id",
            "project_revision",
            "coordinator_epoch",
            "authority_version",
            "source_snapshot_id",
        ]
        .iter()
        .any(|k| read[*k] != current[*k])
        {
            return Err(invalid().into());
        }
    }
    if claim["owned_by_client"] != true
        || claim["session_id"] != sid
        || claim["claim_id"] != claim_id
        || claim["current_fence"] != true
        || claim["fence"] != run["fence"]
        || claim["lease_live"] != true
        || claim["state"] != "active"
        || desc["data"]["contract"] != "awr-delivery-submission-v1"
        || work.contract_hash != run["contract_hash"]
    {
        return Err(invalid().into());
    }
    let git = published(&root, args)?;
    let (candidate, digest) = measured(args, &git, &desc["data"], run)?;
    let prior = &desc["data"]["stored_selection"];
    let replacement = if !review.is_null() {
        let round = string_at(review, "/id").ok_or_else(invalid)?;
        let response = client.query_raw(&json!({"protocol_version":1, "op":"review.inspect",
            "work_id":args.work,"workstream_id":work.workstream_id,"review_round_id":round}))?;
        let inspected = &response["data"]["review"];
        if response["project_revision"] != current["project_revision"]
            || inspected["work_id"] != args.work
        {
            return Err(invalid().into());
        }
        replacement_digest(review, inspected, prior, run, &git.head, &digest)?
    } else {
        unreviewed_selection(obs, &desc, &digest)?
    };
    if args.dry_run {
        print_value(
            &json!({"dry_run":true,"work":args.work,"candidate_digest":digest,"candidate":candidate}),
            json_output,
        );
        return Ok(());
    }
    if prior.is_null() || replacement.is_some() {
        let selected = submit(
            &client,
            &mut work,
            "delivery.candidate.select",
            json!({
                "source_snapshot_id":current["source_snapshot_id"],"session_id":sid,
                "claim_id":claim_id,"fence":claim["fence"],"lease_version":claim["lease_version"],
                "expected_selected_digest":replacement,"candidate":candidate
            }),
        )?;
        if selected["candidate_digest"] != digest {
            return Err(invalid().into());
        }
    }
    let session_version = |w: &PreparedWork| -> CliResult<String> {
        let session = inspect_session(&client, &sid, &args.work, Some(&w.workstream_id))?;
        if session["project_revision"] != w.project_revision {
            return Err(invalid().into());
        }
        Ok(
            string_at(active_session(w, &session, &sid)?, "/session_version")
                .ok_or_else(invalid)?,
        )
    };
    let ver = session_version(&work)?;
    let evidence = submit(
        &client,
        &mut work,
        "delivery.evidence.submit",
        json!({
            "session_id":sid,"expected_session_version":ver,"execution_id":run["execution_id"],
            "artifact_text":git.content,"dirty_tree":false,"input_digest":run["input_digest"],
            "delivery_payload":{"delivery_candidate_digest":digest,"output_digest":run["latest_receipt"]["payload"]["output_digest"]}
        }),
    )?;
    let evidence_id = string_at(&evidence, "/evidence_id").ok_or_else(invalid)?;
    let ver = session_version(&work)?;
    let review = submit(
        &client,
        &mut work,
        "delivery.submit_and_request_review",
        json!({
            "session_id":sid,"expected_session_version":ver,"evidence_id":evidence_id
        }),
    )?;
    let round = string_at(&review, "/round_id").ok_or_else(invalid)?;
    print_value(
        &json!({"ok":true,"work":args.work,"source_revision":git.head,"candidate_digest":digest,
         "evidence_id":evidence_id,"review_round_id":round,"next_action":"Await independent verification and review. No merge or release was performed."}),
        json_output,
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_selection_retired_by_reopen_can_be_replaced() {
        let old = "a".repeat(64);
        let new = "b".repeat(64);
        let obs = json!({
            "work_id":"report","runtime":{"last_fence":"5"},
            "claim":{"lease_live":true},
            "execution":{"execution_id":"second","work_id":"report","state":"succeeded",
                "effects_settled":true,"owned_by_client":true,"session_id":"session",
                "claim_id":"current","fence":"5","lease_live":true,"contract_matches_current":true,
                "epoch_matches_current":true,"recovery_blocked":false},
            "collaboration":{"candidate":{"retired_by_reopen":true,"current":false,
                "selection_version":"3","digest":old}}
        });
        let desc = json!({"project_revision":"21","data":{"project_revision":"21","work_id":"report",
            "stored_selection":{"current":false,"selection_version":"3","binding_digest":old}}});
        let check = |o: &Value, d: &Value| {
            if !settled_for_claim(o, "session", "current") {
                return Err(invalid());
            }
            unreviewed_selection(o, d, &new)
        };
        assert_eq!(check(&obs, &desc).unwrap().as_deref(), Some(old.as_str()));
        assert!(unreviewed_selection(&obs, &desc, &old).is_err());
        for version in [Value::Null, json!("0"), json!("03"), json!(3)] {
            let (mut altered, mut description) = (obs.clone(), desc.clone());
            altered["collaboration"]["candidate"]["selection_version"] = version.clone();
            description["data"]["stored_selection"]["selection_version"] = version;
            assert!(check(&altered, &description).is_err());
        }
        for (path, changed) in [
            ("/claim/lease_live", json!(false)),
            ("/execution/state", json!("failed")),
            ("/execution/effects_settled", json!(false)),
            ("/execution/claim_id", json!("retired")),
            ("/execution/execution_id", Value::Null),
            ("/execution/lease_live", json!(false)),
            ("/execution/fence", json!("2")),
            ("/collaboration/candidate/retired_by_reopen", Value::Null),
            ("/collaboration/candidate/retired_by_reopen", json!(false)),
            ("/collaboration/candidate/selection_version", json!("2")),
            ("/collaboration/candidate/digest", json!("c".repeat(64))),
            ("/collaboration/candidate/current", json!(true)),
        ] {
            let mut altered = obs.clone();
            *altered.pointer_mut(path).unwrap() = changed;
            assert!(check(&altered, &desc).is_err(), "{path}");
        }
        for (path, changed) in [
            ("/data/project_revision", json!("22")),
            ("/data/work_id", json!("other")),
            ("/data/stored_selection", Value::Null),
            ("/data/stored_selection/selection_version", json!("4")),
            (
                "/data/stored_selection/binding_digest",
                json!("c".repeat(64)),
            ),
            ("/data/stored_selection/current", Value::Null),
            ("/data/stored_selection/current", json!(true)),
        ] {
            let mut altered = desc.clone();
            *altered.pointer_mut(path).unwrap() = changed;
            assert!(check(&obs, &altered).is_err(), "{path}");
        }
    }

    #[test]
    fn initial_submission_and_exact_selection_retry_do_not_replace_anything() {
        let digest = "a".repeat(64);
        let empty = json!({"data":{"stored_selection":null}});
        assert_eq!(
            unreviewed_selection(&json!({}), &empty, &digest).unwrap(),
            None
        );
        let obs = json!({"collaboration":{"candidate":{"digest":digest,"current":true}}});
        let desc = json!({"data":{"stored_selection":{"binding_digest":digest,"current":true}}});
        assert_eq!(unreviewed_selection(&obs, &desc, &digest).unwrap(), None);
        assert!(unreviewed_selection(&obs, &desc, &"c".repeat(64)).is_err());
    }

    #[test]
    fn only_a_new_commit_and_run_can_replace_the_exact_returned_candidate() {
        check_returned_review("old", Some("old"));
    }

    #[test]
    fn resuming_requires_the_exact_replacement_and_consistent_returned_review() {
        check_returned_review("new", None);
    }

    fn check_returned_review(selected: &str, expected: Option<&str>) {
        let current = selected == "old";
        let review = json!({"state":"rejected","current_candidate":current,"id":"r","candidate_digest":"old"});
        let inspected = json!({"round_id":"r","contract_hash":"c","state":"rejected","execution_id":"e1",
            "submission":{"candidate_current":current,"candidate_digest":"old","source_revision":{"value":"abc"}}});
        let prior = json!({"binding_digest":selected,"current":true});
        let run = json!({"contract_hash":"c","execution_id":"e2"});
        let check =
            |r: &Value, i: &Value, p: &Value, h: &str| replacement_digest(r, i, p, &run, h, "new");
        let replacement = check(&review, &inspected, &prior, "def").unwrap();
        assert_eq!(replacement.as_deref(), expected);
        assert!(check(&review, &inspected, &prior, "abc").is_err());
        for (path, value) in [
            ("/state", json!("approved")),
            ("/state", json!("open")),
            ("/execution_id", json!("e2")),
            ("/contract_hash", json!("other")),
            ("/round_id", json!("other")),
            ("/submission/candidate_current", json!(!current)),
            ("/submission/candidate_digest", json!("other")),
        ] {
            let mut changed = inspected.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert!(check(&review, &changed, &prior, "def").is_err());
        }
        for changed in [
            json!({"current":false,"binding_digest":selected}),
            json!({"current":true,"binding_digest":"other"}),
            Value::Null,
        ] {
            assert!(check(&review, &inspected, &changed, "def").is_err());
        }
        let mut changed = review.clone();
        changed["current_candidate"] = json!(!current);
        assert!(check(&changed, &inspected, &prior, "def").is_err());
    }

    #[test]
    fn remote_tip_must_be_unique_and_exact() {
        let sha = "1".repeat(40);
        let refs = format!("{sha}\trefs/heads/more/main\n{sha}\trefs/heads/main\n");
        assert_eq!(advertised(&refs, "refs/heads/main").unwrap(), sha);
        assert!(advertised(&refs, "main").is_err());
        assert!(advertised(&refs.repeat(2), "refs/heads/main").is_err());
        assert!(advertised("bad\trefs/heads/main", "refs/heads/main").is_err());
    }

    #[test]
    fn git_candidate_binds_the_declared_output_and_both_revisions() {
        let args = SubmitGitArgs {
            work: "w".into(),
            target: "main".into(),
            file: "report.md".into(),
            dry_run: true,
        };
        let mut git = Published {
            branch: "refs/heads/feature".into(),
            head: "1".repeat(40),
            base: "2".repeat(40),
            target: "refs/heads/main".into(),
            content: "the report\n".into(),
        };
        let channel =
            json!({"provider":"local_git","current_epoch":true,"enabled":true,"resource":"repo"});
        let mut desc = json!({"binding_values":{"work_id":"w","workstream_id":"main","scope_id":"main","project_id":"p","tenant_id":"t","contract_hash":"a".repeat(64),"required_checks":["local_git.manifest"]},"connectors":[channel],"connectors_truncated":false});
        let mut run = json!({"execution_id":"execution","contract_hash":"a".repeat(64),"latest_receipt":{"payload":{"output_digest":format!("{:x}",Sha256::digest(&git.content)),"observed_paths":["report.md"]}}});
        let (candidate, digest) = measured(&args, &git, &desc, &run).unwrap();
        assert_eq!(
            candidate["manifest"]["entries"][0]["locator"],
            "git-blob:report.md"
        );
        assert!(!candidate.to_string().contains("the report"));
        assert_eq!(measured(&args, &git, &desc, &run).unwrap().1, digest);
        git.base = "3".repeat(40);
        let changed = measured(&args, &git, &desc, &run).unwrap().1;
        assert_ne!(digest, changed);
        git.head = "4".repeat(40);
        assert_ne!(changed, measured(&args, &git, &desc, &run).unwrap().1);
        git.content.push('x');
        assert!(measured(&args, &git, &desc, &run).is_err());
        git.content.pop();
        desc["connectors"] = json!([channel, channel]);
        assert!(measured(&args, &git, &desc, &run).is_err());
        desc["connectors"] = json!([channel]);
        run["latest_receipt"]["payload"]["observed_paths"] = json!(["other.md"]);
        assert!(measured(&args, &git, &desc, &run).is_err());
    }
}
