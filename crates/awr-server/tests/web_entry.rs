//! WS-044 web entry: per-project authorization on login/discovery (CR #143).
#![cfg(feature = "pg-tests")]
#[path = "../../awr-team-pg/tests/common/mod.rs"]
mod common;
#[path = "../../awr-team-pg/tests/fixtures/workstream_access.rs"]
mod fixture;

use awr_server::service::{ProjectBinding, ServiceConfig};
use awr_team_pg::WorkstreamReadStore;
use fixture::*;
use serde_json::{Value, json};
use std::time::Duration;

struct Server {
    base: String,
    origin: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start(store: WorkstreamReadStore, projects: Vec<ProjectBinding>) -> Server {
    store.check_schema().await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("http://127.0.0.1:7381");
    let config = ServiceConfig {
        version: 1,
        listen: address,
        allowed_hosts: vec![],
        allowed_web_origins: vec![origin.clone()],
        oauth: None,
        web_sso: None,
        projects,
    };
    let router = awr_server::service::router(config, address, store).unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    Server {
        base: format!("http://{address}"),
        origin,
        task,
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

fn web_headers(origin: &str, cookie: Option<&str>) -> reqwest::header::HeaderMap {
    let mut h = reqwest::header::HeaderMap::new();
    h.insert("origin", origin.parse().unwrap());
    h.insert("x-awr-web", "1".parse().unwrap());
    h.insert("content-type", "application/json".parse().unwrap());
    if let Some(c) = cookie {
        h.insert("cookie", c.parse().unwrap());
    }
    h
}

fn session_cookie(set_cookie: &reqwest::header::HeaderValue) -> String {
    let raw = set_cookie.to_str().unwrap();
    raw.split(';')
        .next()
        .expect("cookie pair")
        .trim()
        .to_string()
}

async fn login_cookie(server: &Server, bearer: &str) -> String {
    let response = http()
        .post(format!("{}/v1/web/login", server.base))
        .headers(web_headers(&server.origin, None))
        .json(&json!({"bearer":bearer}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    session_cookie(response.headers().get("set-cookie").unwrap())
}

async fn connections_request(
    server: &Server,
    cookie: &str,
    action: &str,
    request: Value,
) -> (u16, Value) {
    let response = http()
        .post(format!(
            "{}/v1/web/projects/one/connections/{action}",
            server.base
        ))
        .headers(web_headers(&server.origin, Some(cookie)))
        .json(&request)
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

#[tokio::test]
async fn browser_connections_are_individually_revoked_without_disclosing_cookies() {
    let (_guard, _, _, store) = setup().await;
    let server = start(
        store,
        vec![ProjectBinding {
            key: "one".into(),
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
        }],
    )
    .await;
    let current = login_cookie(&server, A).await;
    let other = login_cookie(&server, A).await;
    let peer = login_cookie(&server, B).await;
    let (status, list) =
        connections_request(&server, &current, "list", json!({"protocol_version":1})).await;
    assert_eq!(status, 200, "{list}");
    let items = list["data"]["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .filter(|item| item["kind"] == "browser")
            .count(),
        2
    );
    for secret in [A, B, &current, &other, &peer, "sha256:"] {
        assert!(!list.to_string().contains(secret));
    }
    let target = items
        .iter()
        .find(|item| item["kind"] == "browser" && item["is_current"] == false)
        .unwrap()["connection_id"]
        .clone();
    let request = json!({"protocol_version":1,"connection_id":target});
    let (denied, _) = connections_request(&server, &peer, "revoke", request.clone()).await;
    assert_eq!(denied, 403);
    for _ in 0..2 {
        let (status, result) =
            connections_request(&server, &current, "revoke", request.clone()).await;
        assert_eq!(status, 200, "{result}");
        assert_eq!(result["data"]["state"], "revoked");
        assert_eq!(result["data"]["ends_current"], false);
    }
    assert_eq!(
        connections_request(&server, &other, "list", json!({"protocol_version":1}))
            .await
            .0,
        401
    );
    assert_eq!(
        connections_request(&server, &current, "list", json!({"protocol_version":1}))
            .await
            .0,
        200
    );
    assert_eq!(
        connections_request(
            &server,
            &current,
            "revoke",
            json!({"protocol_version":1,"connection_id":"browser_unknown"})
        )
        .await
        .0,
        403
    );
    let (status, _) = connections_request(
        &server,
        &current,
        "list",
        json!({"protocol_version":1,"subject":{"actor_id":"agent","client_id":"cli-b"}}),
    )
    .await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn shared_access_revocation_ends_every_browser_using_that_credential() {
    let (_guard, _, _, store) = setup().await;
    let server = start(
        store,
        vec![ProjectBinding {
            key: "one".into(),
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
        }],
    )
    .await;
    let current = login_cookie(&server, A).await;
    let other = login_cookie(&server, A).await;
    let peer = login_cookie(&server, B).await;
    let (_, list) = connections_request(
        &server,
        &current,
        "list",
        json!({"protocol_version":1,"limit":100}),
    )
    .await;
    let shared = list["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "shared_access")
        .unwrap();
    assert_eq!(shared["revocation_scope"], "shared_account_access");
    let (status, result) = connections_request(
        &server,
        &current,
        "revoke",
        json!({"protocol_version":1,"connection_id":shared["connection_id"]}),
    )
    .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["data"]["state"], "revoked");
    assert_eq!(result["data"]["ends_current"], true);
    for cookie in [&current, &other] {
        assert_eq!(
            connections_request(&server, cookie, "list", json!({"protocol_version":1}))
                .await
                .0,
            403
        );
    }
    assert_eq!(
        connections_request(&server, &peer, "list", json!({"protocol_version":1}))
            .await
            .0,
        200
    );
}

fn assert_no_project_metadata(body: &Value, forbidden: &str) {
    let mut metadata = body.clone();
    // The opaque session identifier can randomly contain a short project key.
    // Keep every other field in the disclosure check, including unexpected ones.
    if let Some(session_id) = metadata.as_object_mut().unwrap().remove("session_id") {
        assert!(
            session_id.is_string(),
            "session identifier must be opaque text"
        );
    }
    assert!(
        !metadata.to_string().contains(forbidden),
        "unauthorized project metadata"
    );
}

#[test]
fn opaque_session_substrings_are_not_project_metadata() {
    let body = json!({"session_id":"synthetic-aaa-other", "projects":["zzz"]});
    assert_no_project_metadata(&body, "aaa");
    assert_no_project_metadata(&body, "other");
}

#[test]
#[should_panic(expected = "unauthorized project metadata")]
fn unauthorized_project_key_is_still_rejected() {
    assert_no_project_metadata(
        &json!({"session_id":"synthetic-aaa", "projects":["zzz","aaa"]}),
        "aaa",
    );
}

#[test]
#[should_panic(expected = "unauthorized project metadata")]
fn unexpected_project_metadata_is_still_rejected() {
    assert_no_project_metadata(
        &json!({"session_id":"synthetic-aaa", "projects":["zzz"], "extra":{"tenant":"other-tenant"}}),
        "other-tenant",
    );
}

/// Lexicographically first binding is unauthorized; member only on later project.
#[tokio::test]
async fn login_discovers_second_project_only_member_without_exposing_first() {
    let (_guard, _, _, store) = setup().await;
    // "aaa" sorts before "zzz"; token A is only valid on reader-tenant (zzz).
    let server = start(
        store,
        vec![
            ProjectBinding {
                key: "aaa".into(),
                tenant_id: "other-tenant".into(),
                project_id: PROJECT.into(),
            },
            ProjectBinding {
                key: "zzz".into(),
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
            },
        ],
    )
    .await;

    let res = http()
        .post(format!("{}/v1/web/login", server.base))
        .headers(web_headers(&server.origin, None))
        .json(&json!({"bearer": A}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    let set = res
        .headers()
        .get_all("set-cookie")
        .iter()
        .next()
        .cloned()
        .expect("set-cookie");
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["ok"], true);
    let projects = body["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0], "zzz");
    assert_no_project_metadata(&body, "aaa");

    let cookie = session_cookie(&set);
    let listed = http()
        .get(format!("{}/v1/web/projects", server.base))
        .headers(web_headers(&server.origin, Some(&cookie)))
        .send()
        .await
        .unwrap();
    assert_eq!(listed.status(), 200);
    let listed: Value = listed.json().await.unwrap();
    let keys: Vec<&str> = listed["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, vec!["zzz"]);
    assert_no_project_metadata(&listed, "other-tenant");
}

#[tokio::test]
async fn login_with_explicit_unauthorized_project_is_denied() {
    let (_guard, _, _, store) = setup().await;
    let server = start(
        store,
        vec![
            ProjectBinding {
                key: "aaa".into(),
                tenant_id: "other-tenant".into(),
                project_id: PROJECT.into(),
            },
            ProjectBinding {
                key: "zzz".into(),
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
            },
        ],
    )
    .await;

    let res = http()
        .post(format!("{}/v1/web/login", server.base))
        .headers(web_headers(&server.origin, None))
        .json(&json!({"bearer": A, "project": "aaa"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
}

#[tokio::test]
async fn project_discovery_drops_revoked_credential_access() {
    let (_guard, admin, _, store) = setup().await;
    let server = start(
        store,
        vec![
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
    )
    .await;

    let login = http()
        .post(format!("{}/v1/web/login", server.base))
        .headers(web_headers(&server.origin, None))
        .json(&json!({"bearer": A}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);
    let set = login
        .headers()
        .get_all("set-cookie")
        .iter()
        .next()
        .cloned()
        .expect("set-cookie");
    let cookie = session_cookie(&set);
    let before: Value = http()
        .get(format!("{}/v1/web/projects", server.base))
        .headers(web_headers(&server.origin, Some(&cookie)))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(before["projects"].as_array().unwrap().len(), 1);
    assert_eq!(before["projects"][0]["key"], "one");

    // Revoke the underlying credential — discovery must re-check authorization.
    admin
        .execute(
            "UPDATE awr_team.credentials SET revoked_at=clock_timestamp() WHERE id='reader-a'",
            &[],
        )
        .await
        .unwrap();

    let after: Value = http()
        .get(format!("{}/v1/web/projects", server.base))
        .headers(web_headers(&server.origin, Some(&cookie)))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after["ok"], true);
    assert!(
        after["projects"].as_array().unwrap().is_empty(),
        "revoked credential must not keep project discovery: {after}"
    );

    let session: Value = http()
        .get(format!("{}/v1/web/session", server.base))
        .headers(web_headers(&server.origin, Some(&cookie)))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(session["projects"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn disjoint_project_credentials_do_not_enumerate_peer_projects() {
    let (_guard, _, _, store) = setup().await;
    let server = start(
        store,
        vec![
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
    )
    .await;

    let login = http()
        .post(format!("{}/v1/web/login", server.base))
        .headers(web_headers(&server.origin, None))
        .json(&json!({"bearer": A}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);
    let body: Value = login.json().await.unwrap();
    assert_eq!(body["projects"], json!(["one"]));
    assert_no_project_metadata(&body, "other");
}

#[tokio::test]
async fn web_session_records_updates_but_cannot_decide_or_dispatch_work() {
    let (_guard, admin, _db, store) = setup().await;
    enable_writes(&admin).await;
    // Grant Supervisor business role & person binding to `agent` so `update.record` succeeds.
    admin
        .batch_execute(
            "UPDATE awr_team.project_memberships
             SET role='maintainer', business_roles='[\"supervisor\"]'::jsonb,
                 membership_version=membership_version+1
             WHERE tenant_id='reader-tenant' AND project_id='reader-project' AND actor_id='agent';
             INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status)
             VALUES('reader-tenant','reader-project','agent','Lead Supervisor','active')
             ON CONFLICT DO NOTHING;
             INSERT INTO awr_team.person_agent_bindings(tenant_id,project_id,id,person_id,agent_id,status)
             VALUES('reader-tenant','reader-project','bind-agent-sup','agent','agent','active')
             ON CONFLICT DO NOTHING;",
        )
        .await
        .unwrap();
    let server = start(
        store,
        vec![ProjectBinding {
            key: "one".into(),
            tenant_id: TENANT.into(),
            project_id: PROJECT.into(),
        }],
    )
    .await;
    let cookie = login_cookie(&server, A).await;

    // 1. Unauthenticated update.record is refused.
    let unauth = http()
        .post(format!(
            "{}/v1/web/projects/one/updates/record",
            server.base
        ))
        .headers(web_headers(&server.origin, None))
        .json(&json!({
            "protocol_version": 1,
            "request_id": "web-upd-unauth",
            "period_kind": "week",
            "period_key": "2026-W47",
            "starts_on": "2026-11-16",
            "ends_on": "2026-11-22",
            "status": "ok",
            "summary": "Unauthenticated attempt"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);

    // 2. Authenticated Supervisor records a periodic update via Web session cookie.
    let update_req = json!({
        "protocol_version": 1,
        "request_id": "web-upd-1",
        "period_kind": "week",
        "period_key": "2026-W47",
        "starts_on": "2026-11-16",
        "ends_on": "2026-11-22",
        "status": "risk",
        "summary": "Review queue delayed integration by one day."
    });
    let recorded = http()
        .post(format!(
            "{}/v1/web/projects/one/updates/record",
            server.base
        ))
        .headers(web_headers(&server.origin, Some(&cookie)))
        .json(&update_req)
        .send()
        .await
        .unwrap();
    assert_eq!(recorded.status(), 200);
    let rec_val: Value = recorded.json().await.unwrap();
    assert_eq!(rec_val["replayed"], false);
    assert_eq!(rec_val["receipt"]["op"], "update.record");
    assert_eq!(rec_val["receipt"]["status"], "risk");
    assert_eq!(
        rec_val["receipt"]["summary"],
        "Review queue delayed integration by one day."
    );

    // 3. Exact replay returns idempotent receipt.
    let replayed = http()
        .post(format!(
            "{}/v1/web/projects/one/updates/record",
            server.base
        ))
        .headers(web_headers(&server.origin, Some(&cookie)))
        .json(&update_req)
        .send()
        .await
        .unwrap();
    assert_eq!(replayed.status(), 200);
    let rep_val: Value = replayed.json().await.unwrap();
    assert_eq!(rep_val["replayed"], true);
    assert_eq!(
        rep_val["receipt"]["update_id"],
        rec_val["receipt"]["update_id"]
    );

    // 4. A valid cookie cannot replace an explicit, authenticated planning decision.
    let mut task = awr_team::TaskDraft {
        work_id: "web-plan-task".into(),
        external_key: "web-plan-task".into(),
        title: "Web planning draft task".into(),
        goals: vec!["ship".into()],
        scope_paths: vec!["src".into()],
        acceptance: vec!["verified".into()],
        required_dependencies: vec![],
        completion_policy: "review".into(),
        dependency_acceptance: None,
        hard_rules: None,
        verification_requirements: None,
        execution_settlement: None,
        examples: None,
        definition_state: awr_team::DraftDefinitionState::Draft,
        workstream: Some("00000000000000000000000001".into()),
        split_from: None,
        split_children: vec![],
    };
    task.workstream = Some("00000000000000000000000001".into());
    let draft_resp = http()
        .post(format!("{}/v1/projects/one/planning/draft", server.base))
        .bearer_auth(A)
        .json(&json!({
            "protocol_version": 1,
            "request_id": "web-plan-draft-1",
            "mode": "create",
            "changes": [{"op": "create_task", "after": task}],
            "allowed_spec_roots": ["src"],
            "project_goal_keys": ["ship"],
            "self_approve_policy": awr_team::OrdinaryPlanningSelfApprovePolicy::ordinary_default()
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(draft_resp.status(), 200);
    let draft_val: Value = draft_resp.json().await.unwrap();
    let cand_id = draft_val["result"]["candidate_id"].as_str().unwrap();
    let cand_digest = draft_val["result"]["candidate_digest"].as_str().unwrap();

    let decision = json!({
        "protocol_version": 1,
        "request_id": "web-plan-reject-1",
        "candidate_id": cand_id,
        "candidate_digest": cand_digest,
        "reason": "Clarify acceptance scope before approving"
    });
    for action in ["planning/reject", "planning/approve", "command"] {
        let refused = http()
            .post(format!("{}/v1/web/projects/one/{action}", server.base))
            .headers(web_headers(&server.origin, Some(&cookie)))
            .json(&decision)
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), 403, "{action}");
    }

    // The original candidate and request are still available to the authorized caller.
    let rejected = http()
        .post(format!("{}/v1/projects/one/planning/reject", server.base))
        .bearer_auth(A)
        .json(&decision)
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), 200);
    let rej_val: Value = rejected.json().await.unwrap();
    assert_eq!(rej_val["already_recorded"], false);
    assert_eq!(rej_val["op"], "planning.reject");
    assert_eq!(rej_val["result"]["state"], "rejected");
}

#[tokio::test]
async fn web_login_skips_unbootstrapped_sibling_projects_when_another_project_is_ready() {
    let (_guard, admin, _db, store) = setup().await;
    // Seed an unbootstrapped sibling project in the same tenant where workstreams are not enabled
    // and the caller is a member with a tenant-scoped credential (matching `quickstart` + `team push`).
    admin
        .batch_execute(
            "INSERT INTO awr_team.projects(tenant_id,id,key,mode,coordinator_epoch,authority_epoch,status)
             VALUES('reader-tenant','seed-project','seed','team','epoch-0',0,'active')
             ON CONFLICT DO NOTHING;
             INSERT INTO awr_team.project_memberships(tenant_id,project_id,actor_id,role)
             VALUES('reader-tenant','seed-project','agent','project_admin')
             ON CONFLICT DO NOTHING;
             UPDATE awr_team.credentials SET project_id=NULL
             WHERE tenant_id='reader-tenant' AND id='reader-a';",
        )
        .await
        .unwrap();

    let server = start(
        store,
        vec![
            ProjectBinding {
                key: "seed".into(),
                tenant_id: TENANT.into(),
                project_id: "seed-project".into(),
            },
            ProjectBinding {
                key: "one".into(),
                tenant_id: TENANT.into(),
                project_id: PROJECT.into(),
            },
        ],
    )
    .await;

    let login = http()
        .post(format!("{}/v1/web/login", server.base))
        .headers(web_headers(&server.origin, None))
        .json(&json!({"bearer": A}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);
    let body: Value = login.json().await.unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["projects"], json!(["one"]));
}
