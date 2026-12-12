//! Goal accounting reads over current PostgreSQL ownership, evidence and session facts.
#![cfg(feature = "pg-tests")]
mod common;
#[path = "fixtures/workstream_access.rs"]
mod fixture;

use awr_core::Id;
use awr_team_pg::{SourceFile, WorkstreamReadStore};
use fixture::*;
use serde_json::{Value, json};

fn sources() -> Vec<SourceFile> {
    vec![
        SourceFile {
            path: "source_binding.json".into(),
            bytes: serde_json::to_vec(&json!({
                "kind":"server_directory", "locator":"/example", "ledger_relative_path":"outcomes.yaml"
            })).unwrap(),
        },
        SourceFile {
            path: "outcomes.yaml".into(),
            bytes: br#"
workstreams:
  version: 1
  definitions:
    - id: '00000000000000000000000001'
      external_key: alpha
      title: Fulfilment
      state: active
      authority_version: 1
      goal_keys: [ship, alpha]
      acceptance_contracts: []
goals:
  ship: {title: Ship the order, status: confirmed}
  alpha: {title: Prepare the manifest, status: active}
"#.to_vec(),
        },
    ]
}

async fn inspect(store: &WorkstreamReadStore) -> Value {
    let mut q = query("goal.inspect");
    q.goal_id = Some("ship".into());
    store.query(TENANT, PROJECT, A, q).await.unwrap()["data"]["goal"].take()
}

#[tokio::test]
async fn goal_effort_counts_overlaps_counter_resets_and_shared_work_once_per_goal() {
    let (_guard, admin, _db, store) = setup_with_specs(sources()).await;
    admin.batch_execute(r#"
        UPDATE awr_team.work_contracts SET contract_json=jsonb_set(contract_json,'{goals}','["alpha","ship","ship"]')
          WHERE work_id='a';
        UPDATE awr_team.sessions SET state='ended';
        INSERT INTO awr_team.sessions(tenant_id,project_id,id,scope_id,work_id,actor_id,client_id,conversation_id,state,workstream_id,ownership_version)
          SELECT tenant_id,project_id,'session-c',scope_id,'c',actor_id,client_id,'packing','ended',workstream_id,ownership_version
          FROM awr_team.sessions WHERE id='session-a';
        INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,workstream_id,payload_json,created_at)
          SELECT s.tenant_id,s.project_id,'event-'||v.rev,v.rev,0,v.kind,s.actor_id,s.work_id,s.workstream_id,
                 jsonb_build_object('session_id',s.id),to_timestamp(v.seconds)
          FROM awr_team.sessions s JOIN (VALUES
            ('session-a',4,'session.start',10), ('session-a',5,'session.end',14),
            ('session-c',6,'task.accept_assignment',12), ('session-c',7,'session.end',15),
            ('session-b',8,'session.start',1), ('session-b',9,'session.end',99)
          ) AS v(id,rev,kind,seconds) ON v.id=s.id;
        INSERT INTO awr_team.checkpoints(tenant_id,project_id,id,session_id,context_hash,contract_hash,observed_revision,next_action,open_loops_json,usage_json)
          SELECT s.tenant_id,s.project_id,'reading-'||v.rev,s.id,'ctx',c.contract_hash,v.rev,'check','[]',
            jsonb_build_object('source','client','counter_id',v.counter,'scope','host_session',
              'coverage','complete','input_tokens',v.tokens,'output_tokens',v.output)
          FROM awr_team.sessions s JOIN awr_team.work_contracts c USING(tenant_id,project_id,scope_id,work_id)
          JOIN (VALUES ('session-a',10,'before',100,20), ('session-a',11,'before',120,30),
             ('session-a',12,'before',120,30), ('session-a',13,'after',40,5),
             ('session-c',14,'before',0,0), ('session-b',15,'hidden',8888,9999)
          ) AS v(id,rev,counter,tokens,output) ON v.id=s.id;
    "#).await.unwrap();
    let result = store
        .query(TENANT, PROJECT, A, query("goals.list"))
        .await
        .unwrap();
    let goals = result["data"]["items"].as_array().unwrap();
    let ship = goals.iter().find(|goal| goal["goal_id"] == "ship").unwrap();
    let manifest = goals
        .iter()
        .find(|goal| goal["goal_id"] == "alpha")
        .unwrap();
    assert_eq!(ship["progress"]["active_tasks"], 2);
    assert_eq!(ship["progress"]["shared_tasks"], 1);
    assert_eq!(ship["effort"]["session_count"], 2);
    assert_eq!(ship["effort"]["tokens"]["input_tokens"], 160);
    assert_eq!(ship["effort"]["tokens"]["output_tokens"], 35);
    assert!(ship["effort"]["tokens"]["cached_input_tokens"].is_null());
    assert_eq!(ship["effort"]["duration"]["summed_ms"], 7000);
    assert_eq!(ship["effort"]["duration"]["wall_clock_ms"], 5000);
    assert_eq!(ship["effort"]["coverage"]["usage_status"], "partial");
    assert_eq!(ship["effort"]["coverage"]["duration_status"], "partial");
    assert_eq!(ship["effort"]["additive_across_goals"], false);
    assert_eq!(manifest["effort"]["session_count"], 1);
    assert_eq!(manifest["effort"]["tokens"]["input_tokens"], 160);
    assert_eq!(manifest["effort"]["coverage"]["usage_status"], "complete");
    assert_eq!(inspect(&store).await["effort"], ship["effort"]);
    assert!(!result.to_string().contains("b-private"));
    assert!(!result.to_string().contains("actor_id"));
    let mut scoped = query("goal.inspect");
    scoped.goal_id = Some("ship".into());
    scoped.workstream_id = Some(Id::from(1));
    let goal = &store.query(TENANT, PROJECT, A, scoped).await.unwrap()["data"]["goal"];
    assert_eq!(goal["effort"]["coverage"]["usage_status"], "complete");
    assert_eq!(goal["effort"]["coverage"]["duration_status"], "complete");
    // A stale ownership version cannot contribute to a new assignment.
    admin
        .batch_execute("UPDATE awr_team.sessions SET ownership_version=2 WHERE id='session-a'")
        .await
        .unwrap();
    let goal = inspect(&store).await;
    assert_eq!(goal["effort"]["session_count"], 1);
    assert_eq!(goal["effort"]["tokens"]["input_tokens"], 0);
    assert_eq!(goal["effort"]["coverage"]["tasks_without_sessions"], 1);
}

#[tokio::test]
async fn only_current_selected_outcomes_count_and_duplicate_rework_stays_one_round() {
    let (_guard, admin, _db, store) = setup_with_specs(sources()).await;
    admin.batch_execute(r#"
        INSERT INTO awr_team.evidence(tenant_id,project_id,id,work_id,contract_hash,evidence_kind,trust_basis,digest,payload_json,created_by)
          SELECT tenant_id,project_id,'proof-'||work_id,work_id,contract_hash,'report','caller_asserted','result-'||work_id,'{}','agent'
          FROM awr_team.work_contracts;
        INSERT INTO awr_team.completion_receipts(tenant_id,project_id,id,work_id,scope_id,contract_hash,result_digest,
          dependency_binding_hash,evidence_bundle_hash,policy,approved_by_json,independence_kind,evidence_id)
          SELECT tenant_id,project_id,'accepted-'||work_id,work_id,'main',contract_hash,digest,'deps',digest,'review','{}',
                 CASE WHEN work_id='c' THEN 'personal_self_review' ELSE 'team_independent' END,id
          FROM awr_team.evidence;
        INSERT INTO awr_team.completion_evidence(tenant_id,project_id,completion_id,evidence_id,criterion_id)
          SELECT tenant_id,project_id,id,evidence_id,'contract' FROM awr_team.completion_receipts;
        INSERT INTO awr_team.work_runtime(tenant_id,project_id,scope_id,work_id,state,selected_completion_id)
          SELECT tenant_id,project_id,scope_id,work_id,'completed',id FROM awr_team.completion_receipts;
        INSERT INTO awr_team.review_rounds(tenant_id,project_id,id,work_id,round_index,bundle_hash,contract_hash,author_actor_id,state)
          SELECT tenant_id,project_id,work_id||'-round-'||n,work_id,n,'bundle',
                 CASE WHEN n=1 THEN 'older' ELSE contract_hash END,'agent','rejected'
          FROM awr_team.work_contracts CROSS JOIN generate_series(1,3) n WHERE work_id<>'c';
        INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,workstream_id,payload_json)
          SELECT tenant_id,project_id,'rework-'||n,n,0,'work.rework',actor_id,work_id,workstream_id,
            jsonb_build_object('round_id',CASE WHEN n=4 THEN 'a-round-1' ELSE 'a-round-2' END)
          FROM awr_team.sessions CROSS JOIN generate_series(4,6) n WHERE id='session-a';
    "#).await.unwrap();
    let goal = inspect(&store).await;
    assert_eq!(goal["progress"]["completed"], 2);
    assert_eq!(goal["progress"]["independently_verified"], 1);
    assert_eq!(goal["progress"]["open"], 0);
    assert_eq!(goal["progress"]["returned_tasks"], 1);
    assert_eq!(goal["progress"]["return_count"], 2);
    assert_eq!(goal["progress"]["rework_tasks"], 1);
    assert_eq!(goal["progress"]["rework_count"], 1);
    assert_eq!(goal["tasks"][0]["outcome"]["receipt_id"], "accepted-a");
    assert_eq!(goal["tasks"][1]["outcome"]["independently_verified"], false);
    assert!(!goal.to_string().contains("b-private"));
    admin
        .batch_execute(
            "UPDATE awr_team.evidence SET digest='changed' WHERE work_id='a';
        UPDATE awr_team.completion_receipts SET contract_hash='older' WHERE work_id='c'",
        )
        .await
        .unwrap();
    let stale = inspect(&store).await;
    assert_eq!(stale["progress"]["completed"], 0);
    assert_eq!(stale["progress"]["independently_verified"], 0);
    assert_eq!(stale["progress"]["stale_completions"], 2);
    assert_eq!(stale["progress"]["open"], 2);
    assert!(stale["tasks"][0]["outcome"]["receipt_id"].is_null());
    // Reopening work removes the stale selection. The old evidence stays
    // historical until a fresh, matching receipt is selected.
    admin.batch_execute("UPDATE awr_team.work_runtime SET state='unclaimed',selected_completion_id=NULL WHERE work_id='a';
        INSERT INTO awr_team.completion_receipts(tenant_id,project_id,id,work_id,scope_id,contract_hash,result_digest,
          dependency_binding_hash,evidence_bundle_hash,policy,approved_by_json,independence_kind,evidence_id)
          SELECT tenant_id,project_id,'replacement',work_id,'main',contract_hash,digest,'deps',digest,'review','{}','team_independent',id
          FROM awr_team.evidence WHERE work_id='a';
        INSERT INTO awr_team.completion_evidence(tenant_id,project_id,completion_id,evidence_id,criterion_id)
          SELECT tenant_id,project_id,id,evidence_id,'contract' FROM awr_team.completion_receipts WHERE id='replacement';").await.unwrap();
    assert_eq!(inspect(&store).await["progress"]["completed"], 0);
    admin.batch_execute("UPDATE awr_team.work_runtime SET state='completed',selected_completion_id='replacement' WHERE work_id='a'").await.unwrap();
    let restored = inspect(&store).await;
    assert_eq!(restored["progress"]["independently_verified"], 1);
    assert_eq!(restored["tasks"][0]["outcome"]["receipt_id"], "replacement");
    admin
        .batch_execute(
            "UPDATE awr_team.work_contracts SET definition_state='cancelled' WHERE work_id='a';
        UPDATE awr_team.work_contracts SET definition_state='archived' WHERE work_id='c'",
        )
        .await
        .unwrap();
    let retired = inspect(&store).await;
    assert_eq!(retired["progress"]["visible_tasks"], 1);
    assert_eq!(retired["progress"]["cancelled"], 1);
    assert_eq!(retired["progress"]["active_tasks"], 0);
    assert_eq!(retired["progress"]["return_count"], 0);
    assert_eq!(retired["effort"]["session_count"], 0);
}

#[tokio::test]
async fn missing_measurements_remain_unknown_and_live_duration_does_not_break_paging() {
    let (_guard, admin, _db, store) = setup_with_specs(sources()).await;
    let goal = inspect(&store).await;
    assert_eq!(goal["effort"]["coverage"]["usage_status"], "not_collected");
    assert_eq!(
        goal["effort"]["coverage"]["duration_status"],
        "not_collected"
    );
    assert!(goal["effort"]["duration"]["wall_clock_ms"].is_null());
    assert!(goal["effort"]["tokens"]["input_tokens"].is_null());
    assert!(goal["effort"]["cost"]["amount_micros"].is_null());
    assert_eq!(goal["effort"]["cost"]["status"], "not_collected");
    admin.batch_execute("INSERT INTO awr_team.events(tenant_id,project_id,id,project_revision,event_index,event_type,actor_id,work_id,workstream_id,payload_json)
        SELECT tenant_id,project_id,'opening',4,0,'task.claim_available',actor_id,work_id,workstream_id,jsonb_build_object('session_id',id)
        FROM awr_team.sessions WHERE id='session-a'").await.unwrap();
    let mut q = query("goal.inspect");
    q.goal_id = Some("ship".into());
    q.limit = Some(1);
    let first = store.query(TENANT, PROJECT, A, q.clone()).await.unwrap();
    q.cursor = Some(first["data"]["next_cursor"].as_str().unwrap().into());
    let later = store.query(TENANT, PROJECT, A, q).await.unwrap();
    let page = &later["data"]["goal"];
    assert_eq!(page["tasks"][0]["work_id"], "c");
    assert_eq!(page["progress"], first["data"]["goal"]["progress"]);
    assert_eq!(page["progress"]["active_tasks"], 2);
    assert_eq!(page["effort"]["active_session_count"], 1);
    assert_eq!(page["effort"]["coverage"]["duration_status"], "partial");
    assert_eq!(page["effort"]["coverage"]["tasks_without_sessions"], 1);
    assert!(page["effort"]["duration"]["wall_clock_ms"].is_number());
    assert_eq!(later["data"]["read_only"], true);
    assert_eq!(later["data"]["execution_authorized"], false);
}
