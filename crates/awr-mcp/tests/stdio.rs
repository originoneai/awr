use awr_core::*;
use awr_source::{Manifest, index_project};
use awr_store::Store;
use rmcp::{
    RoleClient, ServiceExt, model::*, service::RunningService, transport::TokioChildProcess,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::PathBuf, time::Duration};
use tokio::{process::Command, time::timeout};

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CRITERION: &str = "Deliver the reviewed analysis";
const WORK: &str = "work_items:\n- id: W\n  title: Prepare customer analysis\n  status: ready\n  owner: business-coordinator\n  next_action: Draft the analysis\n  depends_on: [D]\n  acceptance: [Deliver the reviewed analysis]\n  verification:\n    evidence_level: none\n  evidence: []\n- id: D\n  title: Required input\n  status: completed\n- id: NEXT\n  title: Prepare follow-up\n  status: ready\n  next_action: Review next steps\n  acceptance: [Follow-up is available]\n";
const MANIFEST: &str = "[project]\nname='MCP fixture'\nexternal_key='mcp-fixture'\n[[sources]]\ndomain='ledger'\nrole='primary'\npath='work.yaml'\nadapter='yaml-ledger-v1'\n[[sources]]\ndomain='rules'\nrole='primary'\npath='rules.md'\nadapter='markdown-rules-v1'\n[[sources]]\ndomain='goal'\nrole='primary'\npath='goal.md'\nadapter='markdown-heading-v1'\n[sources.options]\nstatus='active'\n[[sources]]\ndomain='decisions'\nrole='supporting'\npath='decisions'\nadapter='markdown-directory-v1'\n";

fn usage_record_input(f: &Fixture, key: &str) -> Value {
    let project = f.store().1;
    json!({"expected_revision":project.project_revision,"request_key":key,
        "record":{"kind":"receipt","data":{"receipt_id":"observed-call","project_id":project.id,
            "provider_namespace":"fixture-account","provider":"fixture-provider","call_id":"provider-call",
            "model":"fixture-model","session_id":"fixture-session","occurred_at_ms":10,"channel":"model",
            "attribution":{"work_id":"W","execution_id":"E","workstream_id":null},
            "tokens":{"input":100,"output":20,"cached_input":10},
            "cost":{"actual":{"currency":"USD","micros":100}}}}})
}

#[tokio::test]
async fn usage_mcp_reuses_the_runtime_codec_with_discovery_and_read_only_queries() {
    let f = Fixture::new();
    let client = f.client().await;
    assert_eq!(client.list_all_tools().await.unwrap().len(), 8);
    let manifest = success(call(&client, "awr_evidence", json!({})).await);
    assert!(
        manifest["children"]
            .as_array()
            .unwrap()
            .iter()
            .any(|child| child["name"] == "awr_usage_record")
    );
    let arguments = usage_record_input(&f, "observed-intake");
    let recorded = success(
        call(
            &client,
            "awr_evidence",
            json!({"child_tool":"awr_usage_record","arguments":arguments}),
        )
        .await,
    );
    assert_eq!(recorded["receipt"]["replayed"], false);
    let replay = success(call(&client, "awr_usage_record", arguments).await);
    assert_eq!(replay["receipt"]["replayed"], true);
    let revision = f.rev();
    let query = json!({"kind":"summary"});
    let through_mcp = success(call(&client, "awr_usage_query", query.clone()).await);
    let (store, project) = f.store();
    let binding = awr_runtime::AttestedUsageProject {
        project_id: project.id.to_string(),
        project: project.id,
        attested: true,
    };
    assert_eq!(through_mcp, binding.query(&store, query).unwrap());
    assert_eq!(through_mcp["data"]["costs"]["actual_micros"]["USD"], 100);
    assert!(through_mcp["data"]["time"].is_null());
    assert!(through_mcp["data"]["coverage"]["expected_calls"].is_null());
    assert_eq!(f.rev(), revision);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn usage_mcp_recovers_missing_responses_for_new_and_replayed_ledger_records() {
    for preexisting in [false, true] {
        let f = Fixture::new();
        let (mut store, project) = f.store();
        let binding = awr_runtime::AttestedUsageProject {
            project_id: project.id.to_string(),
            project: project.id,
            attested: true,
        };
        let mut input = usage_record_input(&f, "recoverable-intake");
        if preexisting {
            binding.record(&mut store, input.clone()).unwrap();
        }
        let revision = store.project(project.id).unwrap().project_revision;
        let operation = store
            .begin_mcp_operation(
                project.id,
                revision,
                "stdio",
                "missing-usage-response",
                "awr_usage_record",
                &"a".repeat(64),
            )
            .unwrap();
        input["expected_revision"] = json!(operation.started_revision);
        awr_store::with_mcp_operation(project.id, operation.id, || {
            binding.record(&mut store, input)
        })
        .unwrap();
        drop(store);
        let client = f.client().await;
        let unknown = success(
            call(
                &client,
                "awr_operation_get",
                json!({"request_id":"missing-usage-response"}),
            )
            .await,
        );
        assert_eq!(unknown["outcome"], "unknown");
        let recovered = success(
            call(
                &client,
                "awr_operation_recover",
                json!({
            "request_id":"missing-usage-response","expected_revision":f.rev()}),
            )
            .await,
        );
        assert_eq!(recovered["recovered"], true);
        assert_eq!(recovered["write_outcome"], "committed");
        let summary = success(call(&client, "awr_usage_query", json!({"kind":"summary"})).await);
        assert_eq!(summary["data"]["costs"]["unique_calls"], 1);
        assert_eq!(summary["data"]["costs"]["actual_micros"]["USD"], 100);
        client.cancel().await.unwrap();
    }
}

fn mcp_check_fixture() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.root.join("oracle.txt"),
        "Inspect the installed Git version\n",
    )
    .unwrap();
    fs::write(f.root.join("work.yaml"), serde_json::to_vec_pretty(&json!({
        "work_items":[{"id":"W","title":"Check the local toolchain","status":"in_progress","next_action":"Inspect the toolchain",
            "acceptance":[CRITERION],"definition":{"version":1,"purpose":"implementation","tier":"required",
            "examples":[{"id":"toolchain","criterion":CRITERION,"kind":"positive",
                "given":"an installed toolchain","when":"the version is requested","then":"it is available",
                "check":{"run":["git","--version"],"files":["oracle.txt"]}}]}}]
    })).unwrap()).unwrap();
    f.reindex();
    f
}

#[tokio::test]
async fn mcp_check_is_a_second_level_write_and_flat_calls_remain_available() {
    let f = mcp_check_fixture();
    let session = f.session("W", true, None).session.id;
    let client = f.client().await;
    let catalog = client.list_all_tools().await.unwrap();
    assert_eq!(catalog.len(), 8, "a check must not add a first-level tool");
    assert!(catalog.iter().all(|t| t.name != "awr_work_check"));
    assert!(awr_mcp::TOOL_NAMES.contains(&"awr_work_check"));
    let manifest = success(call(&client, "awr_work", json!({})).await);
    let check = manifest["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "awr_work_check")
        .expect("work manifest must expose checks");
    assert_eq!(check["read_only"], false);
    assert!(check["description"].as_str().unwrap().len() <= 200);
    let properties = &check["input_schema"]["properties"];
    assert!(properties["request_id"].is_object());
    assert!(properties.get("status").is_none());
    let transition = awr_mcp::tools()
        .into_iter()
        .find(|t| t.name == "awr_work_transition")
        .unwrap();
    assert!(
        transition.input_schema["properties"]["completion"]["properties"]["check_waiver"]
            .is_object()
    );
    for domain in [false, true] {
        let arguments = json!({"work":"W","session":session,"phase":"baseline","expected_revision":f.rev(),
            "examples":["toolchain"],"timeout_seconds":10,"request_id":format!("check-{domain}")});
        let result = if domain {
            call(
                &client,
                "awr_work",
                json!({"child_tool":"awr_work_check","arguments":arguments}),
            )
            .await
        } else {
            call(&client, "awr_work_check", arguments).await
        };
        let checked = success(result);
        assert_eq!(checked["results"][0]["outcome"], "passed");
        assert_eq!(
            checked["met"], false,
            "a passing baseline is recorded, not relabeled"
        );
        assert_eq!(checked["operation"]["status"], "finished");
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_check_rejects_status_bad_selection_stale_revision_and_require_met() {
    let f = mcp_check_fixture();
    let session = f.session("W", true, None).session.id;
    let client = f.client().await;
    for extra in [
        json!({"status":true}),
        json!({"examples":["missing"]}),
        json!({"timeout_seconds":0}),
    ] {
        let before = f.logical_state();
        let mut args =
            json!({"work":"W","session":session,"phase":"baseline","expected_revision":f.rev()});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        error(call(&client, "awr_work_check", args).await, "InvalidInput");
        assert_eq!(f.logical_state(), before);
    }
    let before = f.logical_state();
    error(
        call(
            &client,
            "awr_work_check",
            json!({"work":"W","session":session,"phase":"baseline",
        "expected_revision":f.rev()-1}),
        )
        .await,
        "RevisionConflict",
    );
    assert_eq!(f.logical_state(), before);
    let failed = call(
        &client,
        "awr_work_check",
        json!({"work":"W","session":session,"phase":"baseline",
        "expected_revision":f.rev(),"require_met":true}),
    )
    .await;
    assert_eq!(failed.is_error, Some(true));
    let checked = body(&failed);
    assert_eq!(checked["error"]["code"], "RuleViolation");
    assert_eq!(checked["results"][0]["outcome"], "passed");
    assert_eq!(checked["met"], false);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_check_obligations_and_work_summary_are_readonly() {
    let f = mcp_check_fixture();
    fs::write(
        f.root.join(".awr/gates.toml"),
        "version=1\n[checks]\nmode='enforce'\nscope='all'\n",
    )
    .unwrap();
    let client = f.client().await;
    let before = f.logical_state();
    let work = success(
        call(
            &client,
            "awr_work_get",
            json!({"work":"W","source_sha":SHA}),
        )
        .await,
    );
    assert!(
        work["checks"]["unmet"]
            .as_array()
            .is_some_and(|v| !v.is_empty()),
        "{work}"
    );
    let prepared = success(
        call(
            &client,
            "awr_work_prepare",
            json!({"work":"W","source_sha":SHA}),
        )
        .await,
    );
    assert_eq!(prepared["check_obligations"], work["checks"]["obligations"]);
    assert_eq!(f.logical_state(), before);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_check_recovers_a_bound_check_receipt_without_rerunning() {
    let f = mcp_check_fixture();
    let session = f.session("W", true, None).session.id;
    let (mut store, project) = f.store();
    let operation = store
        .begin_mcp_operation(
            project.id,
            project.project_revision,
            "stdio",
            "lost-check",
            "awr_work_check",
            &"a".repeat(64),
        )
        .unwrap();
    awr_store::with_mcp_operation(project.id, operation.id, || {
        awr_runtime::run_check(
            &mut store,
            &f.root,
            &awr_runtime::RunCheckRequest {
                work: "W".into(),
                session,
                phase: CheckPhase::Baseline,
                examples: vec![],
                timeout_seconds: None,
                expected_revision: operation.started_revision,
            },
        )
    })
    .unwrap();
    drop(store);
    let client = f.client().await;
    let recovered = success(
        call(
            &client,
            "awr_operation_recover",
            json!({"request_id":"lost-check","expected_revision":f.rev()}),
        )
        .await,
    );
    assert_eq!(recovered["write_outcome"], "committed");
    assert_eq!(recovered["recovered"], true);
    let (store, project) = f.store();
    assert_eq!(store.check_events(project.id, "W", None).unwrap().len(), 1);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_check_wait_requires_a_reply_before_execution() {
    let f = mcp_check_fixture();
    let client = f.client().await;
    let started = success(call(&client, "awr_session_start", json!({"work":"W","conversation":"check-wait",
        "agent":"checker","provider":"fixture","model":"test","claim":true,"expected_revision":f.rev()})).await);
    let session = started["session"]["id"].clone();
    let wait = success(call(&client, "awr_session_wait", json!({"session":session,
        "expected_revision":f.rev(),"question":"Proceed with the local check?","context_hash":"a".repeat(64),
        "digest":"Waiting before running checks","next_action":"Record the reply"})).await);
    let before = f.logical_state();
    error(
        call(
            &client,
            "awr_work_check",
            json!({"work":"W","session":session,
        "phase":"baseline","expected_revision":f.rev()}),
        )
        .await,
        "InvalidTransition",
    );
    assert_eq!(f.logical_state(), before);
    success(
        call(
            &client,
            "awr_session_reply",
            json!({"wait":wait["wait"]["id"],
        "expected_revision":f.rev(),"reply":"Proceed with the local check"}),
        )
        .await,
    );
    let checked = success(
        call(
            &client,
            "awr_work_check",
            json!({"work":"W","session":session,
        "phase":"baseline","expected_revision":f.rev()}),
        )
        .await,
    );
    assert_eq!(checked["results"][0]["outcome"], "passed");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_check_completion_requires_checks_or_a_policy_scoped_small_work_waiver() {
    let f = mcp_check_fixture();
    let path = f.root.join("work.yaml");
    let mut work: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    work["work_items"][0]["definition"]["size"] = json!("small");
    fs::write(path, serde_json::to_vec(&work).unwrap()).unwrap();
    f.reindex();
    fs::write(
        f.root.join(".awr/gates.toml"),
        "version=1\n[checks]\nmode='enforce'\nscope='all'\nsmall_work='reason'\n",
    )
    .unwrap();
    let session = f.session("W", true, None).session.id;
    let client = f.client().await;
    success(
        call(
            &client,
            "awr_evidence_record",
            record_report(&f, "W", CRITERION, "waiver-report"),
        )
        .await,
    );
    let mut args = json!({"work":"W","session":session,"action":"complete","reason":"Reviewed the small change",
        "expected_revision":f.rev(),"completion":{"version":1,"source_sha":SHA,
            "acceptance":[{"criterion":CRITERION,"evidence":["waiver-report"]}]}});
    error(
        call(&client, "awr_work_transition", args.clone()).await,
        "EvidenceMissing",
    );
    args["completion"]["check_waiver"] = json!("Reviewed this bounded toolchain metadata change.");
    let completed = success(call(&client, "awr_work_transition", args).await);
    assert_eq!(completed["event"]["event_type"], "work.completed");
    assert_eq!(
        completed["event"]["payload"]["work_action"]["completion"]["check_waiver"],
        "Reviewed this bounded toolchain metadata change."
    );
    client.cancel().await.unwrap();
}

fn quickstart_installation(page: &str) -> bool {
    let page = page.replace("\r\n", "\n");
    let Some(step) = page.split("### 3. ").nth(1) else {
        return false;
    };
    let step = step.split("\n### ").next().unwrap().replace("\\\n", " ");
    if step.lines().any(|line| line.trim_start().starts_with('>')) {
        return false;
    }
    let mut previewed = false;
    for command in step
        .lines()
        .filter_map(|line| line.split_once("client install --client codex"))
        .map(|(_, arguments)| arguments)
        .filter(|arguments| {
            arguments
                .chars()
                .next()
                .is_none_or(|value| value.is_whitespace() || value == ')')
        })
    {
        let arguments: Vec<_> = command.split_whitespace().collect();
        if arguments.contains(&"--accept") {
            let fingerprint = arguments
                .windows(2)
                .find(|pair| pair[0] == "--expected-preview")
                .map(|pair| pair[1]);
            return previewed && fingerprint.is_some_and(documented_preview_argument);
        }
        previewed = true;
    }
    false
}

fn documented_preview_argument(argument: &str) -> bool {
    let argument = argument
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(argument);
    if argument == "PREVIEW_SHA256" {
        return true;
    }
    let Some(name) = argument.strip_prefix('$') else {
        return false;
    };
    let name = name
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
        .unwrap_or(name);
    !name.is_empty()
        && name.chars().enumerate().all(|(index, value)| {
            value == '_' || value.is_ascii_alphabetic() || (index > 0 && value.is_ascii_digit())
        })
}

fn fallback_agreement(page: &str) -> String {
    let page = page.replace("\r\n", "\n");
    page.split("### Hosts without lifecycle hooks\n")
        .nth(1)
        .unwrap_or("")
        .split("\n### ")
        .next()
        .unwrap_or("")
        .lines()
        .filter_map(|line| line.strip_prefix("> "))
        .collect::<Vec<_>>()
        .join(" ")
}

fn agreement_matches(instructions: &str, fallback: &str) -> bool {
    !WORKING_AGREEMENT.is_empty()
        && instructions.contains(WORKING_AGREEMENT)
        && fallback == WORKING_AGREEMENT
}

fn agreement_is_bounded(agreement: &str) -> bool {
    !agreement.is_empty() && agreement.len() <= 600 && agreement.split_whitespace().count() <= 60
}

#[test]
fn quickstarts_use_previewed_installation_in_step_three() {
    for (name, page) in [
        ("README.md", include_str!("../../../README.md")),
        ("README.zh-CN.md", include_str!("../../../README.zh-CN.md")),
        (
            "quickstart.md",
            include_str!("../../../docs/series/quickstart.md"),
        ),
    ] {
        assert!(
            quickstart_installation(page),
            "{name}: preview and accept the adapter in step three"
        );
    }
}

#[test]
fn quickstart_check_rejects_pasted_agreements_and_unreviewed_installation() {
    let preview = "awr client install --client codex\n";
    let accept = "awr client install --client codex --accept --expected-preview PREVIEW_SHA256\n";
    let valid = format!("### 3. Install the adapter\n{preview}{accept}");
    assert!(quickstart_installation(&valid));
    assert!(!quickstart_installation(&format!(
        "{valid}> Paste this agreement to your agent.\n"
    )));
    assert!(!quickstart_installation(&format!(
        "### 3. Install the adapter\n{preview}"
    )));
    assert!(!quickstart_installation(&format!(
        "### 3. Install the adapter\n{accept}"
    )));
}

#[test]
fn quickstart_check_accepts_captured_fingerprints_and_line_continuations() {
    let page = "### 3. Install the adapter\n\
PREVIEW=$(awr --json client install --client codex)\n\
FINGERPRINT=$(printf '%s' \"$PREVIEW\" | jq -er '.preview_fingerprint')\n\
awr client install --client codex --accept \\\n+  --expected-preview \"$FINGERPRINT\"\n";
    assert!(quickstart_installation(page));
}

#[test]
fn quickstart_check_requires_preview_before_accept_and_a_fingerprint_value() {
    let preview = "awr client install --client codex\n";
    let accept = "awr client install --client codex --accept --expected-preview PREVIEW_SHA256\n";
    assert!(!quickstart_installation(&format!(
        "### 3. Install the adapter\n{accept}{preview}"
    )));
    let invalid_preview = preview.replace("codex", "codex-extra");
    assert!(!quickstart_installation(&format!(
        "### 3. Install the adapter\n{invalid_preview}{accept}"
    )));
    for accept in [
        "awr client install --client codex --accept\n",
        "awr client install --client codex --accept --expected-preview\n",
        "awr client install --client codex --accept --expected-preview --accept\n",
        "awr client install --client codex --accept --expected-preview NOT_A_FINGERPRINT\n",
        "awr client install --client codex --accept --expected-preview '$FINGERPRINT'\n",
    ] {
        assert!(!quickstart_installation(&format!(
            "### 3. Install the adapter\n{preview}{accept}"
        )));
    }
}

#[tokio::test]
async fn mcp_and_documented_fallback_use_the_core_working_agreement() {
    let f = Fixture::new();
    let client = f.client().await;
    let instructions = client.peer_info().unwrap().instructions.clone().unwrap();
    let fallback = fallback_agreement(include_str!("../../../docs/series/agents.md"));
    assert!(agreement_matches(&instructions, &fallback));
    client.cancel().await.unwrap();
}

#[test]
fn working_agreement_check_rejects_independent_mcp_and_documentation_edits() {
    assert!(agreement_matches(WORKING_AGREEMENT, WORKING_AGREEMENT));
    assert!(!agreement_matches(
        "A separately edited instruction.",
        WORKING_AGREEMENT
    ));
    assert!(!agreement_matches(
        WORKING_AGREEMENT,
        "A separately edited fallback."
    ));
    assert!(!agreement_matches(WORKING_AGREEMENT, ""));
}

#[test]
fn documented_fallback_and_core_working_agreement_stay_within_the_limits() {
    let fallback = fallback_agreement(include_str!("../../../docs/series/agents.md"));
    assert!(agreement_is_bounded(&fallback));
    assert!(agreement_is_bounded(WORKING_AGREEMENT));
}

#[test]
fn fallback_check_rejects_more_than_sixty_words_or_six_hundred_bytes() {
    assert!(agreement_is_bounded(&"word ".repeat(60)));
    assert!(!agreement_is_bounded(&"word ".repeat(61)));
    assert!(agreement_is_bounded(&"a".repeat(600)));
    assert!(!agreement_is_bounded(&"a".repeat(601)));
    assert!(!agreement_is_bounded(""));
}

#[test]
fn documentation_checks_accept_crlf_without_agreement_drift() {
    for page in [
        include_str!("../../../README.md"),
        include_str!("../../../README.zh-CN.md"),
        include_str!("../../../docs/series/quickstart.md"),
    ] {
        let crlf = page.replace("\r\n", "\n").replace('\n', "\r\n");
        assert!(quickstart_installation(&crlf));
    }
    let page = include_str!("../../../docs/series/agents.md")
        .replace("\r\n", "\n")
        .replace('\n', "\r\n");
    assert_eq!(fallback_agreement(&page), WORKING_AGREEMENT);
}

#[tokio::test]
async fn personal_input_diagnostics_stdio_preserve_state_and_defaults() {
    let f = Fixture::new();
    let sid = f.session("W", true, None).session.id;
    let client = f.client().await;
    let revision = f.rev();
    let before = f.logical_state();
    let source = fs::read(f.root.join("work.yaml")).unwrap();
    let cases = [
        (
            "awr_search",
            json!({"kind":"private-fixture-kind","limit":-1}),
            "/limit",
            "parse",
        ),
        (
            "awr_session_claim",
            json!({"session":sid,"expected_revision":revision,"action":"private-fixture-action","claim":"private-fixture-id"}),
            "/claim",
            "parse",
        ),
        (
            "awr_session_checkpoint",
            json!({"session":sid,"expected_revision":revision,"agent":null,"context_hash":"a".repeat(64),"digest":false,"next_action":"Review"}),
            "/digest",
            "type",
        ),
        (
            "awr_session_end",
            json!({"session":sid,"expected_revision":revision}),
            "/outcome",
            "required",
        ),
        (
            "awr_session_end",
            json!({"session":sid,"expected_revision":revision,"outcome":"ended","unexpected-input-name":"private-fixture-content"}),
            "/",
            "unexpected_field",
        ),
        (
            "awr_session_end",
            json!({"session":sid,"expected_revision":revision,"outcome":"private-fixture-outcome"}),
            "/outcome",
            "enum",
        ),
        (
            "awr_search",
            json!({"limit":0,"text":false}),
            "/text",
            "type",
        ),
        (
            "awr_search",
            json!({"kind":"private-fixture-kind","text":false}),
            "/text",
            "type",
        ),
        (
            "awr_event_append",
            json!({"expected_revision":revision,"event_type":"review.observed","summary":"Review","payload":false,"work":false}),
            "/work",
            "type",
        ),
        ("awr_operation_get", json!({}), "/request_id", "required"),
        (
            "awr_operation_recover",
            json!({"request_id":false,"expected_revision":revision}),
            "/request_id",
            "type",
        ),
        (
            "awr_change_status",
            json!({"request_id":"fixture","kind":false}),
            "/kind",
            "type",
        ),
        (
            "awr_change_preview",
            json!({"request_id":"fixture","reason":false,"change":{"kind":"create","title":"Review"}}),
            "/reason",
            "type",
        ),
        (
            "awr_work_get",
            json!({"explain":false,"work":false}),
            "/work",
            "type",
        ),
        (
            "awr_work_get",
            json!({"explain":"private-fixture-value"}),
            "/explain",
            "type",
        ),
        (
            "awr_session_end",
            json!({"session":sid,"expected_revision":revision,"request_id":false}),
            "/request_id",
            "type",
        ),
        (
            "awr_session_end",
            json!({"conversation":false,"expected_revision":revision,"outcome":false}),
            "/conversation",
            "type",
        ),
        (
            "awr_event_append",
            json!({"expected_revision":revision,"event_type":"review.observed","summary":"Review the input","payload":false}),
            "/payload",
            "type",
        ),
    ];
    for (name, args, path, constraint) in cases {
        let rejected = call(&client, name, args).await;
        assert_eq!(rejected.is_error, Some(true));
        let detail = body(&rejected);
        assert_eq!(detail["code"], "InvalidInput");
        assert_eq!(detail["invalid_field"], path, "{detail}");
        assert_eq!(detail["constraint"], constraint);
        assert!(
            !serde_json::to_string(&rejected)
                .unwrap()
                .contains("private-fixture")
        );
        assert!(
            !serde_json::to_string(&rejected)
                .unwrap()
                .contains("unexpected-input-name")
        );
        assert_eq!(f.logical_state(), before);
    }
    for (name, message) in [
        ("awr_work_ready", "ready limit must be 1..100"),
        ("awr_search", "search limit must be 1..100"),
    ] {
        let result = call(&client, name, json!({"limit":0})).await;
        let detail = error(result, "InvalidInput");
        assert_eq!(detail["message"], format!("invalid input: {message}"));
        assert!(detail.get("invalid_field").is_none());
        assert_eq!(f.logical_state(), before);
    }
    let legacy = call(&client, "awr_work_get", json!({"work":"W","branch":null})).await;
    let tolerated = call(
        &client,
        "awr_work_get",
        json!({"work":"W","branch":null,"explain":null}),
    )
    .await;
    assert_eq!(
        serde_json::to_value(&legacy).unwrap(),
        serde_json::to_value(&tolerated).unwrap()
    );
    assert_eq!(f.logical_state(), before);
    let saved = success(call(&client, "awr_session_checkpoint", json!({"session":sid,"expected_revision":revision,"agent":null,"context_hash":"a".repeat(64),"digest":"Review","next_action":"Review"})).await);
    assert_eq!(saved["checkpoint_save"]["actor"]["origin"], "undeclared");
    assert!(saved.get("invalid_field").is_none());
    let ended = success(
        call(
            &client,
            "awr_session_end",
            json!({"session":sid,"expected_revision":f.rev(),"outcome":"ended"}),
        )
        .await,
    );
    assert_eq!(ended["session"]["status"], "ended");
    assert!(ended.get("invalid_field").is_none());
    assert_eq!(source, fs::read(f.root.join("work.yaml")).unwrap());
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn action_view_preserves_exact_context_and_compaction_stdio_matches_runtime() {
    let f = Fixture::new();
    let session = f.session("W", true, None).session.id;
    let client = f.client().await;
    let full = success(
        call(
            &client,
            "awr_work_prepare",
            json!({"work":"W","session":session}),
        )
        .await,
    );
    let action = success(
        call(
            &client,
            "awr_work_prepare",
            json!({"work":"W","session":session,"response_view":"action"}),
        )
        .await,
    );
    assert_eq!(
        full["context"]["work_context"]["rendered_context"],
        action["context"]["work_context"]["rendered_context"]
    );
    assert_eq!(
        full["context"]["work_context"]["context_hash"],
        action["context"]["work_context"]["context_hash"]
    );
    assert_eq!(
        full["management"]["decision"]["required_actions"],
        action["management"]["decision"]["required_actions"]
    );
    assert!(serde_json::to_vec(&action).unwrap().len() < serde_json::to_vec(&full).unwrap().len());
    assert_eq!(action["response_view"]["view"], "action");
    assert_eq!(
        action["response_view"]["full_result"]["tool"],
        "awr_work_prepare"
    );
    let observation = json!({"compaction_id":"stdio-compact","sequence":1,"observed_at":now_millis().unwrap(),"trigger":"automatic","model":"fixture-model","source":"fixture.full_request","measurement_scope":"full_request","measurement_basis":"host_reported","after_tokens":180000,"context_window_tokens":256000});
    success(
        call(
            &client,
            "awr_compaction_observe",
            json!({"session":session,"expected_revision":f.rev(),"observation":observation}),
        )
        .await,
    );
    let mcp = success(
        call(
            &client,
            "awr_compaction_get",
            json!({"session":session,"include_observation":true}),
        )
        .await,
    );
    let (store, _) = f.store();
    let runtime = awr_runtime::inspect_compaction(
        &store,
        &f.root,
        &awr_runtime::InspectCompactionRequest {
            session,
            include_observation: true,
        },
    )
    .unwrap();
    assert_eq!(runtime, mcp);
    let basic = call(&client, "awr_work_prepare", json!({"work":"W","budget":1})).await;
    let guided = call(
        &client,
        "awr_work_prepare",
        json!({"work":"W","budget":1,"response_view":"action"}),
    )
    .await;
    assert_eq!(body(&basic), body(&guided));
    client.cancel().await.unwrap();
}

struct Fixture {
    root: PathBuf,
}

#[tokio::test]
async fn scoped_context_transport_preserves_semantic_identity_and_opaque_dependency_gaps() {
    let root = std::env::temp_dir().join(format!("awr-scoped-context-mcp-{}", Id::new()));
    fs::create_dir_all(root.join(".awr")).unwrap();
    let work = include_str!("../../../tests/fixtures/workstreams/context.yaml");
    fs::write(root.join("work.yaml"), work).unwrap();
    fs::write(
        root.join("rules.md"),
        "# Shared {#shared severity=hard scope=project value=*}\n\nPreserve approved contracts.\n",
    )
    .unwrap();
    fs::write(
        root.join(".awr/project.toml"),
        include_str!("../../../tests/fixtures/workstreams/context.toml"),
    )
    .unwrap();
    let f = Fixture { root };
    let mut store = Store::open(&f.db()).unwrap();
    assert!(
        index_project(
            &mut store,
            &f.root,
            &Manifest::load(&f.root).unwrap(),
            false
        )
        .unwrap()
        .ok
    );
    drop(store);
    let client = f.client().await;
    let before = success(call(&client, "awr_context_compile", json!({"work":"API-1"})).await);
    assert_eq!(before["work_context"]["policy"], "awr.workstream_chunks.v1");
    assert!(
        !serde_json::to_string(&before)
            .unwrap()
            .contains("PRIVATE_CLIENT")
    );
    fs::write(
        f.root.join("work.yaml"),
        work.replace("Implement the client.", "Review the client."),
    )
    .unwrap();
    error(
        call(&client, "awr_context_compile", json!({"work":"API-1"})).await,
        "SourceStale",
    );
    f.reindex();
    let after = success(call(&client, "awr_context_compile", json!({"work":"API-1"})).await);
    for field in ["context_hash", "rendered_context"] {
        assert_eq!(before["work_context"][field], after["work_context"][field]);
    }
    let blocked = call(&client, "awr_context_compile", json!({"work":"CLIENT-1"})).await;
    assert_eq!(blocked.is_error, Some(true));
    let report = body(&blocked);
    assert_eq!(report["completeness"]["dependencies_complete"], false);
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains("Implement the interface.")
    );
    client.cancel().await.unwrap();
}
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("awr-mcp-{}", Id::new()));
        fs::create_dir_all(path.join(".awr")).unwrap();
        let root = path.canonicalize().unwrap();
        fs::create_dir(root.join("decisions")).unwrap();
        fs::write(root.join("work.yaml"), WORK).unwrap();
        fs::write(root.join("rules.md"), "# Authority {#authority severity=hard scope=project value=*}\n\nPreserve exact acceptance and source facts.\n").unwrap();
        fs::write(
            root.join("goal.md"),
            "# Deliver useful analysis\n\nPersist work and deliver reviewed customer results.\n",
        )
        .unwrap();
        fs::write(root.join(".awr/project.toml"), MANIFEST).unwrap();
        let f = Self { root };
        let mut store = Store::open(&f.db()).unwrap();
        assert!(
            index_project(
                &mut store,
                &f.root,
                &Manifest::load(&f.root).unwrap(),
                false
            )
            .unwrap()
            .ok
        );
        f
    }
    fn db(&self) -> PathBuf {
        self.root.join(".awr/state.db")
    }
    fn store(&self) -> (Store, Project) {
        let store = Store::open_existing(&self.db()).unwrap();
        let project = store.project_by_root(&self.root).unwrap();
        (store, project)
    }
    fn rev(&self) -> Revision {
        self.store().1.project_revision
    }
    fn reindex(&self) {
        let (mut store, _) = self.store();
        assert!(
            index_project(
                &mut store,
                &self.root,
                &Manifest::load(&self.root).unwrap(),
                false
            )
            .unwrap()
            .ok
        );
    }
    fn session(&self, key: &str, claim: bool, branch: Option<Id>) -> SessionStarted {
        let (mut store, p) = self.store();
        store
            .start_session(
                p.id,
                p.project_revision,
                SessionDraft {
                    work_item_key: Some(key.into()),
                    agent_id: format!("executor-{}", Id::new()),
                    provider: "fixture".into(),
                    model: "test".into(),
                    branch_id: branch,
                    claim,
                    claim_ttl_ms: Some(600_000),
                },
            )
            .unwrap()
            .0
    }
    fn logical_state(&self) -> BTreeMap<String, Vec<String>> {
        let conn = rusqlite::Connection::open_with_flags(
            self.db(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let tables = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        tables
            .into_iter()
            .map(|table| {
                let mut stmt = conn
                    .prepare(&format!("SELECT * FROM \"{}\"", table.replace('"', "\"\"")))
                    .unwrap();
                let columns = stmt.column_count();
                let mut rows = stmt
                    .query_map([], |r| {
                        (0..columns)
                            .map(|i| r.get_ref(i).map(|v| format!("{v:?}")))
                            .collect::<std::result::Result<Vec<_>, _>>()
                            .map(|v| v.join("|"))
                    })
                    .unwrap()
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap();
                rows.sort();
                (table, rows)
            })
            .collect()
    }
    async fn client(&self) -> RunningService<RoleClient, ()> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_awr-mcp"));
        command.arg("--project").arg(&self.root).kill_on_drop(true);
        timeout(
            Duration::from_secs(20),
            ().serve(TokioChildProcess::new(command).unwrap()),
        )
        .await
        .unwrap()
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

async fn call(client: &RunningService<RoleClient, ()>, name: &str, args: Value) -> CallToolResult {
    timeout(
        Duration::from_secs(30),
        client.call_tool(
            CallToolRequestParams::new(name.to_owned())
                .with_arguments(args.as_object().unwrap().clone()),
        ),
    )
    .await
    .unwrap()
    .unwrap()
}
fn body(result: &CallToolResult) -> Value {
    let value = result
        .structured_content
        .clone()
        .expect("structured result");
    assert_eq!(
        serde_json::from_str::<Value>(&result.content[0].as_text().unwrap().text).unwrap(),
        value
    );
    value
}
fn success(result: CallToolResult) -> Value {
    assert_eq!(result.is_error, Some(false), "{result:?}");
    body(&result)
}

#[tokio::test]
async fn work_get_carries_the_definition_report_only_for_work_that_declares_one() {
    let f = Fixture::new();
    f.reindex();
    let client = f.client().await;
    let plain = success(call(&client, "awr_work_get", json!({"work":"W"})).await);
    assert!(plain["work"].get("definition").is_none(), "{plain}");
    drop(client);
    fs::write(
        f.root.join("work.yaml"),
        WORK.replace(
            "  verification:\n",
            "  definition: {version: 1, purpose: research}\n  verification:\n",
        ),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let shown = success(call(&client, "awr_work_get", json!({"work":"W"})).await);
    let report = &shown["work"]["definition"];
    assert_eq!(report["state"], "gaps", "{report}");
    assert_eq!(report["purpose"], "research");
    let codes: Vec<&str> = report["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["code"].as_str().unwrap())
        .collect();
    for code in [
        "intent_missing",
        "contribution_missing",
        "deliverable_missing",
    ] {
        assert!(codes.contains(&code), "{code} in {codes:?}");
    }
    // The CLI answers from the same function, so both surfaces agree.
    let (store, project) = f.store();
    let expected = awr_runtime::work_definition_report(&store, project.id, "W").unwrap();
    assert_eq!(*report, serde_json::to_value(expected).unwrap());
}

#[tokio::test]
async fn specification_check_is_discoverable_read_only_and_conservative() {
    let f = Fixture::new();
    let metadata = json!({"id":"SPEC","status":"accepted","affected_keys":["W"],"specification":{"version":"2","items":[
        {"id":"OLD","disposition":"superseded","superseded_by":"NEW"},
        {"id":"NEW","disposition":"future"},
        {"id":"CANCELLED","disposition":"cancelled"}
    ]}});
    let document = format!(
        "---\n{}\n---\n# Synthetic specification\n\n## Decision\nUse the reviewed boundary.\n",
        serde_json::to_string_pretty(&metadata).unwrap()
    );
    fs::write(f.root.join("decisions/spec.md"), &document).unwrap();
    let reference = json!({"specification":"SPEC","item":"OLD","source_fingerprint":format!("sha256:{}","a".repeat(64)),"criterion":CRITERION});
    fs::write(
        f.root.join("work.yaml"),
        WORK.replace(
            "  verification:\n",
            &format!("  spec_refs: [{}]\n  verification:\n", reference),
        ),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let before = f.logical_state();
    let source = fs::read(f.root.join("work.yaml")).unwrap();
    let manifest = success(call(&client, "awr_work", json!({})).await);
    let tool = manifest["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "awr_spec_check")
        .unwrap();
    assert_eq!(tool["read_only"], true);
    let result = success(
        call(
            &client,
            "awr_work",
            json!({"child_tool":"awr_spec_check","arguments":{"spec":"SPEC"}}),
        )
        .await,
    );
    assert_eq!(result["status"], "needs_review");
    assert_eq!(result["references"][0]["replacement"], "NEW");
    assert_eq!(result["references"][0]["observed_version"], "2");
    assert_eq!(result["references"][0]["reference"], reference);
    assert_eq!(result["counts"]["uncovered"], 1);
    assert_eq!(result["counts"]["not_required"], 2);
    assert_eq!(result["read_only"], true);
    let (store, _) = f.store();
    let expected = awr_runtime::check_specifications(
        &store,
        &f.root,
        &awr_runtime::SpecificationCheckRequest {
            spec: Some("SPEC".into()),
            limit: 1000,
        },
    )
    .unwrap();
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(&result[key], value, "{key}");
    }
    drop(store);
    let unknown = success(call(&client, "awr_spec_check", json!({"spec":"missing"})).await);
    assert_eq!(unknown["status"], "unknown");
    error(
        call(&client, "awr_spec_check", json!({"limit":0})).await,
        "InvalidInput",
    );
    assert_eq!(f.logical_state(), before);
    assert_eq!(fs::read(f.root.join("work.yaml")).unwrap(), source);
    assert_eq!(
        fs::read_to_string(f.root.join("decisions/spec.md")).unwrap(),
        document
    );
    fs::write(
        f.root.join("decisions/spec.md"),
        document + "\nChanged source.\n",
    )
    .unwrap();
    error(
        call(&client, "awr_spec_check", json!({"spec":"SPEC"})).await,
        "SourceStale",
    );
    assert_eq!(f.logical_state(), before);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn specification_queue_briefs_are_bounded_and_details_preserve_bindings() {
    let checked = |result: CallToolResult, phase: &str| {
        assert_eq!(result.is_error, Some(false), "{phase}: {result:?}");
        body(&result)
    };
    let f = Fixture::new();
    let criterion = "Reviewed requirement ".to_owned() + &"x".repeat(4000);
    let refs = (0..100).map(|i|json!({"specification":"SPEC","item":format!("R{i}"),"source_fingerprint":format!("sha256:{}","a".repeat(64)),"criterion":criterion})).collect::<Vec<_>>();
    fs::write(f.root.join("work.yaml"), serde_json::to_vec(&json!({"work_items":[{"id":"W","title":"Review specification","status":"ready","next_action":"Review","acceptance":[criterion],"spec_refs":refs}]})).unwrap()).unwrap();
    f.reindex();
    let client = f.client().await;
    let before = f.logical_state();
    let queue = checked(
        call(&client, "awr_work_ready", json!({"limit":1})).await,
        "queue",
    );
    assert!(queue["ready"][0].get("spec_refs_count").is_none());
    assert!(queue["ready"][0].get("spec_refs").is_none());
    assert!(serde_json::to_vec(&queue).unwrap().len() < 20000);
    let status = checked(
        call(&client, "awr_project_status", json!({"view":"full"})).await,
        "ready status",
    );
    assert!(
        !serde_json::to_string(&status)
            .unwrap()
            .contains("\"spec_refs\":")
    );
    assert!(serde_json::to_vec(&status).unwrap().len() < 20000);
    let detail = checked(
        call(&client, "awr_work_get", json!({"work":"W"})).await,
        "detail",
    );
    assert_eq!(detail["work"]["spec_refs"].as_array().unwrap().len(), 100);
    let check = checked(call(&client, "awr_spec_check", json!({})).await, "coverage");
    assert_eq!(check["references"].as_array().unwrap().len(), 100);
    assert_eq!(f.logical_state(), before);
    let mut ledger: Value =
        serde_json::from_slice(&fs::read(f.root.join("work.yaml")).unwrap()).unwrap();
    ledger["work_items"][0]["status"] = json!("in_progress");
    fs::write(
        f.root.join("work.yaml"),
        serde_json::to_vec(&ledger).unwrap(),
    )
    .unwrap();
    f.reindex();
    let status = checked(
        call(&client, "awr_project_status", json!({"view":"full"})).await,
        "current status",
    );
    assert!(status["current"][0].get("spec_refs_count").is_none());
    assert!(status["current"][0].get("spec_refs").is_none());
    assert!(serde_json::to_vec(&status).unwrap().len() < 20000);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn specification_association_diagnostics_do_not_infer_or_gate_coverage() {
    let f = Fixture::new();
    let metadata = json!({"id":"SPEC","status":"accepted","affected_keys":["LISTED"],"specification":{"version":"one","items":[{"id":"R","disposition":"required"},{"id":"F","disposition":"future"}]}});
    let document = format!(
        "---\n{metadata}\n---\n# Requirements\n\n## Requirements\nUse the declared requirements.\n"
    );
    fs::write(f.root.join("decisions/spec.md"), &document).unwrap();
    let ledger = json!({"work_items":[{"id":"W","status":"planned","spec_refs":[{"specification":"SPEC","item":"R","source_fingerprint":awr_source::fingerprint(document.as_bytes())}]},{"id":"LISTED","status":"planned"}]});
    fs::write(
        f.root.join("work.yaml"),
        serde_json::to_vec(&ledger).unwrap(),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let before = f.logical_state();
    let result = success(call(&client, "awr_spec_check", json!({"spec":"SPEC","limit":6})).await);
    assert_eq!(result["status"], "needs_review");
    assert_eq!(result["references"][0]["status"], "current");
    assert_eq!(result["counts"]["covered"], 1);
    assert_eq!(result["counts"]["uncovered"], 1);
    assert_eq!(
        result["association_diagnostics"].as_array().unwrap().len(),
        2
    );
    assert_eq!(result["source_warnings"], 1);
    assert_eq!(result["source_refresh_performed"], false);
    let (store, _) = f.store();
    let expected = awr_runtime::check_specifications(
        &store,
        &f.root,
        &awr_runtime::SpecificationCheckRequest {
            spec: Some("SPEC".into()),
            limit: 6,
        },
    )
    .unwrap();
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(&result[key], value, "{key}");
    }
    drop(store);
    error(
        call(&client, "awr_spec_check", json!({"spec":"SPEC","limit":5})).await,
        "BudgetExceeded",
    );
    assert_eq!(f.logical_state(), before);
    assert_eq!(
        fs::read_to_string(f.root.join("decisions/spec.md")).unwrap(),
        document
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn specification_supersession_stays_unknown_without_a_document_chain() {
    let f = Fixture::new();
    for (key, status) in [("OLD", "superseded"), ("NEW", "accepted")] {
        let metadata = json!({"id":key,"status":status,"affected_keys":[],"superseded_by":if key=="OLD" {json!({"source_id":Id::new(),"external_key":"MISSING","source_fingerprint":format!("sha256:{}","a".repeat(64))})}else{Value::Null},"specification":{"version":"one","items":[{"id":"R","disposition":"required"}]}});
        fs::write(f.root.join(format!("decisions/{key}.md")),format!("---\n{metadata}\n---\n# Specification\n\n## Decision\nUse the explicit requirement.\n")).unwrap();
    }
    f.reindex();
    let client = f.client().await;
    let before = f.logical_state();
    let result = success(call(&client, "awr_spec_check", json!({"spec":"OLD"})).await);
    assert_eq!(result["status"], "unknown");
    assert_eq!(
        result["specifications"][0]["diagnostic"],
        "specification_superseded"
    );
    assert_eq!(result["requirements"].as_array().unwrap().len(), 1);
    assert_eq!(result["requirements"][0]["status"], "unknown");
    assert_eq!(f.logical_state(), before);
    client.cancel().await.unwrap();
}

fn error(result: CallToolResult, expected: &str) -> Value {
    assert_eq!(result.is_error, Some(true), "{result:?}");
    let value = body(&result);
    let code = value
        .get("code")
        .or_else(|| value.get("error").and_then(|e| e.get("code")))
        .unwrap();
    assert_eq!(code, expected, "{value}");
    value
}
fn action(f: &Fixture, session: Id, action: &str) -> Value {
    json!({"work":"W","session":session,"action":action,"expected_revision":f.rev(),"reason":"Apply the reviewed work change"})
}

fn small_observation() -> Value {
    json!({"observed_at":now_millis().unwrap(),"note":"Synthetic bounded analysis with one executor and no deferred work",
        "single_outcome":true,"bounded_scope":true,"single_executor":true,"no_deferred_wait":true,
        "independently_schedulable_units":1,"plan_valid":true,"outcome_known":true})
}

#[path = "../../../tests/common/compact_indexes.rs"]
mod index_contract;

#[tokio::test]
async fn default_concise_stdio_is_bounded_and_preserves_full_drilldown() {
    let f = Fixture::new();
    let mut work = fs::read_to_string(f.root.join("work.yaml")).unwrap();
    for n in 0..40 {
        work.push_str(&format!(
            "- id: HISTORY-{n}\n  title: Review support item {n}\n  status: completed\n"
        ));
    }
    fs::write(f.root.join("work.yaml"), work).unwrap();
    f.reindex();
    let client = f.client().await;
    let manifest = success(call(&client, "awr_context", json!({})).await);
    let prepare = manifest["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "awr_work_prepare")
        .unwrap();
    for field in ["compact_indexes", "response_budget"] {
        assert!(prepare["input_schema"]["properties"].get(field).is_none());
    }
    let full = success(
        call(
            &client,
            "awr_work_prepare",
            json!({"work":"W","budget":100000,"branch":"main","source_sha":SHA}),
        )
        .await,
    );
    let pack = &full["context"]["work_context"];
    let budgets = [
        100000,
        pack["token_estimate"].as_u64().unwrap() - 1,
        pack["required_tokens"].as_u64().unwrap() + 50,
    ];
    let before = f.logical_state();
    for (case, budget) in budgets.into_iter().enumerate() {
        for explain in [false, true] {
            let args = json!({"work":"W","budget":budget,"explain":explain,"branch":"main","source_sha":SHA});
            let full = success(call(&client, "awr_work_prepare", args.clone()).await);
            let mut explicit = args.clone();
            explicit["response_view"] = json!("full");
            assert_eq!(
                success(call(&client, "awr_work_prepare", explicit).await),
                full
            );
            let count = full["context"]["work_context"]["omitted_chunks"]
                .as_array()
                .unwrap()
                .len();
            match case {
                0 => assert_eq!(count, 0),
                1 => assert_eq!(count, 1),
                _ => assert!(count > 10),
            }
            for view in ["summary", "action"] {
                let mut args = args.clone();
                args["response_view"] = json!(view);
                let result = call(&client, "awr_work_prepare", args.clone()).await;
                let concise = success(result.clone());
                index_contract::assert_prepared_view(&full, &concise, count);
                let routed = success(
                    call(
                        &client,
                        "awr_context",
                        json!({"child_tool":"awr_work_prepare","arguments":args}),
                    )
                    .await,
                );
                assert_eq!(routed, concise);
                let query = &concise["response_view"]["full_result"];
                assert_eq!(query["arguments"]["branch"], "main");
                assert_eq!(query["arguments"]["source_sha"], SHA);
                assert_eq!(query["arguments"]["budget"], budget);
                let detail = success(
                    call(
                        &client,
                        query["tool"].as_str().unwrap(),
                        query["arguments"].clone(),
                    )
                    .await,
                );
                assert_eq!(
                    detail["context"]["work_context"]["omitted_chunks"],
                    full["context"]["work_context"]["omitted_chunks"]
                );
                assert_eq!(detail["project_revision"], concise["project_revision"]);
                assert_eq!(
                    detail["context"]["work_context"]["context_hash"],
                    concise["context"]["work_context"]["context_hash"]
                );
                if view == "action" {
                    assert!(serde_json::to_vec(&concise["guidance"]).unwrap().len() <= 1024);
                }
            }
        }
    }
    assert_eq!(
        before,
        f.logical_state(),
        "presentation reads must not mutate runtime state"
    );
    let session = f.session("W", true, None).session;
    let concise = success(
        call(
            &client,
            "awr_work_prepare",
            json!({"work":"W","session":session.id,"budget":100000,"response_view":"action"}),
        )
        .await,
    );
    assert_eq!(
        concise["context"]["work_context"]["omitted_chunks"],
        json!([])
    );
    assert!(!concise["active_claims"].as_array().unwrap().is_empty());
    assert_eq!(
        concise["response_view"]["full_result"]["arguments"]["session"],
        json!(session.id)
    );
    let query = &concise["response_view"]["full_result"];
    fs::write(
        f.root.join("work.yaml"),
        fs::read_to_string(f.root.join("work.yaml"))
            .unwrap()
            .replace("Draft the analysis", "Review the analysis"),
    )
    .unwrap();
    f.reindex();
    let changed = success(
        call(
            &client,
            query["tool"].as_str().unwrap(),
            query["arguments"].clone(),
        )
        .await,
    );
    assert_ne!(changed["project_revision"], concise["project_revision"]);
    assert_ne!(
        changed["context"]["work_context"]["context_hash"],
        concise["context"]["work_context"]["context_hash"]
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn concise_stdio_preserves_budget_errors_and_incomplete_context() {
    let f = Fixture::new();
    let client = f.client().await;
    let baseline = call(&client, "awr_work_prepare", json!({"work":"W","budget":1})).await;
    assert_eq!(baseline.is_error, Some(true));
    for view in ["full", "summary", "action"] {
        let result = call(
            &client,
            "awr_work_prepare",
            json!({"work":"W","budget":1,"response_view":view}),
        )
        .await;
        assert_eq!(result.is_error, baseline.is_error);
        assert_eq!(body(&result), body(&baseline));
    }
    fs::write(
        f.root.join("work.yaml"),
        WORK.replace(
            "acceptance: [Deliver the reviewed analysis]",
            "acceptance: []",
        ),
    )
    .unwrap();
    f.reindex();
    let baseline = call(&client, "awr_work_prepare", json!({"work":"W"})).await;
    for view in ["full", "summary", "action"] {
        let result = call(
            &client,
            "awr_work_prepare",
            json!({"work":"W","response_view":view}),
        )
        .await;
        assert_eq!(result.is_error, Some(true));
        let value = body(&result);
        assert_eq!(value["context"], body(&baseline)["context"]);
        assert_eq!(value["context"]["completeness"]["complete"], false);
        assert!(value["response_view"].get("detail_counts").is_none());
        assert!(value["response_view"].get("detail_note").is_none());
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn summary_views_preserve_context_and_queryable_full_transition_receipts() {
    let f = Fixture::new();
    let client = f.client().await;
    let session = f.session("W", true, None).session;
    let args = json!({"work":"W","session":session.id});
    let full = success(call(&client, "awr_work_prepare", args.clone()).await);
    let mut concise_args = args.clone();
    concise_args["response_view"] = json!("summary");
    let concise = success(call(&client, "awr_work_prepare", concise_args).await);
    index_contract::assert_prepared_view(
        &full,
        &concise,
        full["context"]["work_context"]["omitted_chunks"]
            .as_array()
            .unwrap()
            .len(),
    );
    for field in [
        "management",
        "diagnostics",
        "continuity",
        "active_claims",
        "ready",
        "project_revision",
    ] {
        assert_eq!(full[field], concise[field]);
    }
    assert_eq!(
        full["context"]["completeness"],
        concise["context"]["completeness"]
    );
    assert!(serde_json::to_vec(&concise).unwrap().len() < serde_json::to_vec(&full).unwrap().len());
    let mut transition = action(&f, session.id, "progress");
    transition["next_action"] = json!("Review the draft analysis");
    transition["response_view"] = json!("summary");
    error(
        call(&client, "awr_work_transition", transition.clone()).await,
        "InvalidInput",
    );
    transition["request_id"] = json!("concise-progress");
    let changed = success(call(&client, "awr_work_transition", transition.clone()).await);
    assert_eq!(changed["changes"]["status"], "in_progress");
    assert!(changed["proposal"].get("patch").is_none());
    let revision = f.rev();
    let receipt = success(
        call(
            &client,
            "awr_operation_get",
            json!({"request_id":"concise-progress"}),
        )
        .await,
    );
    assert_eq!(
        receipt["operation"]["result"]["proposal"]["patch"]["changes"]["status"],
        "in_progress"
    );
    transition["response_view"] = json!("full");
    let replay = success(call(&client, "awr_work_transition", transition).await);
    assert_eq!(replay["operation"]["replayed"], true);
    assert!(replay["proposal"]["patch"].is_object());
    assert_eq!(f.rev(), revision);
    let failure = call(&client, "awr_work_prepare", json!({"work":"W","budget":1})).await;
    let concise_failure = call(
        &client,
        "awr_work_prepare",
        json!({"work":"W","budget":1,"response_view":"summary"}),
    )
    .await;
    assert_eq!(failure.is_error, concise_failure.is_error);
    assert_eq!(body(&failure), body(&concise_failure));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn bounded_exploration_can_be_lightweight_with_explicit_observations_and_limits_as_acceptance()
 {
    let f = Fixture::new();
    fs::write(
        f.root.join("work.yaml"),
        WORK.replace(
            "title: Prepare customer analysis",
            "title: Explore source quality\n  kind: exploration",
        )
        .replace(
            "Deliver the reviewed analysis",
            "Explain observations and remaining unknowns",
        ),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let session = f.session("W", true, None).session;
    let a = success(call(&client, "awr_work_assess", json!({"work":"W"})).await);
    let saved=success(call(&client,"awr_work_manage",json!({"work":"W","session":session.id,"expected_revision":f.rev(),"request_key":"exploration","contract_fingerprint":a["contract_fingerprint"],"observation":small_observation()})).await);
    assert_eq!(saved["assessment"]["decision"]["mode"], "lightweight");
    let prepared = success(
        call(
            &client,
            "awr_work_prepare",
            json!({"work":"W","session":session.id}),
        )
        .await,
    );
    assert!(
        prepared["context"]["work_context"]["rendered_context"]
            .as_str()
            .unwrap()
            .contains("Explain observations and remaining unknowns")
    );
    assert_eq!(
        prepared["management"]["decision"]["completion_policy"],
        "unchanged_source_policy"
    );
    client.cancel().await.unwrap();
}
#[tokio::test]
async fn management_preserves_identity_replay_current_contract_and_completion_guards() {
    let f = Fixture::new();
    let client = f.client().await;
    let session = f.session("W", true, None).session;
    let before = fs::read(f.root.join("work.yaml")).unwrap();
    let assessment = success(call(&client, "awr_work_assess", json!({"work":"W"})).await);
    assert_eq!(assessment["decision"]["mode"], "undetermined");
    let mut args = json!({"work":"W","session":session.id,"expected_revision":f.rev(),"request_key":"small",
        "contract_fingerprint":assessment["contract_fingerprint"],"observation":small_observation()});
    args["observation"]["active_elapsed_ms"] = json!(1800000);
    args["observation"]["completed_rework_cycles"] = json!(3);
    let saved = success(call(&client, "awr_work_manage", args.clone()).await);
    assert_eq!(saved["assessment"]["decision"]["mode"], "lightweight");
    assert_eq!(
        saved["assessment"]["decision"]["reevaluation_signals"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let state = f.logical_state();
    let replay = success(call(&client, "awr_work_manage", args.clone()).await);
    assert_eq!(replay["event"]["id"], saved["event"]["id"]);
    assert_eq!(state, f.logical_state());
    args["observation"]["note"] = json!("changed request content");
    error(
        call(&client, "awr_work_manage", args).await,
        "SourceConflict",
    );
    let current = success(call(&client, "awr_work_assess", json!({"work":"W"})).await);
    assert_eq!(current["work_id"], assessment["work_id"]);
    assert_eq!(current["decision"]["mode"], "lightweight");
    assert_eq!(current["observer"], session.agent_id);
    error(
        call(
            &client,
            "awr_work_transition",
            action(&f, session.id, "complete"),
        )
        .await,
        "EvidenceMissing",
    );
    assert_eq!(fs::read(f.root.join("work.yaml")).unwrap(), before);
    error(call(&client,"awr_event_append",json!({"expected_revision":f.rev(),"work":"W","session":session.id,"event_type":"management.assessed","summary":"forge a mode","payload":{}})).await,"InvalidInput");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_real_wait_upgrades_the_same_task_and_reply_does_not_downgrade_it() {
    let f = Fixture::new();
    let client = f.client().await;
    let started=success(call(&client,"awr_session_start",json!({"work":"W","conversation":"waiting-management","agent":"coordinator","provider":"fixture","model":"fixture","claim":true,"expected_revision":f.rev()})).await);
    let session: Session = serde_json::from_value(started["session"].clone()).unwrap();
    let assessment = success(call(&client, "awr_work_assess", json!({"work":"W"})).await);
    success(call(&client,"awr_work_manage",json!({"work":"W","session":session.id,"expected_revision":f.rev(),"request_key":"before-wait","contract_fingerprint":assessment["contract_fingerprint"],"observation":small_observation()})).await);
    let ctx = success(
        call(
            &client,
            "awr_work_prepare",
            json!({"work":"W","session":session.id,"source_sha":SHA}),
        )
        .await,
    );
    assert!(
        ctx["context"]["work_context"]["rendered_context"]
            .as_str()
            .unwrap()
            .contains(CRITERION)
    );
    let wait=success(call(&client,"awr_session_wait",json!({"session":session.id,"expected_revision":f.rev(),"question":"Which reporting period should this analysis cover?","context_hash":ctx["context"]["work_context"]["context_hash"],"digest":"Input period remains unresolved","next_action":"Continue after the period is supplied","open_loops":["reporting period"]})).await);
    let waiting = success(call(&client, "awr_work_assess", json!({"work":"W"})).await);
    assert_eq!(waiting["decision"]["mode"], "continuous");
    assert_eq!(waiting["work_id"], assessment["work_id"]);
    success(call(&client,"awr_session_reply",json!({"wait":wait["wait"]["id"],"expected_revision":f.rev(),"reply":"Use the previous full quarter."})).await);
    success(call(&client,"awr_work_manage",json!({"work":"W","session":session.id,"expected_revision":f.rev(),"request_key":"after-wait","contract_fingerprint":waiting["contract_fingerprint"],"observation":small_observation()})).await);
    let after = success(call(&client, "awr_work_assess", json!({"work":"W"})).await);
    assert_eq!(after["decision"]["mode"], "continuous");
    assert_eq!(
        after["decision"]["completion_policy"],
        "unchanged_source_policy"
    );
    assert!(
        after["decision"]["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["basis"] == "runtime_history")
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn changed_scope_unknown_results_and_missing_acceptance_remain_explicit() {
    let f = Fixture::new();
    let client = f.client().await;
    let session = f.session("W", true, None).session;
    let first = success(call(&client, "awr_work_assess", json!({"work":"W"})).await);
    let mut input = json!({"work":"W","session":session.id,"expected_revision":f.rev(),"request_key":"initial","contract_fingerprint":first["contract_fingerprint"],"observation":small_observation()});
    success(call(&client, "awr_work_manage", input.clone()).await);
    let source = WORK
        .replace(
            "acceptance: [Deliver the reviewed analysis]",
            "acceptance: [Explain observations and remaining unknowns]",
        )
        .replace(
            "title: Prepare customer analysis",
            "title: Explore available data\n  kind: exploration",
        );
    fs::write(f.root.join("work.yaml"), &source).unwrap();
    f.reindex();
    let changed = success(call(&client, "awr_work_assess", json!({"work":"W"})).await);
    assert_eq!(changed["decision"]["mode"], "continuous");
    assert!(changed["observation"].is_null());
    input["expected_revision"] = json!(f.rev());
    input["request_key"] = json!("stale-contract");
    error(
        call(&client, "awr_work_manage", input.clone()).await,
        "SourceConflict",
    );
    input["contract_fingerprint"] = changed["contract_fingerprint"].clone();
    input["observation"]["outcome_known"] = json!(false);
    input["request_key"] = json!("unknown-result");
    let saved = success(call(&client, "awr_work_manage", input.clone()).await);
    assert_eq!(saved["assessment"]["decision"]["mode"], "continuous");
    input["expected_revision"] = json!(f.rev());
    input["request_key"] = json!("known-again");
    input["observation"]["outcome_known"] = json!(true);
    success(call(&client, "awr_work_manage", input).await);
    let retained = success(call(&client, "awr_work_assess", json!({"work":"W"})).await);
    assert_eq!(retained["decision"]["mode"], "continuous");
    assert_eq!(retained["observation"]["outcome_known"], true);
    fs::write(
        f.root.join("work.yaml"),
        source.replace(
            "acceptance: [Explain observations and remaining unknowns]",
            "acceptance: []",
        ),
    )
    .unwrap();
    f.reindex();
    let missing = success(call(&client, "awr_work_assess", json!({"work":"W"})).await);
    assert!(
        missing["admission_gaps"]
            .as_array()
            .unwrap()
            .contains(&json!("source_acceptance_missing_or_ambiguous"))
    );
    error(
        call(
            &client,
            "awr_work_prepare",
            json!({"work":"W","session":session.id}),
        )
        .await,
        "ContextIncomplete",
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn preparation_composes_the_same_required_context_without_runtime_writes() {
    let f = Fixture::new();
    let client = f.client().await;
    let before = f.logical_state();
    let old_work = success(
        call(
            &client,
            "awr_work_get",
            json!({"work":"W","source_sha":SHA}),
        )
        .await,
    );
    let old_context = success(
        call(
            &client,
            "awr_context_compile",
            json!({"work":"W","detached":true,"source_sha":SHA}),
        )
        .await,
    );
    let new = success(
        call(
            &client,
            "awr_work_prepare",
            json!({"work":"W","source_sha":SHA}),
        )
        .await,
    );
    assert_eq!(new["context"]["work_context"], old_context["work_context"]);
    assert_eq!(new["ready"], old_work["work"]["ready"]);
    assert_eq!(new["context_consumed"], false);
    assert_eq!(new["read_only"], true);
    assert_eq!(f.logical_state(), before);
    error(
        call(&client, "awr_work_prepare", json!({"work":"W","budget":1})).await,
        "BudgetExceeded",
    );
    assert_eq!(f.logical_state(), before);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn report_preflight_derives_bytes_and_coverage_without_recording_evidence() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let client = f.client().await;
    let before = f.logical_state();
    let mut report = json!({"version":1,"work_item":"W","source_sha":SHA,"command":"review fixture","scope":["W"],"verified_at":now_millis().unwrap(),
        "checks":[{"name":"review","passed":true,"details":"fixture reviewed","criteria":[CRITERION]}]});
    let bytes = serde_json::to_vec(&report).unwrap();
    fs::write(f.root.join("report.json"), &bytes).unwrap();
    let args = json!({"work":"W","report":"report.json","evidence_key":"E","source_sha":SHA,"level":"locally_verified"});
    // The canonical-form rule is advisory for this release: a report without
    // a trailing newline (the json.dumps/JSON.stringify shape) still
    // preflights, binds the digest to the exact stored bytes, and returns a
    // warning naming the canonical form and the digest it would have. The
    // caller's file is never rewritten.
    let result = success(call(&client, "awr_completion_prepare", args.clone()).await);
    let warning = result["warning"].as_str().unwrap();
    assert!(warning.contains("no trailing newline"), "{warning}");
    assert!(warning.contains("canonical form"), "{warning}");
    let normalized = [bytes.as_slice(), b"\n"].concat();
    assert!(
        warning.contains(&format!("{:x}", Sha256::digest(&normalized))),
        "{warning}"
    );
    assert_eq!(
        result["report_sha256"],
        format!("{:x}", Sha256::digest(&bytes))
    );
    assert_eq!(fs::read(f.root.join("report.json")).unwrap(), bytes);
    // Windows CRLF endings are non-canonical but advisory only: the digest
    // still binds the exact stored CRLF bytes and the warning names the
    // LF-converted canonical form.
    let crlf = [bytes.as_slice(), b"\r\n"].concat();
    fs::write(f.root.join("report.json"), &crlf).unwrap();
    let result = success(call(&client, "awr_completion_prepare", args.clone()).await);
    let warning = result["warning"].as_str().unwrap();
    assert!(warning.contains("CRLF"), "{warning}");
    assert_eq!(
        result["report_sha256"],
        format!("{:x}", Sha256::digest(&crlf))
    );
    // The canonical form produces no warning; the digest binds to the
    // exact stored bytes.
    fs::write(f.root.join("report.json"), &normalized).unwrap();
    let result = success(call(&client, "awr_completion_prepare", args.clone()).await);
    assert_eq!(result["warning"], Value::Null);
    assert_eq!(result["evidence"]["work"], "W");
    assert_eq!(result["evidence"].get("branch"), Some(&Value::Null));
    assert!(result["evidence"].get("work_item_key").is_none());
    assert!(result["evidence"].get("branch_id").is_none());
    assert_eq!(
        result["report_sha256"],
        format!("{:x}", Sha256::digest(&normalized))
    );
    assert_eq!(
        result["completion"]["acceptance"][0]["criterion"],
        CRITERION
    );
    assert_eq!(result["completion_claimed"], false);
    assert_eq!(result["verification_executed"], false);
    report["checks"][0]["criteria"] = json!([]);
    fs::write(
        f.root.join("report.json"),
        format!("{}\n", report.to_string()),
    )
    .unwrap();
    error(
        call(&client, "awr_completion_prepare", args.clone()).await,
        "EvidenceMissing",
    );
    report["checks"][0].as_object_mut().unwrap().remove("name");
    fs::write(
        f.root.join("report.json"),
        format!("{}\n", report.to_string()),
    )
    .unwrap();
    let err = error(
        call(&client, "awr_completion_prepare", args).await,
        "InvalidInput",
    );
    assert_eq!(err["details"]["location"]["locator"], "report.json");
    assert_eq!(f.logical_state(), before);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn source_reindex_exposes_the_same_structured_diagnostic_over_mcp() {
    let f = Fixture::new();
    let client = f.client().await;
    fs::write(
        f.root.join("work.yaml"),
        "work_items:\n- id: W\n  title: [类型错误]\n",
    )
    .unwrap();
    let result = call(
        &client,
        "awr_source_reindex",
        json!({"expected_revision":f.rev()}),
    )
    .await;
    assert_eq!(result.is_error, Some(true));
    let value = body(&result);
    let report = value.get("index").unwrap_or(&value);
    assert_eq!(report["ok"], false);
    assert_eq!(report["projection_complete"], false);
    let details = &report["issues"][0]["details"];
    assert_eq!(details["rule"], "ledger.string");
    assert_eq!(details["location"]["pointer"], "/work_items/0/title");
    assert_eq!(details["location"]["line"], 3);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn project_organization_guides_repairs_and_preserves_readonly_mcp_state() {
    let f = Fixture::new();
    fs::write(
        f.root.join(".awr/project.toml"),
        MANIFEST.replace("[project]\n", "[project]\ncontext_profile='minimal'\n"),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let before = f.logical_state();
    let initial = success(call(&client, "awr_project_status", json!({"view":"full"})).await);
    assert_eq!(initial["organization"]["state"], "needs_organization");
    assert!(
        initial["organization"]["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["code"] == "work_goal_missing")
    );
    assert_eq!(initial["organization"]["business_execution_ready"], false);
    assert_eq!(f.logical_state(), before);

    let goal = initial["organization"]["goals"][0]["key"].as_str().unwrap();
    fs::write(f.root.join("work.yaml"), format!("work_items:\n- id: W\n  title: Deliver customer analysis\n  status: ready\n  goal: {goal}\n  acceptance: [Deliver the reviewed analysis]\n  next_action: Draft the requested analysis\n")).unwrap();
    let unchanged = f.logical_state();
    let stale = error(
        call(&client, "awr_project_status", json!({})).await,
        "SourceStale",
    );
    assert_eq!(stale["organization"]["state"], "source_unreadable");
    assert_eq!(stale["organization"]["business_execution_ready"], false);
    assert_eq!(f.logical_state(), unchanged);
    f.reindex();
    let before = f.logical_state();
    let ready = success(call(&client, "awr_project_status", json!({"view":"full"})).await);
    assert_eq!(ready["organization"]["state"], "ready");
    assert_eq!(ready["organization"]["executable_work"], json!(["W"]));
    assert_eq!(ready["suggested_work"]["external_key"], "W");
    let work_ready = success(call(&client, "awr_work_ready", json!({})).await);
    assert_eq!(work_ready["organization"]["state"], "ready");
    assert_eq!(f.logical_state(), before);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn minimal_profile_context_text_agrees_with_completeness_over_stdio() {
    const RULES_SOURCE: &str = "[[sources]]\ndomain='rules'\nrole='primary'\npath='rules.md'\nadapter='markdown-rules-v1'\n";
    let f = Fixture::new();
    let rendered_gaps = |context: &Value| -> Vec<String> {
        let text = context["work_context"]["rendered_context"]
            .as_str()
            .unwrap();
        match text.split("[hard_context_gaps]\n").nth(1) {
            Some(rest) => rest
                .lines()
                .take_while(|line| !line.starts_with('['))
                .map(str::to_string)
                .collect(),
            None => vec![],
        }
    };
    // No rules source under an explicit minimal profile: legitimate, so flags and text agree that nothing is missing.
    let manifest = MANIFEST.replace(RULES_SOURCE, "");
    assert_ne!(manifest, MANIFEST);
    fs::write(
        f.root.join(".awr/project.toml"),
        manifest.replace("[project]\n", "[project]\ncontext_profile='minimal'\n"),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let minimal = success(call(&client, "awr_context_compile", json!({"work":"W"})).await);
    assert_eq!(minimal["completeness"]["complete"], true);
    assert_eq!(minimal["completeness"]["rules_complete"], true);
    assert!(
        minimal["work_context"]["rendered_context"]
            .as_str()
            .unwrap()
            .contains("Context profile: minimal")
    );
    assert_eq!(rendered_gaps(&minimal), Vec::<String>::new());
    client.cancel().await.unwrap();

    // The same project under the standard profile is refused, in the flags and in the text.
    fs::write(f.root.join(".awr/project.toml"), &manifest).unwrap();
    f.reindex();
    let client = f.client().await;
    let refused = error(
        call(&client, "awr_context_compile", json!({"work":"W"})).await,
        "ContextIncomplete",
    );
    assert_eq!(refused["completeness"]["complete"], false);
    assert_eq!(refused["completeness"]["rules_complete"], false);
    assert!(
        refused["completeness"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "rules_source_missing")
    );
    assert_eq!(
        rendered_gaps(&refused),
        [
            "CONTEXT INCOMPLETE (hard subset)",
            "rules source is missing"
        ]
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn stdio_discovers_tools_and_survives_protocol_and_argument_errors() {
    let f = Fixture::new();
    let before = f.logical_state();
    let client = f.client().await;
    let tools = client.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), awr_mcp::domains::DOMAINS.len());
    let names = tools
        .iter()
        .map(|t| t.name.as_ref())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        names,
        awr_mcp::domains::DOMAINS
            .iter()
            .map(|d| d.name)
            .collect::<std::collections::BTreeSet<_>>()
    );
    assert!(
        serde_json::to_vec(&tools).unwrap().len() < 32_768,
        "catalog must stay compact: {} bytes",
        serde_json::to_vec(&tools).unwrap().len()
    );
    for tool in &tools {
        let annotations = tool.annotations.as_ref().unwrap();
        // Domain entries can dispatch both reads and writes, so they are not
        // advertised as read-only; exact child semantics stay in the manifest.
        assert_eq!(annotations.read_only_hint, Some(false));
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(tool.input_schema["additionalProperties"], false);
    }
    assert!(
        client
            .call_tool(CallToolRequestParams::new("awr_unlisted"))
            .await
            .is_err()
    );
    error(
        call(&client, "awr_work_ready", json!({"limit":0})).await,
        "InvalidInput",
    );
    error(
        call(
            &client,
            "awr_project_status",
            json!({"project":"elsewhere"}),
        )
        .await,
        "InvalidInput",
    );
    error(
        call(&client, "awr_work_get", json!({"work":"MISSING"})).await,
        "NotFound",
    );
    success(call(&client, "awr_project_status", json!({})).await);
    client.cancel().await.unwrap();
    assert_eq!(f.logical_state(), before);
}

#[tokio::test]
async fn work_edit_shortcut_keeps_readonly_preview_review_and_original_journal() {
    let f = Fixture::new();
    let client = f.client().await;
    let before = f.logical_state();
    let bytes = fs::read(f.root.join("work.yaml")).unwrap();
    let input = json!({"request_id":"small-edit","reason":"Clarify the task title","change":{"kind":"work_edit","work":"W","fields":{"title":"Reviewed analysis"}}});
    let preview = success(call(&client, "awr_change_preview", input.clone()).await);
    assert_eq!(preview["view"], "work_edit");
    assert_eq!(preview["read_only"], true);
    assert!(preview.get("preview").is_none());
    assert_eq!(f.logical_state(), before);
    assert_eq!(fs::read(f.root.join("work.yaml")).unwrap(), bytes);
    let mut apply = input.clone();
    apply["expected_revision"] = preview["project_revision"].clone();
    apply["expected_preview"] = preview["preview_fingerprint"].clone();
    // Applying an unbound shortcut is rejected even if its preview hash is known.
    error(
        call(&client, "awr_change_apply", apply.clone()).await,
        "InvalidInput",
    );
    apply["change"] = preview["change"].clone();
    let saved = success(call(&client, "awr_change_apply", apply.clone()).await);
    assert_eq!(saved["write_outcome"], "applied");
    assert_eq!(
        success(call(&client, "awr_change_apply", apply).await)["already_recorded"],
        true
    );
    let status = success(
        call(
            &client,
            "awr_change_status",
            json!({"kind":"work_edit","request_id":"small-edit"}),
        )
        .await,
    );
    assert_eq!(status["found"], true);
    assert_eq!(status["proposal_id"], saved["proposal_id"]);
    let (store, project) = f.store();
    let work = store.work_item(project.id, "W").unwrap();
    assert_eq!(work.item.title, "Reviewed analysis");
    assert_eq!(work.item.status, awr_core::WorkStatus::Ready);
    for fields in [
        json!({"status":"completed"}),
        json!({"verification":{"level":"verified"}}),
        json!({"owner":"other-agent"}),
    ] {
        error(call(&client,"awr_change_preview",json!({"request_id":"bad-edit","reason":"Attempt unsupported field","change":{"kind":"work_edit","work":"W","fields":fields}})).await,"MutationUnsupported");
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn source_preview_create_edit_and_graph_use_one_durable_domain_identity() {
    let f = Fixture::new();
    let client = f.client().await;
    let before = f.logical_state();
    let source_before = fs::read(f.root.join("work.yaml")).unwrap();
    let input = json!({"request_id":"reviewed-follow-up","reason":"Add a bounded follow-up draft","change":{"kind":"create","title":"Review the customer follow-up","fields":{"depends_on":["W"],"next_action":"Review the draft","acceptance":["The follow-up has a reviewed conclusion"]}}});
    let preview = success(call(&client, "awr_change_preview", input.clone()).await);
    assert_eq!(preview["read_only"], true);
    assert_eq!(preview["runtime_write_performed"], false);
    assert_eq!(f.logical_state(), before);
    assert_eq!(fs::read(f.root.join("work.yaml")).unwrap(), source_before);
    let mut apply = input.clone();
    apply["expected_revision"] = preview["project_revision"].clone();
    apply["expected_preview"] = preview["preview"]["fingerprint"].clone();
    let created = success(call(&client, "awr_change_apply", apply.clone()).await);
    assert_eq!(created["status"], "completed");
    let revision = f.rev();
    assert_eq!(
        success(call(&client, "awr_change_apply", apply.clone()).await)["already_recorded"],
        true
    );
    assert_eq!(f.rev(), revision);
    let key = created["external_key"].as_str().unwrap();
    let graph = success(call(&client, "awr_work_graph", json!({"roots":["W"]})).await);
    let nodes = graph["nodes"].as_array().unwrap();
    assert!(
        nodes
            .iter()
            .any(|n| n["key"] == key && n["status"] == "draft" && n["ready"] == false)
    );
    assert!(nodes.iter().any(|n| n["key"] == "D"));
    assert!(!nodes.iter().any(|n| n["key"] == "NEXT"));
    assert!(
        graph["affected"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n == key)
    );
    error(
        call(&client, "awr_work_graph", json!({"roots":["W"],"limit":1})).await,
        "BudgetExceeded",
    );
    apply["change"]["title"] = json!("Different request body");
    error(
        call(&client, "awr_change_apply", apply).await,
        "SourceConflict",
    );
    let status = success(
        call(
            &client,
            "awr_change_status",
            json!({"kind":"create","request_id":"reviewed-follow-up"}),
        )
        .await,
    );
    assert_eq!(status["external_key"], key);
    assert_eq!(status["journal"], "source_change");
    let work = f.store().0.work_item(f.store().1.id, key).unwrap();
    let edit = json!({"request_id":"refine-follow-up","reason":"Clarify the next review action","change":{"kind":"edit","change":{"operation":"fields","kind":"work_item","target":key,"source_fingerprint":work.source.fingerprint,"fields":{"next_action":"Review the conclusion with the customer"}}}});
    let p = success(call(&client, "awr_change_preview", edit.clone()).await);
    let mut edit_apply = edit;
    edit_apply["expected_revision"] = p["project_revision"].clone();
    edit_apply["expected_preview"] = p["preview"]["fingerprint"].clone();
    success(call(&client, "awr_change_apply", edit_apply).await);
    assert_eq!(
        f.store()
            .0
            .work_item(f.store().1.id, key)
            .unwrap()
            .item
            .next_action,
        "Review the conclusion with the customer"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn whole_graph_preflight_rejects_missing_cycles_and_claimed_contract_changes() {
    let f = Fixture::new();
    let client = f.client().await;
    let source = f.store().0.work_item(f.store().1.id, "W").unwrap().source;
    let request = |id: &str, operations: Value| json!({"request_id":id,"reason":"Review the dependency plan","change":{"kind":"batch","change":{"kind":"ledger","source_id":source.id,"source_fingerprint":source.fingerprint,"operations":operations}}});
    let before = f.logical_state();
    let source_before = fs::read(f.root.join("work.yaml")).unwrap();
    let missing = error(
        call(
            &client,
            "awr_change_preview",
            request(
                "missing",
                json!([{"operation":"fields","target":"W","fields":{"depends_on":["absent"]}}]),
            ),
        )
        .await,
        "InvalidInput",
    );
    assert_eq!(missing["details"]["rule"], "work_graph.required_reference");
    assert!(
        missing["details"]["location"]["locator"]
            .as_str()
            .unwrap()
            .contains("work.yaml")
    );
    let cycle = error(
        call(
            &client,
            "awr_change_preview",
            request(
                "cycle",
                json!([{"operation":"fields","target":"D","fields":{"depends_on":["W"]}}]),
            ),
        )
        .await,
        "InvalidInput",
    );
    assert_eq!(cycle["details"]["rule"], "work_graph.acyclic");
    assert_eq!(f.logical_state(), before);
    assert_eq!(fs::read(f.root.join("work.yaml")).unwrap(), source_before);
    let input = request(
        "ordered-plan",
        json!([
            {"operation":"import","external_key":"FOLLOW","title":"Review follow-up","duplicate":"fail","fields":{"depends_on":["RESEARCH"]}},
            {"operation":"import","external_key":"RESEARCH","title":"Collect new observations","duplicate":"fail","fields":{}}
        ]),
    );
    let p = success(call(&client, "awr_change_preview", input.clone()).await);
    let mut apply = input;
    apply["expected_revision"] = p["project_revision"].clone();
    apply["expected_preview"] = p["preview"]["fingerprint"].clone();
    success(call(&client, "awr_change_apply", apply).await);
    let session = f.session("W", true, None);
    let current = f.store().0.work_item(f.store().1.id, "W").unwrap();
    let edit = json!({"request_id":"claimed-plan","reason":"Change the executing contract","change":{"kind":"edit","change":{"operation":"fields","kind":"work_item","target":"W","source_fingerprint":current.source.fingerprint,"fields":{"acceptance":["A changed delivery promise"]}}}});
    error(
        call(&client, "awr_change_preview", edit).await,
        "ClaimConflict",
    );
    assert!(
        f.store()
            .0
            .work_readiness(f.store().1.id, "W", None, now_millis().unwrap())
            .unwrap()
            .active_claims
            .iter()
            .any(|c| c.session_id == session.session.id)
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn all_five_reads_preserve_sources_and_every_runtime_and_search_table() {
    let f = Fixture::new();
    let session = f.session("W", true, None);
    let before = f.logical_state();
    let file = fs::read(f.root.join("work.yaml")).unwrap();
    let client = f.client().await;
    let status = success(call(&client, "awr_project_status", json!({})).await);
    assert_eq!(status["total"], 3);
    let ready = success(call(&client, "awr_work_ready", json!({})).await);
    assert_eq!(ready["ready_total"], 1);
    let work = success(
        call(
            &client,
            "awr_work_get",
            json!({"work":"W","source_sha":SHA}),
        )
        .await,
    );
    assert_eq!(work["acceptance"], json!([CRITERION]));
    assert_eq!(
        work["work"]["active_claims"][0]["session_id"],
        json!(session.session.id)
    );
    let context = success(
        call(
            &client,
            "awr_context_compile",
            json!({"work":"W","session":session.session.id,"source_sha":SHA,"budget":5000}),
        )
        .await,
    );
    assert_eq!(context["completeness"]["complete"], true);
    assert!(
        context["work_context"]["rendered_context"]
            .as_str()
            .unwrap()
            .contains("Preserve exact acceptance and source facts.")
    );
    assert!(context["work_context"]["token_estimate"].as_u64().unwrap() <= 5000);
    let again = success(
        call(
            &client,
            "awr_context_compile",
            json!({"work":"W","session":session.session.id,"source_sha":SHA,"budget":5000}),
        )
        .await,
    );
    assert_eq!(
        again["work_context"]["context_hash"],
        context["work_context"]["context_hash"]
    );
    let found = success(
        call(
            &client,
            "awr_search",
            json!({"text":"customer","kind":"work"}),
        )
        .await,
    );
    assert_eq!(found["hits"][0]["external_key"], "W");
    for value in [status, ready, work, context, found] {
        assert_eq!(value["project_revision"], f.rev());
        assert_eq!(value["read_only"], true);
        assert_eq!(value["source_refresh_performed"], false);
    }
    client.cancel().await.unwrap();
    assert_eq!(fs::read(f.root.join("work.yaml")).unwrap(), file);
    assert_eq!(f.logical_state(), before);
}

#[tokio::test]
async fn stale_files_new_directory_sources_and_changed_mappings_require_explicit_reindex() {
    let f = Fixture::new();
    let client = f.client().await;
    let before = f.logical_state();
    fs::write(
        f.root.join("work.yaml"),
        WORK.replace("Draft the analysis", "Review revised facts"),
    )
    .unwrap();
    for (name, args) in [
        ("awr_project_status", json!({})),
        ("awr_work_ready", json!({})),
        ("awr_work_get", json!({"work":"W"})),
        ("awr_context_compile", json!({"work":"W"})),
        ("awr_search", json!({"text":"analysis"})),
    ] {
        error(call(&client, name, args).await, "SourceStale");
        assert_eq!(f.logical_state(), before);
    }
    f.reindex();
    let work = success(call(&client, "awr_work_get", json!({"work":"W"})).await);
    assert_eq!(work["work"]["next_action"], "Review revised facts");
    let before = f.logical_state();
    fs::write(
        f.root.join("decisions/new.md"),
        "# A newly discovered decision\n\n## Decision\n\nKeep source authority.\n",
    )
    .unwrap();
    error(
        call(&client, "awr_project_status", json!({})).await,
        "SourceStale",
    );
    assert_eq!(f.logical_state(), before);
    f.reindex();
    let before = f.logical_state();
    fs::write(
        f.root.join(".awr/project.toml"),
        MANIFEST.replace("status='active'", "status='planned'"),
    )
    .unwrap();
    error(
        call(&client, "awr_context_compile", json!({"work":"W"})).await,
        "SourceStale",
    );
    assert_eq!(f.logical_state(), before);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn incomplete_context_keeps_diagnostics_and_budget_errors_are_tool_errors() {
    let f = Fixture::new();
    let client = f.client().await;
    let before = f.logical_state();
    let missing = error(
        call(&client, "awr_context_compile", json!({"work":"MISSING"})).await,
        "ContextIncomplete",
    );
    assert_eq!(missing["completeness"]["complete"], false);
    assert!(missing["work_context"].is_null());
    assert!(
        missing["diagnostic_text"]
            .as_str()
            .unwrap()
            .contains("CONTEXT INCOMPLETE")
    );
    error(
        call(
            &client,
            "awr_context_compile",
            json!({"work":"W","budget":1}),
        )
        .await,
        "BudgetExceeded",
    );
    error(
        call(
            &client,
            "awr_context_compile",
            json!({"work":"W","checkpoint":Id::new(),"after_revision":0}),
        )
        .await,
        "InvalidInput",
    );
    assert_eq!(f.logical_state(), before);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn source_actions_use_owned_claims_revision_guards_and_recovery_receipts() {
    let f = Fixture::new();
    let started = f.session("W", true, None);
    let sid = started.session.id;
    let client = f.client().await;
    let before = f.logical_state();
    let mut stale = action(&f, sid, "progress");
    stale["expected_revision"] = json!(f.rev() - 1);
    stale["next_action"] = json!("Review the draft");
    error(
        call(&client, "awr_work_transition", stale).await,
        "RevisionConflict",
    );
    let mut wrong = action(&f, Id::new(), "progress");
    wrong["next_action"] = json!("Review the draft");
    error(
        call(&client, "awr_work_transition", wrong).await,
        "NotFound",
    );
    assert_eq!(f.logical_state(), before);
    for (kind, field, text, status) in [
        ("progress", "next_action", "Review the draft", "in_progress"),
        ("block", "blocker", "Await customer input", "blocked"),
        (
            "unblock",
            "next_action",
            "Review restored input",
            "in_progress",
        ),
        ("cancel", "next_action", "Record cancellation", "cancelled"),
        ("reopen", "next_action", "Replan analysis", "planned"),
    ] {
        let mut args = action(&f, sid, kind);
        args[field] = json!(text);
        let result = success(call(&client, "awr_work_transition", args).await);
        assert_eq!(result["proposal"]["status"], "applied");
        assert!(
            f.root
                .join(result["recovery_directory"].as_str().unwrap())
                .join("before.yaml")
                .is_file()
        );
        let work = success(call(&client, "awr_work_get", json!({"work":"W"})).await);
        assert_eq!(work["work"]["status"], status);
        assert_eq!(work["work"]["owner"], "business-coordinator");
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn report_diagnostics_survive_mcp_and_a_corrected_preflight_completes() {
    let f = Fixture::new();
    let sid = f.session("W", true, None).session.id;
    let client = f.client().await;
    let mut progress = action(&f, sid, "progress");
    progress["next_action"] = json!("Verify the fixture report");
    success(call(&client, "awr_work_transition", progress).await);
    let valid = json!({"version":1,"work_item":"W","source_sha":SHA,
        "command":"review customer analysis","scope":["W"],"verified_at":now_millis().unwrap(),
        "checks":[{"name":"review","passed":true,"details":"Observed the fixture result","criteria":[CRITERION]}]});
    let prepare = json!({"work":"W","report":"report.json","evidence_key":"E","source_sha":SHA,"level":"locally_verified"});
    for (index, code) in ["InvalidInput", "EvidenceMissing"].iter().enumerate() {
        let mut report = valid.clone();
        if index == 0 {
            report["checks"][0]
                .as_object_mut()
                .unwrap()
                .remove("passed");
        } else {
            report["checks"][0]["passed"] = json!(false);
        }
        let bytes = serde_json::to_vec(&report).unwrap();
        fs::write(f.root.join("report.json"), &bytes).unwrap();
        let before = f.logical_state();
        let preflight = error(
            call(
                &client,
                "awr_context",
                json!({"child_tool":"awr_completion_prepare","arguments":prepare}),
            )
            .await,
            code,
        );
        assert_eq!(
            preflight["details"]["location"]["pointer"],
            "/checks/0/passed"
        );
        assert_eq!(f.logical_state(), before);
        let key = format!("rejected-{index}");
        success(call(&client, "awr_evidence_record", json!({"expected_revision":f.rev(),
            "external_key":key,"work":"W","evidence_type":"completion_report","level":"locally_verified",
            "summary":"Fixture report","locator":"report.json","sha256":awr_source::fingerprint(&bytes).trim_start_matches("sha256:"),
            "source_sha":SHA,"command":valid["command"],"scope":valid["scope"],"verified_at":valid["verified_at"]})).await);
        let before = f.logical_state();
        let mut args = action(&f, sid, "complete");
        args["completion"] = json!({"version":1,"source_sha":SHA,"acceptance":[{"criterion":CRITERION,"evidence":[key]}]});
        let rejected = error(
            call(&client, "awr_work_transition", args).await,
            "EvidenceMissing",
        );
        assert_eq!(preflight["details"], rejected["details"]);
        assert_eq!(f.logical_state(), before);
    }
    fs::write(
        f.root.join("report.json"),
        serde_json::to_vec(&valid).unwrap(),
    )
    .unwrap();
    let prepared = success(call(&client, "awr_completion_prepare", prepare).await);
    assert_eq!(prepared["verification_executed"], false);
    assert_eq!(prepared["completion_claimed"], false);
    let mut draft = prepared["evidence"].clone();
    draft["expected_revision"] = json!(f.rev());
    success(call(&client, "awr_evidence_record", draft).await);
    let mut args = action(&f, sid, "complete");
    args["completion"] = prepared["completion"].clone();
    let completed = success(call(&client, "awr_work_transition", args).await);
    assert_eq!(completed["event"]["event_type"], "work.completed");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn completion_requires_actual_bound_evidence_and_releases_only_the_owned_claim() {
    let f = Fixture::new();
    let started = f.session("W", true, None);
    let sid = started.session.id;
    let other = f.session("NEXT", true, None);
    let client = f.client().await;
    let mut progress = action(&f, sid, "progress");
    progress["next_action"] = json!("Review completed analysis");
    success(call(&client, "awr_work_transition", progress).await);
    let before = f.logical_state();
    error(
        call(&client, "awr_work_transition", action(&f, sid, "complete")).await,
        "EvidenceMissing",
    );
    let mut args = action(&f, sid, "complete");
    args["completion"] = json!({"version":1,"source_sha":SHA,"acceptance":[{"criterion":CRITERION,"evidence":["E"]}]});
    error(
        call(&client, "awr_work_transition", args.clone()).await,
        "NotFound",
    );
    assert_eq!(f.logical_state(), before);
    let report = json!({"version":1,"work_item":"W","source_sha":SHA,"command":"review customer analysis","scope":["W"],"verified_at":now_millis().unwrap(),"checks":[{"name":"review and delivery","passed":true,"details":"Reviewed the fixture analysis and receipt","criteria":[CRITERION]}]});
    let bytes = serde_json::to_vec(&report).unwrap();
    fs::write(f.root.join("report.json"), &bytes).unwrap();
    let digest = awr_source::fingerprint(&bytes)
        .trim_start_matches("sha256:")
        .to_owned();
    let recorded=success(call(&client,"awr_evidence_record",json!({"expected_revision":f.rev(),"external_key":"E","work":"W","evidence_type":"completion_report","level":"locally_verified","summary":"Reviewed the fixture analysis","locator":"report.json","sha256":digest,"source_sha":SHA,"command":"review customer analysis","scope":["W"],"verified_at":report["verified_at"]})).await);
    assert_eq!(recorded["validation_basis"], "caller_supplied_bindings");
    let before = f.logical_state();
    fs::write(f.root.join("report.json"), "changed report").unwrap();
    args["expected_revision"] = json!(f.rev());
    let failed = call(&client, "awr_work_transition", args.clone()).await;
    assert_eq!(failed.is_error, Some(true));
    assert_eq!(f.logical_state(), before);
    fs::write(f.root.join("report.json"), &bytes).unwrap();
    args["expected_revision"] = json!(f.rev());
    let result = success(call(&client, "awr_work_transition", args).await);
    assert_eq!(result["event"]["event_type"], "work.completed");
    assert_eq!(
        result["event"]["payload"]["released_claim_ids"],
        json!([started.claim.unwrap().id])
    );
    let (store, p) = f.store();
    assert_eq!(
        store.work_item(p.id, "W").unwrap().item.status,
        WorkStatus::Completed
    );
    assert_eq!(
        store.session(p.id, other.session.id).unwrap().status,
        "active"
    );
    assert_eq!(
        store
            .work_readiness(p.id, "NEXT", None, now_millis().unwrap())
            .unwrap()
            .active_claims[0]
            .id,
        other.claim.unwrap().id
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn generic_events_are_bounded_reserved_and_branch_bound_and_commands_are_inert() {
    let f = Fixture::new();
    let (mut store, p) = f.store();
    let created = awr_runtime::create_branch(
        &mut store,
        &f.root,
        &awr_runtime::CreateBranchRequest {
            name: "review".into(),
            parent: Some("main".into()),
            git_ref: None,
            expected_revision: p.project_revision,
            actor: "fixture".into(),
            reason: "Review isolated work".into(),
        },
    )
    .unwrap();
    drop(store);
    let bid = created.0.id;
    let client = f.client().await;
    let before = f.logical_state();
    error(call(&client,"awr_event_append",json!({"expected_revision":f.rev(),"event_type":"work.completed","summary":"Bypass completion"})).await,"InvalidInput");
    assert_eq!(f.logical_state(), before);
    let recorded=success(call(&client,"awr_event_append",json!({"expected_revision":f.rev(),"work":"W","branch":"review","event_type":"work.observed","importance":"critical","summary":"Review found a useful next step","payload":{"body":"UNINDEXED_PAYLOAD_SENTINEL"}})).await);
    assert_eq!(recorded["event"]["branch_id"], json!(bid));
    let before = f.logical_state();
    let context = success(
        call(
            &client,
            "awr_context_compile",
            json!({"work":"W","branch":"review","detached":true}),
        )
        .await,
    );
    assert!(
        context["work_context"]["rendered_context"]
            .as_str()
            .unwrap()
            .contains("Review found a useful next step")
    );
    let main = success(
        call(
            &client,
            "awr_context_compile",
            json!({"work":"W","branch":"main","detached":true}),
        )
        .await,
    );
    assert!(
        !serde_json::to_string(&main)
            .unwrap()
            .contains("Review found a useful next step")
    );
    let search = success(
        call(
            &client,
            "awr_search",
            json!({"text":"UNINDEXED_PAYLOAD_SENTINEL"}),
        )
        .await,
    );
    assert!(search["hits"].as_array().unwrap().is_empty());
    assert_eq!(f.logical_state(), before);
    let output = f.root.join("must-not-execute");
    success(call(&client,"awr_evidence_record",json!({"expected_revision":f.rev(),"external_key":"observation","work":"W","branch":"review","evidence_type":"note","level":"implemented","summary":"Record an observation","locator":"unread-report.json","scope":["W"],"command":format!("touch {}",output.display())})).await);
    assert!(!output.exists());
    let before = f.logical_state();
    error(call(&client,"awr_evidence_record",json!({"expected_revision":f.rev(),"external_key":"observation","work":"W","branch":"review","evidence_type":"note","level":"implemented","summary":"Duplicate","locator":"unread-report.json","scope":["W"]})).await,"SourceConflict");
    assert_eq!(f.logical_state(), before);
    client.cancel().await.unwrap();
}

#[test]
fn snapshot_limit_and_startup_do_not_initialize_or_modify_a_project() {
    let f = Fixture::new();
    let before = f.logical_state();
    let (store, _) = f.store();
    assert!(store.memory_snapshot(1).is_err());
    let snapshot = store.memory_snapshot(256 * 1024 * 1024).unwrap();
    assert_eq!(
        snapshot.project_by_root(&f.root).unwrap().project_revision,
        f.rev()
    );
    assert_eq!(f.logical_state(), before);
    let empty = f.root.join("empty");
    fs::create_dir(&empty).unwrap();
    assert!(awr_mcp::AwrServer::open(&empty).is_ok());
    assert!(!empty.join(".awr").exists());
}

#[tokio::test]
async fn uninitialized_mcp_project_returns_intake_guidance_without_creating_state() {
    let root = std::env::temp_dir().join(format!("awr-mcp-empty-{}", Id::new()));
    fs::create_dir(&root).unwrap();
    let f = Fixture {
        root: root.canonicalize().unwrap(),
    };
    let client = f.client().await;
    let status = error(
        call(&client, "awr_project_status", json!({})).await,
        "NotFound",
    );
    assert_eq!(status["organization"]["state"], "not_initialized");
    assert_eq!(status["organization"]["business_execution_ready"], false);
    assert_eq!(status["takeover"]["project"]["state"], "discovered");
    assert_eq!(
        status["takeover"]["guidance"]["basis"]["goal_inferred"],
        false
    );
    assert_eq!(
        status["takeover"]["guidance"]["next_action"]["argv"][3],
        "init"
    );
    assert_eq!(
        status["takeover"]["guidance"]["recheck"]["argv"][4],
        "inspect"
    );
    assert!(status["total"].is_null());
    assert!(
        status["organization"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "sources")
    );
    assert!(!f.root.join(".awr").exists());
    error(call(&client,"awr_work_transition",json!({"action":"progress","work":"W","session":Id::new(),"expected_revision":0,"reason":"Record current progress","next_action":"Continue the task"})).await,"NotFound");
    assert!(!f.root.join(".awr").exists());
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn mutation_source_refresh_preserves_human_edits_and_requires_a_reviewed_revision() {
    for name in [
        "awr_event_append",
        "awr_evidence_record",
        "awr_work_transition",
    ] {
        let f = Fixture::new();
        let started = f.session("W", true, None);
        let client = f.client().await;
        let revision = f.rev();
        let human = WORK.replace("Draft the analysis", "Preserve this human source edit");
        fs::write(f.root.join("work.yaml"), &human).unwrap();
        let args = match name {
            "awr_event_append" => {
                json!({"expected_revision":revision,"event_type":"work.observed","summary":"Candidate observation"})
            }
            "awr_evidence_record" => {
                json!({"expected_revision":revision,"external_key":"candidate","work":"W","evidence_type":"note","level":"implemented","summary":"Candidate note","locator":"report.json","scope":["W"]})
            }
            _ => {
                json!({"expected_revision":revision,"work":"W","session":started.session.id,"action":"progress","reason":"Advance reviewed work","next_action":"Review the draft"})
            }
        };
        if name == "awr_work_transition" {
            error(call(&client, name, args).await, "SourceConflict");
            assert_eq!(f.rev(), revision);
            error(
                call(&client, "awr_project_status", json!({})).await,
                "SourceStale",
            );
            f.reindex();
        } else {
            error(call(&client, name, args).await, "RevisionConflict");
        }
        assert_eq!(fs::read_to_string(f.root.join("work.yaml")).unwrap(), human);
        assert!(f.rev() > revision);
        let (store, p) = f.store();
        let work = store.work_item(p.id, "W").unwrap();
        assert_eq!(work.item.status, WorkStatus::Ready);
        assert_eq!(work.item.next_action, "Preserve this human source edit");
        assert!(store.evidence(p.id, "candidate").is_err());
        success(call(&client, "awr_project_status", json!({})).await);
        client.cancel().await.unwrap();
    }
}

#[tokio::test]
async fn legacy_stdio_negotiation_keeps_protocol_stdout_and_clean_eof() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let f = Fixture::new();
    let before = f.logical_state();
    let mut child = Command::new(env!("CARGO_BIN_EXE_awr-mcp"))
        .arg("--project")
        .arg(&f.root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"legacy-fixture","version":"1"}}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"awr_project_status","arguments":{}}}),
    ];
    for request in requests {
        input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        input.flush().await.unwrap();
        let mut line = String::new();
        timeout(Duration::from_secs(20), output.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], request["id"]);
        assert!(reply.get("error").is_none(), "{reply}");
        match request["id"].as_i64().unwrap() {
            1 => {
                assert_eq!(reply["result"]["protocolVersion"], "2025-11-25");
                input
                    .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
                    .await
                    .unwrap();
                input.flush().await.unwrap();
            }
            2 => assert_eq!(
                reply["result"]["tools"].as_array().unwrap().len(),
                awr_mcp::domains::DOMAINS.len()
            ),
            _ => assert_eq!(reply["result"]["structuredContent"]["read_only"], true),
        }
    }
    drop(input);
    assert!(
        timeout(Duration::from_secs(10), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert_eq!(f.logical_state(), before);
}

#[tokio::test]
async fn two_level_progressive_disclosure_shrinks_startup_and_routes_children() {
    let f = Fixture::new();
    let client = f.client().await;
    // Level 1: only bounded domains are advertised by default.
    let tools = client.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), awr_mcp::domains::DOMAINS.len());
    for tool in &tools {
        assert!(awr_mcp::domains::is_public_domain(&tool.name));
    }
    let advertised = serde_json::to_vec(&tools).unwrap().len();
    assert!(
        advertised < 8192,
        "level-1 catalog must stay bounded: {advertised}"
    );
    // Level 2: empty discovery returns exact child names and schemas.
    let manifest = success(call(&client, "awr_query", json!({})).await);
    assert_eq!(manifest["mode"], "manifest");
    assert_eq!(manifest["domain"], "awr_query");
    assert_eq!(manifest["child_total"], 4);
    let names: Vec<&str> = manifest["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "awr_project_status",
            "awr_work_ready",
            "awr_work_get",
            "awr_search"
        ]
    );
    assert!(manifest["children"][0]["input_schema"]["properties"].is_object());
    // Level 3: child execution routes through the domain entry.
    let ready = success(
        call(
            &client,
            "awr_query",
            json!({"child_tool":"awr_work_ready","arguments":{}}),
        )
        .await,
    );
    assert_eq!(ready["ready_total"], 2);
    // Integrated hosts may still call the flat child name directly.
    let direct = success(call(&client, "awr_work_ready", json!({})).await);
    assert_eq!(direct["ready_total"], 2);
    // Child names outside the domain are rejected without dispatch.
    let error = timeout(
        Duration::from_secs(30),
        client.call_tool(
            CallToolRequestParams::new("awr_query").with_arguments(
                json!({"child_tool":"awr_session_start","arguments":{}})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        ),
    )
    .await
    .unwrap();
    assert!(error.is_err());
    assert!(
        error
            .unwrap_err()
            .to_string()
            .contains("child_tool is not a member"),
        "expected membership rejection"
    );
}

#[tokio::test]
async fn governed_claims_over_mcp_need_a_current_decision_and_reads_report_the_state() {
    let f = Fixture::new();
    fs::write(
        f.root.join(".awr/project.toml"),
        MANIFEST.replace(
            "adapter='yaml-ledger-v1'\n",
            "adapter='yaml-ledger-v1'\n[sources.options.admission_policy]\nversion=1\nmode='governed_enforce'\nscope='all'\n",
        ),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let shown = success(call(&client, "awr_work_get", json!({"work":"NEXT"})).await);
    assert_eq!(shown["work"]["admission"]["state"], "missing", "{shown}");
    assert_eq!(shown["work"]["admission"]["enforced"], true);
    // Starting a session that claims governed work is refused with the admission reason.
    let refused = error(
        call(
            &client,
            "awr_session_start",
            json!({"work":"NEXT","conversation":"conv-1","agent":"agent-n","provider":"fixture",
                   "model":"test","expected_revision":f.rev(),"claim":true}),
        )
        .await,
        "AdmissionRequired",
    );
    let details = refused
        .get("details")
        .or_else(|| refused["error"].get("details"))
        .unwrap();
    assert_eq!(details["reason"], "admission_missing", "{refused}");
    // Nothing was claimed by the refused start.
    let (store, project) = f.store();
    assert!(
        store
            .work_readiness(project.id, "NEXT", None, 0)
            .unwrap()
            .active_claims
            .is_empty()
    );
    // A session without a claim is still available for reading and recovery.
    let (mut store, project) = f.store();
    let started = store
        .start_session(
            project.id,
            project.project_revision,
            SessionDraft {
                work_item_key: Some("NEXT".into()),
                agent_id: "agent-n".into(),
                provider: "fixture".into(),
                model: "test".into(),
                branch_id: None,
                claim: false,
                claim_ttl_ms: None,
            },
        )
        .unwrap();
    assert!(started.0.claim.is_none());
}

#[tokio::test]
async fn admission_is_recorded_over_mcp_and_then_admits_the_claim_exactly_once() {
    let f = Fixture::new();
    fs::write(
        f.root.join(".awr/project.toml"),
        MANIFEST.replace(
            "adapter='yaml-ledger-v1'\n",
            "adapter='yaml-ledger-v1'\n[sources.options.admission_policy]\nversion=1\nmode='governed_enforce'\nscope='all'\n",
        ),
    )
    .unwrap();
    let decision = "---\n{\"id\":\"scope\",\"status\":\"accepted\",\"affected_keys\":[\"*\"]}\n---\n# Scope\n\n## Decision\nThe first release is local only.\n";
    fs::write(f.root.join("decisions/scope.md"), decision).unwrap();
    let pin = awr_source::fingerprint(decision.as_bytes());
    let outcome = "Users keep their input when saving fails";
    let ledger = json!({
        "goals": [{"id": "G", "title": "Safe saving", "status": "active", "success_criteria": [outcome]}],
        "work_items": [{"id": "R", "title": "Research failure modes", "status": "planned", "goal": "G",
            "acceptance": ["The failure modes are listed"], "next_action": "Investigate",
            "definition": {"version": 1, "purpose": "research",
                "intent": [{"role": "user_decision", "decision": "scope", "source_fingerprint": pin}],
                "contributes": [{"goal": "G", "outcome": outcome, "claim": "Maps the failure modes", "by": "agent-a"}],
                "granularity": {"judgment": "independent_result", "reason": "One answer a reviewer can judge", "by": "agent-a"},
                "deliverable": "A list of failure modes with their limits"}}]
    });
    fs::write(
        f.root.join("work.yaml"),
        serde_json::to_vec_pretty(&ledger).unwrap(),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let start = |conversation: &str, agent: &str, claim: bool| {
        json!({"work":"R","conversation":conversation,"agent":agent,"provider":"fixture","model":"test",
               "expected_revision":f.rev(),"claim":claim})
    };
    // Without a decision the claim is refused with its own reason.
    let refused = error(
        call(
            &client,
            "awr_session_start",
            start("conv-w", "agent-w", true),
        )
        .await,
        "AdmissionRequired",
    );
    let details = refused
        .get("details")
        .or_else(|| refused["error"].get("details"))
        .unwrap();
    assert_eq!(details["reason"], "admission_missing", "{refused}");
    // A reviewer's session carries no claim, so it is available to decide.
    let reviewer = success(
        call(
            &client,
            "awr_session_start",
            start("conv-r", "reviewer", false),
        )
        .await,
    );
    let session = reviewer["session"]["id"].as_str().unwrap().to_string();
    let assessed = success(call(&client, "awr_work_assess", json!({"work":"R"})).await);
    let request = json!({"work":"R","session":session,"expected_revision":f.rev(),"request_key":"approve-1",
        "decision":"approved","contract_fingerprint":assessed["contract_fingerprint"],
        "judgment":{"contribution":"Advances the saving outcome","necessity":"The failure modes are unknown",
                    "alternatives":"Existing reports were checked","deliverable":"A list of failure modes",
                    "exit":"Stop when the list is reviewed","responsibility":"research-owner"}});
    let first = success(call(&client, "awr_work_admit", request.clone()).await);
    assert_eq!(first["already_recorded"], false, "{first}");
    assert_eq!(first["admission"]["state"], "approved");
    assert_eq!(first["completion_claimed"], false);
    // A replay of the same request returns the original receipt and records nothing new.
    let replay = success(call(&client, "awr_work_admit", request).await);
    assert_eq!(replay["already_recorded"], true, "{replay}");
    assert_eq!(replay["event"]["id"], first["event"]["id"]);
    // The decision now admits the claim.
    let claimed = success(
        call(
            &client,
            "awr_session_start",
            start("conv-w", "agent-w", true),
        )
        .await,
    );
    assert_eq!(claimed["claim"]["status"], "active", "{claimed}");
}

#[tokio::test]
async fn containment_is_recorded_over_mcp_and_then_admits_the_child_exactly_once() {
    let f = Fixture::new();
    fs::write(
        f.root.join(".awr/project.toml"),
        MANIFEST.replace(
            "adapter='yaml-ledger-v1'\n",
            "adapter='yaml-ledger-v1'\n[sources.options.admission_policy]\nversion=1\nmode='governed_enforce'\nscope='all'\n",
        ),
    )
    .unwrap();
    let decision = "---\n{\"id\":\"scope\",\"status\":\"accepted\",\"affected_keys\":[\"*\"]}\n---\n# Scope\n\n## Decision\nThe first release is local only.\n";
    fs::write(f.root.join("decisions/scope.md"), decision).unwrap();
    let pin = awr_source::fingerprint(decision.as_bytes());
    let outcome = "Users keep their input when saving fails";
    let ledger = json!({
        "goals": [{"id": "G", "title": "Safe saving", "status": "active", "success_criteria": [outcome]}],
        "work_items": [
            {"id": "P", "title": "Keep user input", "status": "planned", "goal": "G",
             "acceptance": ["Every save keeps the input"], "paths": ["crates/storage"], "next_action": "Split it"},
            {"id": "C1", "title": "Research failure modes", "status": "planned", "goal": "G",
             "acceptance": ["The failure modes are listed"], "paths": ["crates/storage/src"], "next_action": "Investigate",
             "definition": {"version": 1, "purpose": "research", "parent": "P",
                "intent": [{"role": "user_decision", "decision": "scope", "source_fingerprint": pin}],
                "contributes": [{"goal": "G", "outcome": outcome, "claim": "Maps the failure modes", "by": "agent-a"}],
                "granularity": {"judgment": "step_of_parent", "reason": "One step of the parent", "by": "agent-a"},
                "deliverable": "A list of failure modes with their limits"}}
        ]
    });
    fs::write(
        f.root.join("work.yaml"),
        serde_json::to_vec_pretty(&ledger).unwrap(),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let shown = success(call(&client, "awr_work_get", json!({"work":"P"})).await);
    assert_eq!(shown["work"]["containment"]["state"], "missing", "{shown}");
    assert_eq!(shown["work"]["containment"]["children"], json!(["C1"]));
    let change_set = shown["work"]["containment"]["current"]["change_set"].clone();
    let request = json!({"parent":"P","agent":"lead","expected_revision":f.rev(),"request_key":"approve-1",
        "decision":"approved","change_set_fingerprint":change_set,
        "judgment":{"contained_because":"The child only maps the failure modes of the saving path",
                    "reuse_checked":"No existing report covers them","out_of_scope_excluded":"Fixes are left to later work"}});
    let first = success(call(&client, "awr_work_contain", request.clone()).await);
    assert_eq!(first["already_recorded"], false, "{first}");
    assert_eq!(first["containment"]["state"], "approved");
    let replay = success(call(&client, "awr_work_contain", request).await);
    assert_eq!(replay["already_recorded"], true, "{replay}");
    assert_eq!(replay["event"]["id"], first["event"]["id"]);
    // The child still needs its own admission, then its claim goes through.
    let assessed = success(call(&client, "awr_work_assess", json!({"work":"C1"})).await);
    let admitted = success(
        call(
            &client,
            "awr_work_admit",
            json!({"work":"C1","agent":"lead","expected_revision":f.rev(),"request_key":"admit-c1","decision":"approved",
                   "contract_fingerprint":assessed["contract_fingerprint"],
                   "judgment":{"contribution":"Advances the saving outcome","necessity":"The failure modes are unknown",
                               "alternatives":"Existing reports were checked","deliverable":"A list of failure modes",
                               "exit":"Stop when the list is reviewed","responsibility":"research-owner"}}),
        )
        .await,
    );
    assert_eq!(admitted["admission"]["state"], "approved", "{admitted}");
    let claimed = success(
        call(
            &client,
            "awr_session_start",
            json!({"work":"C1","conversation":"conv-w","agent":"agent-w","provider":"fixture","model":"test",
                   "expected_revision":f.rev(),"claim":true}),
        )
        .await,
    );
    assert_eq!(claimed["claim"]["status"], "active", "{claimed}");
}

#[tokio::test]
async fn reassessment_is_recorded_over_mcp_for_an_outcome_the_host_cannot_tell() {
    let f = Fixture::new();
    fs::write(
        f.root.join(".awr/project.toml"),
        MANIFEST.replace(
            "adapter='yaml-ledger-v1'\n",
            "adapter='yaml-ledger-v1'\n[sources.options.admission_policy]\nversion=1\nmode='governed_enforce'\nscope='all'\n",
        ),
    )
    .unwrap();
    let decision = "---\n{\"id\":\"scope\",\"status\":\"accepted\",\"affected_keys\":[\"*\"]}\n---\n# Scope\n\n## Decision\nThe first release is local only.\n";
    fs::write(f.root.join("decisions/scope.md"), decision).unwrap();
    let pin = awr_source::fingerprint(decision.as_bytes());
    let outcome = "Users keep their input when saving fails";
    let ledger = json!({
        "goals": [{"id": "G", "title": "Safe saving", "status": "active", "success_criteria": [outcome]}],
        "work_items": [{"id": "R", "title": "Research failure modes", "status": "planned", "goal": "G",
            "acceptance": ["The failure modes are listed"], "next_action": "Investigate",
            "definition": {"version": 1, "purpose": "research",
                "intent": [{"role": "user_decision", "decision": "scope", "source_fingerprint": pin}],
                "contributes": [{"goal": "G", "outcome": outcome, "claim": "Maps the failure modes", "by": "agent-a"}],
                "granularity": {"judgment": "independent_result", "reason": "One answer a reviewer can judge", "by": "agent-a"},
                "deliverable": "A list of failure modes with their limits"}}]
    });
    fs::write(
        f.root.join("work.yaml"),
        serde_json::to_vec_pretty(&ledger).unwrap(),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let (mut store, project) = f.store();
    let session = store
        .start_session(
            project.id,
            project.project_revision,
            SessionDraft {
                work_item_key: Some("R".into()),
                agent_id: "agent-r".into(),
                provider: "fixture".into(),
                model: "test".into(),
                branch_id: None,
                claim: false,
                claim_ttl_ms: None,
            },
        )
        .unwrap()
        .0
        .session;
    drop(store);
    let quiet = success(call(&client, "awr_work_get", json!({"work":"R"})).await);
    assert!(quiet["work"].get("reassessment").is_none(), "{quiet}");
    // The host says it cannot tell how its last action ended.
    let assessed = success(call(&client, "awr_work_assess", json!({"work":"R"})).await);
    success(
        call(
            &client,
            "awr_work_manage",
            json!({"work":"R","session":session.id,"expected_revision":f.rev(),"request_key":"unknown-1",
                   "contract_fingerprint":assessed["contract_fingerprint"],
                   "observation":{"observed_at":now_millis().unwrap(),"note":"The connection dropped while the check ran","outcome_known":false}}),
        )
        .await,
    );
    let shown = success(call(&client, "awr_work_get", json!({"work":"R"})).await);
    assert_eq!(
        shown["work"]["reassessment"]["state"], "required",
        "{shown}"
    );
    assert_eq!(
        shown["work"]["reassessment"]["deviations"][0]["basis"],
        "host_reported"
    );
    let facts = shown["work"]["reassessment"]["current"]["facts_fingerprint"].clone();
    let request = json!({"work":"R","agent":"lead","expected_revision":f.rev(),"request_key":"wait-1",
        "decision":"wait","facts_fingerprint":facts,
        "judgment":{"reason":"The host will query the outcome before anything is retried",
                    "next_step":"Wait for the host to report the outcome",
                    "evidence_considered":"The host note about the dropped connection"}});
    let first = success(call(&client, "awr_work_reassess", request.clone()).await);
    assert_eq!(first["already_recorded"], false, "{first}");
    assert_eq!(first["reassessment"]["state"], "current");
    let replay = success(call(&client, "awr_work_reassess", request).await);
    assert_eq!(replay["already_recorded"], true, "{replay}");
    assert_eq!(replay["event"]["id"], first["event"]["id"]);
    let shown = success(call(&client, "awr_work_get", json!({"work":"R"})).await);
    assert_eq!(shown["work"]["reassessment"]["state"], "current", "{shown}");
}

#[tokio::test]
async fn a_gap_is_opened_and_closed_over_mcp_and_shown_with_what_it_puts_in_question() {
    let f = Fixture::new();
    fs::write(
        f.root.join(".awr/project.toml"),
        MANIFEST.replace(
            "adapter='yaml-ledger-v1'\n",
            "adapter='yaml-ledger-v1'\n[sources.options.admission_policy]\nversion=1\nmode='governed_enforce'\nscope='all'\n",
        ),
    )
    .unwrap();
    let decision = "---\n{\"id\":\"scope\",\"status\":\"accepted\",\"affected_keys\":[\"*\"]}\n---\n# Scope\n\n## Decision\nThe first release is local only.\n";
    fs::write(f.root.join("decisions/scope.md"), decision).unwrap();
    let pin = awr_source::fingerprint(decision.as_bytes());
    let outcome = "Users keep their input when saving fails";
    let ledger = json!({
        "goals": [{"id": "G", "title": "Safe saving", "status": "active", "success_criteria": [outcome]}],
        "work_items": [{"id": "R", "title": "Research failure modes", "status": "planned", "goal": "G",
            "acceptance": ["The failure modes are listed"], "next_action": "Investigate",
            "definition": {"version": 1, "purpose": "research",
                "intent": [{"role": "user_decision", "decision": "scope", "source_fingerprint": pin}],
                "contributes": [{"goal": "G", "outcome": outcome, "claim": "Maps the failure modes", "by": "agent-a"}],
                "granularity": {"judgment": "independent_result", "reason": "One answer a reviewer can judge", "by": "agent-a"},
                "deliverable": "A list of failure modes with their limits"}}]
    });
    fs::write(
        f.root.join("work.yaml"),
        serde_json::to_vec_pretty(&ledger).unwrap(),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let quiet = success(call(&client, "awr_work_get", json!({"work":"R"})).await);
    assert!(quiet["work"].get("gaps").is_none(), "{quiet}");
    let open = json!({"work":"R","agent":"lead","expected_revision":f.rev(),"request_key":"open-1",
        "gap_key":"offline","action":"open","route":"acceptance","resolution":"fact_lookup",
        "subject":"The criterion does not say what happens offline"});
    let first = success(call(&client, "awr_work_gap", open.clone()).await);
    assert_eq!(first["already_recorded"], false, "{first}");
    assert_eq!(first["gaps"]["open"], json!(["offline"]));
    let replay = success(call(&client, "awr_work_gap", open).await);
    assert_eq!(replay["already_recorded"], true, "{replay}");
    assert_eq!(replay["event"]["id"], first["event"]["id"]);
    let shown = success(call(&client, "awr_work_get", json!({"work":"R"})).await);
    assert_eq!(
        shown["work"]["gaps"]["suspensions"],
        json!([{"judgment":"admission","gaps":["offline"]}]),
        "{shown}"
    );
    let resolve = json!({"work":"R","agent":"lead","expected_revision":f.rev(),"request_key":"resolve-1",
        "gap_key":"offline","action":"resolve","outcome":"Offline saves are queued and replayed",
        "sources":["docs/offline.md"]});
    let closed = success(call(&client, "awr_work_gap", resolve).await);
    assert_eq!(closed["gaps"]["gaps"][0]["state"], "resolved", "{closed}");
    assert_eq!(closed["gaps"]["open"], json!([]));
    assert_eq!(closed["execution_started"], false);
}

#[tokio::test]
async fn a_finding_is_recorded_over_mcp_with_a_derived_severity_and_shown_with_the_work() {
    let f = Fixture::new();
    fs::write(
        f.root.join(".awr/project.toml"),
        MANIFEST.replace(
            "adapter='yaml-ledger-v1'\n",
            "adapter='yaml-ledger-v1'\n[sources.options.admission_policy]\nversion=1\nmode='governed_enforce'\nscope='all'\n",
        ),
    )
    .unwrap();
    let decision = "---\n{\"id\":\"scope\",\"status\":\"accepted\",\"affected_keys\":[\"*\"]}\n---\n# Scope\n\n## Decision\nThe first release is local only.\n";
    fs::write(f.root.join("decisions/scope.md"), decision).unwrap();
    let pin = awr_source::fingerprint(decision.as_bytes());
    let outcome = "Users keep their input when saving fails";
    let ledger = json!({
        "goals": [{"id": "G", "title": "Safe saving", "status": "active", "success_criteria": [outcome]}],
        "work_items": [{"id": "R", "title": "Research failure modes", "status": "planned", "goal": "G",
            "acceptance": ["The failure modes are listed"], "next_action": "Investigate",
            "definition": {"version": 1, "purpose": "research",
                "intent": [{"role": "user_decision", "decision": "scope", "source_fingerprint": pin}],
                "contributes": [{"goal": "G", "outcome": outcome, "claim": "Maps the failure modes", "by": "agent-a"}],
                "granularity": {"judgment": "independent_result", "reason": "One answer a reviewer can judge", "by": "agent-a"},
                "deliverable": "A list of failure modes with their limits"}}]
    });
    fs::write(
        f.root.join("work.yaml"),
        serde_json::to_vec_pretty(&ledger).unwrap(),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let quiet = success(call(&client, "awr_work_get", json!({"work":"R"})).await);
    assert!(quiet["work"].get("findings").is_none(), "{quiet}");
    let style = json!({"work":"R","agent":"reviewer","expected_revision":f.rev(),"request_key":"style-1",
        "finding_key":"style","action":"record","round":2,"summary":"Prefer shorter names"});
    let first = success(call(&client, "awr_work_finding", style.clone()).await);
    assert_eq!(first["already_recorded"], false, "{first}");
    assert_eq!(first["findings"]["findings"][0]["severity"], "non_blocking");
    let replay = success(call(&client, "awr_work_finding", style).await);
    assert_eq!(replay["already_recorded"], true, "{replay}");
    assert_eq!(replay["event"]["id"], first["event"]["id"]);
    let bug = json!({"work":"R","agent":"reviewer","expected_revision":f.rev(),"request_key":"bug-1",
        "finding_key":"bug","action":"record","round":1,"summary":"A failed save deletes the draft",
        "criterion":"The failure modes are listed",
        "counterexample":{"given":"the storage is read-only","when":"the user saves","then":"the draft is gone"}});
    let blocking = success(call(&client, "awr_work_finding", bug).await);
    assert_eq!(
        blocking["findings"]["findings"][1]["severity"], "blocking",
        "{blocking}"
    );
    assert_eq!(blocking["findings"]["open_blocking"], json!(["bug"]));
    let shown = success(call(&client, "awr_work_get", json!({"work":"R"})).await);
    assert_eq!(
        shown["work"]["findings"]["open_blocking"],
        json!(["bug"]),
        "{shown}"
    );
    assert_eq!(shown["work"]["findings"]["open_deferred"], json!(["style"]));
    let resolved = success(
        call(
            &client,
            "awr_work_finding",
            json!({"work":"R","agent":"reviewer","expected_revision":f.rev(),"request_key":"bug-2",
                   "finding_key":"bug","action":"resolve","resolution":"The fallback keeps the draft"}),
        )
        .await,
    );
    assert_eq!(
        resolved["findings"]["open_blocking"],
        json!([]),
        "{resolved}"
    );
}

#[tokio::test]
async fn the_governance_instruction_is_the_action_view_of_work_prepare_over_mcp() {
    let f = Fixture::new();
    fs::write(
        f.root.join(".awr/project.toml"),
        MANIFEST.replace(
            "adapter='yaml-ledger-v1'\n",
            "adapter='yaml-ledger-v1'\n[sources.options.admission_policy]\nversion=1\nmode='governed_enforce'\nscope='all'\n",
        ),
    )
    .unwrap();
    let decision = "---\n{\"id\":\"scope\",\"status\":\"accepted\",\"affected_keys\":[\"*\"]}\n---\n# Scope\n\n## Decision\nThe first release is local only.\n";
    fs::write(f.root.join("decisions/scope.md"), decision).unwrap();
    let pin = awr_source::fingerprint(decision.as_bytes());
    let outcome = "Users keep their input when saving fails";
    let ledger = json!({
        "goals": [{"id": "G", "title": "Safe saving", "status": "active", "success_criteria": [outcome]}],
        "work_items": [{"id": "R", "title": "Research failure modes", "status": "planned", "goal": "G",
            "acceptance": ["The failure modes are listed"], "next_action": "Investigate",
            "definition": {"version": 1, "purpose": "research",
                "intent": [{"role": "user_decision", "decision": "scope", "source_fingerprint": pin}],
                "contributes": [{"goal": "G", "outcome": outcome, "claim": "Maps the failure modes", "by": "agent-a"}],
                "granularity": {"judgment": "independent_result", "reason": "One answer a reviewer can judge", "by": "agent-a"},
                "deliverable": "A list of failure modes with their limits"}}]
    });
    fs::write(
        f.root.join("work.yaml"),
        serde_json::to_vec_pretty(&ledger).unwrap(),
    )
    .unwrap();
    f.reindex();
    let client = f.client().await;
    let prepare = json!({"work":"R","budget":12000,"response_view":"action"});
    // Without a decision the one instruction is to admit, in one call, and it is bounded.
    let prepared = success(call(&client, "awr_work_prepare", prepare.clone()).await);
    assert_eq!(
        prepared["guidance"]["when"], "Governed work has no admission decision",
        "{prepared}"
    );
    assert!(
        prepared["guidance"]["next_action"]
            .as_str()
            .unwrap()
            .contains("work admit")
    );
    assert!(serde_json::to_vec(&prepared["guidance"]).unwrap().len() <= 1024);
    // After the decision whatever instruction remains is no longer about admission.
    let reviewer = success(
        call(
            &client,
            "awr_session_start",
            json!({"work":"R","conversation":"conv-r","agent":"reviewer","provider":"fixture","model":"test",
                   "expected_revision":f.rev(),"claim":false}),
        )
        .await,
    );
    let session = reviewer["session"]["id"].as_str().unwrap().to_string();
    let assessed = success(call(&client, "awr_work_assess", json!({"work":"R"})).await);
    success(
        call(
            &client,
            "awr_work_admit",
            json!({"work":"R","session":session,"expected_revision":f.rev(),"request_key":"approve-1",
                   "decision":"approved","contract_fingerprint":assessed["contract_fingerprint"],
                   "judgment":{"contribution":"Advances the saving outcome","necessity":"The failure modes are unknown",
                               "alternatives":"Existing reports were checked","deliverable":"A list of failure modes",
                               "exit":"Stop when the list is reviewed","responsibility":"research-owner"}}),
        )
        .await,
    );
    let after = success(call(&client, "awr_work_prepare", prepare.clone()).await);
    assert!(
        !after["guidance"]["basis"]
            .as_str()
            .unwrap()
            .starts_with("admission_"),
        "{after}"
    );
}

const CLAIM_POLICY: &str =
    "version = 1\n\n[claims]\ndefault_ttl = \"4h\"\nrenew_on_activity = true\n";

/// `at` is about `from_now` milliseconds from now (the server took some time to answer).
fn about(at: Option<i64>, from_now: i64) -> bool {
    at.is_some_and(|at| (at - now_millis().unwrap() - from_now).abs() < 120_000)
}

fn claim_expiry(f: &Fixture, claim: &str) -> Option<i64> {
    rusqlite::Connection::open(f.db())
        .unwrap()
        .query_row(
            "SELECT expires_at FROM claims WHERE id=?1",
            [claim],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn a_claim_started_over_mcp_gets_the_project_default_unless_it_names_a_lifetime_or_none() {
    const HOUR: i64 = 3_600_000;
    for (extra, expected) in [
        (json!({}), Some(4 * HOUR)),
        (json!({"ttl_ms":600_000}), Some(600_000)),
        (json!({"no_expiry":true}), None),
    ] {
        let f = Fixture::new();
        fs::write(f.root.join(".awr/policy.toml"), CLAIM_POLICY).unwrap();
        let client = f.client().await;
        let mut args = json!({"work":"W","conversation":"policy","agent":"worker","provider":"fixture","model":"test","expected_revision":f.rev(),"claim":true});
        for (name, value) in extra.as_object().unwrap() {
            args[name] = value.clone();
        }
        let started = success(call(&client, "awr_session_start", args).await);
        let at = started["claim"]["expires_at"].as_i64();
        match expected {
            Some(from_now) => assert!(about(at, from_now), "{extra}: {started}"),
            None => assert!(at.is_none(), "{extra}: {started}"),
        }
        client.cancel().await.unwrap();
    }
    // A lifetime and none at once is refused, and so is none without a claim.
    let f = Fixture::new();
    let client = f.client().await;
    for extra in [
        json!({"claim":true,"ttl_ms":600_000,"no_expiry":true}),
        json!({"claim":false,"no_expiry":true}),
    ] {
        let mut args = json!({"work":"W","conversation":"policy","agent":"worker","provider":"fixture","model":"test","expected_revision":f.rev()});
        for (name, value) in extra.as_object().unwrap() {
            args[name] = value.clone();
        }
        error(
            call(&client, "awr_session_start", args).await,
            "InvalidInput",
        );
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_claim_acquired_over_mcp_gets_the_default_and_none_when_asked_for() {
    const HOUR: i64 = 3_600_000;
    let f = Fixture::new();
    fs::write(f.root.join(".awr/policy.toml"), CLAIM_POLICY).unwrap();
    let client = f.client().await;
    let started = success(
        call(
            &client,
            "awr_session_start",
            json!({"work":"W","conversation":"policy","agent":"worker","provider":"fixture","model":"test","expected_revision":f.rev()}),
        )
        .await,
    );
    let sid = started["session"]["id"].as_str().unwrap().to_string();
    let acquired = success(
        call(
            &client,
            "awr_session_claim",
            json!({"session":sid,"expected_revision":f.rev(),"action":"acquire"}),
        )
        .await,
    );
    assert!(
        about(acquired["claim"]["expires_at"].as_i64(), 4 * HOUR),
        "{acquired}"
    );
    let claim = acquired["claim"]["id"].as_str().unwrap().to_string();
    success(
        call(
            &client,
            "awr_session_claim",
            json!({"session":sid,"expected_revision":f.rev(),"action":"release","claim":claim}),
        )
        .await,
    );
    let unlimited = success(
        call(
            &client,
            "awr_session_claim",
            json!({"session":sid,"expected_revision":f.rev(),"action":"acquire","no_expiry":true}),
        )
        .await,
    );
    assert!(unlimited["claim"]["expires_at"].is_null(), "{unlimited}");
    // Releasing with a lifetime named is not a request that means anything.
    error(
        call(
            &client,
            "awr_session_claim",
            json!({"session":sid,"expected_revision":f.rev(),"action":"release","claim":unlimited["claim"]["id"],"no_expiry":true}),
        )
        .await,
        "InvalidInput",
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_checkpoint_and_a_transition_over_mcp_extend_the_claim_in_their_own_revision() {
    const HOUR: i64 = 3_600_000;
    let f = Fixture::new();
    fs::write(f.root.join(".awr/policy.toml"), CLAIM_POLICY).unwrap();
    let started = f.session("W", true, None);
    let sid = started.session.id;
    let claim = started.claim.unwrap().id.to_string();
    let client = f.client().await;
    assert!(claim_expiry(&f, &claim).unwrap() < now_millis().unwrap() + HOUR);
    let saved = success(
        call(
            &client,
            "awr_session_checkpoint",
            json!({"session":sid,"expected_revision":f.rev(),"agent":null,"context_hash":"a".repeat(64),"digest":"Progress so far","next_action":"Go on"}),
        )
        .await,
    );
    assert!(about(claim_expiry(&f, &claim), 4 * HOUR));
    assert_eq!(saved["project_revision"], json!(f.rev()));
    // Back to ten minutes; the transition extends it again, and its reply revision is the live one.
    rusqlite::Connection::open(f.db())
        .unwrap()
        .execute(
            "UPDATE claims SET expires_at=?1 WHERE id=?2",
            rusqlite::params![now_millis().unwrap() + 600_000, claim],
        )
        .unwrap();
    let mut transition = action(&f, sid, "progress");
    transition["next_action"] = json!("Review the draft analysis");
    transition["request_id"] = json!("policy-progress");
    let changed = success(call(&client, "awr_work_transition", transition).await);
    assert!(about(claim_expiry(&f, &claim), 4 * HOUR), "{changed}");
    assert_eq!(changed["project_revision"], json!(f.rev()), "{changed}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_claim_acquired_by_resume_over_mcp_gets_the_default_and_an_inherited_one_keeps_its_expiry()
 {
    const HOUR: i64 = 3_600_000;
    let f = Fixture::new();
    fs::write(f.root.join(".awr/policy.toml"), CLAIM_POLICY).unwrap();
    let client = f.client().await;
    let identity = |session: &Value, conversation: &str, extra: Value| {
        let mut args = json!({"session":session,"conversation":conversation,"agent":"worker","provider":"fixture","model":"test","expected_revision":f.rev()});
        for (name, value) in extra.as_object().unwrap() {
            args[name] = value.clone();
        }
        args
    };
    let started = success(
        call(
            &client,
            "awr_session_start",
            json!({"work":"W","conversation":"first","agent":"worker","provider":"fixture","model":"test","expected_revision":f.rev(),"claim":true,"ttl_ms":600_000}),
        )
        .await,
    );
    // Acquiring through resume is a new request for a claim: it gets the default lifetime.
    let acquired = success(
        call(
            &client,
            "awr_session_resume",
            identity(
                &started["session"]["id"],
                "second",
                json!({"claim":"acquire"}),
            ),
        )
        .await,
    );
    assert!(
        about(
            acquired["resumed"]["claim"]["expires_at"].as_i64(),
            4 * HOUR
        ),
        "{acquired}"
    );
    // ... or none when it asks for none.
    let unlimited = success(
        call(
            &client,
            "awr_session_resume",
            identity(
                &acquired["resumed"]["session"]["id"],
                "third",
                json!({"claim":"acquire","no_expiry":true}),
            ),
        )
        .await,
    );
    assert!(
        unlimited["resumed"]["claim"]["expires_at"].is_null(),
        "{unlimited}"
    );
    // Inheriting keeps the expiry the claim has; the default is neither applied nor renewed on the way.
    let held = now_millis().unwrap() + HOUR;
    rusqlite::Connection::open(f.db())
        .unwrap()
        .execute(
            "UPDATE claims SET expires_at=?1 WHERE id=?2",
            rusqlite::params![held, unlimited["resumed"]["claim"]["id"].as_str().unwrap()],
        )
        .unwrap();
    let inherited = success(
        call(
            &client,
            "awr_session_resume",
            identity(&unlimited["resumed"]["session"]["id"], "fourth", json!({})),
        )
        .await,
    );
    assert_eq!(
        inherited["resumed"]["claim"]["expires_at"],
        json!(held),
        "{inherited}"
    );
    client.cancel().await.unwrap();
}

fn record_report(f: &Fixture, work: &str, criterion: &str, key: &str) -> Value {
    let report = json!({"version":1,"work_item":work,"source_sha":SHA,"command":"review the delivery","scope":[work],"verified_at":now_millis().unwrap(),"checks":[{"name":"review and delivery","passed":true,"details":"Reviewed the fixture delivery and receipt","criteria":[criterion]}]});
    let bytes = serde_json::to_vec(&report).unwrap();
    let locator = format!("{key}.json");
    fs::write(f.root.join(&locator), &bytes).unwrap();
    json!({"expected_revision":f.rev(),"external_key":key,"work":work,"evidence_type":"completion_report","level":"locally_verified","summary":"Reviewed the fixture delivery","locator":locator,"sha256":awr_source::fingerprint(&bytes).trim_start_matches("sha256:"),"source_sha":SHA,"command":"review the delivery","scope":[work],"verified_at":report["verified_at"]})
}

#[tokio::test]
async fn a_completion_tells_how_to_close_the_session_and_can_end_it_in_the_same_request() {
    let f = Fixture::new();
    let first = f.session("W", true, None).session.id;
    let second = f.session("NEXT", true, None).session.id;
    let client = f.client().await;
    // The tool offers the argument, and only as a boolean.
    let manifest = success(call(&client, "awr_work", json!({})).await);
    let transition = manifest["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|child| child["name"] == "awr_work_transition")
        .unwrap();
    assert_eq!(
        transition["input_schema"]["properties"]["end_session"]["type"],
        json!(["boolean", "null"])
    );
    // The server states the closing convention in one short sentence.
    let instructions = client.peer_info().unwrap().instructions.clone().unwrap();
    assert!(instructions.contains("checkpoint and end the session"));
    assert!(instructions.contains("never complete work by editing status fields"));
    let sentence = instructions
        .split(". ")
        .find(|part| part.contains("checkpoint and end the session"))
        .unwrap();
    assert!(
        sentence.len() <= 200,
        "{} bytes: {sentence}",
        sentence.len()
    );
    for (work, session, criterion, key) in [
        ("W", first, CRITERION, "E-W"),
        ("NEXT", second, "Follow-up is available", "E-NEXT"),
    ] {
        let mut progress = action(&f, session, "progress");
        progress["work"] = json!(work);
        progress["next_action"] = json!("Review the delivery");
        success(call(&client, "awr_work_transition", progress).await);
        let draft = record_report(&f, work, criterion, key);
        success(call(&client, "awr_evidence_record", draft).await);
    }
    // Without the argument the call is the old one: the work is completed and the instruction says what to do next.
    let mut plain = action(&f, first, "complete");
    plain["completion"] = json!({"version":1,"source_sha":SHA,"acceptance":[{"criterion":CRITERION,"evidence":["E-W"]}]});
    let done = success(call(&client, "awr_work_transition", plain).await);
    assert_eq!(done["event"]["event_type"], "work.completed");
    assert!(
        done["close_out"]["next"]
            .as_str()
            .unwrap()
            .contains("session end")
    );
    assert!(awr_context::token_count(&done["close_out"].to_string()) <= 60);
    assert!(done.get("session_end").is_none());
    // Only a completion can end the session with it.
    let mut wrong = action(&f, second, "progress");
    wrong["work"] = json!("NEXT");
    wrong["next_action"] = json!("Still reviewing");
    wrong["end_session"] = json!(true);
    error(
        call(&client, "awr_work_transition", wrong).await,
        "InvalidInput",
    );
    // With it, the completion and the end of the session are one request.
    let mut ending = action(&f, second, "complete");
    ending["work"] = json!("NEXT");
    ending["end_session"] = json!(true);
    ending["completion"] = json!({"version":1,"source_sha":SHA,"acceptance":[{"criterion":"Follow-up is available","evidence":["E-NEXT"]}]});
    let done = success(call(&client, "awr_work_transition", ending).await);
    assert_eq!(done["event"]["event_type"], "work.completed");
    assert_eq!(done["session_end"]["status"], "ended");
    assert_eq!(
        done["session_end"]["completion_event_id"],
        done["event"]["id"]
    );
    assert!(done.get("close_out").is_none());
    let (store, project) = f.store();
    assert_eq!(store.session(project.id, second).unwrap().status, "ended");
    assert_eq!(store.session(project.id, first).unwrap().status, "active");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn joining_team_fences_personal_history_even_for_an_open_local_client() {
    let f = Fixture::new();
    let client = f.client().await;
    let before = f.logical_state();
    fs::write(
        f.root.join(".awr/team-binding.json"),
        json!({
            "authority_mode":"team_server", "project_key":"demo",
            "mcp_url":"https://team.example.invalid/v1/projects/demo/mcp",
            "credential_file":".awr/private.token"
        })
        .to_string(),
    )
    .unwrap();
    let status = success(call(&client, "awr_project_status", json!({})).await);
    assert_eq!(status["authority_mode"], "team_connected");
    assert!(!status.to_string().contains("private.token"));
    for (name, args) in [
        ("awr_work_prepare", json!({"work":"W"})),
        ("awr_context_compile", json!({})),
        ("awr_work_transition", json!({"work":"W"})),
    ] {
        let problem = error(call(&client, name, args).await, "RuleViolation");
        assert!(problem.to_string().contains("work.next"), "{problem}");
    }
    assert_eq!(f.logical_state(), before);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_reused_binding_never_reports_an_unmet_claim_request_as_success() {
    let f = Fixture::new();
    let client = f.client().await;
    let start = |claim: bool| {
        json!({"work":"W","conversation":"analysis","agent":"analyst","provider":"fixture",
               "model":"test","expected_revision":f.rev(),"claim":claim})
    };
    let opened = success(call(&client, "awr_session_start", start(false)).await);
    let session = &opened["session"]["id"];
    let rev = f.rev();
    let refused = error(
        call(&client, "awr_session_start", start(true)).await,
        "ClaimConflict",
    );
    assert!(
        refused.to_string().contains("awr_session_claim"),
        "{refused}"
    );
    assert_eq!(f.rev(), rev);
    let claimed = success(
        call(
            &client,
            "awr_session_claim",
            json!({"session":session,"action":"acquire","expected_revision":rev}),
        )
        .await,
    );
    let rev = f.rev();
    let reused = success(call(&client, "awr_session_start", start(true)).await);
    assert_eq!(reused["binding_reused"], true);
    assert_eq!(&reused["session"]["id"], session);
    assert_eq!(reused["claim"], claimed["claim"]);
    assert_eq!(f.rev(), rev);
    success(
        call(
            &client,
            "awr_session_end",
            json!({"session":session,"outcome":"interrupted","expected_revision":rev}),
        )
        .await,
    );
    let rev = f.rev();
    error(
        call(&client, "awr_session_start", start(true)).await,
        "InvalidTransition",
    );
    assert_eq!(f.rev(), rev);
    client.cancel().await.unwrap();
}
