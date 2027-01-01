#![cfg(feature = "pg-tests")]
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod fixture;
#[path = "../../awr-team-pg/tests/fixtures/review_actors.rs"]
mod review_actors;
use awr_server::service::{ProjectBinding, ServiceConfig};
use awr_team_pg::WorkstreamReadStore;
use fixture::*;
use rmcp::{
    RoleClient, ServiceExt,
    model::CallToolRequestParams,
    service::RunningService,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use std::time::Duration;

type Client = RunningService<RoleClient, ()>;

#[tokio::test]
async fn dependency_observation_discovery_is_read_only_and_matches_http_delivery_inspection() {
    let (_guard, admin, _, store) = setup().await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let query_tool = tools
        .iter()
        .find(|tool| tool.name == "awr_team_query")
        .unwrap();
    assert!(
        query_tool.input_schema["properties"]["op"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("dependencies.list"))
    );
    let q = json!({"protocol_version":1,"op":"dependencies.list","work_id":"c",
        "workstream_id":awr_core::Id::from(1).to_string(),"limit":1,"max_context_bytes":65536});
    let before: i64 = admin
        .query_one("SELECT count(*) FROM awr_team.events", &[])
        .await
        .unwrap()
        .get(0);
    let mcp = call(&client, "awr_team_query", q.clone(), false).await;
    let response = http()
        .post(format!("{}/one/query", server.url))
        .bearer_auth(A)
        .json(&q)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let http_result: Value = response.json().await.unwrap();
    assert_eq!(mcp["data"]["items"], http_result["data"]["items"]);
    assert_eq!(mcp["data"]["items"][0]["reason"], "permission_restricted");
    assert!(mcp["data"]["items"][0]["provider_title"].is_null());
    let inspect = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"delivery.inspect","work_id":"c"}),
        false,
    )
    .await;
    let mut edge = mcp["data"]["items"][0].clone();
    edge.as_object_mut().unwrap().remove("dependency_position");
    edge.as_object_mut().unwrap().remove("work_title");
    assert_eq!(inspect["data"]["delivery"]["dependencies"], json!([edge]));
    let mut invalid = q;
    invalid["session_id"] = json!("session-a");
    let refused = call(&client, "awr_team_query", invalid, true).await;
    assert_eq!(refused["code"], "InvalidInput");
    let after: i64 = admin
        .query_one("SELECT count(*) FROM awr_team.events", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(before, after);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_compact_catalog_client_lists_a_slim_command_tool_and_reads_every_contract_from_the_full_catalog()
 {
    let (_guard, _admin, _, store) = setup().await;
    let server = start(store).await;
    let full = connect(&server, "one", A).await.unwrap();
    let compact = connect_with_query(&server, "one", A, "catalog=compact")
        .await
        .unwrap();
    let full_tools = full.list_tools(Default::default()).await.unwrap().tools;
    let compact_tools = compact.list_tools(Default::default()).await.unwrap().tools;
    let command = |tools: &[rmcp::model::Tool]| {
        tools
            .iter()
            .find(|tool| tool.name == "awr_team_command")
            .unwrap()
            .clone()
    };
    for tools in [&full_tools, &compact_tools] {
        assert!(
            command(tools)
                .description
                .as_deref()
                .unwrap()
                .contains("delivery.reopen")
        );
    }
    assert!(command(&full_tools).input_schema.get("allOf").is_some());
    assert!(command(&compact_tools).input_schema.get("allOf").is_none());
    assert_eq!(
        full_tools.iter().map(|tool| &tool.name).collect::<Vec<_>>(),
        compact_tools
            .iter()
            .map(|tool| &tool.name)
            .collect::<Vec<_>>()
    );
    assert!(
        serde_json::to_vec(&*command(&compact_tools).input_schema)
            .unwrap()
            .len()
            < 64 * 1024
    );
    let compact_query = compact_tools
        .iter()
        .find(|tool| tool.name == "awr_team_query")
        .unwrap();
    assert!(
        compact_query
            .description
            .as_deref()
            .unwrap()
            .contains("protocol_version=1")
    );
    let missing = call(
        &compact,
        "awr_team_query",
        json!({"op":"capabilities"}),
        true,
    )
    .await;
    assert_eq!(missing["code"], "InvalidInput");
    assert_eq!(missing["invalid_field"], "/protocol_version");
    assert!(
        missing["action_guidance"]["next_action"]
            .as_str()
            .unwrap()
            .contains("protocol_version=1")
    );
    let request = json!({"protocol_version":1,"op":"capabilities"});
    let capabilities: Value = http()
        .post(format!("{}/one/query", server.url))
        .bearer_auth(A)
        .json(&request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(capabilities["identity"].is_object());
    for client in [&full, &compact] {
        let result = client
            .call_tool(
                CallToolRequestParams::new("awr_team_query")
                    .with_arguments(request.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert!(!result.is_error.unwrap_or(false));
        assert_eq!(result.content.len(), 1);
        let text = &result.content[0].as_text().unwrap().text;
        assert!(
            text.starts_with(r#"{"identity":"#),
            "viewer identity must come first"
        );
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), capabilities);
        assert_eq!(result.structured_content.as_ref(), Some(&capabilities));
        // Parsing alone can hide duplicate keys. Reordering the same compact
        // object must preserve its byte count, including all escaped values.
        assert_eq!(text.len(), serde_json::to_vec(&capabilities).unwrap().len());
    }

    // The exact operation input is read from the full catalog whichever view the client lists.
    for op in [
        "session.checkpoint",
        "evidence.submit",
        "task.assign",
        "work.rework.resolve",
        "delivery.reopen",
        "execution.prepare",
        "execution.report",
        "delivery.candidate.select",
    ] {
        let args = json!({"protocol_version":1,"tool":"awr_team_command","op":op});
        let from_compact = call(&compact, "awr_team_input_contract", args.clone(), false).await;
        let from_full = call(&full, "awr_team_input_contract", args, false).await;
        assert_eq!(from_compact, from_full, "{op}");
        if matches!(
            op,
            "execution.prepare" | "execution.report" | "delivery.candidate.select"
        ) {
            let guidance = from_compact["value_sources"].to_string();
            assert!(guidance.contains("authorized clean workspace"));
            assert!(guidance.contains("replay only your in-scope changes"));
            assert!(guidance.contains("required separate review"));
            assert_eq!(from_compact["usage"]["authority_granted"], false);
        }
    }
    // A profile that does not exist is refused when listing; it is never guessed.
    let odd = connect_with_query(&server, "one", A, "catalog=odd")
        .await
        .unwrap();
    assert!(odd.list_tools(Default::default()).await.is_err());
}

#[tokio::test]
async fn operation_input_contracts_project_the_live_catalog_without_dynamic_values() {
    let (_guard, _admin, _, store) = setup().await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let listed = client.list_tools(Default::default()).await.unwrap();
    let contract_tool = listed
        .tools
        .iter()
        .find(|tool| tool.name == "awr_team_input_contract")
        .unwrap();
    assert_eq!(
        contract_tool.annotations.as_ref().unwrap().read_only_hint,
        Some(true)
    );
    let command_tool = listed
        .tools
        .iter()
        .find(|tool| tool.name == "awr_team_command")
        .unwrap();
    let query_tool = listed
        .tools
        .iter()
        .find(|tool| tool.name == "awr_team_query")
        .unwrap();

    let checkpoint_result = client
        .call_tool(
            CallToolRequestParams::new("awr_team_input_contract").with_arguments(
                json!({"protocol_version":1,"tool":"awr_team_command","op":"session.checkpoint"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert!(!checkpoint_result.is_error.unwrap_or(false));
    assert!(serde_json::to_vec(&checkpoint_result).unwrap().len() < 32_768);
    let checkpoint = checkpoint_result.structured_content.unwrap();
    assert_eq!(checkpoint["protocol"], "awr-team-mcp-input-contract-v1");
    assert_eq!(
        checkpoint["schema_source"],
        "current tools/list inputSchema"
    );
    assert_eq!(
        checkpoint["schema"]["properties"]["op"]["const"],
        "session.checkpoint"
    );
    assert_eq!(
        checkpoint["schema"]["required"],
        command_tool.input_schema["required"]
    );
    assert_eq!(
        checkpoint["schema"]["properties"]["args"]["properties"]["client_info"]["properties"]["product"]
            ["type"],
        "string"
    );
    assert_eq!(
        checkpoint["schema"]["properties"]["args"]["properties"]["progress"]["properties"]["tests"]
            ["items"]["properties"]["outcome"]["enum"],
        json!(["passed", "failed", "not_run"])
    );
    assert_eq!(checkpoint["usage"]["dynamic_values_included"], false);
    assert_eq!(checkpoint["usage"]["authority_granted"], false);
    assert_eq!(checkpoint["execution_authorized"], false);

    let report_result = client
        .call_tool(
            CallToolRequestParams::new("awr_team_input_contract").with_arguments(
                json!({"protocol_version":1,"tool":"awr_team_command","op":"execution.report"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert!(!report_result.is_error.unwrap_or(false));
    assert!(serde_json::to_vec(&report_result).unwrap().len() < 32_768);
    let report = report_result.structured_content.unwrap();
    assert_eq!(
        report["schema"]["properties"]["args"]["properties"]["outcome"]["enum"],
        json!(["succeeded", "failed", "cancelled", "unknown"])
    );

    let claim = call(
        &client,
        "awr_team_input_contract",
        json!({"protocol_version":1,"tool":"awr_team_query","op":"claim.inspect"}),
        false,
    )
    .await;
    assert_eq!(
        claim["schema"]["required"],
        query_tool.input_schema["required"]
    );
    let constraints = claim["schema"]["allOf"].as_array().unwrap();
    assert!(
        constraints
            .iter()
            .any(|branch| branch["required"] == json!(["claim_id"]))
    );
    assert!(constraints.iter().any(|branch| {
        branch["anyOf"] == json!([{"required":["work_id"]},{"required":["session_id"]}])
    }));

    let unknown = call(
        &client,
        "awr_team_input_contract",
        json!({"protocol_version":1,"tool":"awr_team_command","op":"private-unknown-op"}),
        true,
    )
    .await;
    assert_eq!(unknown["code"], "UnsupportedOperation");
    assert_eq!(unknown["invalid_field"], "/op");
    assert!(unknown["next_step"].is_string());
    assert!(!unknown.to_string().contains("private-unknown-op"));
    assert!(serde_json::to_vec(&unknown).unwrap().len() < 1024);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn artifact_segments_reconstruct_exact_bytes_with_bounded_mcp_envelopes() {
    use base64::Engine;
    use sha2::Digest;
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let text = "line: \"雪🌱\" \\ tab\t\r\n".repeat(1200);
    let binary: Vec<u8> = (0..19001).map(|i| (i % 256) as u8).collect();
    for (case, bytes, budget) in [
        ("unicode", text.into_bytes(), 4096),
        ("binary", binary, 2047),
        ("empty", vec![], 1),
    ] {
        let args = json!({"session_id":"session-a","expected_session_version":"1",
            "payload":{"passed":true},"artifact_hex":bytes.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "dirty_tree":false});
        let submitted = call(
            &client,
            "awr_team_command",
            serde_json::to_value(command(
                &prepared(&client).await,
                &format!("segments-{case}"),
                "evidence.submit",
                args,
            ))
            .unwrap(),
            false,
        )
        .await;
        let digest = format!("{:x}", sha2::Sha256::digest(&bytes));
        assert_eq!(submitted["receipt"]["data"]["artifact_digest"], digest);
        let initial = json!({"protocol_version":1,"op":"artifact.segment","work_id":"a",
            "artifact_id":submitted["receipt"]["data"]["artifact_id"],"expected_sha256":digest,"max_context_bytes":budget});
        let mut query = initial.clone();
        let mut combined = Vec::new();
        let mut pages = 0;
        loop {
            let response = client
                .call_tool(
                    CallToolRequestParams::new("awr_team_query")
                        .with_arguments(query.as_object().unwrap().clone()),
                )
                .await
                .unwrap();
            assert!(!response.is_error.unwrap_or(false), "{response:?}");
            assert!(
                serde_json::to_vec(&response).unwrap().len()
                    <= awr_team_pg::WorkstreamQuery::MAX_ARTIFACT_SEGMENT_WIRE_BYTES
            );
            let value = response.structured_content.as_ref().unwrap();
            let data = &value["data"];
            assert_eq!(data["range"]["start"], combined.len());
            let part = base64::engine::general_purpose::STANDARD
                .decode(data["content_base64"].as_str().unwrap())
                .unwrap();
            assert!(part.len() <= budget);
            assert_eq!(
                data["segment_sha256"],
                format!("{:x}", sha2::Sha256::digest(&part))
            );
            combined.extend(part);
            assert_eq!(data["range"]["end_exclusive"], combined.len());
            assert_eq!(data["byte_length"], bytes.len());
            assert_eq!(data["sha256"], digest);
            assert_eq!(data["execution_authorized"], false);
            pages += 1;
            assert!(pages < 50);
            if data["end_of_artifact"] == true {
                assert!(data["next_query"].is_null());
                assert!(data["next_cursor"].is_null());
                break;
            }
            assert!(data["next_cursor"].is_string());
            query = data["next_query"].clone();
        }
        assert_eq!(combined, bytes);
        assert_eq!(format!("{:x}", sha2::Sha256::digest(&combined)), digest);
        assert_eq!(pages == 1, bytes.is_empty());
        // The old full read still returns the entire object, never a prefix.
        let mut full = initial.clone();
        full["op"] = json!("artifact.content");
        full.as_object_mut().unwrap().remove("max_context_bytes");
        let old = call(&client, "awr_team_query", full, false).await;
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            assert_eq!(old["data"]["text"], text);
        } else {
            assert_eq!(
                base64::engine::general_purpose::STANDARD
                    .decode(old["data"]["content_base64"].as_str().unwrap())
                    .unwrap(),
                bytes
            );
        }
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn artifact_segments_reauthorize_each_page_and_reject_stale_or_invalid_ranges() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let submitted = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "segment-boundary-evidence",
            "evidence.submit",
            json!({"session_id":"session-a","expected_session_version":"1",
            "payload":{"passed":true},"artifact_text":"abcdefghi","dirty_tree":false}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let initial = json!({"protocol_version":1,"op":"artifact.segment","work_id":"a",
        "artifact_id":submitted["receipt"]["data"]["artifact_id"],"expected_sha256":submitted["receipt"]["data"]["artifact_digest"],"max_context_bytes":3});
    let first = call(&client, "awr_team_query", initial.clone(), false).await;
    let next = first["data"]["next_query"].clone();
    let second = call(&client, "awr_team_query", next.clone(), false).await;
    assert_eq!(second["data"]["range"]["start"], 3);
    assert_eq!(
        second["data"],
        call(&client, "awr_team_query", next.clone(), false).await["data"]
    );
    let mut smaller_page = next.clone();
    smaller_page["max_context_bytes"] = json!(2);
    let smaller = call(&client, "awr_team_query", smaller_page, false).await;
    assert_eq!(
        smaller["data"]["range"],
        json!({"start":3,"end_exclusive":5})
    );
    assert_eq!(smaller["data"]["next_query"]["max_context_bytes"], 2);
    for (field, value) in [
        ("cursor", json!("bad")),
        ("expected_sha256", json!("f".repeat(64))),
        ("work_id", json!("b-private")),
        ("artifact_id", json!("missing")),
        ("max_context_bytes", json!(4097)),
    ] {
        let mut bad = next.clone();
        bad[field] = value;
        call(&client, "awr_team_query", bad, true).await;
    }
    for offset in [2_u64, 4, 9, u64::MAX] {
        let mut bad = next.clone();
        let mut cursor: Value = serde_json::from_str(bad["cursor"].as_str().unwrap()).unwrap();
        cursor["offset"] = json!(offset);
        bad["cursor"] = json!(cursor.to_string());
        call(&client, "awr_team_query", bad, true).await;
    }
    let artifact_id = submitted["receipt"]["data"]["artifact_id"]
        .as_str()
        .unwrap();
    admin
        .execute(
            "UPDATE awr_team.artifacts SET byte_length=byte_length+1 WHERE id=$1",
            &[&artifact_id],
        )
        .await
        .unwrap();
    call(&client, "awr_team_query", initial.clone(), true).await;
    admin
        .execute(
            "UPDATE awr_team.artifacts SET byte_length=byte_length-1 WHERE id=$1",
            &[&artifact_id],
        )
        .await
        .unwrap();
    admin.batch_execute("UPDATE awr_team.workstream_ownership SET ownership_version=ownership_version+1 WHERE work_id='a';
        UPDATE awr_team.workstream_snapshot_ownership SET ownership_version=ownership_version+1 WHERE work_id='a'").await.unwrap();
    call(&client, "awr_team_query", next.clone(), true).await;
    call(&client, "awr_team_query", initial.clone(), false).await;
    let mut no_digest = initial.clone();
    no_digest.as_object_mut().unwrap().remove("expected_sha256");
    let refused = call(&client, "awr_team_query", no_digest, true).await;
    assert_eq!(refused["invalid_field"], "/expected_sha256");
    admin.batch_execute("UPDATE awr_team.workstream_grants SET grant_version=grant_version+1 WHERE client_id='cli-a'").await.unwrap();
    call(&client, "awr_team_query", next.clone(), true).await;
    let fresh = call(&client, "awr_team_query", initial.clone(), false).await;
    admin.batch_execute("UPDATE awr_team.workstream_grants SET can_read=false,can_write=false,grant_version=grant_version+1 WHERE client_id='cli-a'").await.unwrap();
    let revoked = client
        .call_tool(
            CallToolRequestParams::new("awr_team_query")
                .with_arguments(fresh["data"]["next_query"].as_object().unwrap().clone()),
        )
        .await
        .unwrap_err();
    assert!(
        revoked.to_string().contains("HTTP 403 Forbidden"),
        "{revoked}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn shared_role_guidance_has_http_mcp_reconnect_and_revocation_parity() {
    let (_guard, admin, _db, store) = setup().await;
    enable_writes(&admin).await;
    admin.batch_execute("UPDATE awr_team.project_memberships SET assignment_grant=true WHERE actor_id='agent';
        INSERT INTO awr_team.review_rounds(tenant_id,project_id,id,work_id,round_index,bundle_hash,contract_hash,author_actor_id,state)
        SELECT tenant_id,project_id,'round-a',work_id,1,'bundle-a',contract_hash,'reviewer','open' FROM awr_team.work_contracts WHERE work_id='a'").await.unwrap();
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let caps = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"capabilities"}),
        false,
    )
    .await;
    assert_eq!(
        caps["work_guidance"]["optional_advice_in_context_hash"],
        false
    );
    let page = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.inbox"}),
        false,
    )
    .await;
    let expected = page["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["work_id"] == "a")
        .unwrap()["guidance"]
        .clone();
    assert_eq!(expected["code"], "review");
    for op in ["work.observe", "work.prepare", "work.snapshot"] {
        let args = json!({"protocol_version":1,"op":op,"work_id":"a","max_context_bytes":65536});
        let response = call(&client, "awr_team_query", args.clone(), false).await;
        let hint = if op == "work.snapshot" {
            &response["data"]["observation"]["guidance"]
        } else {
            &response["data"]["guidance"]
        };
        assert_eq!(hint, &expected);
        let via_http: Value = http()
            .post(format!("{}/one/query", server.url))
            .bearer_auth(A)
            .json(&args)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(via_http["data"]["guidance"], response["data"]["guidance"]);
    }
    call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.observe","work_id":"a","max_context_bytes":1}),
        true,
    )
    .await;
    client.cancel().await.unwrap();
    let resumed = connect(&server, "one", A).await.unwrap();
    let args = json!({"protocol_version":1,"op":"work.observe","work_id":"a"});
    let before = call(&resumed, "awr_team_query", args.clone(), false).await;
    assert_eq!(before["data"]["guidance"], expected);
    admin.batch_execute("UPDATE awr_team.workstream_grants SET can_write=false,grant_version=grant_version+1 WHERE client_id='cli-a'").await.unwrap();
    let after = call(&resumed, "awr_team_query", args, false).await;
    assert_eq!(after["data"]["guidance"]["code"], "inspect_only");
    assert_eq!(
        after["data"]["collaboration"],
        before["data"]["collaboration"]
    );
    resumed.cancel().await.unwrap();
}

struct Server {
    url: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn start(store: WorkstreamReadStore) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let config = ServiceConfig {
        version: 1,
        listen: address,
        allowed_hosts: vec![],
        allowed_web_origins: vec![],
        oauth: None,
        web_sso: None,
        projects: vec![
            ProjectBinding {
                key: "one".into(),
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
            },
            ProjectBinding {
                key: "other".into(),
                tenant_id: "other-tenant".into(),
                project_id: PROJECT.into(),
            },
        ],
    };
    let router = awr_server::service::router(config, address, store).unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    Server {
        url: format!("http://{address}/v1/projects"),
        task,
    }
}
fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}
async fn connect(server: &Server, alias: &str, token: &str) -> Result<Client, String> {
    let transport = StreamableHttpClientTransport::with_client(
        http(),
        StreamableHttpClientTransportConfig::with_uri(format!("{}/{alias}/mcp", server.url))
            .auth_header(token),
    );
    tokio::time::timeout(Duration::from_secs(10), ().serve(transport))
        .await
        .map_err(|_| "timeout".to_owned())?
        .map_err(|e| e.to_string())
}
async fn connect_with_query(
    server: &Server,
    alias: &str,
    token: &str,
    query: &str,
) -> Result<Client, String> {
    let transport = StreamableHttpClientTransport::with_client(
        http(),
        StreamableHttpClientTransportConfig::with_uri(format!(
            "{}/{alias}/mcp?{query}",
            server.url
        ))
        .auth_header(token),
    );
    tokio::time::timeout(Duration::from_secs(10), ().serve(transport))
        .await
        .map_err(|_| "timeout".to_owned())?
        .map_err(|e| e.to_string())
}
async fn call(client: &Client, name: &str, args: Value, error: bool) -> Value {
    let result = client
        .call_tool(
            CallToolRequestParams::new(name.to_owned())
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_eq!(result.is_error.unwrap_or(false), error, "{result:?}");
    result.structured_content.unwrap()
}
async fn prepared(client: &Client) -> Value {
    call(
        client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.prepare","work_id":"a"}),
        false,
    )
    .await
}

fn assert_session_end_rejection(
    response: &Value,
    reason: &str,
    action_fragment: &str,
    private_values: &[&str],
) {
    assert_eq!(response["code"], "RecoveryBlocked");
    assert_eq!(response["message"], "recovery blocked");
    assert_eq!(response["rejection"]["reason"], reason);
    assert_eq!(response["rejection"]["operation"], "session.end");
    assert_eq!(response["rejection"]["outcome"], "known_rejection");
    assert_eq!(response["rejection"].as_object().unwrap().len(), 4);
    assert_eq!(
        response["rejection"]["action_guidance"]
            .as_object()
            .unwrap()
            .len(),
        4
    );
    for field in ["when", "because", "action", "recheck_on"] {
        assert!(response["rejection"]["action_guidance"][field].is_string());
    }
    assert!(
        response["rejection"]["action_guidance"]["action"]
            .as_str()
            .unwrap()
            .contains(action_fragment)
    );
    assert!(serde_json::to_vec(response).unwrap().len() < 1024);
    assert!(!response.to_string().contains("command.inspect"));
    for private in private_values {
        assert!(!response.to_string().contains(private));
    }
}
fn rpc(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
}
fn raw(server: &Server, token: &str) -> reqwest::RequestBuilder {
    http()
        .post(format!("{}/one/mcp", server.url))
        .bearer_auth(token)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-03-26")
}

#[tokio::test]
async fn delegated_session_reads_match_http_and_mcp_and_recheck_revocation() {
    use awr_core::*;
    use awr_team_pg::AuthorizationStore;
    use std::collections::BTreeSet;

    let (_guard, admin, db, store) = setup().await;
    admin.batch_execute("UPDATE awr_team.actors SET kind='agent' WHERE tenant_id='reader-tenant' AND id='agent';
        INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status) VALUES('reader-tenant','reader-project','alice','Alice','active');
        INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status) VALUES('reader-tenant','reader-project','bind-agent','alice','agent','active');
        INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read)
        SELECT tenant_id,project_id,actor_id,'cli-a',workstream_id,authority_version,can_read FROM awr_team.workstream_grants WHERE client_id='cli-b';").await.unwrap();
    let authorizations =
        AuthorizationStore::from_config(common::with_app_role(&common::test_config(), &db));
    for (id, stream, created_at_ms) in [("alpha-read", 1, 1000), ("beta-read", 2, 1001)] {
        authorizations
            .issue(
                TENANT,
                PROJECT,
                &IssueAuthorizationRequest {
                    request_key: id.into(),
                    authorization: AgentAuthorization {
                        id: id.into(),
                        authorizer_person_id: PersonId::new("alice").unwrap(),
                        responsible_person_id: PersonId::new("alice").unwrap(),
                        subject_kind: ExecutionSubjectKind::Agent,
                        subject_id: "agent".into(),
                        client_id: "cli-a".into(),
                        session_id: None,
                        model_id: None,
                        scope: AuthorizationScope::Workstream {
                            project_id: PROJECT.into(),
                            workstream_id: Id::from(stream).to_string(),
                        },
                        actions: BTreeSet::from([AuthorizedAction::Inspect]),
                        expires_at_ms: None,
                        status: AuthorizationStatus::Active,
                        revoked_at_ms: None,
                        revoked_by: None,
                        verifiable_capabilities: vec![],
                        self_reported_skill_hints: vec![],
                        parent_authorization_id: None,
                        maintainer_person_id: None,
                        created_at_ms,
                        binding_id: Some("bind-agent".into()),
                    },
                },
            )
            .await
            .unwrap();
    }
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    for revoked in [false, true] {
        if revoked {
            authorizations
                .revoke(
                    TENANT,
                    PROJECT,
                    &RevokeAuthorizationRequest {
                        request_key: "revoke-beta".into(),
                        authorization_id: "beta-read".into(),
                        revoked_by: PersonId::new("alice").unwrap(),
                        revoked_at_ms: 2000,
                        reason: "Synthetic session-read revocation check".into(),
                    },
                )
                .await
                .unwrap();
        }
        for op in ["work.observe", "session.inspect"] {
            let args = json!({"protocol_version":1,"op":op,"session_id":"session-b"});
            let mcp = call(&client, "awr_team_query", args.clone(), revoked).await;
            let response = http()
                .post(format!("{}/one/query", server.url))
                .bearer_auth(A)
                .json(&args)
                .send()
                .await
                .unwrap();
            if revoked {
                assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
                assert_eq!(mcp, json!({"code":"Forbidden","message":"access denied"}));
                assert_eq!(response.json::<Value>().await.unwrap(), mcp);
            } else {
                assert_eq!(response.status(), reqwest::StatusCode::OK);
                let http: Value = response.json().await.unwrap();
                for read in [&mcp, &http] {
                    assert_eq!(read["selection_basis"], "session");
                    assert_eq!(read["workstream_id"], Id::from(2).to_string());
                    if op == "work.observe" {
                        assert_eq!(read["data"]["work_id"], "b-private");
                        assert_eq!(read["data"]["session"]["id"], "session-b");
                        assert_eq!(read["data"]["execution_authorized"], false);
                    } else {
                        assert_eq!(read["data"]["items"][0]["session_id"], "session-b");
                    }
                }
                let mut mcp_data = mcp["data"].clone();
                let mut http_data = http["data"].clone();
                mcp_data
                    .as_object_mut()
                    .unwrap()
                    .remove("observed_at_unix_ms");
                http_data
                    .as_object_mut()
                    .unwrap()
                    .remove("observed_at_unix_ms");
                assert_eq!(mcp_data, http_data);
            }
        }
    }
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_inbox_discovery_reconnect_and_http_reads_share_current_scoped_conditions() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships SET assignment_grant=true WHERE actor_id='agent'",
        )
        .await
        .unwrap();
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let schema = &tools
        .iter()
        .find(|t| t.name == "awr_team_query")
        .unwrap()
        .input_schema;
    assert!(
        schema["properties"]["op"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("work.inbox"))
    );
    let caps = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"capabilities"}),
        false,
    )
    .await;
    assert_eq!(caps["work_inbox"]["provider_webhook_required"], false);
    let args = json!({"protocol_version":1,"op":"work.inbox","limit":1,"max_context_bytes":16384});
    let page = call(&client, "awr_team_query", args.clone(), false).await;
    assert_eq!(page["data"]["items"][0]["guidance"]["code"], "assignment");
    assert!(!page.to_string().contains("b-private"));
    assert_eq!(page["data"]["execution_authorized"], false);
    let response = http()
        .post(format!("{}/one/query", server.url))
        .bearer_auth(A)
        .json(&args)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let via_http: Value = response.json().await.unwrap();
    assert_eq!(via_http["data"]["items"], page["data"]["items"]);
    let next = page["data"]["items"][0]["next_query"].clone();
    assert_eq!(
        call(&client, "awr_team_query", next, false).await["data"]["work_id"],
        "a"
    );
    let error = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.inbox","work_id":"a"}),
        true,
    )
    .await;
    assert!(!error.to_string().contains("PRIVATE NEXT ACTION"));
    client.cancel().await.unwrap();
    let resumed = connect(&server, "one", A).await.unwrap();
    assert_eq!(
        call(&resumed, "awr_team_query", args, false).await["data"]["items"],
        page["data"]["items"]
    );
    admin.batch_execute("UPDATE awr_team.workstream_grants SET can_write=false,grant_version=grant_version+1 WHERE client_id='cli-a'").await.unwrap();
    let now = call(
        &resumed,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.inbox"}),
        false,
    )
    .await;
    assert!(now["data"]["items"].as_array().unwrap().is_empty());
    let count: i64 = admin
        .query_one("SELECT count(*) FROM awr_team.claims", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
    resumed.cancel().await.unwrap();
}

#[tokio::test]
async fn task_assignment_acceptance_and_replay_share_http_mcp_responsibility() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships SET assignment_grant=true WHERE actor_id='agent'",
        )
        .await
        .unwrap();
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let command_tool = tools.iter().find(|t| t.name == "awr_team_command").unwrap();
    for op in [
        "task.assign",
        "task.accept_assignment",
        "task.claim_available",
    ] {
        assert!(
            command_tool.input_schema["properties"]["op"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!(op))
        );
    }
    let p = prepared(&client).await;
    let reservation = call(&client,"awr_team_command",serde_json::to_value(command(&p,"dispatch","task.assign",json!({
        "assignee_person_id":"agent","expected_responsibility_version":p["data"]["responsibility"]["version"]}))).unwrap(),false).await;
    assert_eq!(
        reservation["receipt"]["data"]["coordination_claim_acquired"],
        false
    );
    let p = prepared(&client).await;
    let request = serde_json::to_value(command(&p,"accept","task.accept_assignment",json!({
        "session_id":"session-a","expected_session_version":"1","expected_work_version":"0","ttl_seconds":60,
        "expected_responsibility_version":p["data"]["responsibility"]["version"],
        "assignment_request_key":p["data"]["responsibility"]["pending"]["transfer_request_key"]}))).unwrap();
    let response = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(A)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let accepted: Value = response.json().await.unwrap();
    assert_eq!(accepted["current_responsibility"]["owner"], "agent");
    assert!(accepted["current_responsibility"]["pending"].is_null());
    assert_eq!(accepted["execution_authorized"], false);
    let replay = call(&client, "awr_team_command", request, false).await;
    assert_eq!(replay["receipt"], accepted["receipt"]);
    assert_eq!(replay["replayed"], true);
    let count: i64 = admin
        .query_one("SELECT count(*) FROM awr_team.claims", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 1);
    client.cancel().await.unwrap();
    let resumed = connect(&server, "one", A).await.unwrap();
    let observed = call(
        &resumed,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.observe","work_id":"a"}),
        false,
    )
    .await;
    assert_eq!(
        observed["data"]["responsibility"]["owner_person_id"],
        "agent"
    );
    assert_eq!(
        observed["data"]["responsibility"]["relation"],
        "owned_by_me"
    );
    resumed.cancel().await.unwrap();
}

#[tokio::test]
async fn rejected_completion_has_http_mcp_parity_and_never_completes_work() {
    let (_guard, admin, _db, store) = setup().await;
    enable_writes(&admin).await;
    let before = prepare(&store, A, "a").await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();

    for (request, requested_policy, code) in [
        (
            "completion-policy-rejected",
            Some("ordinary_confirm"),
            "PolicyDowngrade",
        ),
        ("completion-evidence-rejected", None, "EvidenceInvalid"),
    ] {
        let mut args = json!({
            "session_id":"session-a", "expected_session_version":"1",
            "evidence_id":"missing-evidence", "context_complete":true
        });
        if let Some(policy) = requested_policy {
            args["requested_policy"] = json!(policy);
        }
        let envelope =
            serde_json::to_value(fixture::command(&before, request, "work.complete", args))
                .unwrap();
        let http = http()
            .post(format!("{}/one/command", server.url))
            .bearer_auth(A)
            .json(&envelope)
            .send()
            .await
            .unwrap();
        assert_eq!(http.status(), reqwest::StatusCode::CONFLICT, "{code}");
        let body = http.json::<Value>().await.unwrap();
        assert_eq!(body["code"], code);
        assert!(body.get("request_reserved").is_none());
        assert!(body.get("reservation_scope").is_none());
        assert!(body["next_step"].as_str().unwrap().len() > 0);
        assert!(body.to_string().len() < 700);

        // The identical rejected request remains a rejection across transports;
        // it must not acquire a success receipt or be presented as unavailable.
        let mcp = call(&client, "awr_team_command", envelope.clone(), true).await;
        assert_eq!(mcp, body);
        assert_eq!(
            call(&client, "awr_team_command", envelope, true).await,
            body
        );
    }

    let after = prepared(&client).await;
    assert_eq!(after["project_revision"], before["project_revision"]);
    let count: i64 = admin.query_one(
        "SELECT count(*) FROM awr_team.completion_receipts WHERE tenant_id=$1 AND project_id=$2 AND work_id='a'",
        &[&TENANT, &PROJECT],
    ).await.unwrap().get(0);
    assert_eq!(
        count, 0,
        "a diagnostic must not weaken the completion gates"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn numeric_command_versions_are_rejected_without_mutation_and_strings_succeed() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let before = prepared(&client).await;
    let request = serde_json::to_value(command(
        &before,
        "version-input-sentinel",
        "claim.acquire",
        json!({"session_id":"session-a","expected_session_version":"1",
            "expected_work_version":"0","ttl_seconds":60}),
    ))
    .unwrap();
    let post = |token: &str, input: &Value| {
        http()
            .post(format!("{}/one/command", server.url))
            .bearer_auth(token)
            .json(input)
            .send()
    };
    let counts_sql = "SELECT (SELECT count(*) FROM awr_team.claims),
        (SELECT count(*) FROM awr_team.operations),
        (SELECT count(*) FROM awr_team.checkpoints),
        (SELECT count(*) FROM awr_team.executions)";
    let baseline = admin.query_one(counts_sql, &[]).await.unwrap();
    for (nested, field, number) in [
        (true, "expected_session_version", 1),
        (true, "expected_work_version", 0),
        (false, "expected_project_revision", 1),
    ] {
        let mut invalid = request.clone();
        if nested {
            invalid["args"][field] = json!(number);
        } else {
            invalid[field] = json!(number);
        }
        let response = post(A, &invalid).await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        let error = call(&client, "awr_team_command", invalid, true).await;
        assert_eq!(response.json::<Value>().await.unwrap(), error);
        assert_eq!(error["code"], "InvalidInput");
        assert_eq!(error["request_reserved"], false, "{field}");
        assert_eq!(error["reservation_scope"], "this_attempt");
        assert_eq!(error["message"], "command fields or bounds are invalid");
        assert!(
            error["next_step"]
                .as_str()
                .unwrap()
                .contains("decimal strings")
        );
        for private in ["version-input-sentinel", "session-a", A] {
            assert!(!error.to_string().contains(private));
        }
        let audit = admin
            .query_one(
                "SELECT result, finished_at IS NOT NULL FROM awr_team.request_audit
                 WHERE action='claim.acquire' ORDER BY created_at DESC,id DESC LIMIT 1",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(audit.get::<_, String>(0), "failed");
        assert!(audit.get::<_, bool>(1));
        let after = admin.query_one(counts_sql, &[]).await.unwrap();
        for index in 0..4 {
            assert_eq!(after.get::<_, i64>(index), baseline.get::<_, i64>(index));
        }
        assert_eq!(
            prepared(&client).await["project_revision"],
            before["project_revision"]
        );
    }
    let denied = post(B, &request).await.unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);
    let denied: Value = denied.json().await.unwrap();
    assert_eq!(denied["code"], "Forbidden");
    assert!(denied.get("request_reserved").is_none());
    assert!(denied.get("reservation_scope").is_none());

    let receipt = call(&client, "awr_team_command", request.clone(), false).await;
    assert_eq!(receipt["receipt"]["data"]["state"], "active");
    assert_eq!(receipt["replayed"], false);
    assert!(receipt.get("request_reserved").is_none());
    assert!(receipt.get("reservation_scope").is_none());
    let committed = command_state(&admin).await;

    // A malformed retry did not reserve this call. The original receipt still exists.
    let mut invalid = request.clone();
    invalid["args"]["expected_work_version"] = json!(0);
    let response = post(A, &invalid).await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["code"], "InvalidInput");
    assert_eq!(error["request_reserved"], false);
    assert_eq!(error["reservation_scope"], "this_attempt");
    assert_eq!(command_state(&admin).await, committed);

    let response = post(A, &request).await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let replay: Value = response.json().await.unwrap();
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["receipt"], receipt["receipt"]);
    assert!(replay.get("request_reserved").is_none());
    assert!(replay.get("reservation_scope").is_none());
    assert_eq!(command_state(&admin).await, committed);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn missing_execution_prepare_session_binding_is_actionable_and_does_not_mutate() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let claimed = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "prepare-guidance-claim",
            "claim.acquire",
            json!({"session_id":"session-a","expected_session_version":"1",
                "expected_work_version":"0","ttl_seconds":60}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let claim = &claimed["receipt"]["data"];
    let before = prepared(&client).await;
    let counts_sql = "SELECT
        (SELECT count(*) FROM awr_team.executions WHERE tenant_id=$1 AND project_id=$2),
        (SELECT count(*) FROM awr_team.operations WHERE tenant_id=$1 AND project_id=$2),
        (SELECT count(*) FROM awr_team.events WHERE tenant_id=$1 AND project_id=$2),
        (SELECT project_revision FROM awr_team.projects WHERE tenant_id=$1 AND id=$2)";
    let baseline = admin
        .query_one(counts_sql, &[&TENANT, &PROJECT])
        .await
        .unwrap();
    let prepare_args = json!({
        "claim_id":claim["claim_id"],
        "expected_fence":claim["fence"],
        "expected_lease_version":claim["lease_version"],
        "expected_work_version":before["data"]["runtime"]["work_version"],
        "input_digest":"a".repeat(64),
        "declared_scope":["src"]
    });
    let missing = serde_json::to_value(command(
        &before,
        "prepare-missing-session-binding",
        "execution.prepare",
        prepare_args.clone(),
    ))
    .unwrap();

    let error = call(&client, "awr_team_command", missing, true).await;
    assert_eq!(error["code"], "InvalidInput");
    assert_eq!(
        error["message"],
        "args.session_id and args.expected_session_version are required for execution.prepare"
    );
    assert_eq!(
        error["next_step"],
        "Inspect your owned session with session.inspect or follow work.next resume, then retry with that session_id and its current session_version as a JSON decimal string."
    );
    let audit = admin
        .query_one(
            "SELECT result, finished_at IS NOT NULL FROM awr_team.request_audit
             WHERE action='execution.prepare' ORDER BY created_at DESC,id DESC LIMIT 1",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(audit.get::<_, String>(0), "failed");
    assert!(audit.get::<_, bool>(1));
    let after = admin
        .query_one(counts_sql, &[&TENANT, &PROJECT])
        .await
        .unwrap();
    for index in 0..4 {
        assert_eq!(after.get::<_, i64>(index), baseline.get::<_, i64>(index));
    }
    assert_eq!(
        prepared(&client).await["project_revision"],
        before["project_revision"]
    );

    let mut corrected_args = prepare_args;
    corrected_args["session_id"] = json!("session-a");
    corrected_args["expected_session_version"] = json!("1");
    let corrected = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &before,
            "prepare-corrected-session-binding",
            "execution.prepare",
            corrected_args,
        ))
        .unwrap(),
        false,
    )
    .await;
    assert_eq!(corrected["receipt"]["data"]["state"], "prepared");
    assert_eq!(corrected["receipt"]["data"]["session_id"], "session-a");
    assert_eq!(corrected["receipt"]["data"]["dispatched"], false);
    assert_eq!(corrected["receipt"]["execution_authorized"], false);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn missing_session_start_conversation_id_is_actionable_and_does_not_mutate() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let before = prepared(&client).await;
    let counts_sql = "SELECT
        (SELECT count(*) FROM awr_team.sessions WHERE tenant_id=$1 AND project_id=$2),
        (SELECT count(*) FROM awr_team.operations WHERE tenant_id=$1 AND project_id=$2),
        (SELECT count(*) FROM awr_team.events WHERE tenant_id=$1 AND project_id=$2),
        (SELECT project_revision FROM awr_team.projects WHERE tenant_id=$1 AND id=$2)";
    let baseline = admin
        .query_one(counts_sql, &[&TENANT, &PROJECT])
        .await
        .unwrap();
    let missing = serde_json::to_value(command(
        &before,
        "session-start-missing-conversation",
        "session.start",
        json!({}),
    ))
    .unwrap();

    let error = call(&client, "awr_team_command", missing, true).await;
    assert_eq!(error["code"], "InvalidInput");
    assert_eq!(
        error["message"],
        "args.conversation_id is required for session.start"
    );
    assert_eq!(
        error["next_step"],
        "Retry session.start with args.conversation_id set to a stable, nonempty host conversation, thread, or session identifier that is at most 128 UTF-8 bytes and contains no control characters."
    );
    let audit = admin
        .query_one(
            "SELECT result, finished_at IS NOT NULL FROM awr_team.request_audit
             WHERE action='session.start' ORDER BY created_at DESC,id DESC LIMIT 1",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(audit.get::<_, String>(0), "failed");
    assert!(audit.get::<_, bool>(1));
    let after = admin
        .query_one(counts_sql, &[&TENANT, &PROJECT])
        .await
        .unwrap();
    for index in 0..4 {
        assert_eq!(after.get::<_, i64>(index), baseline.get::<_, i64>(index));
    }
    assert_eq!(
        prepared(&client).await["project_revision"],
        before["project_revision"]
    );

    let corrected = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &before,
            "session-start-corrected",
            "session.start",
            json!({"conversation_id":"stable-host-thread"}),
        ))
        .unwrap(),
        false,
    )
    .await;
    assert_eq!(corrected["receipt"]["data"]["state"], "active");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn query_contract_diagnostics_match_http_and_mcp_and_corrected_reads_succeed() {
    let (_guard, admin, _, store) = setup_with_specs(vec![
        awr_team_pg::SourceFile {
            path: "docs/alpha.md".into(),
            bytes: b"Public acceptance specification\n".to_vec(),
        },
        awr_team_pg::SourceFile {
            path: "docs/private-beta.md".into(),
            bytes: b"Other stream specification\n".to_vec(),
        },
    ])
    .await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let submitted = call(&client, "awr_team_command", serde_json::to_value(command(
        &prepared(&client).await, "query-diagnostic-evidence", "evidence.submit",
        json!({"session_id":"session-a","expected_session_version":"1","payload":{},"artifact_text":"Public evidence\n","dirty_tree":false}),
    )).unwrap(), false).await;
    let before = prepared(&client).await;
    let counts_sql = "SELECT json_build_array((SELECT count(*) FROM awr_team.operations), (SELECT count(*) FROM awr_team.claims), (SELECT count(*) FROM awr_team.execution_receipts), (SELECT count(*) FROM awr_team.checkpoints))";
    let before_counts: Value = admin.query_one(counts_sql, &[]).await.unwrap().get(0);
    let cases = [
        (
            json!({"op":"work.next"}),
            "max_context_bytes",
            json!(65536),
            "unsupported_for_operation",
        ),
        (
            json!({"op":"evidence.inspect","work_id":"a","evidence_id":submitted["receipt"]["data"]["evidence_id"]}),
            "max_context_bytes",
            json!(65536),
            "unsupported_for_operation",
        ),
        (
            json!({"op":"completion.inspect","work_id":"a"}),
            "max_context_bytes",
            json!(65536),
            "unsupported_for_operation",
        ),
        (
            json!({"op":"source.content","source_path":"docs/alpha.md"}),
            "limit",
            json!(1),
            "unsupported_for_operation",
        ),
        (
            json!({"op":"source.content","source_path":"docs/alpha.md"}),
            "source_path",
            json!("../synthetic-private-value"),
            "relative_path",
        ),
        (
            json!({"op":"source.content","source_path":"docs/alpha.md"}),
            "max_context_bytes",
            json!(262145),
            "bounds",
        ),
        (
            json!({"op":"source.content","source_path":"docs/alpha.md"}),
            "expected_sha256",
            json!("synthetic-private-value"),
            "sha256_format",
        ),
        (json!({"op":"work.next"}), "limit", json!(101), "bounds"),
        (json!({"op":"work.next"}), "limit", json!(-1), "bounds"),
        (json!({"op":"work.next"}), "limit", json!(65536), "bounds"),
        (
            json!({"op":"work.list"}),
            "cursor",
            json!("synthetic-private-value".repeat(256)),
            "max_bytes",
        ),
        (
            json!({"op":"work.prepare","work_id":"a"}),
            "work_id",
            json!("synthetic-private-value".repeat(8)),
            "selector_format",
        ),
    ];
    for (mut corrected, field, value, constraint) in cases {
        corrected["protocol_version"] = json!(1);
        let mut invalid = corrected.clone();
        invalid[field] = value;
        let mcp = call(&client, "awr_team_query", invalid.clone(), true).await;
        let response = http()
            .post(format!("{}/one/query", server.url))
            .bearer_auth(A)
            .json(&invalid)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        assert_eq!(mcp, response.json::<Value>().await.unwrap());
        assert_eq!(mcp["code"], "InvalidInput");
        assert!(mcp.get("request_reserved").is_none());
        assert!(mcp.get("reservation_scope").is_none());
        assert_eq!(mcp["invalid_field"], format!("/{field}"));
        assert_eq!(mcp["constraint"], constraint);
        assert!(!mcp["action_guidance"]["basis"].is_null());
        for part in ["condition", "next_action", "recheck"] {
            assert!(!mcp["action_guidance"][part].as_str().unwrap().is_empty());
        }
        assert!(!mcp.to_string().contains("synthetic-private"));
        assert!(mcp.to_string().len() < 900);
        let mut read = call(&client, "awr_team_query", corrected.clone(), false).await;
        let response = http()
            .post(format!("{}/one/query", server.url))
            .bearer_auth(A)
            .json(&corrected)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let mut http: Value = response.json().await.unwrap();
        assert!(http.get("request_reserved").is_none());
        assert!(http.get("reservation_scope").is_none());
        // The HTTP and MCP reads are separate transactions; each list item's
        // per-read summary as-of times are their own measurement, so zero those
        // before comparing the payloads.
        for result in [&mut http, &mut read] {
            let count = result["data"]["items"]
                .as_array()
                .map(|a| a.len())
                .unwrap_or(0);
            for index in 0..count {
                for field in ["execution", "acceptance_count", "external_wait"] {
                    if let Some(time) = result
                        .pointer_mut(&format!(
                            "/data/items/{index}/summary/{field}/as_of_unix_ms"
                        ))
                        .filter(|v| v.is_i64())
                    {
                        *time = json!(0);
                    }
                }
            }
        }
        assert_eq!(http["data"], read["data"]);
    }
    // A syntactically valid selector does not confer access. Unregistered source
    // paths are refused before checking availability, preserving the same
    // boundary as private sources. Denials reveal no path or query guidance.
    for (token, input) in [
        (
            "synthetic-private-credential",
            json!({"protocol_version":1,"op":"work.next","max_context_bytes":65536}),
        ),
        (
            A,
            json!({"protocol_version":1,"op":"work.next","actor_id":"synthetic-private-value"}),
        ),
        (
            A,
            json!({"protocol_version":1,"op":"completion.inspect","work_id":"b-private"}),
        ),
        (
            A,
            json!({"protocol_version":1,"op":"source.content","source_path":"src/synthetic-private-value.rs"}),
        ),
        (
            A,
            json!({"protocol_version":1,"op":"source.content","source_path":"docs/private-beta.md"}),
        ),
    ] {
        let response = http()
            .post(format!("{}/one/query", server.url))
            .bearer_auth(token)
            .json(&input)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"code":"Forbidden","message":"access denied"})
        );
        if token == A {
            assert_eq!(
                call(&client, "awr_team_query", input, true).await["code"],
                "Forbidden"
            );
        }
    }
    assert_eq!(
        prepared(&client).await["project_revision"],
        before["project_revision"]
    );
    let after_counts: Value = admin.query_one(counts_sql, &[]).await.unwrap().get(0);
    assert_eq!(after_counts, before_counts);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn evidence_input_diagnostics_are_safe_and_identical_over_http_and_mcp() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let before = prepared(&client).await;
    let args = json!({"session_id":"session-a","expected_session_version":"1",
        "payload":{},"artifact_text":"Measured report\r\n","dirty_tree":false});
    let body = serde_json::to_value(command(
        &before,
        "rejected-evidence",
        "evidence.submit",
        args,
    ))
    .unwrap();
    let cases = [
        ("missing", "/args/dirty_tree", "required"),
        ("extra", "/args", "unexpected_field"),
        ("type", "/args/dirty_tree", "type"),
        ("version", "/args/expected_session_version", "pattern"),
        ("header", "/expected_project_revision", "type"),
    ];
    for (case, field, constraint) in cases {
        let mut input = body.clone();
        match case {
            "missing" => {
                input["args"].as_object_mut().unwrap().remove("dirty_tree");
            }
            "extra" => {
                input["args"]["synthetic-secret-key"] = json!("synthetic-secret-value");
            }
            "type" => {
                input["args"]["dirty_tree"] = json!("synthetic-secret-value");
            }
            "version" => {
                input["args"]["expected_session_version"] = json!("synthetic-secret-value");
            }
            "header" => {
                input["expected_project_revision"] = json!(1);
            }
            _ => unreachable!(),
        }
        let mcp = call(&client, "awr_team_command", input.clone(), true).await;
        let response = http()
            .post(format!("{}/one/command", server.url))
            .bearer_auth(A)
            .json(&input)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        let http: Value = response.json().await.unwrap();
        assert_eq!(mcp, http);
        assert_eq!(mcp["code"], "InvalidInput");
        assert_eq!(mcp["invalid_field"], field);
        assert_eq!(mcp["constraint"], constraint);
        assert!(!mcp.to_string().contains("synthetic-secret"));
        assert!(mcp.to_string().len() < 1024);
    }
    for (op, selector) in [
        ("claim.inspect", "claim_id"),
        ("review.inspect", "review_round_id"),
        ("evidence.inspect", "evidence_id"),
    ] {
        let input = json!({"protocol_version":1,"op":op,"work_id":"a"});
        let mcp = call(&client, "awr_team_query", input.clone(), true).await;
        let response = http()
            .post(format!("{}/one/query", server.url))
            .bearer_auth(A)
            .json(&input)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        assert_eq!(mcp, response.json::<Value>().await.unwrap());
        assert_eq!(mcp["invalid_field"], format!("/{selector}"));
    }
    assert_eq!(
        prepared(&client).await["project_revision"],
        before["project_revision"]
    );
    // Corrected input uses the original request ID: refused inputs never became
    // business receipts. Successful exact replay still returns the same evidence.
    let accepted = call(&client, "awr_team_command", body.clone(), false).await;
    assert!(
        !accepted["receipt"]["data"]["evidence_id"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    let replay = call(&client, "awr_team_command", body, false).await;
    assert_eq!(replay["receipt"], accepted["receipt"]);
    assert_eq!(replay["replayed"], true);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn discovered_review_and_evidence_selectors_reach_scoped_records() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let schema = &tools
        .iter()
        .find(|tool| tool.name == "awr_team_query")
        .unwrap()
        .input_schema;
    for field in [
        "evidence_id",
        "review_round_id",
        "claim_id",
        "change_id",
        "member_actor_id",
        "category",
    ] {
        assert_eq!(schema["properties"][field]["type"], "string");
        assert_eq!(schema["properties"][field]["maxLength"], 128);
    }
    assert_eq!(schema["properties"]["include_denies"]["type"], "boolean");
    let command_schema = &tools
        .iter()
        .find(|tool| tool.name == "awr_team_command")
        .unwrap()
        .input_schema;
    assert_eq!(
        command_schema["properties"]["args"]["properties"]["artifact_text"]["type"],
        json!(["string", "null"])
    );
    let report = "Scoped evidence: 验证 🦀\r\n";
    let submitted = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "selector-evidence",
            "evidence.submit",
            json!({"session_id":"session-a","expected_session_version":"1",
                "payload":{"passed":true},"artifact_text":report,"dirty_tree":false}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let evidence_id = &submitted["receipt"]["data"]["evidence_id"];
    let artifact = call(
        &client,
        "awr_team_query",
        json!({
            "protocol_version":1,"op":"artifact.content","work_id":"a",
            "artifact_id":submitted["receipt"]["data"]["artifact_id"],
            "expected_sha256":submitted["receipt"]["data"]["artifact_digest"]
        }),
        false,
    )
    .await;
    assert_eq!(artifact["data"]["text"], report);
    let opened = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(&prepared(&client).await, "selector-review", "review.open",
            json!({"session_id":"session-a","expected_session_version":"1","evidence_id":evidence_id}))).unwrap(),
        false,
    ).await;
    let round_id = &opened["receipt"]["data"]["round_id"];
    for (op, field, id) in [
        ("evidence.inspect", "evidence_id", evidence_id),
        ("review.inspect", "review_round_id", round_id),
    ] {
        let mut args = json!({"protocol_version":1,"op":op,"work_id":"a"});
        assert_eq!(
            call(&client, "awr_team_query", args.clone(), true).await["code"],
            "InvalidInput"
        );
        args[field] = id.clone();
        let record = call(&client, "awr_team_query", args.clone(), false).await;
        assert!(record["data"].to_string().contains(id.as_str().unwrap()));
        args["work_id"] = json!("b-private");
        assert_eq!(
            call(&client, "awr_team_query", args, true).await["code"],
            "Forbidden"
        );
    }
    // Audit filters remain restricted to the operations that support them.
    for args in [
        json!({"protocol_version":1,"op":"audit.history","change_id":"change",
            "member_actor_id":"agent","category":"access","include_denies":false}),
        json!({"protocol_version":1,"op":"audit.requests","member_actor_id":"agent"}),
        json!({"protocol_version":1,"op":"audit.development","member_actor_id":"agent"}),
    ] {
        let query: awr_team_pg::WorkstreamQuery = serde_json::from_value(args).unwrap();
        query.validate().unwrap();
    }
    assert_eq!(
        call(
            &client,
            "awr_team_query",
            json!({"protocol_version":1,"op":"work.prepare","work_id":"a","include_denies":true}),
            true
        )
        .await["code"],
        "InvalidInput"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn independent_reviewer_can_read_the_submitted_bytes_and_correct_a_refused_finding() {
    let (_guard, admin, _, store) = setup().await;
    review_actors::seed_review_actors(&admin).await;
    let server = start(store).await;
    let author = connect(&server, "one", A).await.unwrap();
    let reviewer = connect(&server, "one", review_actors::REVIEWER_TOKEN)
        .await
        .unwrap();
    let report = "Offline changes are lost after reconnecting.";
    let evidence = call(
        &author,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&author).await,
            "offline-evidence",
            "evidence.submit",
            json!({"session_id":"session-a","expected_session_version":"1",
            "payload":{"passed":true},"artifact_text":report,"dirty_tree":false}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let opened = call(
        &author,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&author).await,
            "offline-open",
            "review.open",
            json!({"session_id":"session-a","expected_session_version":"1",
            "evidence_id": evidence["receipt"]["data"]["evidence_id"]}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let round = &opened["receipt"]["data"]["round_id"];
    let inspect =
        json!({"protocol_version":1,"op":"review.inspect","work_id":"a","review_round_id":round});
    let view = call(&reviewer, "awr_team_query", inspect.clone(), false).await;
    let read = &view["data"]["review"]["submission"]["artifacts"][0]["query"];
    assert_eq!(
        read["expected_sha256"],
        evidence["receipt"]["data"]["artifact_digest"]
    );
    assert_eq!(
        call(&reviewer, "awr_team_query", read.clone(), false).await["data"]["text"],
        report
    );

    let prepared = prepared(&reviewer).await;
    let mut args = json!({"session_id":"session-reviewer","expected_session_version":"1",
        "round_id":round,"decision":"reject","reason":"Reconnect loses unsaved changes.",
        "findings":[{"finding_key":"lost-edit","summary":"An offline change disappeared.",
            "criterion":"private-incorrect-reference",
            "counterexample":{"given":"an offline edit","when":"reconnecting","then":"the edit disappears"}}]});
    let decision =
        |id, args| serde_json::to_value(command(&prepared, id, "review.decide", args)).unwrap();
    let before = command_state(&admin).await;
    let denied = call(
        &reviewer,
        "awr_team_command",
        decision("wrong-entry", args.clone()),
        true,
    )
    .await;
    assert_eq!(denied["invalid_field"], "/args/findings/0/criterion");
    assert_eq!(denied["request_reserved"], false);
    assert!(!denied.to_string().contains("private-incorrect-reference"));
    assert_eq!(command_state(&admin).await, before);

    args["findings"][0]
        .as_object_mut()
        .unwrap()
        .remove("criterion");
    args["findings"][0]["criterion_ref"] =
        prepared["data"]["finding_references"]["acceptance"][0].clone();
    let corrected = decision("current-entry", args);
    let returned = call(&reviewer, "awr_team_command", corrected.clone(), false).await;
    assert_eq!(returned["receipt"]["data"]["state"], "rejected");
    let after = command_state(&admin).await;
    assert_eq!(
        after["operations"].as_i64().unwrap(),
        before["operations"].as_i64().unwrap() + 1
    );
    reviewer.cancel().await.unwrap();
    let resumed = connect(&server, "one", review_actors::REVIEWER_TOKEN)
        .await
        .unwrap();
    let replay = call(&resumed, "awr_team_command", corrected, false).await;
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["receipt"], returned["receipt"]);
    assert_eq!(command_state(&admin).await, after);
    let updated = call(&author, "awr_team_query", inspect.clone(), false).await;
    let name = |value: &Value| {
        value["data"]["review"]["decisions"][0]
            .get("reviewer_display_name")
            .cloned()
    };
    // Reading one work is insufficient for the optional person name.
    assert_eq!(name(&updated), None);
    admin
        .batch_execute(
            "INSERT INTO awr_team.workstream_grants(
        tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,can_read)
        SELECT tenant_id,project_id,actor_id,'cli-a',workstream_id,authority_version,can_read
        FROM awr_team.workstream_grants WHERE client_id='cli-b'",
        )
        .await
        .unwrap();
    let named = call(&author, "awr_team_query", inspect.clone(), false).await;
    assert_eq!(name(&named), Some(json!("Reviewer")));
    let mut tight = inspect.clone();
    tight["max_context_bytes"] = json!(serde_json::to_vec(&updated["data"]).unwrap().len());
    let limited = call(&author, "awr_team_query", tight, false).await;
    assert_eq!(name(&limited), None);
    admin
        .batch_execute(
            "UPDATE awr_team.workstream_grants SET can_read=false,grant_version=grant_version+1
        WHERE client_id='cli-a' AND workstream_id IN
        (SELECT workstream_id FROM awr_team.workstream_grants WHERE client_id='cli-b')",
        )
        .await
        .unwrap();
    let restricted = call(&author, "awr_team_query", inspect, false).await;
    assert_eq!(name(&restricted), None);
    let recorded = &updated["data"]["review"]["findings"]["findings"];
    assert_eq!(recorded.as_array().unwrap().len(), 1);
    assert_eq!(
        recorded[0]["criterion"],
        prepared["data"]["published_contract"]["acceptance"][0]
    );
    resumed.cancel().await.unwrap();
    author.cancel().await.unwrap();
}

#[tokio::test]
async fn claim_and_review_inspection_missing_scope_have_http_mcp_parity() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let taken = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "scope-parity-claim",
            "claim.acquire",
            json!({"session_id":"session-a","expected_session_version":"1","expected_work_version":"0","ttl_seconds":60}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let claim_id = taken["receipt"]["data"]["claim_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let submitted = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "scope-parity-evidence",
            "evidence.submit",
            json!({"session_id":"session-a","expected_session_version":"1","payload":{},"dirty_tree":false}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let opened = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "scope-parity-review",
            "review.open",
            json!({"session_id":"session-a","expected_session_version":"1","evidence_id":submitted["receipt"]["data"]["evidence_id"]}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let round_id = opened["receipt"]["data"]["round_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let before = prepared(&client).await;
    let counts_sql = "SELECT json_build_array((SELECT count(*) FROM awr_team.operations), (SELECT count(*) FROM awr_team.claims), (SELECT count(*) FROM awr_team.review_rounds), (SELECT count(*) FROM awr_team.events))";
    let before_counts: Value = admin.query_one(counts_sql, &[]).await.unwrap().get(0);
    // Missing work/session scope shares one bounded diagnostic across
    // transports; a workstream id is not a scope; selector values stay hidden.
    for (op, selector, value) in [
        ("claim.inspect", "claim_id", claim_id.clone()),
        ("review.inspect", "review_round_id", round_id.clone()),
    ] {
        for extra in [
            json!({}),
            json!({"workstream_id":before["workstream_id"].clone()}),
        ] {
            let mut input = json!({"protocol_version":1,"op":op});
            input[selector] = json!(value);
            input
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let mcp = call(&client, "awr_team_query", input.clone(), true).await;
            let response = http()
                .post(format!("{}/one/query", server.url))
                .bearer_auth(A)
                .json(&input)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST, "{op}");
            let http: Value = response.json().await.unwrap();
            assert_eq!(mcp, http, "{op}");
            assert_eq!(mcp["code"], "InvalidInput", "{op}");
            assert_eq!(mcp["invalid_field"], "/work_id", "{op}");
            assert_eq!(mcp["constraint"], "required_selection", "{op}");
            assert!(!mcp.to_string().contains(&value), "{op}");
        }
    }
    // The record selector stays required in addition to the work/session scope.
    let input = json!({"protocol_version":1,"op":"claim.inspect","work_id":"a"});
    let mcp = call(&client, "awr_team_query", input.clone(), true).await;
    let response = http()
        .post(format!("{}/one/query", server.url))
        .bearer_auth(A)
        .json(&input)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    let http: Value = response.json().await.unwrap();
    assert_eq!(mcp, http);
    assert_eq!(mcp["code"], "InvalidInput");
    assert_eq!(mcp["invalid_field"], "/claim_id");
    assert_eq!(mcp["constraint"], "required");
    // work_id, session_id and both consistent selectors reach the records.
    for scope in [
        json!({"work_id":"a"}),
        json!({"session_id":"session-a"}),
        json!({"work_id":"a","session_id":"session-a"}),
    ] {
        let mut input = json!({"protocol_version":1,"op":"claim.inspect"});
        input["claim_id"] = json!(claim_id);
        input
            .as_object_mut()
            .unwrap()
            .extend(scope.as_object().unwrap().clone());
        let record = call(&client, "awr_team_query", input, false).await;
        assert!(record["data"].to_string().contains(&claim_id));
        let mut input = json!({"protocol_version":1,"op":"review.inspect"});
        input["review_round_id"] = json!(round_id);
        input
            .as_object_mut()
            .unwrap()
            .extend(scope.as_object().unwrap().clone());
        let record = call(&client, "awr_team_query", input, false).await;
        assert!(record["data"].to_string().contains(&round_id));
    }
    // An unauthorized work scope stays Forbidden without exposing the record.
    for (op, selector, value) in [
        ("claim.inspect", "claim_id", claim_id.clone()),
        ("review.inspect", "review_round_id", round_id.clone()),
    ] {
        let mut input = json!({"protocol_version":1,"op":op,"work_id":"b-private"});
        input[selector] = json!(value);
        let denied = call(&client, "awr_team_query", input, true).await;
        assert_eq!(
            denied,
            json!({"code":"Forbidden","message":"access denied"}),
            "{op}"
        );
        assert!(!denied.to_string().contains(&value), "{op}");
    }
    // Rejected and successful inspections stay read-only.
    assert_eq!(
        prepared(&client).await["project_revision"],
        before["project_revision"]
    );
    let after_counts: Value = admin.query_one(counts_sql, &[]).await.unwrap().get(0);
    assert_eq!(after_counts, before_counts);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn rework_field_and_lifecycle_rejections_share_http_mcp_facts_without_mutation() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let evidence = call(&client, "awr_team_command", serde_json::to_value(command(
        &prepared(&client).await, "rework-evidence", "evidence.submit",
        json!({"session_id":"session-a","expected_session_version":"1","payload":{},"dirty_tree":false})
    )).unwrap(), false).await;
    let opened = call(&client, "awr_team_command", serde_json::to_value(command(
        &prepared(&client).await, "rework-open", "review.open",
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id":evidence["receipt"]["data"]["evidence_id"]})
    )).unwrap(), false).await;
    let round_id = opened["receipt"]["data"]["round_id"].as_str().unwrap();
    let base = prepared(&client).await;
    let args = json!({"session_id":"session-a","expected_session_version":"1","round_id":round_id,"note":"private-value-sentinel"});
    for case in [
        "reason",
        "extra",
        "numeric",
        "missing-version",
        "open",
        "approved",
        "invalidated",
        "unavailable",
    ] {
        if matches!(case, "open" | "approved" | "invalidated") {
            // An isolated state fixture; authorized review transitions have their own regression coverage.
            admin
                .execute(
                    "UPDATE awr_team.review_rounds SET state=$1 WHERE id=$2",
                    &[&case, &round_id],
                )
                .await
                .unwrap();
        }
        let mut selected = args.clone();
        match case {
            "reason" => {
                selected.as_object_mut().unwrap().remove("note");
                selected["reason"] = json!("private-value-sentinel");
            }
            "extra" => {
                selected["private-key-sentinel"] = json!("private-value-sentinel");
            }
            "numeric" => {
                selected["expected_session_version"] = json!(1);
            }
            "missing-version" => {
                selected
                    .as_object_mut()
                    .unwrap()
                    .remove("expected_session_version");
            }
            "unavailable" => {
                selected["round_id"] = json!("private-round-sentinel");
            }
            _ => {}
        }
        let input = serde_json::to_value(command(
            &base,
            &format!("rework-state-{case}"),
            "work.rework",
            selected,
        ))
        .unwrap();
        let before: Value = admin
            .query_one(
                "SELECT jsonb_build_object(
            'reviews',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM awr_team.review_rounds r),
            'operations',(SELECT jsonb_agg(to_jsonb(o) ORDER BY id) FROM awr_team.operations o),
            'events',(SELECT jsonb_agg(to_jsonb(e) ORDER BY id) FROM awr_team.events e))",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        let mcp = call(&client, "awr_team_command", input.clone(), true).await;
        let response = http()
            .post(format!("{}/one/command", server.url))
            .bearer_auth(A)
            .json(&input)
            .send()
            .await
            .unwrap();
        let expected = match case {
            "open" | "approved" | "invalidated" => (
                reqwest::StatusCode::CONFLICT,
                "ReworkRequiresReturnedReview",
            ),
            "unavailable" => (reqwest::StatusCode::NOT_FOUND, "ReviewUnavailable"),
            _ => (reqwest::StatusCode::BAD_REQUEST, "InvalidInput"),
        };
        assert_eq!(response.status(), expected.0, "{case}");
        assert_eq!(mcp, response.json::<Value>().await.unwrap(), "{case}");
        assert_eq!(mcp["code"], expected.1, "{case}");
        assert!(!mcp.to_string().contains("private-"), "{case}");
        assert!(mcp.to_string().len() < 1024);
        if expected.1 == "InvalidInput" {
            assert_eq!(
                mcp["invalid_field"],
                match case {
                    "reason" => "/args/note",
                    "extra" => "/args",
                    _ => "/args/expected_session_version",
                }
            );
        } else {
            assert!(mcp.get("invalid_field").is_none());
            assert_eq!(mcp["action_guidance"]["basis"]["inspect"], "review.inspect");
            assert!(mcp.to_string().len() < 700);
        }
        assert_eq!(
            prepared(&client).await["project_revision"],
            base["project_revision"]
        );
        let after: Value = admin
            .query_one(
                "SELECT jsonb_build_object(
            'reviews',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM awr_team.review_rounds r),
            'operations',(SELECT jsonb_agg(to_jsonb(o) ORDER BY id) FROM awr_team.operations o),
            'events',(SELECT jsonb_agg(to_jsonb(e) ORDER BY id) FROM awr_team.events e))",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(after, before, "{case}");
    }
    admin
        .execute(
            "UPDATE awr_team.review_rounds SET state='rejected' WHERE id=$1",
            &[&round_id],
        )
        .await
        .unwrap();
    let input = serde_json::to_value(command(&base, "returned-acknowledgment", "work.rework",
        json!({"session_id":"session-a","expected_session_version":"1","round_id":round_id,"note":"Addressing the independent return"}))).unwrap();
    let accepted = call(&client, "awr_team_command", input.clone(), false).await;
    assert_eq!(accepted["receipt"]["data"]["rework_acknowledged"], true);
    assert_eq!(accepted["receipt"]["data"]["history_retained"], true);
    assert_eq!(accepted["receipt"]["data"]["task_complete"], false);
    let replay = call(&client, "awr_team_command", input, false).await;
    assert_eq!(replay["receipt"], accepted["receipt"]);
    assert_eq!(replay["replayed"], true);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn review_completion_fields_are_flat_discoverable_and_event_id_is_not_an_alias() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let schema = &tools
        .iter()
        .find(|tool| tool.name == "awr_team_command")
        .unwrap()
        .input_schema;
    let flat = &schema["properties"]["args"]["properties"];
    for selector in ["evidence_id", "round_id", "escalation_id"] {
        assert_eq!(flat[selector]["type"], "string", "{selector}");
        assert_eq!(flat[selector]["minLength"], 1, "{selector}");
        assert_eq!(flat[selector]["maxLength"], 128, "{selector}");
    }
    assert!(
        flat["evidence_id"]["description"]
            .as_str()
            .unwrap()
            .contains("review.open")
    );
    assert!(
        flat["round_id"]["description"]
            .as_str()
            .unwrap()
            .contains("work.rework")
    );
    assert_eq!(
        flat["decision"]["enum"],
        json!([
            "approve",
            "reject",
            "reduce_scope",
            "increase_budget",
            "pause_or_cancel"
        ])
    );
    assert_eq!(flat["context_complete"]["type"], "boolean");
    assert_eq!(flat["requested_policy"]["type"], json!(["string", "null"]));
    // Shared definitions keep their wider publications; event_id stays a
    // separate delivery.facts.ingest field, never an evidence_id alias.
    assert_eq!(flat["session_id"]["maxLength"], 128);
    assert_eq!(flat["note"]["maxLength"], 4096);
    assert!(flat["note"].get("x-nonblank-utf8").is_none());
    assert_eq!(flat["reason"]["type"], "string");
    assert_eq!(
        flat["expected_work_version"]["pattern"],
        "^(0|[1-9][0-9]*)$"
    );
    assert_eq!(flat["input_digest"]["type"], json!(["string", "null"]));
    assert!(flat.get("event_id").is_some());
    assert_ne!(flat["evidence_id"], flat["event_id"]);

    let resolution = schema["allOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|branch| branch["if"]["properties"]["op"]["const"] == "work.rework.resolve")
        .unwrap();
    let args = &resolution["then"]["properties"]["args"];
    assert_eq!(args["additionalProperties"], false);
    assert_eq!(
        args["required"],
        json!(["escalation_id", "decision", "note"])
    );
    assert_eq!(args["properties"].as_object().unwrap().len(), 3);
    assert_eq!(
        args["properties"]["decision"]["enum"],
        json!(["reduce_scope", "increase_budget", "pause_or_cancel"])
    );
    let forged = command(
        &prepared(&client).await,
        "forged-resolution",
        "work.rework.resolve",
        json!({"escalation_id":"unverified","decision":"increase_budget","note":"One additional round","actor_id":"self-reported"}),
    );
    let denied = call(
        &client,
        "awr_team_command",
        serde_json::to_value(forged).unwrap(),
        true,
    )
    .await;
    assert_eq!(
        denied,
        json!({"code":"Forbidden","message":"access denied"})
    );

    for (op, extra, optional) in [
        (
            "review.open",
            vec!["evidence_id"],
            vec!["requested_reviewer"],
        ),
        (
            "delivery.submit_and_request_review",
            vec!["evidence_id"],
            vec!["requested_reviewer"],
        ),
        (
            "review.accept",
            vec!["round_id", "reason"],
            vec!["findings", "resolutions"],
        ),
        (
            "review.return",
            vec!["round_id", "reason"],
            vec!["findings"],
        ),
        (
            "review.decide",
            vec!["round_id", "decision", "reason"],
            vec!["findings", "resolutions"],
        ),
        ("work.rework", vec!["round_id", "note"], vec![]),
        (
            "work.complete",
            vec!["evidence_id", "context_complete"],
            vec!["requested_policy"],
        ),
        (
            "delivery.finalize",
            vec!["evidence_id", "context_complete"],
            vec!["requested_policy"],
        ),
    ] {
        let branch = schema["allOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|branch| branch["if"]["properties"]["op"]["const"] == op)
            .unwrap_or_else(|| panic!("missing operation branch: {op}"));
        let args = &branch["then"]["properties"]["args"];
        assert_eq!(args["additionalProperties"], false, "{op}");
        let required: Vec<&str> = ["session_id", "expected_session_version"]
            .into_iter()
            .chain(extra.iter().copied())
            .collect();
        assert_eq!(args["required"], json!(required), "{op}");
        let mut keys: Vec<&str> = args["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        let mut expected: Vec<&str> = required
            .iter()
            .copied()
            .chain(optional.iter().copied())
            .collect();
        expected.sort_unstable();
        assert_eq!(keys, expected, "{op}");
        assert_eq!(
            args["properties"]["expected_session_version"]["pattern"], "^[1-9][0-9]*$",
            "{op}"
        );
        for selector in ["evidence_id", "round_id"] {
            if let Some(field) = args["properties"].get(selector) {
                assert_eq!(field["type"], "string", "{op}");
                assert_eq!(field["minLength"], 1, "{op}");
                assert_eq!(field["maxLength"], 128, "{op}");
            }
        }
        if matches!(op, "review.accept" | "review.return" | "review.decide") {
            let item = &args["properties"]["findings"]["items"];
            assert_eq!(
                item["properties"]["criterion_ref"]["pattern"],
                "^a-[0-9a-f]{16}$"
            );
            assert_eq!(
                item["properties"]["rule_ref"]["pattern"],
                "^r-[0-9a-f]{16}$"
            );
            assert_eq!(item["not"]["anyOf"].as_array().unwrap().len(), 2);
        }
        if op == "review.decide" {
            assert_eq!(
                args["properties"]["decision"]["enum"],
                json!(["approve", "reject"])
            );
        }
        if matches!(op, "work.complete" | "delivery.finalize") {
            assert_eq!(args["properties"]["context_complete"]["type"], "boolean");
            assert_eq!(
                args["properties"]["requested_policy"]["type"],
                json!(["string", "null"])
            );
        }
    }

    let evidence = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "flat-vocabulary-evidence",
            "evidence.submit",
            json!({"session_id":"session-a","expected_session_version":"1",
                "payload":{"passed":true},"artifact_text":"flat vocabulary evidence","dirty_tree":false}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let evidence_id = evidence["receipt"]["data"]["evidence_id"].clone();
    let base = prepared(&client).await;
    let state_sql = "SELECT jsonb_build_object(
        'reviews',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM awr_team.review_rounds r),
        'operations',(SELECT jsonb_agg(to_jsonb(o) ORDER BY id) FROM awr_team.operations o),
        'events',(SELECT jsonb_agg(to_jsonb(e) ORDER BY id) FROM awr_team.events e),
        'completions',(SELECT count(*) FROM awr_team.completion_receipts))";
    let before: Value = admin.query_one(state_sql, &[]).await.unwrap().get(0);

    let hidden = [
        "private-evidence-sentinel",
        "private-key-sentinel",
        "private-value-sentinel",
    ];
    let valid_open =
        json!({"session_id":"session-a","expected_session_version":"1","evidence_id":evidence_id});
    let mut missing = valid_open.clone();
    missing.as_object_mut().unwrap().remove("evidence_id");
    let mut wrong_type = valid_open.clone();
    wrong_type["evidence_id"] = json!(1);
    let mut unknown = valid_open.clone();
    unknown["private-key-sentinel"] = json!("private-value-sentinel");
    let mut open_event_alias = valid_open.clone();
    open_event_alias
        .as_object_mut()
        .unwrap()
        .remove("evidence_id");
    open_event_alias["event_id"] = json!("private-evidence-sentinel");
    let complete_event_alias = json!({"session_id":"session-a","expected_session_version":"1",
        "context_complete":true,"event_id":"private-evidence-sentinel"});
    for (id, op, args, field, constraint) in [
        (
            "flat-open-missing",
            "review.open",
            missing,
            "/args/evidence_id",
            "required",
        ),
        (
            "flat-open-wrong-type",
            "review.open",
            wrong_type,
            "/args/evidence_id",
            "type",
        ),
        (
            "flat-open-unknown",
            "review.open",
            unknown,
            "/args",
            "unexpected_field",
        ),
        (
            "flat-open-event-id",
            "review.open",
            open_event_alias.clone(),
            "/args/evidence_id",
            "required",
        ),
        (
            "flat-submit-event-id",
            "delivery.submit_and_request_review",
            open_event_alias,
            "/args/evidence_id",
            "required",
        ),
        (
            "flat-finalize-event-id",
            "delivery.finalize",
            complete_event_alias.clone(),
            "/args/evidence_id",
            "required",
        ),
        (
            "flat-complete-event-id",
            "work.complete",
            complete_event_alias.clone(),
            "/args/evidence_id",
            "required",
        ),
    ] {
        let input = serde_json::to_value(command(&base, id, op, args)).unwrap();
        assert_command_rejection(
            &server,
            &client,
            &input,
            reqwest::StatusCode::BAD_REQUEST,
            Some(field),
            Some(constraint),
            &hidden,
        )
        .await;
    }
    let missing_context = valid_open.clone();
    let input = serde_json::to_value(command(
        &base,
        "flat-complete-missing-context",
        "work.complete",
        missing_context,
    ))
    .unwrap();
    assert_command_rejection(
        &server,
        &client,
        &input,
        reqwest::StatusCode::BAD_REQUEST,
        Some("/args/context_complete"),
        Some("required"),
        &hidden,
    )
    .await;
    let after: Value = admin.query_one(state_sql, &[]).await.unwrap().get(0);
    assert_eq!(after, before);
    assert_eq!(
        prepared(&client).await["project_revision"],
        base["project_revision"]
    );

    // Replay the identical request, including its original project revision.
    let open_request = serde_json::to_value(command(
        &prepared(&client).await,
        "flat-vocabulary-open",
        "review.open",
        valid_open,
    ))
    .unwrap();
    let opened = call(&client, "awr_team_command", open_request.clone(), false).await;
    assert!(opened["receipt"]["data"]["round_id"].is_string());
    let replayed: Value = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(A)
        .json(&open_request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replayed["receipt"], opened["receipt"]);
    assert_eq!(replayed["replayed"], true);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_snapshot_is_discoverable_consumable_and_keeps_feedback_separate_from_authority() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let query_schema = &tools
        .iter()
        .find(|t| t.name == "awr_team_query")
        .unwrap()
        .input_schema;
    assert!(
        query_schema["properties"]["op"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("work.snapshot"))
    );
    let caps = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"capabilities"}),
        false,
    )
    .await;
    let command_schema = &tools
        .iter()
        .find(|t| t.name == "awr_team_command")
        .unwrap()
        .input_schema;
    assert_eq!(
        command_schema["properties"]["args"]["properties"]["progress"]["properties"]["phase"]["enum"],
        caps["session_feedback"]["declared_phases"]
    );
    let before = prepared(&client).await;
    let snapshot = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.snapshot","session_id":"session-a"}),
        false,
    )
    .await;
    assert_eq!(
        snapshot["data"]["context_hash"],
        before["data"]["context_hash"]
    );
    assert_eq!(
        snapshot["data"]["snapshot"]["project_revision"],
        snapshot["project_revision"]
    );
    let input = serde_json::to_value(command(&snapshot, "snapshot-feedback", "session.checkpoint", json!({
        "session_id":"session-a","expected_session_version":"1",
        "context_hash":snapshot["data"]["context_hash"],"next_action":"Verify the revised result","open_loops":[],
        "progress":{"phase":"reworking","summary":"Addressing independent review feedback."}
    }))).unwrap();
    let receipt = call(&client, "awr_team_command", input.clone(), false).await;
    assert_eq!(
        call(&client, "awr_team_command", input, false).await["receipt"],
        receipt["receipt"]
    );
    let after = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.snapshot","work_id":"a"}),
        false,
    )
    .await;
    assert_eq!(
        after["data"]["context_hash"],
        before["data"]["context_hash"]
    );
    assert_eq!(
        after["data"]["observation"]["progress"]["phase"],
        "reworking"
    );
    assert_eq!(
        after["data"]["observation"]["progress"]["provenance"],
        "caller_declared"
    );
    assert!(after["data"]["observation"]["progress"]["client_observed_at_unix_ms"].is_null());
    assert_eq!(after["data"]["observation"]["execution_authorized"], false);
    assert_eq!(after["data"]["execution_admission"], "not_evaluated");
    assert_eq!(
        call(
            &client,
            "awr_team_query",
            json!({"protocol_version":1,"op":"work.snapshot","work_id":"b-private"}),
            true
        )
        .await["code"],
        "Forbidden"
    );
    assert_eq!(
        call(
            &client,
            "awr_team_query",
            json!({"protocol_version":1,"op":"work.snapshot","work_id":"a","max_context_bytes":1}),
            true
        )
        .await["code"],
        "ContextIncomplete"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn checkpoint_test_entries_can_be_corrected_and_saved_as_structured_results() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let before = prepared(&client).await;
    let tests = json!([
        {"name":"smoke","outcome":"passed","reference":"checks.txt"},
        {"name":"lint","outcome":"not_run"}
    ]);
    let request = serde_json::to_value(command(
        &before,
        "checkpoint-test-shape",
        "session.checkpoint",
        json!({
            "session_id":"session-a","expected_session_version":"1",
            "context_hash":before["data"]["context_hash"],
            "next_action":"Run lint","open_loops":[],
            "progress":{"phase":"testing","summary":"Smoke checks passed","tests":tests}
        }),
    ))
    .unwrap();
    for (bad, path, constraint) in [
        (json!("private-data"), "/args/progress/tests/1", "type"),
        (
            json!({"name":"private-data","status":"private-outcome"}),
            "/args/progress/tests/1/outcome",
            "required",
        ),
    ] {
        let mut invalid = request.clone();
        invalid["args"]["progress"]["tests"][1] = bad;
        let error = call(&client, "awr_team_command", invalid, true).await;
        assert_eq!(error["code"], "InvalidInput");
        assert_eq!(error["invalid_field"], path);
        assert_eq!(error["constraint"], constraint);
        assert_eq!(error["item_index"], 1);
        assert_eq!(
            error["expected_item"]["required"],
            json!(["name", "outcome"])
        );
        assert_eq!(
            error["expected_item"]["properties"]["outcome"]["enum"],
            json!(["passed", "failed", "not_run"])
        );
        assert!(!error.to_string().contains("private-"));
    }
    assert_eq!(
        prepared(&client).await["project_revision"],
        before["project_revision"]
    );
    let saved = call(&client, "awr_team_command", request, false).await;
    assert_eq!(saved["receipt"]["data"]["session_version"], "2");
    assert_eq!(saved["replayed"], false);
    let observed = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.observe","session_id":"session-a"}),
        false,
    )
    .await;
    let reports = &observed["data"]["progress"]["tests"];
    assert_eq!(reports[0]["reference"], "checks.txt");
    assert_eq!(reports[1]["name"], "lint");
    assert_eq!(reports[1]["outcome"], "not_run");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn checkpoint_summary_byte_limit_preserves_audit_and_allows_correction() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let before = prepared(&client).await;
    let summary = format!("{}ok", "测".repeat(682));
    assert_eq!(summary.len(), 2048);
    let mut request = serde_json::to_value(command(
        &before,
        "summary-boundary",
        "session.checkpoint",
        json!({
            "session_id":"session-a","expected_session_version":"1",
            "context_hash":before["data"]["context_hash"],
            "next_action":"Check the result","open_loops":[],
            "client_info":{"product":"Synthetic Agent","capabilities":{"progress":"supported"}},
            "progress":{"phase":"testing","summary":format!("{summary}!")}
        }),
    ))
    .unwrap();
    let error = call(&client, "awr_team_command", request.clone(), true).await;
    assert_eq!(error["code"], "InvalidInput");
    assert_eq!(error["invalid_field"], "/args/progress/summary");
    assert_eq!(error["constraint"], "x-max-utf8-bytes");
    assert_eq!(error["actual_bytes"], 2049);
    assert_eq!(error["maximum_bytes"], 2048);
    assert!(
        error["next_step"]
            .as_str()
            .unwrap()
            .contains("2048 UTF-8 bytes")
    );
    assert!(!error.to_string().contains("测"));
    let audit = admin
        .query_one(
            "SELECT result, finished_at IS NOT NULL FROM awr_team.request_audit
             WHERE action='session.checkpoint' ORDER BY created_at DESC,id DESC LIMIT 1",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(audit.get::<_, String>(0), "failed");
    assert!(audit.get::<_, bool>(1));
    assert_eq!(
        prepared(&client).await["project_revision"],
        before["project_revision"]
    );

    request["args"]["progress"]["summary"] = json!(summary);
    let saved = call(&client, "awr_team_command", request, false).await;
    assert_eq!(saved["replayed"], false);
    assert_eq!(saved["receipt"]["data"]["session_version"], "2");
    let observed = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.observe","session_id":"session-a"}),
        false,
    )
    .await;
    assert_eq!(observed["data"]["progress"]["summary"], summary);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_feedback_is_discoverable_nonterminal_and_does_not_change_consumed_context() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let schema = &tools
        .iter()
        .find(|t| t.name == "awr_team_command")
        .unwrap()
        .input_schema;
    assert_eq!(
        schema["properties"]["args"]["properties"]["progress"]["required"],
        json!(["phase", "summary"])
    );
    let summary = &schema["properties"]["args"]["properties"]["progress"]["properties"]["summary"];
    assert_eq!(summary["x-max-utf8-bytes"], 2048);
    assert!(
        summary["description"]
            .as_str()
            .unwrap()
            .contains("2048 UTF-8 bytes")
    );
    assert_eq!(
        schema["properties"]["args"]["properties"]["usage"]["properties"]["scope"]["const"],
        "host_session"
    );
    let before = prepared(&client).await;
    assert_eq!(before["data"]["guidance"]["code"], "declare_client");
    let command=serde_json::to_value(command(&before,"mcp-feedback","session.checkpoint",json!({
        "session_id":"session-a","expected_session_version":"1","context_hash":before["data"]["context_hash"],
        "next_action":"Await design confirmation","open_loops":["User confirmation"],
        "client_info":{"product":"Example Agent","capabilities":{"model":"unsupported","usage":"unsupported","progress":"supported"}},
        "progress":{"phase":"waiting_user","summary":"Implementation options are ready for confirmation."}
    }))).unwrap();
    let receipt = call(&client, "awr_team_command", command.clone(), false).await;
    assert_eq!(receipt["execution_authorized"], false);
    assert_eq!(
        call(&client, "awr_team_command", command, false).await["replayed"],
        true
    );
    let after = prepared(&client).await;
    assert_eq!(
        after["data"]["context_hash"],
        before["data"]["context_hash"]
    );
    assert_eq!(after["data"]["guidance"]["code"], "blocked");
    assert_eq!(after["data"]["guidance"]["action"]["op"], "work.observe");
    assert!(after["data"]["guidance"].to_string().len() < 900);
    let observation = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.observe","session_id":"session-a"}),
        false,
    )
    .await;
    assert_eq!(observation["data"]["progress"]["phase"], "waiting_user");
    assert_eq!(observation["data"]["guidance"], after["data"]["guidance"]);
    let inbox = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.inbox"}),
        false,
    )
    .await;
    let waiting = inbox["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["work_id"] == "a")
        .unwrap();
    assert_eq!(waiting["guidance"], after["data"]["guidance"]);
    assert_eq!(
        observation["data"]["missing"]["model"],
        "client_collection_unsupported"
    );
    let mut baseline = before["data"].clone();
    baseline.as_object_mut().unwrap().remove("guidance");
    let budget = serde_json::to_vec(&baseline).unwrap().len();
    let compact = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.prepare","work_id":"a","max_context_bytes":budget}),
        false,
    )
    .await;
    assert!(compact["data"].get("guidance").is_none());
    assert_eq!(
        compact["data"]["context_hash"],
        before["data"]["context_hash"]
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn sdk_clients_negotiate_tools_and_isolate_workstreams_on_one_service() {
    let (_guard, _, _, store) = setup().await;
    let server = start(store).await;
    let (a, b) = tokio::join!(connect(&server, "one", A), connect(&server, "one", B));
    let (a, b) = (a.unwrap(), b.unwrap());
    let info = a.peer_info().unwrap();
    assert_eq!(info.server_info.as_ref().unwrap().name, "awr-team-mcp");
    assert!(info.capabilities.tools.is_some());
    let tools = a.list_all_tools().await.unwrap();
    // Query/command, input contracts, connections, directory, member access,
    // planning, project updates and the member portfolio overview are
    // discoverable; calls still recheck authority.
    assert_eq!(tools.len(), 22);
    for name in [
        "awr_team_planning_reject",
        "awr_team_update_record",
        "awr_team_portfolio_overview",
    ] {
        assert!(tools.iter().any(|tool| tool.name == name), "missing {name}");
    }
    let caps = call(
        &a,
        "awr_team_query",
        json!({"protocol_version":1,"op":"capabilities"}),
        false,
    )
    .await;
    for (tool, ops, read) in [
        ("awr_team_query", "queries", true),
        ("awr_team_command", "commands", false),
    ] {
        let t = tools.iter().find(|t| t.name == tool).unwrap();
        assert_eq!(t.annotations.as_ref().unwrap().read_only_hint, Some(read));
        assert_eq!(t.input_schema["properties"]["op"]["enum"], caps[ops]);
    }
    assert_eq!(caps["execution_admission"], true);
    let observation = call(
        &a,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.observe","work_id":"a"}),
        false,
    )
    .await;
    assert_eq!(observation["data"]["session"]["id"], "session-a");
    assert_eq!(observation["data"]["execution_authorized"], false);
    let args = json!({"protocol_version":1,"op":"work.list"});
    let (ar, br) = tokio::join!(
        call(&a, "awr_team_query", args.clone(), false),
        call(&b, "awr_team_query", args, false)
    );
    assert_eq!(ar["data"]["total"], 2);
    assert!(!ar.to_string().contains("private"));
    // The execution liveness fact rides the same summary over MCP: the first
    // readable work has a live session, and no session id appears anywhere.
    assert_eq!(
        ar["data"]["items"][0]["summary"]["execution"]["value"]["session_state"],
        "active"
    );
    assert!(
        ar["data"]["items"][0]["summary"]["execution"]["value"]["last_checkpoint_at_unix_ms"]
            .is_i64()
    );
    assert!(
        ar["data"]["items"][1]["summary"]["execution"]["reason"] == "no_session"
            && ar["data"]["items"][1]["summary"]["execution"]["value"].is_null()
    );
    assert!(!ar.to_string().contains("session-a"));
    assert_eq!(br["data"]["items"][0]["work_id"], "b-private");
    for work in ["b-private", "does-not-exist"] {
        let r = call(
            &a,
            "awr_team_query",
            json!({"protocol_version":1,"op":"work.prepare","work_id":work}),
            true,
        )
        .await;
        assert_eq!(r, json!({"code":"Forbidden","message":"access denied"}));
    }
    let dep = call(
        &a,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.prepare","work_id":"c"}),
        false,
    )
    .await;
    assert_eq!(dep["data"]["context_complete"], false);
    assert_eq!(dep["data"]["dependency_export_unavailable"], true);
    assert!(!dep.to_string().contains("b-private"));
    assert!(connect(&server, "other", A).await.is_err());
    assert!(connect(&server, "one", NONE).await.is_err());
    a.cancel().await.unwrap();
    b.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_claims_reconnect_and_share_live_state_and_historical_http_receipts() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let a = connect(&server, "one", A).await.unwrap();
    let b = connect(&server, "one", B).await.unwrap();
    let request = serde_json::to_value(command(&prepared(&a).await,"mcp-take","claim.acquire",
        json!({"session_id":"session-a","expected_session_version":"1","expected_work_version":"0","ttl_seconds":60}))).unwrap();
    let denied = call(&b, "awr_team_command", request.clone(), true).await;
    assert_eq!(denied["code"], "Forbidden");
    let taken = call(&a, "awr_team_command", request.clone(), false).await;
    assert_eq!(taken["receipt"]["execution_authorized"], false);
    let claim = &taken["receipt"]["data"];
    let query = json!({"protocol_version":1,"op":"claim.inspect","session_id":"session-a","claim_id":claim["claim_id"]});
    a.cancel().await.unwrap();
    let a = connect(&server, "one", A).await.unwrap();
    assert_eq!(
        call(&a, "awr_team_query", query.clone(), false).await["data"]["lease_live"],
        true
    );
    let hidden = call(&b, "awr_team_query", query.clone(), true).await;
    assert_eq!(hidden["code"], "Forbidden");
    let mut args = json!({"session_id":"session-a","expected_session_version":"1","claim_id":claim["claim_id"],
        "expected_fence":claim["fence"],"expected_lease_version":"1","ttl_seconds":120});
    let renew = serde_json::to_value(command(
        &prepared(&a).await,
        "http-renew",
        "claim.renew",
        args.clone(),
    ))
    .unwrap();
    let renewed: Value = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(A)
        .json(&renew)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(renewed["receipt"]["data"]["lease_version"], "2");
    let stale = serde_json::to_value(command(
        &prepared(&a).await,
        "stale-renew",
        "claim.renew",
        args.clone(),
    ))
    .unwrap();
    assert_eq!(
        call(&a, "awr_team_command", stale, true).await["code"],
        "PreconditionsChanged"
    );
    args["expected_lease_version"] = json!("2");
    args.as_object_mut().unwrap().remove("ttl_seconds");
    let release = serde_json::to_value(command(
        &prepared(&a).await,
        "mcp-release",
        "claim.release",
        args,
    ))
    .unwrap();
    let released = call(&a, "awr_team_command", release, false).await;
    assert_eq!(released["receipt"]["data"]["state"], "released");
    assert_eq!(
        released["receipt"]["data"]["resource_release_performed"],
        false
    );
    let replay = call(&a, "awr_team_command", request, false).await;
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["receipt"], taken["receipt"]);
    assert_eq!(
        call(&a, "awr_team_query", query, false).await["data"]["lease_live"],
        false
    );
    let observed = call(
        &a,
        "awr_team_query",
        json!({"protocol_version":1,"op":"command.inspect",
        "work_id":"a","request_id":"http-renew"}),
        false,
    )
    .await;
    assert_eq!(observed["data"]["receipt"], renewed["receipt"]);
    a.cancel().await.unwrap();
    b.cancel().await.unwrap();
}

#[tokio::test]
async fn execution_intents_share_http_mcp_identity_without_dispatching_effects() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let a = connect(&server, "one", A).await.unwrap();
    let b = connect(&server, "one", B).await.unwrap();
    let take=serde_json::to_value(command(&prepared(&a).await,"take","claim.acquire",
        json!({"session_id":"session-a","expected_session_version":"1","expected_work_version":"0","ttl_seconds":60}))).unwrap();
    let taken = call(&a, "awr_team_command", take, false).await;
    let claim = &taken["receipt"]["data"];
    for prepare_via_http in [true, false] {
        let p = prepared(&a).await;
        let id = if prepare_via_http {
            "http-intent"
        } else {
            "mcp-intent"
        };
        let request=serde_json::to_value(command(&p,id,"execution.prepare",json!({"session_id":"session-a",
            "expected_session_version":"1","claim_id":claim["claim_id"],"expected_fence":claim["fence"],
            "expected_lease_version":claim["lease_version"],"expected_work_version":p["data"]["runtime"]["work_version"],
            "input_digest":"a".repeat(64),"declared_scope":["src"]}))).unwrap();
        let begun: Value = if prepare_via_http {
            http()
                .post(format!("{}/one/command", server.url))
                .bearer_auth(A)
                .json(&request)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap()
        } else {
            call(&a, "awr_team_command", request.clone(), false).await
        };
        let e = &begun["receipt"]["data"];
        assert_eq!(begun["receipt"]["execution_authorized"], false);
        assert_eq!(e["dispatched"], false);
        let q = json!({"protocol_version":1,"op":"execution.inspect","work_id":"a","execution_id":e["execution_id"]});
        assert_eq!(
            call(&b, "awr_team_query", q.clone(), true).await["code"],
            "Forbidden"
        );
        assert_eq!(
            call(&a, "awr_team_query", q.clone(), false).await["data"]["state"],
            "prepared"
        );
        let stop=serde_json::to_value(command(&prepared(&a).await,&format!("cancel-{id}"),"execution.cancel",
            json!({"session_id":"session-a","expected_session_version":"1","execution_id":e["execution_id"],"expected_execution_version":"1"}))).unwrap();
        let denied = http()
            .post(format!("{}/one/command", server.url))
            .bearer_auth(B)
            .json(&stop)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), 403);
        let cancelled: Value = if prepare_via_http {
            call(&a, "awr_team_command", stop, false).await
        } else {
            http()
                .post(format!("{}/one/command", server.url))
                .bearer_auth(A)
                .json(&stop)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap()
        };
        assert_eq!(cancelled["receipt"]["data"]["stop_confirmed"], true);
        let replay = call(&a, "awr_team_command", request, false).await;
        assert_eq!(replay["receipt"], begun["receipt"]);
        assert_eq!(replay["replayed"], true);
        let now: Value = http()
            .post(format!("{}/one/query", server.url))
            .bearer_auth(A)
            .json(&q)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(now["data"]["state"], "cancelled");
        assert_eq!(now["data"]["execution_authorized"], false);
    }
    assert_eq!(
        admin
            .query_one("SELECT count(*) FROM awr_team.outbox", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    a.cancel().await.unwrap();
    b.cancel().await.unwrap();
}

#[tokio::test]
async fn admission_observation_and_authorized_recovery_share_transport_identity() {
    for trusted in [false, true] {
        recovery_over_transports(trusted, "caller_managed", false).await;
    }
    recovery_over_transports(true, "reference_write_v1", false).await;
}

#[tokio::test]
async fn previous_epoch_recovery_requires_explicit_review_over_http_and_replays_over_mcp() {
    recovery_over_transports(false, "caller_managed", true).await;
    recovery_over_transports(true, "reference_write_v1", true).await;
}

#[tokio::test]
async fn baseline_transition_discovery_and_report_are_concise_and_transport_stable() {
    for operation in ["fast_forward_only", "merge_no_ff"] {
        baseline_report_over_transports(operation).await;
    }
}

async fn baseline_report_over_transports(operation: &str) {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let mut contract: awr_team::WorkContract = serde_json::from_value(
        admin
            .query_one(
                "SELECT contract_json FROM awr_team.work_contracts WHERE work_id='a'",
                &[],
            )
            .await
            .unwrap()
            .get(0),
    )
    .unwrap();
    contract.codec = awr_team::WorkContract::CODEC_V3.into();
    contract.completion_policy = awr_team::ExecutionSettlementPolicy::COMPLETION_POLICY.into();
    contract.execution_settlement = Some(awr_team::ExecutionSettlementPolicy {
        mode: awr_team::ExecutionSettlementMode::IndependentWorkspaceV1,
        workspace_id: "mcp-workspace".into(),
    });
    admin
        .execute(
            "UPDATE awr_team.work_contracts SET contract_json=$1,contract_hash=$2 WHERE work_id='a'",
            &[&json!(contract), &contract.hash().unwrap()],
        )
        .await
        .unwrap();
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let command_schema = &tools
        .iter()
        .find(|tool| tool.name == "awr_team_command")
        .unwrap()
        .input_schema;
    let fields = &command_schema["properties"]["args"]["properties"];
    let transition_schema = &fields["baseline_transition"];
    assert_eq!(transition_schema["additionalProperties"], false);
    assert_eq!(
        transition_schema["required"],
        json!([
            "kind",
            "operation",
            "workspace_before_revision",
            "imported_revision",
            "workspace_after_revision",
            "contribution_paths"
        ])
    );
    assert_eq!(
        transition_schema["properties"]["operation"]["enum"],
        json!(["fast_forward_only", "merge_no_ff"])
    );
    assert_eq!(
        transition_schema["properties"]["contribution_paths"]["maxItems"],
        128
    );
    assert_eq!(
        transition_schema["properties"]["contribution_paths"]["uniqueItems"],
        true
    );
    let trees = &transition_schema["properties"]["contribution_trees"];
    assert_eq!(trees["additionalProperties"], false);
    assert_eq!(trees["required"], json!(["imported", "result"]));
    for field in ["imported", "result"] {
        assert_eq!(trees["properties"][field]["type"], "string");
    }
    assert!(fields.get("baseline_transition_provenance").is_none());
    assert!(
        fields["observed_paths"]["description"]
            .as_str()
            .unwrap()
            .contains("all actual workspace effects")
    );
    let transition_description = transition_schema["description"].as_str().unwrap();
    assert!(transition_description.contains("caller-asserted Git attribution"));
    assert!(transition_description.contains("never scope"));
    assert!(transition_description.contains("verify the delivered commit"));
    assert!(transition_description.contains("reviewed baseline task"));
    assert!(transition_description.contains("fresh independent review"));
    assert!(
        transition_schema["properties"]["contribution_paths"]["description"]
            .as_str()
            .unwrap()
            .contains("Provenance only")
    );
    let claim = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "transition-claim",
            "claim.acquire",
            json!({"session_id":"session-a","expected_session_version":"1",
                "expected_work_version":"0","ttl_seconds":60}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let claim = &claim["receipt"]["data"];
    let prepared_execution = prepared(&client).await;
    let execution = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared_execution,
            "transition-prepare",
            "execution.prepare",
            json!({"session_id":"session-a","expected_session_version":"1",
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"],
                "expected_work_version":prepared_execution["data"]["runtime"]["work_version"],
                "input_digest":"a".repeat(64),"declared_scope":["src"]}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let execution = &execution["receipt"]["data"];
    let prepared_start = prepared(&client).await;
    let started = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared_start,
            "transition-start",
            "execution.start",
            json!({"session_id":"session-a","expected_session_version":"1",
                "execution_id":execution["execution_id"],
                "expected_execution_version":execution["execution_version"],
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"],
                "expected_work_version":prepared_start["data"]["runtime"]["work_version"],
                "execution_mode":"caller_managed"}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let mut transition = json!({
        "kind":"caller_asserted_git_baseline_v1",
        "operation":operation,
        "workspace_before_revision":{
            "resource":"local-repository:mcp-regression","format":"git_sha1","value":"1".repeat(40)},
        "imported_revision":{
            "resource":"local-repository:mcp-regression","format":"git_sha1","value":"2".repeat(40)},
        "workspace_after_revision":{
            "resource":"local-repository:mcp-regression","format":"git_sha1","value":"2".repeat(40)},
        "contribution_paths":[]
    });
    if operation == "merge_no_ff" {
        transition["workspace_after_revision"]["value"] = json!("3".repeat(40));
    }
    let mut report = serde_json::to_value(command(
        &prepared(&client).await,
        "transition-report",
        "execution.report",
        json!({"session_id":"session-a","expected_session_version":"1",
            "execution_id":execution["execution_id"],
            "expected_execution_version":started["receipt"]["data"]["execution_version"],
            "outcome":"succeeded","output_digest":"b".repeat(64),
            "observed_paths":["src/imported.rs"],"note":"Reported the actual transition.",
            "workspace_settlement":{"workspace_id":"mcp-workspace","input_digest":"a".repeat(64),
                "environment_digest":"c".repeat(64),"claim_id":claim["claim_id"],
                "expected_fence":claim["fence"],"expected_lease_version":claim["lease_version"],
                "executor_stopped":true,"no_external_effects":true},
            "baseline_transition":transition.clone()}),
    ))
    .unwrap();
    // A terminal report without an explicit effect declaration is refused with the same
    // value-free diagnostic on both transports, and leaves the request id unused.
    let mut incomplete = report.clone();
    incomplete["args"]["workspace_settlement"]
        .as_object_mut()
        .unwrap()
        .remove("no_external_effects");
    let invalid_report = async |input: &Value| {
        let refused = http()
            .post(format!("{}/one/command", server.url))
            .bearer_auth(A)
            .json(input)
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), reqwest::StatusCode::BAD_REQUEST);
        let body = refused.json::<Value>().await.unwrap();
        assert_eq!(body["code"], "InvalidInput");
        assert_eq!(body["request_reserved"], false);
        assert!(!body.to_string().contains("mcp-workspace"));
        assert_eq!(
            call(&client, "awr_team_command", input.clone(), true).await,
            body
        );
        body
    };
    let body = invalid_report(&incomplete).await;
    assert_eq!(body["reason"], "settlement_declaration_incomplete");
    assert_eq!(
        body["invalid_field"],
        "/args/workspace_settlement/no_external_effects"
    );
    assert!(
        body["next_step"]
            .as_str()
            .unwrap()
            .contains("re-send with both declarations")
    );
    incomplete["args"]["workspace_settlement"]["executor_stopped"] = Value::Null;
    incomplete["args"]["workspace_settlement"]["no_external_effects"] = json!(true);
    let null_refused = call(&client, "awr_team_command", incomplete, true).await;
    assert_eq!(
        null_refused["invalid_field"],
        "/args/workspace_settlement/executor_stopped"
    );
    if operation == "merge_no_ff" {
        let before = command_state(&admin).await;
        for different_trees in [false, true] {
            if different_trees {
                report["args"]["baseline_transition"]["contribution_trees"] =
                    json!({"imported":"4".repeat(40),"result":"5".repeat(40)});
            }
            let body = invalid_report(&report).await;
            assert_eq!(body["reason"], "baseline_contribution_unclear");
            assert_eq!(
                body["invalid_field"],
                "/args/baseline_transition/contribution_paths"
            );
            let next = body["next_step"].as_str().unwrap();
            assert!(next.contains("git diff --name-only --no-renames -z"));
            assert!(next.contains("contribution_trees"));
            let text = body.to_string();
            for hidden in [
                "mcp-regression",
                "src/imported.rs",
                &"3".repeat(40),
                &"5".repeat(40),
            ] {
                assert!(!text.contains(hidden));
            }
            assert_eq!(command_state(&admin).await, before);
        }
        transition["contribution_trees"] =
            json!({"imported":"4".repeat(40),"result":"4".repeat(40)});
        report["args"]["baseline_transition"] = transition.clone();
    }
    let still_running: String = admin
        .query_one(
            "SELECT state FROM awr_team.executions WHERE id=$1",
            &[&execution["execution_id"].as_str().unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(still_running, "running");
    let reported = call(&client, "awr_team_command", report.clone(), false).await;
    let data = &reported["receipt"]["data"];
    assert_eq!(data["state"], "succeeded");
    assert_eq!(
        data["baseline_transition_provenance"],
        json!({"origin":"caller_asserted","purpose":"provenance_only"})
    );
    assert!(data.get("baseline_transition").is_none());
    let payload: Value = admin
        .query_one(
            "SELECT payload_json FROM awr_team.execution_receipts WHERE id=$1",
            &[&data["receipt_id"].as_str().unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(payload["baseline_transition"], transition);
    let replay: Value = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(A)
        .json(&report)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay["receipt"], reported["receipt"]);
    assert_eq!(replay["replayed"], true);
    let mut changed = report;
    changed["args"]["baseline_transition"]["contribution_paths"] = json!(["src/relabelled.rs"]);
    changed["args"]["baseline_transition"]
        .as_object_mut()
        .unwrap()
        .remove("contribution_trees");
    assert_eq!(
        call(&client, "awr_team_command", changed, true).await["code"],
        "IdempotencyConflict"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn recovery_coverage_is_scoped_and_consistent_over_http_and_mcp() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    admin.batch_execute("INSERT INTO awr_team.work_runtime(tenant_id,project_id,scope_id,work_id,state,recovery_blocked) VALUES('reader-tenant','reader-project','main','a','pending',true)").await.unwrap();
    let recovery_query = json!({"protocol_version":1,"op":"work.recovery","work_id":"a"});
    let recovery = call(&client, "awr_team_query", recovery_query.clone(), false).await;
    assert_eq!(
        recovery["data"]["reconciliation_coverage"]["status"],
        "none"
    );
    assert!(
        recovery["data"]["guidance"]["action"]["note"]
            .as_str()
            .unwrap()
            .contains("schema owner"),
        "guidance={}",
        recovery["data"]["guidance"]
    );
    let recovery_http: Value = http()
        .post(format!("{}/one/query", server.url))
        .bearer_auth(A)
        .json(&recovery_query)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        recovery["data"]["reconciliation_coverage"],
        recovery_http["data"]["reconciliation_coverage"]
    );
    admin
        .batch_execute("UPDATE awr_team.work_runtime SET recovery_blocked=false WHERE work_id='a'")
        .await
        .unwrap();
    let taken = call(&client,"awr_team_command",serde_json::to_value(command(&prepared(&client).await,"coverage-take","claim.acquire",
        json!({"session_id":"session-a","expected_session_version":"1","expected_work_version":"0","ttl_seconds":60}))).unwrap(),false).await;
    let claim = &taken["receipt"]["data"];
    let p = prepared(&client).await;
    let intent = call(&client,"awr_team_command",serde_json::to_value(command(&p,"coverage-intent","execution.prepare",
        json!({"session_id":"session-a","expected_session_version":"1","claim_id":claim["claim_id"],
        "expected_fence":claim["fence"],"expected_lease_version":claim["lease_version"],
        "expected_work_version":p["data"]["runtime"]["work_version"],"input_digest":"a".repeat(64),"declared_scope":["src"]}))).unwrap(),false).await;
    let e = &intent["receipt"]["data"];
    let q = json!({"protocol_version":1,"op":"execution.inspect","work_id":"a","execution_id":e["execution_id"]});
    let before = call(&client, "awr_team_query", q.clone(), false).await;
    assert_eq!(before["data"]["reconciliation_coverage"]["status"], "none");
    const OP: &str =
        "awr1.coverage-credential.dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    admin.batch_execute("INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status)
        VALUES('reader-tenant','coverage-operator','human','Recovery operator','active');
        INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role)
        VALUES('reader-tenant','reader-project','coverage-operator','admin');
        INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,
        can_read,can_write,can_manage,can_reconcile_execution)
        VALUES('reader-tenant','reader-project','coverage-operator','coverage-client','00000000000000000000000001',1,true,true,true,true)").await.unwrap();
    admin.execute("INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash,project_id)
        VALUES($1,'coverage-credential','coverage-operator','coverage-client',$2,$3)",
        &[&TENANT,&awr_team_pg::workstream_credential_hash(OP).unwrap(),&PROJECT]).await.unwrap();
    let mcp = call(&client, "awr_team_query", q.clone(), false).await;
    let http_response: Value = http()
        .post(format!("{}/one/query", server.url))
        .bearer_auth(A)
        .json(&q)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mcp["data"]["reconciliation_coverage"]["status"], "covered");
    assert_eq!(
        mcp["data"]["reconciliation_coverage"],
        http_response["data"]["reconciliation_coverage"]
    );
    let coverage = mcp["data"]["reconciliation_coverage"].to_string();
    for private in [
        "coverage-operator",
        "coverage-client",
        "coverage-credential",
        OP,
    ] {
        assert!(!coverage.contains(private));
    }
    let denied = http()
        .post(format!("{}/one/query", server.url))
        .bearer_auth(NONE)
        .json(&q)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    admin.batch_execute("UPDATE awr_team.executions SET state='succeeded',terminal_reported=true WHERE work_id='a'; UPDATE awr_team.work_runtime SET recovery_blocked=true WHERE work_id='a'").await.unwrap();
    let terminal = call(&client, "awr_team_query", recovery_query, false).await;
    assert_eq!(
        terminal["data"]["reconciliation_coverage"]["status"],
        "covered"
    );
    assert!(
        terminal["data"]["guidance"]["action"]["note"]
            .as_str()
            .unwrap()
            .contains("does not guarantee availability")
    );
}

async fn recovery_over_transports(trusted: bool, mode: &str, previous_epoch: bool) {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    if trusted {
        admin.batch_execute("UPDATE awr_team.actors SET kind='system' WHERE id='agent';
            UPDATE awr_team.workstream_grants SET can_attest_execution=true WHERE client_id='cli-a'").await.unwrap();
    }
    let server = start(store).await;
    let a = connect(&server, "one", A).await.unwrap();
    let taken = call(&a,"awr_team_command",serde_json::to_value(command(&prepared(&a).await,"take","claim.acquire",
        json!({"session_id":"session-a","expected_session_version":"1","expected_work_version":"0","ttl_seconds":60}))).unwrap(),false).await;
    let claim = &taken["receipt"]["data"];
    let p = prepared(&a).await;
    let intent=call(&a,"awr_team_command",serde_json::to_value(command(&p,"intent","execution.prepare",
        json!({"session_id":"session-a","expected_session_version":"1","claim_id":claim["claim_id"],
        "expected_fence":claim["fence"],"expected_lease_version":claim["lease_version"],
        "expected_work_version":p["data"]["runtime"]["work_version"],"input_digest":"a".repeat(64),"declared_scope":["src"]}))).unwrap(),false).await;
    let e = &intent["receipt"]["data"];
    let p = prepared(&a).await;
    let request=serde_json::to_value(command(&p,"start","execution.start",json!({"session_id":"session-a",
        "expected_session_version":"1","execution_id":e["execution_id"],"expected_execution_version":"1",
        "claim_id":claim["claim_id"],"expected_fence":claim["fence"],"expected_lease_version":claim["lease_version"],
        "expected_work_version":p["data"]["runtime"]["work_version"],"execution_mode":mode,
        "expected_input_digest":"a".repeat(64)}))).unwrap();
    if !trusted {
        let mut denied = request.clone();
        denied["request_id"] = json!("denied-reference-mode");
        denied["args"]["execution_mode"] = json!("reference_write_v1");
        let response = http()
            .post(format!("{}/one/command", server.url))
            .bearer_auth(A)
            .json(&denied)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
    }
    let started: Value = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(A)
        .json(&request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(started["execution_authorized"], true);
    assert_eq!(started["receipt"]["data"]["execution_mode"], mode);
    assert_eq!(started["receipt"]["data"]["input_digest"], "a".repeat(64));
    let replay = call(&a, "awr_team_command", request, false).await;
    assert_eq!(replay["receipt"], started["receipt"]);
    assert_eq!(replay["execution_authorized"], false);
    let report=serde_json::to_value(command(&prepared(&a).await,"report","execution.report",json!({"session_id":"session-a",
        "expected_session_version":"1","execution_id":e["execution_id"],"expected_execution_version":"2",
        "outcome":"succeeded","output_digest":"b".repeat(64),"observed_paths":["src/output"],"note":"Caller observed an output."}))).unwrap();
    let observed = call(&a, "awr_team_command", report.clone(), false).await;
    assert_eq!(observed["receipt"]["data"]["state"], "unknown");
    let retried: Value = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(A)
        .json(&report)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(retried["receipt"], observed["receipt"]);
    assert_eq!(retried["execution_authorized"], false);
    let inspect = call(
        &a,
        "awr_team_query",
        json!({"protocol_version":1,"op":"execution.inspect",
        "work_id":"a","execution_id":e["execution_id"]}),
        false,
    )
    .await;
    assert_eq!(inspect["data"]["recovery_blocked"], true);
    assert_eq!(inspect["data"]["automatic_resume"], false);
    let r=admin.query_one("SELECT (SELECT count(*) FROM awr_team.execution_receipts),
        (SELECT state FROM awr_team.resource_reservations LIMIT 1),(SELECT count(*) FROM awr_team.outbox)",&[]).await.unwrap();
    assert_eq!(r.get::<_, i64>(0), 1);
    assert_eq!(r.get::<_, String>(1), "unknown");
    assert_eq!(r.get::<_, i64>(2), 0);
    let facts = json!({"outcome":"succeeded","input_digest":"a".repeat(64),"output_digest":"b".repeat(64),
        "environment_digest":"c".repeat(64),"observed_paths":["src/output"],"note":"Reviewed the actual effect and its output."});
    let attestation = serde_json::to_value(command(&prepared(&a).await, "attest", "execution.attest",
        json!({"session_id":"session-a","expected_session_version":"1","execution_id":e["execution_id"],
        "expected_execution_version":"3","facts":facts}))).unwrap();
    let attested = call(&a, "awr_team_command", attestation.clone(), !trusted).await;
    if trusted {
        assert_eq!(
            attested["receipt"]["data"]["receipt_kind"],
            "trusted_executor"
        );
        assert_eq!(attested["receipt"]["data"]["recovery_blocked"], true);
        let replay: Value = http()
            .post(format!("{}/one/command", server.url))
            .bearer_auth(A)
            .json(&attestation)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(replay["receipt"], attested["receipt"]);
        assert_eq!(replay["execution_authorized"], false);
    }
    let inspected = call(
        &a,
        "awr_team_query",
        json!({"protocol_version":1,"op":"execution.inspect",
        "work_id":"a","execution_id":e["execution_id"]}),
        false,
    )
    .await;
    let p = prepared(&a).await;
    let denied = serde_json::to_value(command(&p,"unprivileged-recovery","execution.reconcile",
        json!({"session_id":"session-a","expected_session_version":"1","execution_id":e["execution_id"],
        "expected_execution_version":inspected["data"]["execution_version"],"expected_work_version":p["data"]["runtime"]["work_version"],
        "reviewed_receipt_id":inspected["data"]["latest_receipt"]["receipt_id"],"clear_recovery_block":true,"facts":facts}))).unwrap();
    call(&a, "awr_team_command", denied, true).await;
    if previous_epoch {
        // Simulate restore fencing only. Both unknown and settled executions
        // retain their versions and receipts across this boundary.
        admin.batch_execute("UPDATE awr_team.projects SET coordinator_epoch='restored-generation',project_revision=project_revision+1
            WHERE tenant_id='reader-tenant' AND id='reader-project';
            UPDATE awr_team.sessions SET state='interrupted',session_version=session_version+1 WHERE state='active';
            UPDATE awr_team.claims SET state='revoked',lease_version=lease_version+1 WHERE state='active';
            UPDATE awr_team.work_runtime SET recovery_blocked=true,last_fence=last_fence+1,work_version=work_version+1;
            UPDATE awr_team.resource_reservations SET state='unknown' WHERE state='reserved'").await.unwrap();
    }
    const OP: &str =
        "awr1.operator.dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    admin
        .batch_execute(
            "INSERT INTO awr_team.actors(tenant_id,id,kind,display_name,status)
        VALUES('reader-tenant','operator','human','Operator','active');
        INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role)
        VALUES('reader-tenant','reader-project','operator','admin')",
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO awr_team.credentials(tenant_id,id,actor_id,client_id,secret_hash)
        VALUES($1,'operator','operator','operator-cli',$2)",
            &[
                &TENANT,
                &awr_team_pg::workstream_credential_hash(OP).unwrap(),
            ],
        )
        .await
        .unwrap();
    admin.execute("INSERT INTO awr_team.workstream_grants(tenant_id,project_id,actor_id,client_id,workstream_id,authority_version,
        can_read,can_write,can_manage,can_reconcile_execution) VALUES($1,$2,'operator','operator-cli',$3,1,true,true,true,true)",
        &[&TENANT,&PROJECT,&awr_core::Id::from(1).to_string()]).await.unwrap();
    let op = connect(&server, "one", OP).await.unwrap();
    let session = call(
        &op,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&op).await,
            "operator-session",
            "session.start",
            json!({"conversation_id":"recovery"}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let viewed = call(
        &op,
        "awr_team_query",
        json!({"protocol_version":1,"op":"execution.inspect",
        "work_id":"a","execution_id":e["execution_id"]}),
        false,
    )
    .await;
    assert_eq!(viewed["data"]["reconciliation_authority"], true);
    // The selected execution belongs to the developer, but the authority
    // reported in both views must belong to the authenticated viewer.
    let observe_original = json!({"protocol_version":1,"op":"work.observe",
        "work_id":"a","session_id":"session-a"});
    let operator_view = call(&op, "awr_team_query", observe_original.clone(), false).await;
    assert_eq!(operator_view["data"]["session"]["id"], "session-a");
    assert_eq!(
        operator_view["data"]["session_execution"]["reconciliation_authority"],
        true
    );
    assert_eq!(
        operator_view["data"]["execution"]["reconciliation_authority"],
        true
    );
    let developer_view = call(&a, "awr_team_query", observe_original, false).await;
    assert_eq!(
        developer_view["data"]["session_execution"]["reconciliation_authority"],
        false
    );
    assert_eq!(
        developer_view["data"]["execution"]["reconciliation_authority"],
        false
    );
    assert_eq!(
        viewed["data"]["previous_epoch_review_required"],
        previous_epoch
    );
    assert_eq!(
        viewed["data"]["previous_epoch_recovery_available"],
        previous_epoch
    );
    assert_eq!(viewed["data"]["execution_coordinator_epoch"], "epoch-a");
    if previous_epoch {
        assert_eq!(
            viewed["data"]["state"],
            if trusted { "succeeded" } else { "unknown" }
        );
        assert_eq!(
            viewed["data"]["execution_version"],
            inspected["data"]["execution_version"]
        );
        assert_eq!(
            viewed["data"]["latest_receipt"]["receipt_id"],
            inspected["data"]["latest_receipt"]["receipt_id"]
        );
    }
    let p = prepared(&op).await;
    let mut request = serde_json::to_value(command(&p,"operator-recovery","execution.reconcile",
        json!({"session_id":session["receipt"]["data"]["session_id"],"expected_session_version":"1","execution_id":e["execution_id"],
        "expected_execution_version":viewed["data"]["execution_version"],"expected_work_version":p["data"]["runtime"]["work_version"],
        "reviewed_receipt_id":viewed["data"]["latest_receipt"]["receipt_id"],"clear_recovery_block":true,"facts":facts}))).unwrap();
    if previous_epoch {
        let denied = http()
            .post(format!("{}/one/command", server.url))
            .bearer_auth(OP)
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), 409);
        assert_eq!(
            denied.json::<Value>().await.unwrap()["code"],
            "EpochChanged"
        );
        request["args"]["previous_epoch_recovery"] = json!({
            "execution_epoch":viewed["data"]["execution_coordinator_epoch"],
            "executor_stopped":true,"review_reference":"fixture:reviewed-restore-barrier"});
    }
    let settled: Value = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(OP)
        .json(&request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(settled["receipt"]["data"]["receipt_kind"], "reconcile");
    assert_eq!(settled["receipt"]["data"]["recovery_blocked"], false);
    assert_eq!(settled["receipt"]["data"]["work_completed"], false);
    assert_eq!(
        settled["receipt"]["data"]["previous_epoch_reconciled"],
        previous_epoch
    );
    assert_eq!(
        settled["receipt"]["data"]["execution_coordinator_epoch"],
        "epoch-a"
    );
    assert_eq!(
        settled["receipt"]["data"]["reporting_coordinator_epoch"],
        if previous_epoch {
            "restored-generation"
        } else {
            "epoch-a"
        }
    );
    let replay = call(&op, "awr_team_command", request, false).await;
    assert_eq!(replay["receipt"], settled["receipt"]);
    assert_eq!(replay["execution_authorized"], false);
    op.cancel().await.unwrap();
    a.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_session_journal_reconnects_replays_and_shares_http_outcomes() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let a = connect(&server, "one", A).await.unwrap();
    let b = connect(&server, "one", B).await.unwrap();
    let prep = prepared(&a).await;
    let request = serde_json::to_value(command(
        &prep,
        "mcp-start",
        "session.start",
        json!({"conversation_id":"sdk-conversation"}),
    ))
    .unwrap();
    let started = call(&a, "awr_team_command", request.clone(), false).await;
    let id = started["receipt"]["data"]["session_id"].as_str().unwrap();
    a.cancel().await.unwrap(); // MCP connection lifetime is not durable session lifetime.
    let a = connect(&server, "one", A).await.unwrap();
    let inspected = call(
        &a,
        "awr_team_query",
        json!({"protocol_version":1,"op":"command.inspect","work_id":"a","request_id":"mcp-start"}),
        false,
    )
    .await;
    assert_eq!(inspected["data"]["receipt"], started["receipt"]);
    let replay = call(&a, "awr_team_command", request.clone(), false).await;
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["receipt"], started["receipt"]);
    let http_replay: Value = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(A)
        .json(&request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(http_replay, replay);
    let mut changed = request.clone();
    changed["args"]["conversation_id"] = json!("different-intent");
    assert_eq!(
        call(&a, "awr_team_command", changed, true).await["code"],
        "IdempotencyConflict"
    );
    assert_eq!(
        call(&b, "awr_team_command", request, true).await["code"],
        "Forbidden"
    );
    let prep = prepared(&a).await;
    let checkpoint=serde_json::to_value(command(&prep,"mcp-checkpoint","session.checkpoint",json!({"session_id":id,
        "expected_session_version":"1","context_hash":prep["data"]["context_hash"],"next_action":"Review the SDK integration","open_loops":["business acceptance pending"]}))).unwrap();
    let mut mismatch = checkpoint.clone();
    mismatch["args"]["context_hash"] = json!("0".repeat(64));
    let mismatch = call(&a, "awr_team_command", mismatch, true).await;
    assert_eq!(mismatch["code"], "PreconditionsChanged");
    assert!(
        mismatch["next_step"]
            .as_str()
            .unwrap()
            .contains("consume a fresh work.prepare")
    );
    assert!(
        mismatch["next_step"]
            .as_str()
            .unwrap()
            .contains("session.inspect's context_hash is historical")
    );
    call(&a, "awr_team_command", checkpoint, false).await;
    let session = call(
        &a,
        "awr_team_query",
        json!({"protocol_version":1,"op":"session.inspect","session_id":id}),
        false,
    )
    .await;
    assert_eq!(
        session["data"]["items"][0]["next_action"],
        "Review the SDK integration"
    );
    let end = serde_json::to_value(command(
        &prepared(&a).await,
        "mcp-end",
        "session.end",
        json!({"session_id":id,"expected_session_version":"2"}),
    ))
    .unwrap();
    call(&a, "awr_team_command", end, false).await;
    let unknown=call(&a,"awr_team_query",json!({"protocol_version":1,"op":"command.inspect","work_id":"a","request_id":"not-submitted"}),false).await;
    assert_eq!(unknown["data"]["state"], "unknown");
    let count: i64 = admin
        .query_one(
            "SELECT count(*) FROM awr_team.operations WHERE client_id='cli-a'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 3);
    a.cancel().await.unwrap();
    b.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_session_end_known_rejection_guides_release_without_private_state() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let contract = call(
        &client,
        "awr_team_input_contract",
        json!({"protocol_version":1,"tool":"awr_team_command","op":"session.end"}),
        false,
    )
    .await;
    let contract_args = &contract["schema"]["properties"]["args"];
    assert_eq!(contract_args["additionalProperties"], false);
    assert_eq!(
        contract_args["required"],
        json!(["session_id", "expected_session_version"])
    );
    assert_eq!(
        contract_args["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        [
            "expected_session_version".to_owned(),
            "session_id".to_owned()
        ]
        .into_iter()
        .collect()
    );
    assert!(!contract_args.to_string().contains("source_locator"));
    let claimed = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "session-close-claim",
            "claim.acquire",
            json!({"session_id":"session-a","expected_session_version":"1",
                "expected_work_version":"0","ttl_seconds":60}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let claim = claimed["receipt"]["data"].clone();
    let rejected_request_id = "session-close-known-rejection";
    let rejected = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            rejected_request_id,
            "session.end",
            json!({"session_id":"session-a","expected_session_version":"1"}),
        ))
        .unwrap(),
        true,
    )
    .await;
    assert_session_end_rejection(
        &rejected,
        "ACTIVE_CLAIM",
        "claim.release",
        &["session-a", claim["claim_id"].as_str().unwrap(), A],
    );
    let inspected = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"command.inspect","work_id":"a",
            "request_id":rejected_request_id}),
        false,
    )
    .await;
    assert_eq!(inspected["data"]["state"], "unknown");
    assert_eq!(
        admin
            .query_one(
                "SELECT count(*) FROM awr_team.operations WHERE request_id=$1",
                &[&rejected_request_id],
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );

    admin.batch_execute("INSERT INTO awr_team.wait_items(tenant_id,project_id,id,session_id,work_id,question,state)
        VALUES('reader-tenant','reader-project','mcp-private-wait','session-a','a','private wait','open')").await.unwrap();
    let wait_request_id = "session-close-known-wait";
    let waiting = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            wait_request_id,
            "session.end",
            json!({"session_id":"session-a","expected_session_version":"1"}),
        ))
        .unwrap(),
        true,
    )
    .await;
    assert_session_end_rejection(
        &waiting,
        "WAIT_OPEN",
        "Resolve the open wait",
        &["session-a", "mcp-private-wait", "private wait", A],
    );

    admin.batch_execute("INSERT INTO awr_team.executions(tenant_id,project_id,id,work_id,session_id,fence,contract_hash,executor_actor_id,state)
        VALUES('reader-tenant','reader-project','mcp-private-execution','a','session-a',1,'contract','agent','unknown')").await.unwrap();
    let recovery_request_id = "session-close-known-recovery";
    let recovering = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            recovery_request_id,
            "session.end",
            json!({"session_id":"session-a","expected_session_version":"1"}),
        ))
        .unwrap(),
        true,
    )
    .await;
    assert_session_end_rejection(
        &recovering,
        "UNRESOLVED_EFFECTS",
        "work.observe",
        &["session-a", "mcp-private-execution", "private wait", A],
    );
    let rejected_operations = admin
        .query_one(
            "SELECT count(*) FROM awr_team.operations WHERE request_id=ANY($1)",
            &[&&[rejected_request_id, wait_request_id, recovery_request_id][..]],
        )
        .await
        .unwrap()
        .get::<_, i64>(0);
    assert_eq!(rejected_operations, 0);
    admin
        .batch_execute(
            "UPDATE awr_team.executions SET state='succeeded' WHERE id='mcp-private-execution';
        UPDATE awr_team.wait_items SET state='replied' WHERE id='mcp-private-wait'",
        )
        .await
        .unwrap();

    let released = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "session-close-release",
            "claim.release",
            json!({"session_id":"session-a","expected_session_version":"1",
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"]}),
        ))
        .unwrap(),
        false,
    )
    .await;
    assert_eq!(released["receipt"]["data"]["state"], "released");
    let ended = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "session-close-after-release",
            "session.end",
            json!({"session_id":"session-a","expected_session_version":"1"}),
        ))
        .unwrap(),
        false,
    )
    .await;
    assert_eq!(ended["receipt"]["data"]["state"], "ended");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn initialized_clients_recheck_revocation_for_tools_and_discovery() {
    let (_guard, admin, _, store) = setup().await;
    let server = start(store).await;
    let a = connect(&server, "one", A).await.unwrap();
    let b = connect(&server, "one", B).await.unwrap();
    let request = serde_json::to_value(command(
        &prepared(&a).await,
        "reader-cannot-write",
        "session.start",
        json!({"conversation_id":"reader"}),
    ))
    .unwrap();
    assert_eq!(
        call(&a, "awr_team_command", request, true).await["code"],
        "Forbidden"
    );
    admin
        .batch_execute(
            "UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='reader-a'",
        )
        .await
        .unwrap();
    assert!(a.list_all_tools().await.is_err());
    assert!(
        a.call_tool(
            CallToolRequestParams::new("awr_team_query").with_arguments(
                json!({"protocol_version":1,"op":"work.list"})
                    .as_object()
                    .unwrap()
                    .clone()
            )
        )
        .await
        .is_err()
    );
    assert!(b.list_all_tools().await.is_ok());
    admin.batch_execute("UPDATE awr_team.workstream_grants SET can_read=false,grant_version=grant_version+1 WHERE client_id='cli-b'").await.unwrap();
    assert!(b.list_all_tools().await.is_err());
    let count: i64 = admin
        .query_one("SELECT count(*) FROM awr_team.operations", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
    a.cancel().await.unwrap();
    b.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_rejects_forged_identity_unsupported_operations_and_context_truncation() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let a = connect(&server, "one", A).await.unwrap();
    for field in [
        "tenant_id",
        "project_id",
        "actor_id",
        "client_id",
        "grants",
        "project",
    ] {
        let mut query = json!({"protocol_version":1,"op":"capabilities"});
        query[field] = json!("forged");
        // Authority forgeries are denied by the perimeter before strict decoding;
        // an unrelated unknown field still fails the input schema.
        let expected = if field == "project" {
            "InvalidInput"
        } else {
            "Forbidden"
        };
        assert_eq!(
            call(&a, "awr_team_query", query, true).await["code"],
            expected
        );
        let mut c = serde_json::to_value(command(
            &prepared(&a).await,
            "forged",
            "session.start",
            json!({"conversation_id":"fake"}),
        ))
        .unwrap();
        c[field] = json!("forged");
        assert_eq!(
            call(&a, "awr_team_command", c, true).await["code"],
            expected
        );
    }
    for op in ["execution.dispatch", "work.unimplemented", "claim.transfer"] {
        let c = serde_json::to_value(command(&prepared(&a).await, "unimplemented", op, json!({})))
            .unwrap();
        assert_eq!(
            call(&a, "awr_team_command", c, true).await["code"],
            "Unsupported"
        );
    }
    assert_eq!(
        call(
            &a,
            "awr_team_query",
            json!({"protocol_version":2,"op":"capabilities"}),
            true
        )
        .await["code"],
        "Unsupported"
    );
    assert_eq!(
        call(
            &a,
            "awr_team_query",
            json!({"protocol_version":1,"op":"work.prepare","work_id":"a","max_context_bytes":1}),
            true
        )
        .await["code"],
        "ContextIncomplete"
    );
    let count: i64 = admin
        .query_one("SELECT count(*) FROM awr_team.operations", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
    a.cancel().await.unwrap();
}

#[tokio::test]
async fn mcp_http_perimeter_bounds_bodies_and_refuses_sticky_transport_authority() {
    let (_guard, _, _, store) = setup().await;
    let server = start(store).await;
    let request = rpc("tools/list", json!({}));
    let response = raw(&server, A).json(&request).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(response.headers().get("mcp-session-id").is_none());
    for (header, value) in [("host", "attacker.invalid"), ("origin", "http://localhost")] {
        assert_eq!(
            raw(&server, A)
                .header(header, value)
                .json(&request)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    assert_eq!(
        raw(&server, A)
            .header("authorization", format!("Bearer {B}"))
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        raw(&server, "invalid")
            .header("mcp-session-id", "copied-session")
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        raw(&server, A)
            .header("content-type", "application/json")
            .body("x".repeat(65537))
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    let bad = raw(&server, A)
        .header("content-type", "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    // RMCP reports an undecodable JSON body as unsupported media (415).
    assert_eq!(bad.status(), 415);
    assert!(!bad.text().await.unwrap().contains(A));
    let methods = raw(&server, A)
        .json(&rpc(
            "tools/call",
            json!({"name":"awr_work_complete","arguments":{}}),
        ))
        .send()
        .await
        .unwrap();
    let result: Value = methods.json().await.unwrap();
    assert!(result.get("error").is_some() || result["result"]["isError"] == true);
}

#[tokio::test]
async fn mcp_envelope_limit_never_returns_a_partial_large_checkpoint() {
    let (_guard, admin, _, store) = setup().await;
    // Operator/imported historical data can exceed today's journal write limit.
    let long = "PRIVATE_LARGE_CONTENT".repeat(30000);
    admin
        .execute(
            "UPDATE awr_team.checkpoints SET next_action=$1 WHERE id='cp-session-a'",
            &[&long],
        )
        .await
        .unwrap();
    let server = start(store).await;
    let result=raw(&server,A).json(&rpc("tools/call",json!({"name":"awr_team_query","arguments":{"protocol_version":1,"op":"session.inspect","session_id":"session-a"}}))).send().await.unwrap();
    assert_eq!(result.status(), 409);
    assert_eq!(result.headers()["cache-control"], "no-store");
    let body = result.text().await.unwrap();
    assert!(body.contains("ResponseTooLarge"));
    assert!(!body.contains("PRIVATE_LARGE_CONTENT"));
}

async fn assert_command_rejection(
    server: &Server,
    client: &Client,
    input: &Value,
    status: reqwest::StatusCode,
    field: Option<&str>,
    constraint: Option<&str>,
    hidden: &[&str],
) {
    let mcp = call(client, "awr_team_command", input.clone(), true).await;
    let response = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(A)
        .json(input)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), status);
    let body: Value = response.json().await.unwrap();
    assert_eq!(mcp, body);
    if let Some(field) = field {
        assert_eq!(body["invalid_field"], field);
        assert_eq!(body["constraint"], constraint.unwrap());
        assert!(
            body["next_step"]
                .as_str()
                .unwrap()
                .contains("decimal strings")
        );
    } else {
        assert!(body.get("invalid_field").is_none());
    }
    let text = body.to_string();
    for secret in hidden {
        assert!(!text.contains(secret), "{secret}");
    }
    assert!(text.len() < 1024, "{}", text.len());
}

#[tokio::test]
async fn execution_start_schema_names_missing_mode_on_http_and_mcp() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let schema = &tools
        .iter()
        .find(|tool| tool.name == "awr_team_command")
        .unwrap()
        .input_schema;
    let flat = &schema["properties"]["args"]["properties"];
    assert_eq!(
        flat["execution_mode"]["enum"],
        json!(["caller_managed", "reference_write_v1"])
    );
    assert_eq!(
        flat["expected_input_digest"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(
        flat["expected_work_version"]["pattern"],
        "^(0|[1-9][0-9]*)$"
    );
    assert_eq!(flat["input_digest"]["type"], json!(["string", "null"]));
    let start_branch = schema["allOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|branch| branch["if"]["properties"]["op"]["const"] == "execution.start")
        .unwrap();
    let start_args = &start_branch["then"]["properties"]["args"];
    assert_eq!(start_args["additionalProperties"], false);
    assert!(
        start_args["required"]
            .as_array()
            .unwrap()
            .contains(&json!("execution_mode"))
    );
    assert!(
        !start_args["required"]
            .as_array()
            .unwrap()
            .contains(&json!("expected_input_digest"))
    );

    let taken = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "start-schema-claim",
            "claim.acquire",
            json!({"session_id":"session-a","expected_session_version":"1",
                "expected_work_version":"0","ttl_seconds":60}),
        ))
        .unwrap(),
        false,
    )
    .await;
    assert_eq!(taken["receipt"]["execution_authorized"], false);
    let claim = taken["receipt"]["data"].clone();
    let prepared_for_intent = prepared(&client).await;
    let intent = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared_for_intent,
            "start-schema-prepare",
            "execution.prepare",
            json!({"session_id":"session-a","expected_session_version":"1",
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"],
                "expected_work_version":prepared_for_intent["data"]["runtime"]["work_version"],
                "input_digest":"a".repeat(64),"declared_scope":["src"]}),
        ))
        .unwrap(),
        false,
    )
    .await;
    assert_eq!(intent["receipt"]["execution_authorized"], false);
    assert_eq!(intent["receipt"]["data"]["dispatched"], false);
    let execution = intent["receipt"]["data"].clone();
    let header = prepared(&client).await;
    let revision = header["project_revision"].clone();
    let digest = "a".repeat(64);
    let accepted = json!({
        "session_id":"session-a",
        "expected_session_version":"1",
        "execution_id":execution["execution_id"],
        "expected_execution_version":execution["execution_version"],
        "claim_id":claim["claim_id"],
        "expected_fence":claim["fence"],
        "expected_lease_version":claim["lease_version"],
        "expected_work_version":header["data"]["runtime"]["work_version"],
        "execution_mode":"caller_managed",
        "expected_input_digest":Value::Null
    });
    let request = |id: &str, args: &Value| {
        serde_json::to_value(command(&header, id, "execution.start", args.clone())).unwrap()
    };
    let hidden = [
        "synthetic-private-mode",
        "synthetic-secret-key",
        "synthetic-secret-value",
        "private-digest-sentinel",
    ];

    let mut missing_mode = accepted.clone();
    missing_mode
        .as_object_mut()
        .unwrap()
        .remove("execution_mode");
    assert_command_rejection(
        &server,
        &client,
        &request("start-missing-mode", &missing_mode),
        reqwest::StatusCode::BAD_REQUEST,
        Some("/args/execution_mode"),
        Some("required"),
        &hidden,
    )
    .await;

    let mut missing_claim = accepted.clone();
    missing_claim.as_object_mut().unwrap().remove("claim_id");
    assert_command_rejection(
        &server,
        &client,
        &request("start-missing-claim", &missing_claim),
        reqwest::StatusCode::BAD_REQUEST,
        Some("/args/claim_id"),
        Some("required"),
        &hidden,
    )
    .await;

    let mut unknown = accepted.clone();
    unknown["synthetic-secret-key"] = json!("synthetic-secret-value");
    assert_command_rejection(
        &server,
        &client,
        &request("start-unknown-field", &unknown),
        reqwest::StatusCode::BAD_REQUEST,
        Some("/args"),
        Some("unexpected_field"),
        &hidden,
    )
    .await;

    let mut null_execution = accepted.clone();
    null_execution["execution_id"] = Value::Null;
    assert_command_rejection(
        &server,
        &client,
        &request("start-null-execution", &null_execution),
        reqwest::StatusCode::BAD_REQUEST,
        Some("/args/execution_id"),
        Some("type"),
        &hidden,
    )
    .await;

    let mut zero_version = accepted.clone();
    zero_version["expected_work_version"] = json!("0");
    assert_command_rejection(
        &server,
        &client,
        &request("start-zero-version", &zero_version),
        reqwest::StatusCode::BAD_REQUEST,
        Some("/args/expected_work_version"),
        Some("pattern"),
        &hidden,
    )
    .await;

    let mut bad_type = accepted.clone();
    bad_type["expected_fence"] = json!(1);
    assert_command_rejection(
        &server,
        &client,
        &request("start-fence-type", &bad_type),
        reqwest::StatusCode::BAD_REQUEST,
        Some("/args/expected_fence"),
        Some("type"),
        &hidden,
    )
    .await;

    let mut bad_digest = accepted.clone();
    bad_digest["expected_input_digest"] = json!("private-digest-sentinel");
    assert_command_rejection(
        &server,
        &client,
        &request("start-bad-digest", &bad_digest),
        reqwest::StatusCode::BAD_REQUEST,
        Some("/args/expected_input_digest"),
        Some("pattern"),
        &hidden,
    )
    .await;

    let mut reference_missing = accepted.clone();
    reference_missing["execution_mode"] = json!("reference_write_v1");
    reference_missing
        .as_object_mut()
        .unwrap()
        .remove("expected_input_digest");
    assert_command_rejection(
        &server,
        &client,
        &request("start-reference-missing-digest", &reference_missing),
        reqwest::StatusCode::BAD_REQUEST,
        Some("/args/expected_input_digest"),
        Some("required"),
        &hidden,
    )
    .await;

    let mut reference_null = accepted.clone();
    reference_null["execution_mode"] = json!("reference_write_v1");
    assert_command_rejection(
        &server,
        &client,
        &request("start-reference-null-digest", &reference_null),
        reqwest::StatusCode::BAD_REQUEST,
        Some("/args/expected_input_digest"),
        Some("type"),
        &hidden,
    )
    .await;

    let mut unknown_mode = accepted.clone();
    unknown_mode["execution_mode"] = json!("synthetic-private-mode");
    unknown_mode["expected_input_digest"] = json!(digest);
    assert_command_rejection(
        &server,
        &client,
        &request("start-unknown-mode", &unknown_mode),
        reqwest::StatusCode::NOT_IMPLEMENTED,
        None,
        None,
        &hidden,
    )
    .await;
    let unknown_body = call(
        &client,
        "awr_team_command",
        request("start-unknown-mode", &unknown_mode),
        true,
    )
    .await;
    assert_eq!(unknown_body["code"], "Unsupported");

    let mut unattested = accepted.clone();
    unattested["execution_mode"] = json!("reference_write_v1");
    unattested["expected_input_digest"] = json!(digest);
    assert_command_rejection(
        &server,
        &client,
        &request("start-reference-unattested", &unattested),
        reqwest::StatusCode::FORBIDDEN,
        None,
        None,
        &hidden,
    )
    .await;

    let mut mismatched = accepted.clone();
    mismatched["expected_input_digest"] = json!("b".repeat(64));
    assert_command_rejection(
        &server,
        &client,
        &request("start-mismatched-digest", &mismatched),
        reqwest::StatusCode::CONFLICT,
        None,
        None,
        &hidden,
    )
    .await;
    assert_eq!(
        call(
            &client,
            "awr_team_command",
            request("start-mismatched-digest", &mismatched),
            true,
        )
        .await["code"],
        "PreconditionsChanged"
    );
    assert_eq!(prepared(&client).await["project_revision"], revision);

    let started: Value = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(A)
        .json(&request("start-caller-null-digest", &accepted))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(started["execution_authorized"], true);
    assert_eq!(
        started["receipt"]["data"]["execution_mode"],
        "caller_managed"
    );
    assert_eq!(started["receipt"]["data"]["input_digest"], digest);
    assert_eq!(started["receipt"]["data"]["dispatched"], false);
    assert_eq!(started["receipt"]["data"]["state"], "running");
    let replay = call(
        &client,
        "awr_team_command",
        request("start-caller-null-digest", &accepted),
        false,
    )
    .await;
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["receipt"], started["receipt"]);
    assert_eq!(replay["execution_authorized"], false);
    let inspected = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"execution.inspect","work_id":"a",
            "execution_id":execution["execution_id"]}),
        false,
    )
    .await;
    assert_eq!(inspected["data"]["state"], "running");
    assert_eq!(inspected["data"]["execution_authorized"], false);
    assert_eq!(
        admin
            .query_one("SELECT count(*) FROM awr_team.outbox", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn execution_report_schema_names_fields_on_http_and_mcp() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let schema = &tools
        .iter()
        .find(|tool| tool.name == "awr_team_command")
        .unwrap()
        .input_schema;
    let flat = &schema["properties"]["args"]["properties"];
    assert_eq!(
        flat["outcome"]["enum"],
        json!(["succeeded", "failed", "cancelled", "unknown"])
    );
    assert!(flat["note"].get("x-nonblank-utf8").is_none());
    assert_eq!(flat["output_digest"]["type"], json!(["string", "null"]));
    assert_eq!(
        flat["workspace_settlement"]["type"],
        json!(["object", "null"])
    );
    assert_eq!(
        flat["baseline_transition"]["type"],
        json!(["object", "null"])
    );
    assert_eq!(
        flat["expected_work_version"]["pattern"],
        "^(0|[1-9][0-9]*)$"
    );
    assert_eq!(flat["execution_id"]["type"], json!(["string", "null"]));
    let report_branch = schema["allOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|branch| branch["if"]["properties"]["op"]["const"] == "execution.report")
        .unwrap();
    let report_args = &report_branch["then"]["properties"]["args"];
    assert_eq!(report_args["additionalProperties"], false);
    for required in [
        "outcome",
        "note",
        "observed_paths",
        "execution_id",
        "expected_execution_version",
    ] {
        assert!(
            report_args["required"]
                .as_array()
                .unwrap()
                .contains(&json!(required)),
            "{required}"
        );
    }
    assert!(
        !report_args["required"]
            .as_array()
            .unwrap()
            .contains(&json!("output_digest"))
    );
    assert_eq!(report_args["properties"]["note"]["x-nonblank-utf8"], true);
    let start_required = &schema["allOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|branch| branch["if"]["properties"]["op"]["const"] == "execution.start")
        .unwrap()["then"]["properties"]["args"]["required"];
    assert!(
        start_required
            .as_array()
            .unwrap()
            .contains(&json!("execution_mode"))
    );
    assert!(
        !start_required
            .as_array()
            .unwrap()
            .contains(&json!("outcome"))
    );
    assert!(!start_required.as_array().unwrap().contains(&json!("note")));

    let taken = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "report-schema-claim",
            "claim.acquire",
            json!({"session_id":"session-a","expected_session_version":"1",
                "expected_work_version":"0","ttl_seconds":60}),
        ))
        .unwrap(),
        false,
    )
    .await;
    assert_eq!(taken["receipt"]["execution_authorized"], false);
    let claim = taken["receipt"]["data"].clone();
    let prepared_execution = prepared(&client).await;
    let intent = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared_execution,
            "report-schema-prepare",
            "execution.prepare",
            json!({"session_id":"session-a","expected_session_version":"1",
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"],
                "expected_work_version":prepared_execution["data"]["runtime"]["work_version"],
                "input_digest":"a".repeat(64),"declared_scope":["src"]}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let execution = intent["receipt"]["data"].clone();
    let header = prepared(&client).await;
    let started = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &header,
            "report-schema-start",
            "execution.start",
            json!({"session_id":"session-a","expected_session_version":"1",
                "execution_id":execution["execution_id"],
                "expected_execution_version":execution["execution_version"],
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"],
                "expected_work_version":header["data"]["runtime"]["work_version"],
                "execution_mode":"caller_managed","expected_input_digest":Value::Null}),
        ))
        .unwrap(),
        false,
    )
    .await;
    assert_eq!(started["execution_authorized"], true);
    assert_eq!(started["receipt"]["data"]["state"], "running");
    let header = prepared(&client).await;
    let revision = header["project_revision"].clone();
    let version = started["receipt"]["data"]["execution_version"].clone();
    let request = |header: &Value, id: &str, args: Value| {
        serde_json::to_value(command(header, id, "execution.report", args)).unwrap()
    };
    let accepted = json!({
        "session_id":"session-a",
        "expected_session_version":"1",
        "execution_id":execution["execution_id"],
        "expected_execution_version":version,
        "outcome":"failed",
        "output_digest":Value::Null,
        "observed_paths":["src/output"],
        "note":"Recorded a failed synthetic result.",
        "workspace_settlement":Value::Null,
        "baseline_transition":Value::Null
    });
    let hidden = [
        "private-outcome-sentinel",
        "private-digest-sentinel",
        "private-note-sentinel",
        "private-settlement",
        "synthetic-secret-key",
        "synthetic-secret-value",
    ];
    let mut missing_outcome = accepted.clone();
    missing_outcome.as_object_mut().unwrap().remove("outcome");
    let mut missing_note = accepted.clone();
    missing_note.as_object_mut().unwrap().remove("note");
    let mut missing_paths = accepted.clone();
    missing_paths
        .as_object_mut()
        .unwrap()
        .remove("observed_paths");
    let mut bad_outcome = accepted.clone();
    bad_outcome["outcome"] = json!("private-outcome-sentinel");
    let mut bad_type = accepted.clone();
    bad_type["outcome"] = json!(1);
    let mut bad_digest = accepted.clone();
    bad_digest["output_digest"] = json!("private-digest-sentinel");
    let mut succeeded_missing = accepted.clone();
    succeeded_missing["outcome"] = json!("succeeded");
    succeeded_missing
        .as_object_mut()
        .unwrap()
        .remove("output_digest");
    let mut succeeded_null = accepted.clone();
    succeeded_null["outcome"] = json!("succeeded");
    let mut empty_note = accepted.clone();
    empty_note["note"] = json!("");
    let mut blank_note = accepted.clone();
    blank_note["note"] = json!(" \n\t");
    let mut nul_note = accepted.clone();
    nul_note["note"] = json!("private-note-sentinel\u{0000}tail");
    let mut long_note = accepted.clone();
    long_note["note"] = json!("private-note-sentinel".repeat(196));
    let mut unknown_field = accepted.clone();
    unknown_field["synthetic-secret-key"] = json!("synthetic-secret-value");
    let mut bad_settlement = accepted.clone();
    bad_settlement["workspace_settlement"] = json!("private-settlement");
    let mut null_execution = accepted.clone();
    null_execution["execution_id"] = Value::Null;
    for (id, args, field, constraint) in [
        (
            "report-missing-outcome",
            missing_outcome,
            "/args/outcome",
            "required",
        ),
        (
            "report-missing-note",
            missing_note,
            "/args/note",
            "required",
        ),
        (
            "report-missing-paths",
            missing_paths,
            "/args/observed_paths",
            "required",
        ),
        ("report-bad-outcome", bad_outcome, "/args/outcome", "enum"),
        ("report-outcome-type", bad_type, "/args/outcome", "type"),
        (
            "report-bad-digest",
            bad_digest,
            "/args/output_digest",
            "pattern",
        ),
        (
            "report-success-missing-digest",
            succeeded_missing,
            "/args/output_digest",
            "required",
        ),
        (
            "report-success-null-digest",
            succeeded_null,
            "/args/output_digest",
            "type",
        ),
        ("report-empty-note", empty_note, "/args/note", "minLength"),
        ("report-blank-note", blank_note, "/args/note", "minLength"),
        ("report-nul-note", nul_note, "/args/note", "pattern"),
        ("report-long-note", long_note, "/args/note", "maxLength"),
        (
            "report-unknown-field",
            unknown_field,
            "/args",
            "unexpected_field",
        ),
        (
            "report-bad-settlement",
            bad_settlement,
            "/args/workspace_settlement",
            "type",
        ),
        (
            "report-null-execution",
            null_execution,
            "/args/execution_id",
            "type",
        ),
    ] {
        assert_command_rejection(
            &server,
            &client,
            &request(&header, id, args),
            reqwest::StatusCode::BAD_REQUEST,
            Some(field),
            Some(constraint),
            &hidden,
        )
        .await;
    }
    assert_eq!(prepared(&client).await["project_revision"], revision);
    let inspected = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"execution.inspect","work_id":"a",
            "execution_id":execution["execution_id"]}),
        false,
    )
    .await;
    assert_eq!(inspected["data"]["state"], "running");
    assert_eq!(
        admin
            .query_one("SELECT count(*) FROM awr_team.execution_receipts", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );

    let mut version = version;
    for (id, outcome, digest) in [
        ("report-failed", "failed", Value::Null),
        ("report-succeeded", "succeeded", json!("b".repeat(64))),
        ("report-cancelled", "cancelled", Value::Null),
        ("report-unknown", "unknown", Value::Null),
    ] {
        let fresh = prepared(&client).await;
        let mut args = accepted.clone();
        args["expected_execution_version"] = version.clone();
        args["outcome"] = json!(outcome);
        args["output_digest"] = digest;
        args["note"] = json!(format!("Recorded a {outcome} synthetic result."));
        if outcome == "unknown" {
            args.as_object_mut().unwrap().remove("output_digest");
            args.as_object_mut().unwrap().remove("workspace_settlement");
            args.as_object_mut().unwrap().remove("baseline_transition");
        }
        let body = request(&fresh, id, args);
        let reported: Value = http()
            .post(format!("{}/one/command", server.url))
            .bearer_auth(A)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let data = &reported["receipt"]["data"];
        assert_eq!(data["reported_outcome"], outcome);
        assert_eq!(data["effects_settled"], false);
        assert_eq!(data["work_completed"], false);
        assert_eq!(data["state"], "unknown");
        if id == "report-failed" {
            let replay = call(&client, "awr_team_command", body, false).await;
            assert_eq!(replay["replayed"], true);
            assert_eq!(replay["receipt"], reported["receipt"]);
            assert_eq!(replay["execution_authorized"], false);
        }
        version = data["execution_version"].clone();
    }
    assert_eq!(
        admin
            .query_one("SELECT count(*) FROM awr_team.execution_receipts", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        4
    );
    let prepare_again = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"work.prepare","work_id":"a"}),
        false,
    )
    .await;
    assert!(prepare_again["data"]["work_id"].is_string());
    assert_eq!(
        admin
            .query_one("SELECT count(*) FROM awr_team.outbox", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn typed_delivery_evidence_shares_http_mcp_rejection_and_success() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let before = prepare(&store, A, "a").await;
    let counts = "SELECT (SELECT count(*) FROM awr_team.evidence),
                         (SELECT count(*) FROM awr_team.artifacts),
                         (SELECT count(*) FROM awr_team.events),
                         (SELECT count(*) FROM awr_team.operations)";
    let counts_before = admin.query_one(counts, &[]).await.unwrap();
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    // Discovery: the flat MCP schema declares the typed object directly while
    // the generic payload stays untyped, and capability guidance names the entry.
    let tools = client.list_all_tools().await.unwrap();
    let schema = &tools
        .iter()
        .find(|t| t.name == "awr_team_command")
        .unwrap()
        .input_schema;
    assert!(
        schema["properties"]["op"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("delivery.evidence.submit"))
    );
    let flat = &schema["properties"]["args"]["properties"];
    assert_eq!(flat["delivery_payload"]["type"], "object");
    assert!(flat["payload"].get("type").is_none());
    let caps = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"capabilities"}),
        false,
    )
    .await;
    assert_eq!(
        caps["neutral_delivery"]["review_submission"]["evidence_command"],
        "delivery.evidence.submit"
    );
    assert_eq!(
        caps["neutral_delivery"]["review_submission"]["evidence_binding"],
        "args.delivery_payload.delivery_candidate_digest"
    );
    // A malformed delivery_payload is a definite dedicated rejection, identical
    // and value-free on both transports.
    let digest = "c".repeat(64);
    let bad = json!({"session_id":"session-a","expected_session_version":"1",
        "dirty_tree":false,
        "delivery_payload":"private-payload-sentinel"});
    let envelope = serde_json::to_value(command(
        &before,
        "typed-evidence",
        "delivery.evidence.submit",
        bad,
    ))
    .unwrap();
    let rejected_response = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(A)
        .json(&envelope)
        .send()
        .await
        .unwrap();
    assert_eq!(rejected_response.status(), reqwest::StatusCode::BAD_REQUEST);
    let body = rejected_response.json::<Value>().await.unwrap();
    assert_eq!(body["code"], "InvalidInput");
    assert_eq!(body["reason"], "delivery_payload_invalid");
    assert_eq!(body["invalid_field"], "/args/delivery_payload");
    assert_eq!(body["constraint"], "type");
    assert!(
        body["next_step"]
            .as_str()
            .unwrap()
            .contains("delivery.submission.describe")
    );
    assert!(serde_json::to_vec(&body).unwrap().len() < 1024);
    assert!(!body.to_string().contains("private-payload-sentinel"));
    let mcp = call(&client, "awr_team_command", envelope, true).await;
    assert_eq!(mcp, body);
    // The definite rejection persisted nothing and moved no revision; the
    // corrected request under the same request id then succeeds for real.
    let counts_after = admin.query_one(counts, &[]).await.unwrap();
    for (index, table) in ["evidence", "artifacts", "events", "operations"]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            counts_after.get::<_, i64>(index),
            counts_before.get::<_, i64>(index),
            "invalid delivery_payload must not persist {table}"
        );
    }
    let after = prepared(&client).await;
    assert_eq!(after["project_revision"], before["project_revision"]);
    let corrected = serde_json::to_value(command(
        &after,
        "typed-evidence",
        "delivery.evidence.submit",
        json!({"session_id":"session-a","expected_session_version":"1",
            "dirty_tree":false,
            "delivery_payload":{"delivery_candidate_digest":digest,"passed":true,"output_digest":"b".repeat(64)}}),
    ))
    .unwrap();
    let http = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(A)
        .json(&corrected)
        .send()
        .await
        .unwrap();
    assert_eq!(http.status(), reqwest::StatusCode::OK);
    let accepted: Value = http.json().await.unwrap();
    let data = &accepted["receipt"]["data"];
    assert!(data["evidence_id"].is_string());
    assert_eq!(data["review_state_basis"], "at_commit");
    assert_eq!(accepted["execution_authorized"], false);
    let via_mcp = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "typed-evidence-mcp",
            "delivery.evidence.submit",
            json!({"session_id":"session-a","expected_session_version":"1",
                "dirty_tree":false,
                "delivery_payload":{"delivery_candidate_digest":digest}}),
        ))
        .unwrap(),
        false,
    )
    .await;
    assert_eq!(
        via_mcp["receipt"]["data"]["review_state_basis"],
        "at_commit"
    );
    assert_ne!(
        via_mcp["receipt"]["data"]["evidence_id"],
        accepted["receipt"]["data"]["evidence_id"]
    );
    client.cancel().await.unwrap();
}

/// One refused command sent over MCP and then over HTTP: both answer with the same body.
async fn refused_on_both_transports(server: &Server, client: &Client, input: &Value) -> Value {
    let over_mcp = call(client, "awr_team_command", input.clone(), true).await;
    let response = http()
        .post(format!("{}/one/command", server.url))
        .bearer_auth(A)
        .json(input)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    let over_http: Value = response.json().await.unwrap();
    assert_eq!(over_mcp, over_http);
    over_http
}

/// Rows a refused command must leave untouched.
async fn command_state(admin: &tokio_postgres::Client) -> Value {
    admin
        .query_one(
            "SELECT jsonb_build_object(
            'claims',(SELECT jsonb_agg(to_jsonb(c) ORDER BY id) FROM awr_team.claims c),
            'work',(SELECT jsonb_agg(to_jsonb(w) ORDER BY work_id) FROM awr_team.work_runtime w),
            'executions',(SELECT jsonb_agg(to_jsonb(e) ORDER BY id) FROM awr_team.executions e),
            'events',(SELECT count(*) FROM awr_team.events),
            'operations',(SELECT count(*) FROM awr_team.operations),
            'revision',(SELECT project_revision FROM awr_team.projects WHERE tenant_id=$1 AND id=$2))",
            &[&TENANT, &PROJECT],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn an_elapsed_claim_names_its_recovery_identically_over_http_and_mcp_and_the_recovery_works()
{
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let taken = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "lease-take",
            "claim.acquire",
            json!({"session_id":"session-a","expected_session_version":"1",
                "expected_work_version":"0","ttl_seconds":60}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let claim = taken["receipt"]["data"].clone();
    let digest = "a".repeat(64);
    let other_digest = "b".repeat(64);
    let live = prepared(&client).await;
    let intent = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &live,
            "lease-prepare",
            "execution.prepare",
            json!({"session_id":"session-a","expected_session_version":"1",
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"],
                "expected_work_version":live["data"]["runtime"]["work_version"],
                "input_digest":digest,"declared_scope":["src"]}),
        ))
        .unwrap(),
        false,
    )
    .await;
    let execution = intent["receipt"]["data"].clone();
    assert_eq!(execution["state"], "prepared");

    // The claim lapses while an execution prepared under it was never started.
    admin
        .batch_execute(
            "UPDATE awr_team.claims SET expires_at=clock_timestamp()-interval '1 second'",
        )
        .await
        .unwrap();
    let header = prepared(&client).await;
    let claim_args = |extra: Value| {
        let mut args = json!({"session_id":"session-a","expected_session_version":"1",
            "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
            "expected_lease_version":claim["lease_version"]});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    let renew = serde_json::to_value(command(
        &header,
        "lease-sentinel-renew",
        "claim.renew",
        claim_args(json!({"ttl_seconds":120})),
    ))
    .unwrap();
    let start = serde_json::to_value(command(
        &header,
        "lease-sentinel-start",
        "execution.start",
        claim_args(json!({"execution_id":execution["execution_id"],
            "expected_execution_version":execution["execution_version"],
            "expected_work_version":header["data"]["runtime"]["work_version"],
            "execution_mode":"caller_managed","expected_input_digest":Value::Null})),
    ))
    .unwrap();
    let prepare = serde_json::to_value(command(
        &header,
        "lease-sentinel-prepare",
        "execution.prepare",
        claim_args(
            json!({"expected_work_version":header["data"]["runtime"]["work_version"],
            "input_digest":other_digest,"declared_scope":["src"]}),
        ),
    ))
    .unwrap();

    let before = command_state(&admin).await;
    let mut refusals = Vec::new();
    for input in [&renew, &start, &prepare] {
        let body = refused_on_both_transports(&server, &client, input).await;
        // Nothing the caller supplied comes back; the refusal is the same fixed text each time.
        assert_claim_lease_expired(
            &body,
            &[
                "lease-sentinel-renew",
                "lease-sentinel-start",
                "lease-sentinel-prepare",
                "claim.renew",
                "execution.start",
                "execution.prepare",
                claim["claim_id"].as_str().unwrap(),
                execution["execution_id"].as_str().unwrap(),
                "session-a",
                A,
                &digest,
                &other_digest,
                TENANT,
                PROJECT,
            ],
        );
        refusals.push(body);
    }
    assert!(refusals.windows(2).all(|pair| pair[0] == pair[1]));
    // The refused requests wrote nothing and left their request IDs unused.
    assert_eq!(command_state(&admin).await, before);
    assert_eq!(
        admin
            .query_one(
                "SELECT count(*) FROM awr_team.operations WHERE request_id LIKE 'lease-sentinel-%'",
                &[],
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );

    // Follow next_step literally. A prepared execution that was never started is closed first.
    let cancelled = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "lease-cancel",
            "execution.cancel",
            json!({"session_id":"session-a","expected_session_version":"1",
                "execution_id":execution["execution_id"],"expected_execution_version":"1"}),
        ))
        .unwrap(),
        false,
    )
    .await;
    assert_eq!(cancelled["receipt"]["data"]["stop_confirmed"], true);
    // Read the current state: the session survives the expiry and work.prepare shows the version.
    let inspected = call(
        &client,
        "awr_team_query",
        json!({"protocol_version":1,"op":"session.inspect","work_id":"a","session_id":"session-a"}),
        false,
    )
    .await;
    let session = &inspected["data"]["items"][0];
    assert_eq!(session["state"], "active");
    let current = prepared(&client).await;
    let fresh = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &current,
            "lease-reacquire",
            "claim.acquire",
            json!({"session_id":session["session_id"],
                "expected_session_version":session["session_version"],
                "expected_work_version":current["data"]["runtime"]["work_version"],
                "ttl_seconds":60}),
        ))
        .unwrap(),
        false,
    )
    .await["receipt"]["data"]
        .clone();
    assert_ne!(fresh["claim_id"], claim["claim_id"]);
    assert_eq!(fresh["fence"], "2");
    assert_eq!(fresh["lease_version"], "1");
    // The replaced claim stays unusable. These commands refuse it with StaleFence, not LeaseExpired,
    // and keep their bare bodies.
    let header = prepared(&client).await;
    for (request, op, extra) in [
        ("lease-old-renew", "claim.renew", json!({"ttl_seconds":60})),
        ("lease-old-release", "claim.release", json!({})),
        (
            "lease-old-prepare",
            "execution.prepare",
            json!({"expected_work_version":header["data"]["runtime"]["work_version"],
                "input_digest":digest,"declared_scope":["src"]}),
        ),
    ] {
        let body = refused_on_both_transports(
            &server,
            &client,
            &serde_json::to_value(command(&header, request, op, claim_args(extra))).unwrap(),
        )
        .await;
        assert_eq!(body, json!({"code":"StaleFence","message":"stale fence"}));
    }
    // Continue only with the new claim: a fresh execution prepares and the new claim renews.
    let current = prepared(&client).await;
    let next = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &current,
            "lease-fresh-prepare",
            "execution.prepare",
            json!({"session_id":"session-a","expected_session_version":"1",
                "claim_id":fresh["claim_id"],"expected_fence":fresh["fence"],
                "expected_lease_version":fresh["lease_version"],
                "expected_work_version":current["data"]["runtime"]["work_version"],
                "input_digest":digest,"declared_scope":["src"]}),
        ))
        .unwrap(),
        false,
    )
    .await;
    assert_eq!(next["receipt"]["data"]["state"], "prepared");
    assert_ne!(
        next["receipt"]["data"]["execution_id"],
        execution["execution_id"]
    );
    let renewed = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "lease-fresh-renew",
            "claim.renew",
            json!({"session_id":"session-a","expected_session_version":"1",
                "claim_id":fresh["claim_id"],"expected_fence":fresh["fence"],
                "expected_lease_version":fresh["lease_version"],"ttl_seconds":120}),
        ))
        .unwrap(),
        false,
    )
    .await;
    assert_eq!(renewed["receipt"]["data"]["lease_version"], "2");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn a_released_claim_is_refused_like_an_expired_one_when_it_is_renewed() {
    let (_guard, admin, _, store) = setup().await;
    enable_writes(&admin).await;
    let server = start(store).await;
    let client = connect(&server, "one", A).await.unwrap();
    let claim = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "released-take",
            "claim.acquire",
            json!({"session_id":"session-a","expected_session_version":"1",
                "expected_work_version":"0","ttl_seconds":60}),
        ))
        .unwrap(),
        false,
    )
    .await["receipt"]["data"]
        .clone();
    let released = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &prepared(&client).await,
            "released-release",
            "claim.release",
            json!({"session_id":"session-a","expected_session_version":"1",
                "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
                "expected_lease_version":claim["lease_version"]}),
        ))
        .unwrap(),
        false,
    )
    .await["receipt"]["data"]
        .clone();
    assert_eq!(released["state"], "released");
    // A live lease on the clock does not help: the claim itself is no longer active.
    let renew = serde_json::to_value(command(
        &prepared(&client).await,
        "released-sentinel-renew",
        "claim.renew",
        json!({"session_id":"session-a","expected_session_version":"1",
            "claim_id":claim["claim_id"],"expected_fence":claim["fence"],
            "expected_lease_version":released["lease_version"],"ttl_seconds":120}),
    ))
    .unwrap();
    let body = refused_on_both_transports(&server, &client, &renew).await;
    assert_claim_lease_expired(
        &body,
        &[
            "released-sentinel-renew",
            "claim.renew",
            claim["claim_id"].as_str().unwrap(),
            "session-a",
            A,
        ],
    );
    // The same recovery works: the session is active and a new claim takes the next fence.
    let current = prepared(&client).await;
    let fresh = call(
        &client,
        "awr_team_command",
        serde_json::to_value(command(
            &current,
            "released-reacquire",
            "claim.acquire",
            json!({"session_id":"session-a","expected_session_version":"1",
                "expected_work_version":current["data"]["runtime"]["work_version"],
                "ttl_seconds":60}),
        ))
        .unwrap(),
        false,
    )
    .await["receipt"]["data"]
        .clone();
    assert_eq!(fresh["fence"], "2");
    assert_eq!(fresh["state"], "active");
    client.cancel().await.unwrap();
}
