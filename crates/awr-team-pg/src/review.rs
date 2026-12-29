use crate::error::{PgError, PgResult};
use crate::tx::{bind_scope, new_id};
use awr_team::delivery::LegacyPrSnapshot;
use awr_team::{CompletionView, EvidenceBundle, EvidenceGrade, ReviewPolicy, current_completion};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(crate) const AGENT_REVIEW_POLICY: &str = "caller_managed_execution_and_agent_review";
pub(crate) mod simulated_member;

pub(crate) fn approval_basis(independence_kind: &str) -> &'static str {
    match independence_kind {
        "team_independent" => "human_independent_review",
        "personal_self_review" => "human_author_self_review",
        "agent_review" => "agent_review",
        simulated_member::INDEPENDENCE => simulated_member::APPROVAL_BASIS,
        _ => "unspecified",
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct EvidenceRecord {
    pub id: String,
    pub work_id: String,
    pub trust_basis: String,
    pub digest: String,
    pub contract_hash: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReviewRound {
    pub id: String,
    pub work_id: String,
    pub round_index: i32,
    pub bundle_hash: String,
    pub state: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CompletionReceipt {
    pub id: String,
    pub work_id: String,
    pub contract_hash: String,
    pub policy: String,
}

/// Versioned PR delivery binding (TMCP-031). GitHub facts are manually observed;
/// this is not webhook auto-sync.
#[derive(Clone, Debug, Serialize)]
pub struct PrDelivery {
    pub id: String,
    pub work_id: String,
    pub contract_hash: String,
    pub repository: String,
    pub pr_number: i32,
    pub pr_url: String,
    pub head_sha: String,
    pub merge_sha: Option<String>,
    pub test_evidence_id: Option<String>,
    pub gh_submitted: bool,
    pub gh_approved: bool,
    pub gh_merged: bool,
    pub fact_source: String,
    pub observed_at: String,
    pub state: String,
}

/// Shared mapping for the two legacy delivery reads. Both SELECTs use named
/// columns, so an additive projection cannot silently shift field positions.
pub(crate) fn legacy_pr_snapshot(row: &tokio_postgres::Row) -> LegacyPrSnapshot {
    LegacyPrSnapshot {
        delivery_id: row.get("id"),
        repository: row.get("repository"),
        pr_number: row.get("pr_number"),
        pr_url: row.get("pr_url"),
        head_sha: row.get("head_sha"),
        merge_sha: row.get("merge_sha"),
        submitted: row.get("gh_submitted"),
        approved: row.get("gh_approved"),
        merged: row.get("gh_merged"),
        fact_source: row.get("fact_source"),
        observed_at: row.get("observed_at"),
        contract_hash: row.get("contract_hash"),
        state: row.get("state"),
        test_evidence_id: row.get("test_evidence_id"),
    }
}

pub struct ReviewStore {
    pool: crate::PgPool,
}

impl ReviewStore {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            pool: crate::PgPool::new(url),
        }
    }

    /// Build from a validated `tokio_postgres::Config` (see PgPool::from_config).
    pub fn from_config(config: tokio_postgres::Config) -> Self {
        Self {
            pool: crate::PgPool::from_config(config),
        }
    }

    async fn connect(&self) -> PgResult<crate::PgClient> {
        self.pool.get().await
    }

    pub async fn record_evidence(
        &self,
        tenant_id: &str,
        project_id: &str,
        actor_id: &str,
        work_id: &str,
        contract_hash: &str,
        claimed_trust: Option<&str>,
        payload: &Value,
        artifact_bytes: Option<&[u8]>,
        input_digest: Option<&str>,
        dirty_tree: bool,
        execution_id: Option<&str>,
    ) -> PgResult<EvidenceRecord> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_scope(&tx, tenant_id, project_id).await?;
        lock_project(&tx, tenant_id, project_id).await?;
        let actor_kind: String = tx
            .query_opt(
                "SELECT kind FROM awr_team.actors WHERE tenant_id=$1 AND id=$2",
                &[&tenant_id, &actor_id],
            )
            .await?
            .map(|row| row.get(0))
            .ok_or(PgError::Forbidden)?;
        let trust_basis = assigned_trust(&actor_kind, claimed_trust);
        if dirty_tree && input_digest.is_none() && artifact_bytes.is_none() {
            return Err(PgError::EvidenceInvalid);
        }
        let payload = payload.clone();
        if payload.get("passed").and_then(Value::as_bool) == Some(true)
            && artifact_bytes.is_none()
            && payload.get("output_digest").is_none()
        {
            return Err(PgError::EvidenceInvalid);
        }
        // Two DIFFERENT digest contracts live on one evidence row
        // (CR #59 r3 P2-2):
        // - `output_digest` (artifact digest): sha256 of the submitted
        //   artifact bytes, verified against the persisted artifact.
        // - `execution_result_digest`: the executor-reported result digest
        //   the evidence declares to bind (payload "output_digest"),
        //   verified against the executions row at completion. The runner's
        //   result digest hashes path+content pairs, so it is NEVER equal
        //   to a single artifact's digest and must not be overwritten by it
        //   (CR #59 r3 P2-1).
        let output_digest = artifact_bytes.map(|bytes| sha256_hex(bytes));
        let execution_result_digest = payload
            .get("output_digest")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        // The evidence digest binds the FULL context — work, contract,
        // input, artifact identity and the declared execution result — so
        // an approval for one contract can never be reused by re-recording
        // the same payload under another contract (CR #42 P2-3).
        let digest = evidence_digest(
            work_id,
            contract_hash,
            input_digest,
            output_digest.as_deref(),
            execution_result_digest.as_deref(),
            &payload,
        )?;
        let mut artifact_id: Option<String> = None;
        if let Some(bytes) = artifact_bytes {
            let id = new_id();
            // Persist the actual bytes WITH the metadata: 'finalized' means
            // the content is durably readable, not merely described
            // (CR #42 P2-2).
            tx.execute(
                "INSERT INTO awr_team.artifacts(
                    tenant_id, project_id, id, object_key, sha256, byte_length,
                    media_type, state, created_by, content)
                 VALUES ($1,$2,$3,$4,$5,$6,'application/octet-stream','finalized',$7,$8)",
                &[
                    &tenant_id,
                    &project_id,
                    &id,
                    &format!("evidence/{id}"),
                    &sha256_hex(bytes),
                    &(bytes.len() as i64),
                    &actor_id,
                    &bytes,
                ],
            )
            .await?;
            artifact_id = Some(id);
        }
        let id = new_id();
        tx.execute(
            "INSERT INTO awr_team.evidence(
                tenant_id, project_id, id, work_id, execution_id, artifact_id,
                contract_hash, input_digest, output_digest, execution_result_digest,
                evidence_kind, trust_basis, digest, payload_json, created_by)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,'report',$11,$12,$13,$14)",
            &[
                &tenant_id,
                &project_id,
                &id,
                &work_id,
                &execution_id.map(ToOwned::to_owned),
                &artifact_id,
                &contract_hash,
                &input_digest.map(ToOwned::to_owned),
                &output_digest,
                &execution_result_digest,
                &trust_basis,
                &digest,
                &payload,
                &actor_id,
            ],
        )
        .await?;
        let project_epoch: String = tx
            .query_opt(
                "SELECT coordinator_epoch FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
                &[&tenant_id, &project_id],
            )
            .await?
            .map(|r| r.get(0))
            .unwrap_or_default();
        crate::tx::emit_event(
            &tx,
            tenant_id,
            project_id,
            actor_id,
            work_id,
            "evidence.recorded",
            json!({
                "evidence_id": id,
                "trust_basis": trust_basis,
                "digest": digest,
                "coordinator_epoch": project_epoch,
            }),
        )
        .await?;
        tx.commit().await?;
        Ok(EvidenceRecord {
            id,
            work_id: work_id.into(),
            trust_basis,
            digest,
            contract_hash: contract_hash.into(),
        })
    }

    pub async fn open_review(
        &self,
        tenant_id: &str,
        project_id: &str,
        author_actor_id: &str,
        work_id: &str,
        evidence_id: &str,
    ) -> PgResult<ReviewRound> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_scope(&tx, tenant_id, project_id).await?;
        lock_project(&tx, tenant_id, project_id).await?;
        require_legacy_scope(&tx, tenant_id, project_id, work_id).await?;
        let evidence = load_evidence(&tx, tenant_id, project_id, evidence_id).await?;
        if evidence.work_id != work_id {
            return Err(PgError::EvidenceInvalid);
        }
        let live_contract = current_contract(&tx, tenant_id, project_id, "main", work_id).await?;
        let live_contract_hash = current_contract_hash(&live_contract);
        if evidence.contract_hash != live_contract_hash {
            return Err(PgError::EvidenceInvalid);
        }
        let policy = live_contract
            .get("completion_policy")
            .and_then(Value::as_str)
            .unwrap_or("trusted_execution_and_review");
        if policy != "ordinary_confirm"
            && crate::delivery_releases::evidence_payload_declares_failure(&evidence.payload)
        {
            return Err(PgError::EvidenceInvalid);
        }
        if evidence_bytes_changed(&evidence)? {
            return Err(PgError::EvidenceInvalid);
        }
        if evidence.artifact_id.is_some() {
            let art = tx
                .query_opt(
                    "SELECT sha256, state, content, byte_length FROM awr_team.artifacts
                     WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                    &[&tenant_id, &project_id, &evidence.artifact_id],
                )
                .await?
                .ok_or(PgError::EvidenceInvalid)?;
            let sha: String = art.get(0);
            let art_state: String = art.get(1);
            let content: Option<Vec<u8>> = art.get(2);
            let content = content.ok_or(PgError::EvidenceInvalid)?;
            if art_state != "finalized"
                || sha256_hex(&content) != sha
                || evidence.output_digest.as_deref() != Some(sha.as_str())
                || art.get::<_, i64>(3) != content.len() as i64
            {
                return Err(PgError::EvidenceInvalid);
            }
        } else if evidence.output_digest.is_some() {
            return Err(PgError::EvidenceInvalid);
        }
        let has_active_selection: bool = tx
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM awr_team.delivery_selections
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3)",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?
            .get(0);
        let agent_policy = policy == AGENT_REVIEW_POLICY || policy == simulated_member::POLICY;
        if has_active_selection && agent_policy && evidence.execution_id.is_none() {
            return Err(PgError::EvidenceInvalid);
        }
        if has_active_selection || evidence.payload.get("delivery_candidate_digest").is_some() {
            let exec_epoch: Option<String> = if let Some(eid) = evidence.execution_id.as_deref() {
                tx.query_opt(
                    "SELECT coordinator_epoch FROM awr_team.executions
                     WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                    &[&tenant_id, &project_id, &eid],
                )
                .await?
                .and_then(|r| r.get::<_, Option<String>>(0))
            } else {
                None
            };
            crate::delivery_releases::DeliveryReleaseStore::validate_evidence_against_active_selection_in_tx(
                &tx,
                tenant_id,
                project_id,
                work_id,
                &evidence.contract_hash,
                evidence_id,
                &evidence.payload,
                exec_epoch.as_deref(),
            )
            .await?;
        }
        // The author must be a real account in this tenant; accepting an
        // arbitrary string proves nothing about author/reviewer separation
        // (CR #42 P2-5).
        let author_exists: bool = tx
            .query_opt(
                "SELECT 1 FROM awr_team.actors WHERE tenant_id=$1 AND id=$2",
                &[&tenant_id, &author_actor_id],
            )
            .await?
            .is_some();
        if !author_exists {
            return Err(PgError::Forbidden);
        }
        let author_ids = [author_actor_id.to_owned()];
        let resolved_author = resolve_person_ids(&tx, tenant_id, project_id, &author_ids).await?;
        let author_person_pin = match resolved_author.get(author_actor_id) {
            Some(entry) if !entry.has_conflicting_bindings() && !entry.bindings.is_empty() => {
                resolve_person_id(&tx, tenant_id, project_id, author_actor_id)
                    .await
                    .ok()
            }
            _ => None,
        };
        invalidate_open_rounds(&tx, tenant_id, project_id, work_id, &evidence.digest).await?;
        let round_index: i32 = tx
            .query_one(
                "SELECT COALESCE(max(round_index),0)+1 FROM awr_team.review_rounds
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?
            .get(0);
        let id = new_id();
        tx.execute(
            "INSERT INTO awr_team.review_rounds(
                tenant_id, project_id, id, work_id, round_index, bundle_hash,
                contract_hash, author_actor_id, state, author_person_id, evidence_id)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'open',$9,$10)",
            &[
                &tenant_id,
                &project_id,
                &id,
                &work_id,
                &round_index,
                &evidence.digest,
                &evidence.contract_hash,
                &author_actor_id,
                &author_person_pin,
                &evidence_id,
            ],
        )
        .await?;
        crate::tx::emit_event(
            &tx,
            tenant_id,
            project_id,
            author_actor_id,
            work_id,
            "review.opened",
            json!({"round_id": id, "round_index": round_index, "bundle_hash": evidence.digest}),
        )
        .await?;
        tx.commit().await?;
        Ok(ReviewRound {
            id,
            work_id: work_id.into(),
            round_index,
            bundle_hash: evidence.digest,
            state: "open".into(),
        })
    }

    pub async fn decide_review(
        &self,
        tenant_id: &str,
        project_id: &str,
        reviewer_actor_id: &str,
        round_id: &str,
        decision: &str,
        reason: &str,
    ) -> PgResult<ReviewRound> {
        if !matches!(decision, "approve" | "reject") {
            return Err(PgError::Protocol("invalid review decision".into()));
        }
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_scope(&tx, tenant_id, project_id).await?;
        lock_project(&tx, tenant_id, project_id).await?;
        let row = tx
            .query_opt(
                "SELECT work_id, author_actor_id, bundle_hash, state, round_index, contract_hash,
                        evidence_id, execution_id, artifact_digest, execution_result_digest,
                        governance_binding, author_person_id
                 FROM awr_team.review_rounds
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3
                 FOR UPDATE",
                &[&tenant_id, &project_id, &round_id],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("review round not found".into()))?;
        let work_id: String = row.get(0);
        require_legacy_scope(&tx, tenant_id, project_id, &work_id).await?;
        let author: String = row.get(1);
        let bundle_hash: String = row.get(2);
        let state: String = row.get(3);
        let round_index: i32 = row.get(4);
        let round_contract_hash: String = row.get(5);
        let evidence_id: Option<String> = row.get(6);
        let round_exec_id: Option<String> = row.get(7);
        let round_artifact_digest: Option<String> = row.get(8);
        let round_exec_result_digest: Option<String> = row.get(9);
        let round_governance_binding: Option<String> = row.get(10);
        let author_person_pin: Option<String> = row.get(11);
        if state != "open" {
            return Err(PgError::ReviewRequired);
        }
        let contract = current_contract(&tx, tenant_id, project_id, "main", &work_id).await?;
        let live_contract_hash = current_contract_hash(&contract);
        let live_policy = contract
            .get("completion_policy")
            .and_then(Value::as_str)
            .unwrap_or("trusted_execution_and_review");
        if decision == "approve" {
            if round_contract_hash != live_contract_hash {
                return Err(PgError::ReviewRequired);
            }
            let active_snapshot_id: String = tx
                .query_opt(
                    "SELECT COALESCE(active_snapshot_id, '') FROM awr_team.projects
                     WHERE tenant_id=$1 AND id=$2",
                    &[&tenant_id, &project_id],
                )
                .await?
                .map(|r| r.get(0))
                .unwrap_or_default();
            let governance_ok = if !active_snapshot_id.is_empty() {
                Box::pin(crate::governance::current_binding(
                    &tx,
                    tenant_id,
                    project_id,
                    &active_snapshot_id,
                    &work_id,
                ))
                .await
                .is_ok_and(|expected| expected == round_governance_binding)
            } else {
                round_governance_binding.is_none()
            };
            if !governance_ok {
                return Err(PgError::ReviewRequired);
            }
            let has_active_selection: bool = tx
                .query_one(
                    "SELECT EXISTS(SELECT 1 FROM awr_team.delivery_selections
                     WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3)",
                    &[&tenant_id, &project_id, &work_id],
                )
                .await?
                .get(0);
            let round_pins_ok =
                |ev_exec_id: Option<&str>, ev_output: Option<&str>, ev_result: Option<&str>| {
                    round_exec_id
                        .as_deref()
                        .is_none_or(|x| Some(x) == ev_exec_id)
                        && round_artifact_digest
                            .as_deref()
                            .is_none_or(|x| Some(x) == ev_output)
                        && round_exec_result_digest
                            .as_deref()
                            .is_none_or(|x| Some(x) == ev_result)
                };
            let artifact_intact = |ev_artifact_id: Option<&str>,
                                   ev_output: Option<&str>,
                                   art_state: Option<&str>,
                                   art_sha: Option<&str>,
                                   art_content: Option<&[u8]>,
                                   art_len: Option<i64>| {
                if ev_artifact_id.is_some() {
                    art_state == Some("finalized")
                        && art_content.is_some_and(|bytes| {
                            let actual = sha256_hex(bytes);
                            art_len == Some(bytes.len() as i64)
                                && art_sha == Some(actual.as_str())
                                && ev_output == Some(actual.as_str())
                        })
                } else {
                    ev_output.is_none()
                }
            };
            if let Some(eid) = evidence_id.as_deref() {
                let ev_row = tx
                    .query_opt(
                        "SELECT e.status, e.revoked_at IS NOT NULL, e.work_id, e.contract_hash,
                                e.input_digest, e.output_digest, e.execution_result_digest,
                                e.digest, e.payload_json, e.execution_id, e.artifact_id,
                                a.state, a.sha256, a.content, a.byte_length,
                                ex.coordinator_epoch
                         FROM awr_team.evidence e
                         LEFT JOIN awr_team.artifacts a
                           ON a.tenant_id=e.tenant_id AND a.project_id=e.project_id
                          AND a.id=e.artifact_id
                         LEFT JOIN awr_team.executions ex
                           ON ex.tenant_id=e.tenant_id AND ex.project_id=e.project_id
                          AND ex.id=e.execution_id
                         WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.id=$3",
                        &[&tenant_id, &project_id, &eid],
                    )
                    .await?
                    .ok_or(PgError::EvidenceInvalid)?;
                let ev_status: String = ev_row.get(0);
                let ev_revoked: bool = ev_row.get(1);
                let ev_work: String = ev_row.get(2);
                let ev_contract: String = ev_row.get(3);
                let ev_input: Option<String> = ev_row.get(4);
                let ev_output: Option<String> = ev_row.get(5);
                let ev_result: Option<String> = ev_row.get(6);
                let ev_digest: String = ev_row.get(7);
                let ev_payload: Value = ev_row.get(8);
                let ev_exec: Option<String> = ev_row.get(9);
                let ev_artifact_id: Option<String> = ev_row.get(10);
                let a_state: Option<String> = ev_row.get(11);
                let a_sha: Option<String> = ev_row.get(12);
                let a_content: Option<Vec<u8>> = ev_row.get(13);
                let a_len: Option<i64> = ev_row.get(14);
                let exec_epoch: Option<String> = ev_row.get(15);
                let expected = evidence_digest(
                    &ev_work,
                    &ev_contract,
                    ev_input.as_deref(),
                    ev_output.as_deref(),
                    ev_result.as_deref(),
                    &ev_payload,
                )?;
                if ev_status != "active"
                    || ev_revoked
                    || ev_work != work_id
                    || ev_contract != live_contract_hash
                    || bundle_hash.is_empty()
                    || ev_digest != bundle_hash
                    || ev_digest != expected
                    || (live_policy != "ordinary_confirm"
                        && crate::delivery_releases::evidence_payload_declares_failure(&ev_payload))
                    || !round_pins_ok(
                        ev_exec.as_deref(),
                        ev_output.as_deref(),
                        ev_result.as_deref(),
                    )
                    || !artifact_intact(
                        ev_artifact_id.as_deref(),
                        ev_output.as_deref(),
                        a_state.as_deref(),
                        a_sha.as_deref(),
                        a_content.as_deref(),
                        a_len,
                    )
                {
                    return Err(PgError::EvidenceInvalid);
                }
                if has_active_selection || ev_payload.get("delivery_candidate_digest").is_some() {
                    crate::delivery_releases::DeliveryReleaseStore::validate_evidence_against_active_selection_in_tx(
                        &tx,
                        tenant_id,
                        project_id,
                        &work_id,
                        &live_contract_hash,
                        eid,
                        &ev_payload,
                        exec_epoch.as_deref(),
                    )
                    .await?;
                }
            } else {
                if bundle_hash.is_empty() {
                    return Err(PgError::EvidenceInvalid);
                }
                let rows = tx
                    .query(
                        "SELECT e.status, e.revoked_at IS NOT NULL, e.contract_hash, e.input_digest,
                                e.output_digest, e.execution_result_digest, e.digest, e.payload_json,
                                e.execution_id, e.artifact_id,
                                a.state, a.sha256, a.content, a.byte_length,
                                e.id, ex.coordinator_epoch
                         FROM awr_team.evidence e
                         LEFT JOIN awr_team.artifacts a
                           ON a.tenant_id=e.tenant_id AND a.project_id=e.project_id
                          AND a.id=e.artifact_id
                         LEFT JOIN awr_team.executions ex
                           ON ex.tenant_id=e.tenant_id AND ex.project_id=e.project_id
                          AND ex.id=e.execution_id
                         WHERE e.tenant_id=$1 AND e.project_id=$2 AND e.work_id=$3
                           AND e.digest=$4",
                        &[&tenant_id, &project_id, &work_id, &bundle_hash],
                    )
                    .await?;
                let any_revoked = rows
                    .iter()
                    .any(|r| r.get::<_, String>(0) != "active" || r.get::<_, bool>(1));
                let mut any_valid_active = false;
                for r in rows {
                    if r.get::<_, String>(0) != "active" || r.get::<_, bool>(1) {
                        continue;
                    }
                    let r_contract: String = r.get(2);
                    let r_input: Option<String> = r.get(3);
                    let r_output: Option<String> = r.get(4);
                    let r_result: Option<String> = r.get(5);
                    let r_digest: String = r.get(6);
                    let r_payload: Value = r.get(7);
                    let r_exec: Option<String> = r.get(8);
                    let r_artifact_id: Option<String> = r.get(9);
                    let a_state: Option<String> = r.get(10);
                    let a_sha: Option<String> = r.get(11);
                    let a_content: Option<Vec<u8>> = r.get(12);
                    let a_len: Option<i64> = r.get(13);
                    let r_id: String = r.get(14);
                    let r_exec_epoch: Option<String> = r.get(15);
                    let expected = evidence_digest(
                        &work_id,
                        &r_contract,
                        r_input.as_deref(),
                        r_output.as_deref(),
                        r_result.as_deref(),
                        &r_payload,
                    )?;
                    if r_contract == live_contract_hash
                        && r_digest == expected
                        && !(live_policy != "ordinary_confirm"
                            && crate::delivery_releases::evidence_payload_declares_failure(
                                &r_payload,
                            ))
                        && round_pins_ok(
                            r_exec.as_deref(),
                            r_output.as_deref(),
                            r_result.as_deref(),
                        )
                        && artifact_intact(
                            r_artifact_id.as_deref(),
                            r_output.as_deref(),
                            a_state.as_deref(),
                            a_sha.as_deref(),
                            a_content.as_deref(),
                            a_len,
                        )
                        && (!(has_active_selection
                            || r_payload.get("delivery_candidate_digest").is_some())
                            || crate::delivery_releases::DeliveryReleaseStore::validate_evidence_against_active_selection_in_tx(
                                &tx,
                                tenant_id,
                                project_id,
                                &work_id,
                                &live_contract_hash,
                                &r_id,
                                &r_payload,
                                r_exec_epoch.as_deref(),
                            )
                            .await
                            .is_ok())
                    {
                        any_valid_active = true;
                        break;
                    }
                }
                if any_revoked || !any_valid_active {
                    return Err(PgError::EvidenceInvalid);
                }
            }
        } else if let Some(eid) = evidence_id.as_deref() {
            let ev_active = tx
                .query_opt(
                    "SELECT status, revoked_at IS NOT NULL FROM awr_team.evidence
                     WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                    &[&tenant_id, &project_id, &eid],
                )
                .await?
                .is_some_and(|r| r.get::<_, String>(0) == "active" && !r.get::<_, bool>(1));
            if !ev_active {
                return Err(PgError::EvidenceInvalid);
            }
        } else {
            let bundle_valid: bool = tx
                .query_one(
                    "SELECT EXISTS(SELECT 1 FROM awr_team.evidence
                       WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                         AND digest=$4 AND status='active' AND revoked_at IS NULL)
                     AND NOT EXISTS(SELECT 1 FROM awr_team.evidence
                       WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                         AND digest=$4 AND (status='revoked' OR revoked_at IS NOT NULL))",
                    &[&tenant_id, &project_id, &work_id, &bundle_hash],
                )
                .await?
                .get(0);
            if !bundle_valid {
                return Err(PgError::EvidenceInvalid);
            }
        }
        // Reviewer: real, active, approval-capable member (status +
        // membership role), and not an agent (CR #42 P2-5). Independence is
        // judged by responsible person, not by a second agent of the same human.
        let reviewer_kind: String = tx
            .query_opt(
                "SELECT kind FROM awr_team.actors WHERE tenant_id=$1 AND id=$2",
                &[&tenant_id, &reviewer_actor_id],
            )
            .await?
            .map(|r| r.get(0))
            .ok_or(PgError::Forbidden)?;
        if reviewer_kind == "agent" {
            return Err(PgError::AuthorCannotReview);
        }
        crate::tx::validate_reviewer(&tx, tenant_id, project_id, reviewer_actor_id).await?;
        crate::tx::require_independent_review_grant(&tx, tenant_id, project_id, reviewer_actor_id)
            .await?;
        // Unbound legacy agents compare by actor id; humans/agents with
        // bindings compare by responsible person (WS-018). Conflicting active
        // bindings never collapse to an unbound fallback to manufacture independence.
        let author_person = match author_person_pin.clone() {
            Some(pin) => pin,
            None => match resolve_person_id(&tx, tenant_id, project_id, &author).await {
                Ok(person) => person,
                Err(_) => author.clone(),
            },
        };
        let reviewer_person =
            resolve_person_id(&tx, tenant_id, project_id, reviewer_actor_id).await?;
        let same_person = author_matches_or_ambiguous_readonly(
            &tx,
            tenant_id,
            project_id,
            &author,
            author_person_pin.as_deref(),
            reviewer_actor_id,
            Some(&reviewer_person),
        )
        .await?;
        let policy = contract
            .get("completion_policy")
            .and_then(Value::as_str)
            .unwrap_or("trusted_execution_and_review");
        if matches!(policy, AGENT_REVIEW_POLICY | simulated_member::POLICY) {
            return Err(PgError::Unsupported(
                "Agent review requires the authenticated workstream command path".into(),
            ));
        }
        let independence_kind = if same_person {
            if decision == "approve" && !self_review_permitted(policy) {
                return Err(PgError::AuthorCannotReview);
            }
            if decision == "approve" {
                "personal_self_review"
            } else {
                // Reject/return by the authoring person is still a personal action.
                "personal_self_review"
            }
        } else {
            "team_independent"
        };
        let next = if decision == "approve" {
            "approved"
        } else {
            "rejected"
        };
        tx.execute(
            "INSERT INTO awr_team.review_decisions(
                tenant_id, project_id, id, review_round_id, work_id, bundle_hash,
                reviewer_actor_id, decision, reason, reviewer_person_id, independence_kind,
                approval_basis)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
            &[
                &tenant_id,
                &project_id,
                &new_id(),
                &round_id,
                &work_id,
                &bundle_hash,
                &reviewer_actor_id,
                &decision,
                &reason,
                &reviewer_person,
                &independence_kind,
                &approval_basis(independence_kind),
            ],
        )
        .await?;
        tx.execute(
            "UPDATE awr_team.review_rounds SET state=$4
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant_id, &project_id, &round_id, &next],
        )
        .await?;
        crate::tx::emit_event(
            &tx,
            tenant_id,
            project_id,
            reviewer_actor_id,
            &work_id,
            "review.decided",
            json!({
                "round_id": round_id,
                "decision": decision,
                "independence_kind": independence_kind,
                "approval_basis": approval_basis(independence_kind),
                "reviewer_person_id": reviewer_person,
                "author_person_id": author_person,
                "team_independent_acceptance": independence_kind == "team_independent"
                    && decision == "approve",
            }),
        )
        .await?;
        {
            let summary = json!({
                "round_id": round_id,
                "decision": decision,
                "independence_kind": independence_kind,
                "reviewer_person_id": reviewer_person,
            });
            let audit = crate::ops_audit::OpsAuditWrite {
                category: crate::ops_audit::OpsCategory::Delivery,
                action: "review.decide".into(),
                result: "committed",
                person_id: Some(reviewer_person.clone()),
                actor_id: reviewer_actor_id.to_string(),
                client_id: "review".into(),
                target_kind: "review".into(),
                target_id: Some(round_id.to_string()),
                work_id: Some(work_id.clone()),
                change_id: None,
                request_id: None,
                membership_version: None,
                authority_version: None,
                policy_version: Some(awr_team::PERMISSION_POLICY_VERSION as i32),
                source_version: None,
                digest: Some(crate::ops_audit::digest_of(&summary)),
                summary,
            };
            crate::ops_audit::record_in_tx(&tx, tenant_id, project_id, &audit).await?;
        }
        tx.commit().await?;
        Ok(ReviewRound {
            id: round_id.into(),
            work_id,
            round_index,
            bundle_hash,
            state: next.into(),
        })
    }

    /// Complete a work. Idempotent on (client_id, request_id): the same
    /// request returns the original receipt, changed parameters conflict
    /// (CR #42 P2-9). All gates, the receipt, the dependency mapping and the
    /// runtime update commit in ONE transaction (CR #42 P2-10).
    pub async fn complete(
        &self,
        tenant_id: &str,
        project_id: &str,
        actor_id: &str,
        client_id: &str,
        request_id: &str,
        work_id: &str,
        scope_id: &str,
        evidence_id: &str,
        requested_policy: Option<&str>,
        context_complete: bool,
    ) -> PgResult<CompletionReceipt> {
        let op_args = json!({
            "work_id": work_id,
            "scope_id": scope_id,
            "evidence_id": evidence_id,
            "requested_policy": requested_policy,
            "context_complete": context_complete,
        });
        let request_hash = awr_team::request_hash(&json!({
            "op": "work.complete",
            "request_id": request_id,
            "args": op_args,
        }))
        .map_err(|e| PgError::Protocol(e.to_string()))?;
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_scope(&tx, tenant_id, project_id).await?;
        lock_project(&tx, tenant_id, project_id).await?;
        if let Some((stored_hash, result)) =
            load_operation(&tx, tenant_id, project_id, actor_id, client_id, request_id).await?
        {
            if stored_hash != request_hash {
                return Err(PgError::IdempotencyConflict);
            }
            let receipt_id = result
                .get("receipt_id")
                .and_then(Value::as_str)
                .ok_or_else(|| PgError::Protocol("stored completion receipt missing id".into()))?;
            return Ok(CompletionReceipt {
                id: receipt_id.into(),
                work_id: work_id.into(),
                contract_hash: result
                    .get("contract_hash")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                policy: result
                    .get("policy")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
            });
        }
        if scope_id == "main" {
            require_legacy_scope(&tx, tenant_id, project_id, work_id).await?;
        }
        if !context_complete {
            return Err(PgError::ContextIncomplete);
        }
        let unknown: i64 = tx
            .query_one(
                "SELECT count(*) FROM awr_team.executions
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='unknown'",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?
            .get(0);
        if unknown > 0 {
            return Err(PgError::RecoveryBlocked);
        }
        // An explicit recovery block is a deliberate hold; completion must
        // not skip it nor silently clear it (CR #42 P2-8).
        let blocked: bool = tx
            .query_opt(
                "SELECT recovery_blocked FROM awr_team.work_runtime
                 WHERE tenant_id=$1 AND project_id=$2 AND scope_id=$3 AND work_id=$4",
                &[&tenant_id, &project_id, &scope_id, &work_id],
            )
            .await?
            .map(|row| row.get(0))
            .unwrap_or(false);
        if blocked {
            return Err(PgError::RecoveryBlocked);
        }
        let contract = current_contract(&tx, tenant_id, project_id, scope_id, work_id).await?;
        let policy = contract
            .get("completion_policy")
            .and_then(Value::as_str)
            .unwrap_or("trusted_execution_and_review");
        if let Some(requested) = requested_policy {
            if requested != policy {
                return Err(PgError::PolicyDowngrade);
            }
        }
        if matches!(policy, AGENT_REVIEW_POLICY | simulated_member::POLICY) {
            return Err(PgError::Unsupported(
                "Agent-reviewed completion requires the authenticated workstream command path"
                    .into(),
            ));
        }
        require_completion_wait_resolved(&tx, tenant_id, project_id, work_id, policy).await?;
        let evidence = load_evidence(&tx, tenant_id, project_id, evidence_id).await?;
        if evidence.work_id != work_id || evidence.contract_hash != current_contract_hash(&contract)
        {
            return Err(PgError::EvidenceInvalid);
        }
        if evidence_bytes_changed(&evidence)? {
            return Err(PgError::EvidenceInvalid);
        }
        if evidence.artifact_id.is_some() {
            let row = tx
                .query_opt(
                    "SELECT sha256, state, content, byte_length FROM awr_team.artifacts
                     WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                    &[&tenant_id, &project_id, &evidence.artifact_id],
                )
                .await?
                .ok_or(PgError::EvidenceInvalid)?;
            let sha: String = row.get(0);
            let state: String = row.get(1);
            // The artifact must be ACTUALLY readable: re-read the persisted
            // bytes and verify them against both the artifact digest and the
            // evidence output digest (CR #42 P2-2). Metadata-only legacy
            // records cannot satisfy completion.
            let content: Option<Vec<u8>> = row.get(2);
            let content = content.ok_or(PgError::EvidenceInvalid)?;
            if state != "finalized"
                || sha256_hex(&content) != sha
                || evidence.output_digest.as_deref() != Some(sha.as_str())
                || row.get::<_, i64>(3) != content.len() as i64
            {
                return Err(PgError::EvidenceInvalid);
            }
        } else if evidence.output_digest.is_some() {
            return Err(PgError::EvidenceInvalid);
        }
        let grade = match evidence.trust_basis.as_str() {
            "trusted_executor" => EvidenceGrade::TrustedExecutionReceipt,
            "human_review" => EvidenceGrade::AuthorizedReview,
            _ => EvidenceGrade::AgentSelfReport,
        };
        if policy == "ordinary_confirm" {
            let kind: String = tx
                .query_one(
                    "SELECT kind FROM awr_team.actors WHERE tenant_id=$1 AND id=$2",
                    &[&tenant_id, &actor_id],
                )
                .await?
                .get(0);
            if kind != "human" {
                return Err(PgError::Forbidden);
            }
            let exec_epoch: Option<String> = if let Some(eid) = evidence.execution_id.as_deref() {
                tx.query_opt(
                    "SELECT coordinator_epoch FROM awr_team.executions
                     WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                    &[&tenant_id, &project_id, &eid],
                )
                .await?
                .and_then(|r| r.get::<_, Option<String>>(0))
            } else {
                None
            };
            crate::delivery_releases::DeliveryReleaseStore::validate_evidence_against_active_selection_in_tx(
                &tx,
                tenant_id,
                project_id,
                work_id,
                &evidence.contract_hash,
                evidence_id,
                &evidence.payload,
                exec_epoch.as_deref(),
            )
            .await?;
        } else if grade != EvidenceGrade::TrustedExecutionReceipt {
            // trusted_execution_and_review requires a bound trusted
            // receipt — an AuthorizedReview grade (human material) must NOT
            // satisfy it, and AgentSelfReport is never trusted (CR #59 P2-1).
            return Err(PgError::EvidenceInvalid);
        } else {
            // A trusted-execution grade must bind to a SUCCEEDED execution
            // of the same contract and input by the delegated executor —
            // actor kind alone proves nothing (CR #42 P2-1). A report that
            // admits failure (passed=false) can never complete.
            if crate::delivery_releases::evidence_payload_declares_failure(&evidence.payload) {
                return Err(PgError::EvidenceInvalid);
            }
            if crate::delivery_releases::DeliveryReleaseStore::has_unrecovered_verification_failure_for_raw_contract_in_tx(
                &tx,
                tenant_id,
                project_id,
                work_id,
                &contract,
                &evidence.contract_hash,
                evidence
                    .execution_result_digest
                    .as_deref()
                    .or(evidence.output_digest.as_deref()),
                evidence.execution_id.as_deref(),
            )
            .await?
            {
                return Err(PgError::EvidenceInvalid);
            }
            let execution_id = evidence
                .execution_id
                .as_deref()
                .ok_or(PgError::EvidenceInvalid)?;
            let exec = tx
                .query_opt(
                    "SELECT state, contract_hash, input_digest, executor_actor_id,
                            scope_id, result_digest, coordinator_epoch, work_id
                     FROM awr_team.executions
                     WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                    &[&tenant_id, &project_id, &execution_id],
                )
                .await?
                .ok_or(PgError::EvidenceInvalid)?;
            let exec_state: String = exec.get(0);
            let exec_contract: String = exec.get(1);
            let exec_input: Option<String> = exec.get(2);
            let exec_executor: String = exec.get(3);
            let exec_scope: String = exec.get(4);
            let exec_result: Option<String> = exec.get(5);
            let exec_epoch: Option<String> = exec.get(6);
            let exec_work: String = exec.get(7);
            crate::delivery_releases::DeliveryReleaseStore::validate_evidence_against_active_selection_in_tx(
                &tx,
                tenant_id,
                project_id,
                work_id,
                &evidence.contract_hash,
                evidence_id,
                &evidence.payload,
                exec_epoch.as_deref(),
            )
            .await?;
            if exec_state != "succeeded"
                || exec_contract != evidence.contract_hash
                || exec_work != work_id
            {
                return Err(PgError::EvidenceInvalid);
            }
            // The binding is complete: the evidence's submitter IS the
            // delegated executor, the scope matches the completion scope,
            // input digests are EQUAL on both sides (NULL does not skip),
            // and the declared execution result digest is present and equal
            // on both sides (CR #59 P2-1, CR #59 r3 P2-1).
            if exec_executor != evidence.created_by || exec_scope != scope_id {
                return Err(PgError::EvidenceInvalid);
            }
            if exec_input != evidence.input_digest {
                return Err(PgError::EvidenceInvalid);
            }
            // Output binding under the strict policy: the execution must
            // carry a recorded result digest AND the evidence must declare
            // the SAME digest. A missing value on either side proves
            // nothing and fails closed — None == None is not evidence of
            // output identity (CR #59 r3 P2-1). This binds the EXECUTION
            // RESULT digest; the artifact digest was verified against the
            // persisted artifact bytes above and is a separate contract
            // (CR #59 r3 P2-2).
            let declared_result = evidence
                .execution_result_digest
                .as_deref()
                .ok_or(PgError::EvidenceInvalid)?;
            let recorded_result = exec_result.as_deref().ok_or(PgError::EvidenceInvalid)?;
            if declared_result != recorded_result {
                return Err(PgError::EvidenceInvalid);
            }
        }
        let (binding_valid, dependency_links) =
            required_dependencies_covered(&tx, tenant_id, project_id, work_id, scope_id, &contract)
                .await?;
        if binding_valid && !dependency_links.is_empty() && contract.get("codec").is_some() {
            let mut definition = contract.clone();
            definition
                .as_object_mut()
                .ok_or(PgError::SourceDivergence)?
                .remove("contract_hash");
            let parsed =
                serde_json::from_value(definition).map_err(|_| PgError::SourceDivergence)?;
            crate::cross_workstream_adoption::require_execution_inputs(
                &tx,
                tenant_id,
                project_id,
                work_id,
                &parsed,
                evidence.execution_id.as_deref(),
                &dependency_links,
            )
            .await?;
        }
        let pinned_round: Option<String> = tx
            .query_opt(
                "SELECT id FROM awr_team.review_rounds
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND bundle_hash=$4
                 ORDER BY round_index DESC LIMIT 1",
                &[&tenant_id, &project_id, &work_id, &evidence.digest],
            )
            .await?
            .map(|row| row.get(0));
        let mut review = current_review(
            &tx,
            tenant_id,
            project_id,
            work_id,
            &evidence,
            evidence_id,
            policy,
        )
        .await?;
        if policy == "ordinary_confirm" {
            review.required = false;
        }
        // The consumed review must be for THIS contract's bundle — a new
        // contract never reuses an old approval (CR #42 P2-3). Only applies
        // where a review is required at all (ordinary_confirm has none).
        if policy != "ordinary_confirm" {
            let round_contract: Option<String> = tx
                .query_opt(
                    "SELECT contract_hash FROM awr_team.review_rounds
                     WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND bundle_hash=$4
                     ORDER BY round_index DESC LIMIT 1",
                    &[&tenant_id, &project_id, &work_id, &evidence.digest],
                )
                .await?
                .map(|row| row.get(0));
            if round_contract.as_deref() != Some(evidence.contract_hash.as_str()) {
                return Err(PgError::ReviewRequired);
            }
        }
        let bundle = EvidenceBundle {
            grade,
            contract_hash: evidence.contract_hash.clone(),
            artifact_digest: evidence.output_digest.clone(),
            accessible: true,
        };
        let view = current_completion(
            false,
            true,
            Some(&evidence.contract_hash),
            &evidence.contract_hash,
            binding_valid,
            Some(&bundle),
            &review,
        );
        if view != CompletionView::CurrentlyVerified {
            return Err(PgError::CompletionRejected);
        }
        // A work that delivers a selected candidate into a repository is complete only after the
        // integration of that candidate was confirmed, on this path as on the command path.
        crate::delivery_sync::completion::require_confirmed_integration_of_selection(
            &tx, tenant_id, project_id, work_id, policy,
        )
        .await?;
        // The receipt records the ACTUAL approver (from the pinned round's
        // decision) separately from the submitter (CR #42 audit note).
        // The approver comes from the SAME pinned round the gate consumed;
        // never re-pick from other rounds or superseded approvals at receipt time
        // (CR #59 P2-3).
        let approver: Option<String> = if review.approved {
            match &pinned_round {
                Some(round) => tx
                    .query_opt(
                        "SELECT decision, reviewer_actor_id, work_id, bundle_hash
                         FROM awr_team.review_decisions
                         WHERE tenant_id=$1 AND project_id=$2 AND review_round_id=$3
                         ORDER BY created_at DESC, id DESC LIMIT 1",
                        &[&tenant_id, &project_id, round],
                    )
                    .await?
                    .and_then(|row| {
                        let dec: String = row.get(0);
                        let rev: String = row.get(1);
                        let dec_work: String = row.get(2);
                        let dec_bundle: String = row.get(3);
                        (dec == "approve" && dec_work == work_id && dec_bundle == evidence.digest)
                            .then_some(rev)
                    }),
                None => None,
            }
        } else {
            None
        };

        // Active PR delivery (if any) must still match live contract/head binding.
        // Merged/approved GitHub state never substitutes for AWR acceptance.
        let pr_row = tx
            .query_opt(
                "SELECT id, contract_hash, head_sha, gh_merged, state, author_actor_id,
                        owner_person_id, executor_actor_id
                 FROM awr_team.pr_deliveries
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='active'
                 ORDER BY created_at DESC LIMIT 1",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?;
        let mut pr_delivery_id: Option<String> = None;
        let mut pr_author: Option<String> = None;
        let mut pr_owner: Option<String> = None;
        let mut pr_executor: Option<String> = None;
        if let Some(pr) = &pr_row {
            let pr_contract: String = pr.get(1);
            if pr_contract != evidence.contract_hash {
                return Err(PgError::PreconditionsChanged);
            }
            pr_delivery_id = Some(pr.get(0));
            pr_author = pr.get(5);
            pr_owner = pr.get(6);
            pr_executor = pr.get(7);
            let _gh_merged: bool = pr.get(3);
            // Explicit: merge flag is recorded but does not authorize completion.
            let _ = _gh_merged;
        }
        let verified_executor = if let Some(eid) = evidence.execution_id.as_deref() {
            tx.query_opt(
                "SELECT executor_actor_id FROM awr_team.executions
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant_id, &project_id, &eid],
            )
            .await?
            .map(|r| r.get::<_, String>(0))
        } else {
            None
        };
        let author_actor = pr_author
            .clone()
            .or_else(|| Some(evidence.created_by.clone()));
        let executor_actor = pr_executor.clone().or(verified_executor);
        let approved_by = json!({
            "approved_by": approver,
            "submitted_by": actor_id,
            "author_actor_id": author_actor,
            "owner_person_id": pr_owner.clone(),
            "executor_actor_id": executor_actor,
            "reviewer_actor_id": approver.clone(),
            "final_submitter_actor_id": actor_id,
            "pr_delivery_id": pr_delivery_id.clone(),
            "github_merged_does_not_complete": true,
        });
        let dependency_binding_hash = sha256_hex(json!(dependency_links).to_string().as_bytes());
        let receipt_id = new_id();
        tx.execute(
            "INSERT INTO awr_team.completion_receipts(
                tenant_id, project_id, id, work_id, scope_id, contract_hash,
                result_digest, dependency_binding_hash, evidence_bundle_hash,
                policy, approved_by_json,
                author_actor_id, owner_person_id, executor_actor_id,
                final_submitter_actor_id, pr_delivery_id)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)",
            &[
                &tenant_id,
                &project_id,
                &receipt_id,
                &work_id,
                &scope_id,
                &evidence.contract_hash,
                &evidence.digest,
                &dependency_binding_hash,
                &evidence.digest,
                &policy,
                &approved_by,
                &author_actor,
                &pr_owner,
                &executor_actor,
                &actor_id,
                &pr_delivery_id,
            ],
        )
        .await?;
        // Real mappings for audit: which evidence and which predecessor
        // receipts this completion consumed (CR #42 audit note).
        tx.execute(
            "INSERT INTO awr_team.completion_evidence(
                tenant_id, project_id, completion_id, evidence_id, criterion_id)
             VALUES ($1,$2,$3,$4,'contract')",
            &[&tenant_id, &project_id, &receipt_id, &evidence_id],
        )
        .await?;
        for (upstream_work, upstream_receipt) in &dependency_links {
            tx.execute(
                "INSERT INTO awr_team.completion_dependencies(
                    tenant_id, project_id, completion_id, predecessor_work_id,
                    predecessor_completion_id)
                 VALUES ($1,$2,$3,$4,$5)",
                &[
                    &tenant_id,
                    &project_id,
                    &receipt_id,
                    &upstream_work,
                    &upstream_receipt,
                ],
            )
            .await?;
        }
        tx.execute(
            "INSERT INTO awr_team.work_runtime(
                tenant_id, project_id, scope_id, work_id, state, work_version, last_fence,
                selected_completion_id)
             VALUES ($1,$2,$3,$4,'completed',1,0,$5)
             ON CONFLICT (tenant_id, project_id, scope_id, work_id)
             DO UPDATE SET state='completed', selected_completion_id=$5,
                 work_version = awr_team.work_runtime.work_version + 1",
            &[&tenant_id, &project_id, &scope_id, &work_id, &receipt_id],
        )
        .await?;
        let committed_revision = crate::tx::emit_event(
            &tx,
            tenant_id,
            project_id,
            actor_id,
            work_id,
            "work.completed",
            json!({"receipt_id": receipt_id, "evidence_id": evidence_id, "policy": policy}),
        )
        .await?;
        let result = json!({
            "receipt_id": receipt_id,
            "contract_hash": evidence.contract_hash,
            "policy": policy,
            "committed_project_revision": committed_revision.to_string(),
        });
        store_operation(
            &tx,
            tenant_id,
            project_id,
            actor_id,
            client_id,
            request_id,
            "work.complete",
            &request_hash,
            committed_revision,
            &result,
        )
        .await?;
        {
            let summary = json!({
                "receipt_id": receipt_id,
                "contract_hash": evidence.contract_hash,
                "policy": policy,
                "request_id": request_id,
            });
            let audit = crate::ops_audit::OpsAuditWrite {
                category: crate::ops_audit::OpsCategory::Delivery,
                action: "delivery.finalize".into(),
                result: "committed",
                person_id: None,
                actor_id: actor_id.to_string(),
                client_id: client_id.to_string(),
                target_kind: "completion".into(),
                target_id: Some(receipt_id.clone()),
                work_id: Some(evidence.work_id.clone()),
                change_id: None,
                request_id: Some(request_id.to_string()),
                membership_version: None,
                authority_version: None,
                policy_version: Some(awr_team::PERMISSION_POLICY_VERSION as i32),
                source_version: Some(evidence.contract_hash.clone()),
                digest: Some(crate::ops_audit::digest_of(&summary)),
                summary,
            };
            crate::ops_audit::record_in_tx(&tx, tenant_id, project_id, &audit).await?;
        }
        tx.commit().await?;
        Ok(CompletionReceipt {
            id: receipt_id,
            work_id: work_id.into(),
            contract_hash: evidence.contract_hash,
            policy: policy.into(),
        })
    }

    /// Register a PR delivery binding after authorized human GitHub verification.
    /// Does not claim webhook auto-sync; requires fact_source + observed_at.
    pub async fn register_pr_delivery(
        &self,
        tenant_id: &str,
        project_id: &str,
        actor_id: &str,
        work_id: &str,
        contract_hash: &str,
        repository: &str,
        pr_number: i32,
        pr_url: &str,
        head_sha: &str,
        merge_sha: Option<&str>,
        test_evidence_id: Option<&str>,
        fact_source: &str,
        observed_at: &str,
        author_actor_id: Option<&str>,
        owner_person_id: Option<&str>,
        executor_actor_id: Option<&str>,
        gh_submitted: bool,
        gh_approved: bool,
        gh_merged: bool,
    ) -> PgResult<PrDelivery> {
        if pr_number <= 0
            || repository.trim().is_empty()
            || repository.len() > 256
            || !valid_pr_url(pr_url)
            || !is_git_sha(head_sha)
            || merge_sha.is_some_and(|s| !is_git_sha(s))
            || !matches!(
                fact_source,
                "authorized_human_github_verification" | "operator_recorded_observation"
            )
            || observed_at.trim().is_empty()
        {
            return Err(PgError::Protocol("invalid pr delivery registration".into()));
        }
        // URL alone is never sufficient proof — fact_source must be an authorized observation.
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_scope(&tx, tenant_id, project_id).await?;
        lock_project(&tx, tenant_id, project_id).await?;
        let live = current_contract(&tx, tenant_id, project_id, "main", work_id).await?;
        let live_hash = current_contract_hash(&live);
        if live_hash != contract_hash {
            return Err(PgError::PreconditionsChanged);
        }
        let mut test_digest: Option<String> = None;
        if let Some(eid) = test_evidence_id {
            let ev = load_evidence(&tx, tenant_id, project_id, eid).await?;
            if ev.work_id != work_id || ev.contract_hash != contract_hash {
                return Err(PgError::EvidenceInvalid);
            }
            test_digest = Some(ev.digest);
        }
        // Invalidate prior active deliveries for this work when head/contract diverge.
        tx.execute(
            "UPDATE awr_team.pr_deliveries
             SET state='invalidated', invalidation_reason='superseded_by_new_registration'
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='active'",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?;
        let id = new_id();
        let observed_ts = validate_observed_at(observed_at)?;
        tx.execute(
            "INSERT INTO awr_team.pr_deliveries(
                tenant_id, project_id, id, work_id, contract_hash, repository, pr_number, pr_url,
                head_sha, merge_sha, test_evidence_id, test_evidence_digest,
                gh_submitted, gh_approved, gh_merged, fact_source, observed_at,
                registered_by_actor_id, author_actor_id, owner_person_id, executor_actor_id, state)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,'active')",
            &[
                &tenant_id,
                &project_id,
                &id,
                &work_id,
                &contract_hash,
                &repository,
                &pr_number,
                &pr_url,
                &head_sha,
                &merge_sha,
                &test_evidence_id,
                &test_digest,
                &gh_submitted,
                &gh_approved,
                &gh_merged,
                &fact_source,
                &observed_ts,
                &actor_id,
                &author_actor_id,
                &owner_person_id,
                &executor_actor_id,
            ],
        )
        .await?;
        // Head change invalidates open review rounds for mismatched bundle/contract.
        invalidate_open_rounds_for_contract(&tx, tenant_id, project_id, work_id, contract_hash)
            .await?;
        crate::tx::emit_event(
            &tx,
            tenant_id,
            project_id,
            actor_id,
            work_id,
            "delivery.pr_registered",
            json!({
                "delivery_id": id,
                "repository": repository,
                "pr_number": pr_number,
                "head_sha": head_sha,
                "merge_sha": merge_sha,
                "fact_source": fact_source,
                "observed_at": observed_at,
                "webhook_auto_sync": false,
            }),
        )
        .await?;
        {
            let summary = json!({
                "delivery_id": id,
                "repository": repository,
                "pr_number": pr_number,
                "head_sha": head_sha,
                "fact_source": fact_source,
                "contract_hash": contract_hash,
            });
            let audit = crate::ops_audit::OpsAuditWrite {
                category: crate::ops_audit::OpsCategory::Delivery,
                action: "delivery.register_pr".into(),
                result: "committed",
                person_id: owner_person_id.map(|s| s.to_string()),
                actor_id: actor_id.to_string(),
                client_id: "delivery".into(),
                target_kind: "delivery".into(),
                target_id: Some(id.clone()),
                work_id: Some(work_id.to_string()),
                change_id: None,
                request_id: None,
                membership_version: None,
                authority_version: None,
                policy_version: Some(awr_team::PERMISSION_POLICY_VERSION as i32),
                source_version: Some(contract_hash.to_string()),
                digest: Some(crate::ops_audit::digest_of(&summary)),
                summary,
            };
            crate::ops_audit::record_in_tx(&tx, tenant_id, project_id, &audit).await?;
        }
        tx.commit().await?;
        Ok(PrDelivery {
            id,
            work_id: work_id.into(),
            contract_hash: contract_hash.into(),
            repository: repository.into(),
            pr_number,
            pr_url: pr_url.into(),
            head_sha: head_sha.into(),
            merge_sha: merge_sha.map(str::to_owned),
            test_evidence_id: test_evidence_id.map(str::to_owned),
            gh_submitted,
            gh_approved,
            gh_merged,
            fact_source: fact_source.into(),
            observed_at: observed_at.into(),
            state: "active".into(),
        })
    }

    /// Update GitHub observation flags on an active PR delivery (still not webhook sync).
    pub async fn observe_pr_delivery(
        &self,
        tenant_id: &str,
        project_id: &str,
        actor_id: &str,
        delivery_id: &str,
        expected_head_sha: &str,
        fact_source: &str,
        observed_at: &str,
        gh_approved: Option<bool>,
        gh_merged: Option<bool>,
        merge_sha: Option<&str>,
    ) -> PgResult<PrDelivery> {
        if !is_git_sha(expected_head_sha)
            || !matches!(
                fact_source,
                "authorized_human_github_verification" | "operator_recorded_observation"
            )
            || merge_sha.is_some_and(|s| !is_git_sha(s))
        {
            return Err(PgError::Protocol("invalid pr observation".into()));
        }
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_scope(&tx, tenant_id, project_id).await?;
        lock_project(&tx, tenant_id, project_id).await?;
        let row = tx
            .query_opt(
                "SELECT work_id, contract_hash, repository, pr_number, pr_url, head_sha, merge_sha,
                        test_evidence_id, gh_submitted, gh_approved, gh_merged, state
                 FROM awr_team.pr_deliveries
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3 FOR UPDATE",
                &[&tenant_id, &project_id, &delivery_id],
            )
            .await?
            .ok_or_else(|| PgError::Protocol("pr delivery not found".into()))?;
        let work_id: String = row.get(0);
        let contract_hash: String = row.get(1);
        let repository: String = row.get(2);
        let pr_number: i32 = row.get(3);
        let pr_url: String = row.get(4);
        let head_sha: String = row.get(5);
        let mut cur_merge: Option<String> = row.get(6);
        let test_evidence_id: Option<String> = row.get(7);
        let gh_submitted: bool = row.get(8);
        let mut cur_approved: bool = row.get(9);
        let mut cur_merged: bool = row.get(10);
        let state: String = row.get(11);
        if state != "active" {
            return Err(PgError::PreconditionsChanged);
        }
        if head_sha != expected_head_sha {
            tx.execute(
                "UPDATE awr_team.pr_deliveries
                 SET state='invalidated', invalidation_reason='head_sha_mismatch'
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant_id, &project_id, &delivery_id],
            )
            .await?;
            // Mismatched head invalidates open AWR review approvals for this work.
            invalidate_open_rounds_for_contract(
                &tx,
                tenant_id,
                project_id,
                &work_id,
                &contract_hash,
            )
            .await?;
            tx.commit().await?;
            return Err(PgError::PreconditionsChanged);
        }
        let live = current_contract(&tx, tenant_id, project_id, "main", &work_id).await?;
        if current_contract_hash(&live) != contract_hash {
            tx.execute(
                "UPDATE awr_team.pr_deliveries
                 SET state='invalidated', invalidation_reason='contract_hash_mismatch'
                 WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant_id, &project_id, &delivery_id],
            )
            .await?;
            invalidate_open_rounds_for_contract(
                &tx,
                tenant_id,
                project_id,
                &work_id,
                &contract_hash,
            )
            .await?;
            tx.commit().await?;
            return Err(PgError::PreconditionsChanged);
        }
        if let Some(v) = gh_approved {
            cur_approved = v;
        }
        if let Some(v) = gh_merged {
            cur_merged = v;
        }
        if let Some(m) = merge_sha {
            cur_merge = Some(m.to_owned());
        }
        let observed_ts = validate_observed_at(observed_at)?;
        tx.execute(
            "UPDATE awr_team.pr_deliveries
             SET gh_approved=$4, gh_merged=$5, merge_sha=$6, fact_source=$7, observed_at=$8
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[
                &tenant_id,
                &project_id,
                &delivery_id,
                &cur_approved,
                &cur_merged,
                &cur_merge,
                &fact_source,
                &observed_ts,
            ],
        )
        .await?;
        crate::tx::emit_event(
            &tx,
            tenant_id,
            project_id,
            actor_id,
            &work_id,
            "delivery.pr_observed",
            json!({
                "delivery_id": delivery_id,
                "gh_approved": cur_approved,
                "gh_merged": cur_merged,
                "merge_sha": cur_merge,
                "fact_source": fact_source,
                "observed_at": observed_at,
                "awr_acceptance_complete": false,
                "webhook_auto_sync": false,
            }),
        )
        .await?;
        {
            let summary = json!({
                "delivery_id": delivery_id,
                "expected_head_sha": expected_head_sha,
                "gh_approved": cur_approved,
                "gh_merged": cur_merged,
                "fact_source": fact_source,
            });
            let audit = crate::ops_audit::OpsAuditWrite {
                category: crate::ops_audit::OpsCategory::Delivery,
                action: "delivery.observe_pr".into(),
                result: "committed",
                person_id: None,
                actor_id: actor_id.to_string(),
                client_id: "delivery".into(),
                target_kind: "delivery".into(),
                target_id: Some(delivery_id.to_string()),
                work_id: Some(work_id.clone()),
                change_id: None,
                request_id: None,
                membership_version: None,
                authority_version: None,
                policy_version: Some(awr_team::PERMISSION_POLICY_VERSION as i32),
                source_version: Some(contract_hash.clone()),
                digest: Some(crate::ops_audit::digest_of(&summary)),
                summary,
            };
            crate::ops_audit::record_in_tx(&tx, tenant_id, project_id, &audit).await?;
        }
        tx.commit().await?;
        Ok(PrDelivery {
            id: delivery_id.into(),
            work_id,
            contract_hash,
            repository,
            pr_number,
            pr_url,
            head_sha,
            merge_sha: cur_merge,
            test_evidence_id,
            gh_submitted,
            gh_approved: cur_approved,
            gh_merged: cur_merged,
            fact_source: fact_source.into(),
            observed_at: observed_at.into(),
            state: "active".into(),
        })
    }

    /// Combined status: GitHub PR facts vs AWR acceptance (never conflated).
    pub async fn delivery_status(
        &self,
        tenant_id: &str,
        project_id: &str,
        work_id: &str,
    ) -> PgResult<Value> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_scope(&tx, tenant_id, project_id).await?;
        let pr = tx
            .query_opt(
                "SELECT id, repository, pr_number, pr_url, head_sha, merge_sha,
                        gh_submitted, gh_approved, gh_merged, fact_source, observed_at,
                        contract_hash, state, test_evidence_id
                 FROM awr_team.pr_deliveries
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='active'
                 ORDER BY created_at DESC LIMIT 1",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?;
        let runtime: Option<(String, Option<String>)> = tx
            .query_opt(
                "SELECT state, selected_completion_id FROM awr_team.work_runtime
                 WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?
            .map(|r| (r.get(0), r.get(1)));
        let awr_complete = runtime
            .as_ref()
            .is_some_and(|(s, cid)| s == "completed" && cid.is_some());
        let pr = pr.as_ref().map(legacy_pr_snapshot);
        let status = json!({
            "work_id": work_id,
            "pr": pr,
            "neutral_observation": pr.as_ref().map(LegacyPrSnapshot::incomplete_observation),
            "github": {
                "submitted": pr.as_ref().is_some_and(|r| r.submitted),
                "approved": pr.as_ref().is_some_and(|r| r.approved),
                "merged": pr.as_ref().is_some_and(|r| r.merged),
            },
            "awr_acceptance": {
                "complete": awr_complete,
                "runtime_state": runtime.as_ref().map(|(s,_)| s.clone()),
                "selected_completion_id": runtime.as_ref().and_then(|(_,c)| c.clone()),
            },
            "cannot_skip_acceptance_via": [
                "pr_url_alone",
                "green_ci",
                "admin_role",
                "already_merged"
            ],
            "webhook_auto_sync": false,
        });
        tx.commit().await?;
        Ok(status)
    }

    pub async fn source_declared_is_not_complete(
        &self,
        tenant_id: &str,
        project_id: &str,
        work_id: &str,
        scope_id: &str,
    ) -> PgResult<bool> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await?;
        bind_scope(&tx, tenant_id, project_id).await?;
        let completed: i64 = tx
            .query_one(
                "SELECT count(*) FROM awr_team.completion_receipts
                 WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3",
                &[&tenant_id, &project_id, &work_id],
            )
            .await?
            .get(0);
        let runtime: Option<String> = tx
            .query_opt(
                "SELECT state FROM awr_team.work_runtime
                 WHERE tenant_id=$1 AND project_id=$2 AND scope_id=$3 AND work_id=$4",
                &[&tenant_id, &project_id, &scope_id, &work_id],
            )
            .await?
            .map(|row| row.get(0));
        tx.commit().await?;
        Ok(completed == 0 && runtime.as_deref() != Some("completed"))
    }
}

struct LoadedEvidence {
    work_id: String,
    contract_hash: String,
    digest: String,
    trust_basis: String,
    payload: Value,
    artifact_id: Option<String>,
    output_digest: Option<String>,
    execution_result_digest: Option<String>,
    input_digest: Option<String>,
    execution_id: Option<String>,
    created_by: String,
}

fn assigned_trust(actor_kind: &str, claimed: Option<&str>) -> String {
    match actor_kind {
        "system" => "trusted_executor".into(),
        "human" => "human_review".into(),
        _ => {
            let _ = claimed;
            "caller_asserted".into()
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Canonical evidence digest: bound to work/contract/input/artifact AND
/// computed over canonical JSON, so a jsonb round-trip cannot drift it
/// (CR #42 P2-3).
pub(crate) fn evidence_digest(
    work_id: &str,
    contract_hash: &str,
    input_digest: Option<&str>,
    output_digest: Option<&str>,
    execution_result_digest: Option<&str>,
    payload: &Value,
) -> PgResult<String> {
    let canonical = awr_team::canonical_json(&json!({
        "work_id": work_id,
        "contract_hash": contract_hash,
        "input_digest": input_digest,
        "output_digest": output_digest,
        "execution_result_digest": execution_result_digest,
        "payload": payload,
    }))
    .map_err(|e| PgError::Protocol(e.to_string()))?;
    Ok(sha256_hex(&canonical))
}

fn evidence_bytes_changed(evidence: &LoadedEvidence) -> PgResult<bool> {
    let expected = evidence_digest(
        &evidence.work_id,
        &evidence.contract_hash,
        evidence.input_digest.as_deref(),
        evidence.output_digest.as_deref(),
        evidence.execution_result_digest.as_deref(),
        &evidence.payload,
    )?;
    Ok(expected != evidence.digest)
}

fn current_contract_hash(contract: &Value) -> String {
    contract
        .get("contract_hash")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

async fn lock_project(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
) -> PgResult<()> {
    crate::tx::lock_active_project(tx, tenant_id, project_id).await
}

// Both completion paths hold the project lock and resolve replay before this gate.
pub(crate) async fn require_completion_wait_resolved(
    tx: &tokio_postgres::Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
    policy: &str,
) -> PgResult<()> {
    let waiting: bool = tx
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM awr_team.wait_items
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND state='open')",
            &[&tenant, &project, &work],
        )
        .await?
        .get(0);
    if !waiting {
        return Ok(());
    }
    // Keep the existing caller-managed completion error for clients handling recovery.
    if matches!(policy, AGENT_REVIEW_POLICY | simulated_member::POLICY) {
        return Err(PgError::RecoveryBlocked);
    }
    Err(PgError::WaitOpen)
}

// The legacy store cannot bind a review to the active governance definition or record findings.
// A replay of a prior completion still returns its stored receipt before reaching this check.
async fn require_legacy_scope(
    tx: &tokio_postgres::Transaction<'_>,
    tenant: &str,
    project: &str,
    work: &str,
) -> PgResult<()> {
    let snapshot: Option<String> = tx
        .query_one(
            "SELECT active_snapshot_id FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
            &[&tenant, &project],
        )
        .await?
        .get(0);
    if crate::workstream_command::reopen::last_reopen(tx, tenant, project, work)
        .await?
        .is_some()
    {
        return Err(PgError::EvidenceInvalid);
    }
    if let Some(snapshot) = snapshot
        && crate::governance::current_binding(tx, tenant, project, &snapshot, work)
            .await?
            .is_some()
    {
        return Err(PgError::Unsupported(
            "Governed review and completion require authenticated workstream commands".into(),
        ));
    }
    Ok(())
}

async fn load_evidence(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    evidence_id: &str,
) -> PgResult<LoadedEvidence> {
    let row = tx
        .query_opt(
            "SELECT work_id, contract_hash, digest, trust_basis, payload_json, artifact_id, output_digest,
                    execution_result_digest, input_digest, execution_id, created_by, status,
                    revoked_at IS NOT NULL
             FROM awr_team.evidence
             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant_id, &project_id, &evidence_id],
        )
        .await?
        .ok_or(PgError::EvidenceInvalid)?;
    let status: String = row.get(11);
    let is_revoked: bool = row.get(12);
    if status != "active" || is_revoked {
        return Err(PgError::EvidenceInvalid);
    }
    Ok(LoadedEvidence {
        work_id: row.get(0),
        contract_hash: row.get(1),
        digest: row.get(2),
        trust_basis: row.get(3),
        payload: row.get(4),
        artifact_id: row.get(5),
        output_digest: row.get(6),
        execution_result_digest: row.get(7),
        input_digest: row.get(8),
        execution_id: row.get(9),
        created_by: row.get(10),
    })
}

async fn current_contract(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    scope_id: &str,
    work_id: &str,
) -> PgResult<Value> {
    let row = tx
        .query_opt(
            "SELECT c.contract_hash, c.contract_json
             FROM awr_team.projects p
             JOIN awr_team.work_contracts c
               ON c.tenant_id=p.tenant_id AND c.project_id=p.id
              AND c.snapshot_id=p.active_snapshot_id
             WHERE p.tenant_id=$1 AND p.id=$2 AND c.scope_id=$3 AND c.work_id=$4",
            &[&tenant_id, &project_id, &scope_id, &work_id],
        )
        .await?
        .ok_or(PgError::EvidenceInvalid)?;
    let hash: String = row.get(0);
    let mut json: Value = row.get(1);
    if json.get("work_id").is_some() {
        let parsed: awr_team::WorkContract =
            serde_json::from_value(json.clone()).map_err(|_| PgError::SourceDivergence)?;
        let recomputed = parsed.hash().map_err(|_| PgError::SourceDivergence)?;
        if parsed.work_id.as_str() != work_id || recomputed != hash {
            return Err(PgError::SourceDivergence);
        }
    }
    json.as_object_mut()
        .map(|map| map.insert("contract_hash".into(), Value::String(hash)));
    Ok(json)
}

/// Required-dependency coverage: every required predecessor of the current
/// contract must have a completion receipt for ITS current contract; the
/// actual (upstream_work, receipt) pairs are returned for the completion
/// mapping. An empty required set passes; "no invalid binding rows" is NOT
/// proof of coverage (CR #42 P2-6). Agent and simulated-member review require
/// an explicit versioned assurance basis on each required predecessor.
pub(crate) async fn required_dependencies_covered(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    scope_id: &str,
    contract: &Value,
) -> PgResult<(bool, Vec<(String, String)>)> {
    let invalid: i64 = tx
        .query_one(
            "SELECT count(*) FROM awr_team.dependency_bindings
             WHERE tenant_id=$1 AND project_id=$2 AND downstream_work_id=$3 AND valid=FALSE",
            &[&tenant_id, &project_id, &work_id],
        )
        .await?
        .get(0);
    if invalid > 0 {
        return Ok((false, vec![]));
    }
    let (required, modes) = dependency_policy(contract)?;
    let mut links = Vec::new();
    for upstream in &required {
        if let Some(awr_team::DependencyAcceptanceMode::CrossWorkstream(policy)) =
            modes.get(upstream)
        {
            if scope_id != "main" {
                return Ok((false, vec![]));
            }
            let snapshot: String = tx
                .query_one(
                    "SELECT active_snapshot_id FROM awr_team.projects WHERE tenant_id=$1 AND id=$2",
                    &[&tenant_id, &project_id],
                )
                .await?
                .get(0);
            match crate::cross_workstream_adoption::adopted_receipt(
                tx, tenant_id, project_id, &snapshot, work_id, upstream, *policy,
            )
            .await?
            {
                Some(receipt) => links.push((upstream.clone(), receipt)),
                None => return Ok((false, vec![])),
            }
            continue;
        }
        match current_dependency_receipt(
            tx,
            tenant_id,
            project_id,
            upstream,
            scope_id,
            modes.get(upstream).copied(),
        )
        .await?
        {
            Some(row) => links.push((upstream.clone(), row.get(0))),
            None => return Ok((false, vec![])),
        }
    }
    Ok((true, links))
}

/// The same current-receipt and assurance gate serves admission and observation.
pub(crate) async fn current_dependency_receipt(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    upstream: &str,
    scope_id: &str,
    mode: Option<awr_team::DependencyAcceptanceMode>,
) -> PgResult<Option<tokio_postgres::Row>> {
    let receipt = tx
        .query_opt(
            "SELECT r.id,r.independence_kind,r.policy,r.approved_by_json,
                    r.contract_hash,r.evidence_id,p.active_snapshot_id,r.execution_id,
                    e.execution_id,r.evidence_bundle_hash,e.digest,r.result_digest
                 FROM awr_team.completion_receipts r
                 JOIN awr_team.work_runtime w
                   ON w.tenant_id=r.tenant_id AND w.project_id=r.project_id
                  AND w.scope_id=r.scope_id AND w.work_id=r.work_id
                  AND w.selected_completion_id=r.id AND w.state='completed'
                 JOIN awr_team.work_contracts c
                   ON c.tenant_id=r.tenant_id AND c.project_id=r.project_id
                  AND c.work_id=r.work_id AND c.scope_id=r.scope_id
                  AND c.contract_hash=r.contract_hash
                 JOIN awr_team.projects p
                   ON p.tenant_id=c.tenant_id AND p.id=c.project_id
                  AND p.active_snapshot_id=c.snapshot_id
                 LEFT JOIN awr_team.evidence e
                   ON e.tenant_id=r.tenant_id AND e.project_id=r.project_id
                  AND e.id=r.evidence_id AND e.work_id=r.work_id
                  AND e.contract_hash=r.contract_hash
                 WHERE r.tenant_id=$1 AND r.project_id=$2 AND r.work_id=$3
                   AND r.scope_id=$4",
            &[&tenant_id, &project_id, &upstream, &scope_id],
        )
        .await?;
    match receipt {
        Some(row) => {
            let kind: Option<String> = row.get(1);
            let basis: Value = row.get(3);
            let accepted = dependency_receipt_accepted(
                mode,
                kind.as_deref(),
                &row.get::<_, String>(2),
                &basis,
            );
            if !accepted {
                return Ok(None);
            }
            if mode == Some(awr_team::DependencyAcceptanceMode::SimulatedMemberIndependent)
                && !simulated_dependency_verified(tx, tenant_id, project_id, upstream, &row, &basis)
                    .await?
            {
                return Ok(None);
            }
            Ok(Some(row))
        }
        None => Ok(None),
    }
}

pub(crate) async fn simulated_dependency_verified(
    tx: &tokio_postgres::Transaction<'_>,
    tenant: &str,
    project: &str,
    upstream: &str,
    receipt: &tokio_postgres::Row,
    basis: &Value,
) -> PgResult<bool> {
    let (Some(round), Some(decision), Some(evidence)) = (
        basis["review_round_id"].as_str(),
        basis["review_decision_id"].as_str(),
        receipt.get::<_, Option<String>>(5),
    ) else {
        return Ok(false);
    };
    let execution: Option<String> = receipt.get(7);
    let original_execution: Option<String> = receipt.get(8);
    let original_digest: Option<String> = receipt.get(10);
    let evidence_digest: String = receipt.get(9);
    if execution.is_none()
        || execution != original_execution
        || original_digest.as_deref() != Some(evidence_digest.as_str())
        || receipt.get::<_, String>(11) != evidence_digest
    {
        return Ok(false);
    }
    let contract_hash: String = receipt.get(4);
    let snapshot: String = receipt.get(6);
    let actual = simulated_member::verify_completion(
        tx,
        tenant,
        project,
        simulated_member::CompletionBind {
            work: upstream,
            contract_hash: &contract_hash,
            evidence: &evidence,
            round,
            decision,
            snapshot: &snapshot,
        },
    )
    .await;
    match actual {
        Ok(actual) => Ok(basis["member_review_basis"] == actual),
        Err(
            PgError::ReviewRequired
            | PgError::EvidenceInvalid
            | PgError::AuthorCannotReview
            | PgError::Forbidden,
        ) => Ok(false),
        // A failed database read is not an ordinary waiting dependency.
        Err(error) => Err(error),
    }
}

fn dependency_policy(
    contract: &Value,
) -> PgResult<(
    Vec<String>,
    std::collections::BTreeMap<String, awr_team::DependencyAcceptanceMode>,
)> {
    let object = contract.as_object().ok_or(PgError::SourceDivergence)?;
    if !object.contains_key("codec") {
        // Pre-workstream contracts are unversioned documents, not incomplete
        // V1 wire contracts. Keep their dependency gate without introducing an
        // implicit route to the V2 Agent-review assurance policy.
        if object.contains_key("dependency_acceptance") {
            return Err(PgError::SourceDivergence);
        }
        let required: Vec<String> = match object.get("required_dependencies") {
            None => Vec::new(),
            Some(value) => {
                serde_json::from_value(value.clone()).map_err(|_| PgError::SourceDivergence)?
            }
        };
        for work in &required {
            awr_team::WorkId::new(work).map_err(|_| PgError::SourceDivergence)?;
        }
        return Ok((required, Default::default()));
    }
    // The legacy loader adds a hash to its otherwise exact contract document.
    let mut definition = object.clone();
    definition.remove("contract_hash");
    let consumer: awr_team::WorkContract =
        serde_json::from_value(Value::Object(definition)).map_err(|_| PgError::SourceDivergence)?;
    Ok((
        consumer.required_dependencies,
        consumer.dependency_acceptance,
    ))
}

pub(crate) fn dependency_receipt_accepted(
    mode: Option<awr_team::DependencyAcceptanceMode>,
    kind: Option<&str>,
    policy: &str,
    basis: &Value,
) -> bool {
    match mode {
        None => {
            !matches!(kind, Some("agent_review" | "simulated_member_independent"))
                && policy != simulated_member::POLICY
                && basis["approval_basis"] != simulated_member::APPROVAL_BASIS
        }
        Some(awr_team::DependencyAcceptanceMode::AgentReviewedCallerAssertedReconciled) => {
            kind == Some("agent_review")
                && policy == AGENT_REVIEW_POLICY
                && basis["approval_basis"] == "agent_review"
                && basis["execution_basis"] == "caller_asserted_reconciled"
                && basis["human_approval"] == false
                && basis["team_independent_acceptance"] == false
        }
        Some(awr_team::DependencyAcceptanceMode::SimulatedMemberIndependent) => {
            kind == Some(simulated_member::INDEPENDENCE)
                && policy == simulated_member::POLICY
                && basis["approval_basis"] == simulated_member::APPROVAL_BASIS
                && matches!(
                    basis["execution_basis"].as_str(),
                    Some("caller_asserted_reconciled" | "caller_asserted_workspace_settled")
                )
                && basis["human_approval"] == false
                && basis["team_independent_acceptance"] == false
        }
        // A declared cross-stream edge needs an authenticated, version-bound
        // export adoption. This same-stream receipt shortcut cannot grant it.
        Some(awr_team::DependencyAcceptanceMode::CrossWorkstream(_)) => false,
    }
}

#[cfg(test)]
mod dependency_policy_tests {
    use super::*;
    #[test]
    fn cross_stream_declaration_cannot_use_the_same_stream_receipt_shortcut() {
        for review_assurance in [
            awr_team::CrossWorkstreamReviewAssurance::TeamIndependent,
            awr_team::CrossWorkstreamReviewAssurance::SimulatedMemberIndependent,
        ] {
            for version_policy in [
                awr_core::DeliveryVersionPolicy::FixedDelivery,
                awr_core::DeliveryVersionPolicy::CurrentContract,
            ] {
                let mode = Some(awr_team::DependencyAcceptanceMode::CrossWorkstream(
                    awr_team::CrossWorkstreamDependencyPolicy {
                        review_assurance,
                        version_policy,
                    },
                ));
                for kind in [
                    None,
                    Some("team_independent"),
                    Some("agent_review"),
                    Some(simulated_member::INDEPENDENCE),
                ] {
                    for policy in [
                        "independent_review",
                        AGENT_REVIEW_POLICY,
                        simulated_member::POLICY,
                    ] {
                        for basis in [
                            json!({}),
                            json!({
                                "approval_basis":simulated_member::APPROVAL_BASIS,
                                "execution_basis":"caller_asserted_workspace_settled",
                                "human_approval":false,"team_independent_acceptance":false
                            }),
                        ] {
                            assert!(!dependency_receipt_accepted(mode, kind, policy, &basis));
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn reconciled_only_dependency_mode_refuses_workspace_settlement_basis() {
        let basis = json!({"approval_basis":"agent_review","execution_basis":"caller_asserted_workspace_settled",
            "human_approval":false,"team_independent_acceptance":false});
        for mode in [
            None,
            Some(awr_team::DependencyAcceptanceMode::AgentReviewedCallerAssertedReconciled),
        ] {
            assert!(!dependency_receipt_accepted(
                mode,
                Some("agent_review"),
                AGENT_REVIEW_POLICY,
                &basis
            ));
        }
    }
    #[test]
    fn unversioned_contracts_preserve_dependencies_without_v2_opt_in() {
        let (required, modes) = dependency_policy(&json!({
            "completion_policy":"independent_review", "acceptance":["verified"],
            "required_dependencies":["upstream"], "contract_hash":"legacy-hash"
        }))
        .unwrap();
        assert_eq!(required, ["upstream"]);
        assert!(modes.is_empty());
        assert!(
            dependency_policy(&json!({"completion_policy":"ordinary_confirm"}))
                .unwrap()
                .0
                .is_empty()
        );
        for required in [Value::Null, json!("upstream"), json!([1]), json!([""])] {
            assert!(dependency_policy(&json!({"required_dependencies":required})).is_err());
        }
        for mode in [
            Value::Null,
            json!({}),
            json!({"upstream":"agent_reviewed_caller_asserted_reconciled"}),
        ] {
            assert!(
                dependency_policy(
                    &json!({"required_dependencies":["upstream"],"dependency_acceptance":mode})
                )
                .is_err()
            );
        }
        assert!(dependency_policy(&json!({"codec":"unknown"})).is_err());
        assert!(dependency_policy(&json!({"codec":null})).is_err());
        assert!(dependency_policy(&json!({"codec":awr_team::WorkContract::CODEC})).is_err());
    }

    #[test]
    fn versioned_dependency_policy_keeps_closed_v1_and_explicit_v2() {
        let mut contract = json!({"codec":awr_team::WorkContract::CODEC,
            "work_id":"consumer","external_key":"consumer","goals":["ship"],
            "hard_rules":[],"scope_paths":["src"],"acceptance":["verified"],
            "required_dependencies":["upstream"],"completion_policy":"independent_review",
            "verification_requirements":[],"contract_hash":"stored-hash"});
        assert!(dependency_policy(&contract).unwrap().1.is_empty());
        contract["dependency_acceptance"] =
            json!({"upstream":"agent_reviewed_caller_asserted_reconciled"});
        assert!(dependency_policy(&contract).is_err());
        contract["codec"] = json!(awr_team::WorkContract::CODEC_V2);
        let (required, modes) = dependency_policy(&contract).unwrap();
        assert_eq!(required, ["upstream"]);
        assert_eq!(
            modes["upstream"],
            awr_team::DependencyAcceptanceMode::AgentReviewedCallerAssertedReconciled
        );
        contract["unrecognized_field"] = json!(true);
        assert!(dependency_policy(&contract).is_err());
    }

    #[test]
    fn simulated_dependency_metadata_requires_opt_in_without_human_uplift() {
        let mode = Some(awr_team::DependencyAcceptanceMode::SimulatedMemberIndependent);
        for execution in [
            "caller_asserted_reconciled",
            "caller_asserted_workspace_settled",
        ] {
            let basis = json!({"approval_basis":simulated_member::APPROVAL_BASIS,
                "execution_basis":execution,"human_approval":false,"team_independent_acceptance":false});
            assert!(dependency_receipt_accepted(
                mode,
                Some(simulated_member::INDEPENDENCE),
                simulated_member::POLICY,
                &basis
            ));
            assert!(!dependency_receipt_accepted(
                None,
                Some(simulated_member::INDEPENDENCE),
                simulated_member::POLICY,
                &basis
            ));
            assert!(!dependency_receipt_accepted(
                Some(awr_team::DependencyAcceptanceMode::AgentReviewedCallerAssertedReconciled),
                Some(simulated_member::INDEPENDENCE),
                simulated_member::POLICY,
                &basis
            ));
            for field in ["human_approval", "team_independent_acceptance"] {
                for value in [json!(true), Value::Null] {
                    let mut changed = basis.clone();
                    changed[field] = value;
                    assert!(!dependency_receipt_accepted(
                        mode,
                        Some(simulated_member::INDEPENDENCE),
                        simulated_member::POLICY,
                        &changed
                    ));
                }
            }
            let mut changed = basis.clone();
            changed["execution_basis"] = json!("server_attested");
            assert!(!dependency_receipt_accepted(
                mode,
                Some(simulated_member::INDEPENDENCE),
                simulated_member::POLICY,
                &changed
            ));
            for kind in [None, Some("agent_review"), Some("team_independent")] {
                assert!(!dependency_receipt_accepted(
                    None,
                    kind,
                    simulated_member::POLICY,
                    &basis
                ));
                assert!(!dependency_receipt_accepted(
                    None,
                    kind,
                    "ordinary_confirm",
                    &basis
                ));
                assert!(!dependency_receipt_accepted(
                    mode,
                    kind,
                    simulated_member::POLICY,
                    &basis
                ));
            }
            assert!(!dependency_receipt_accepted(
                mode,
                Some(simulated_member::INDEPENDENCE),
                AGENT_REVIEW_POLICY,
                &basis
            ));
        }
    }

    #[test]
    fn mapped_receipt_requires_the_entire_basis_tuple_and_unmapped_keeps_legacy_rule() {
        let mode = Some(awr_team::DependencyAcceptanceMode::AgentReviewedCallerAssertedReconciled);
        let basis = json!({"approval_basis":"agent_review","execution_basis":"caller_asserted_reconciled",
            "human_approval":false,"team_independent_acceptance":false});
        assert!(dependency_receipt_accepted(
            mode,
            Some("agent_review"),
            AGENT_REVIEW_POLICY,
            &basis
        ));
        assert!(!dependency_receipt_accepted(
            None,
            Some("agent_review"),
            AGENT_REVIEW_POLICY,
            &basis
        ));
        for kind in [None, Some("ordinary"), Some("team_independent")] {
            assert!(dependency_receipt_accepted(
                None,
                kind,
                "review",
                &json!({})
            ));
            assert!(!dependency_receipt_accepted(
                mode,
                kind,
                AGENT_REVIEW_POLICY,
                &basis
            ));
        }
        assert!(!dependency_receipt_accepted(
            mode,
            Some("agent_review"),
            "independent_review",
            &basis
        ));
        for key in [
            "approval_basis",
            "execution_basis",
            "human_approval",
            "team_independent_acceptance",
        ] {
            for value in [
                Value::Null,
                json!(true),
                json!("false"),
                json!("trusted_execution"),
            ] {
                let mut changed = basis.clone();
                changed[key] = value;
                assert!(
                    !dependency_receipt_accepted(
                        mode,
                        Some("agent_review"),
                        AGENT_REVIEW_POLICY,
                        &changed
                    ),
                    "{key}"
                );
            }
        }
    }
}

async fn load_operation(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    actor_id: &str,
    client_id: &str,
    request_id: &str,
) -> PgResult<Option<(String, Value)>> {
    let row = tx
        .query_opt(
            "SELECT request_hash, result_json FROM awr_team.operations
             WHERE tenant_id=$1 AND project_id=$2 AND actor_id=$3 AND client_id=$4 AND request_id=$5",
            &[&tenant_id, &project_id, &actor_id, &client_id, &request_id],
        )
        .await?;
    Ok(row.map(|row| (row.get(0), row.get(1))))
}

async fn store_operation(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    actor_id: &str,
    client_id: &str,
    request_id: &str,
    op: &str,
    request_hash: &str,
    committed_revision: i64,
    result: &Value,
) -> PgResult<()> {
    tx.execute(
        "INSERT INTO awr_team.operations(
            tenant_id, project_id, id, actor_id, client_id, request_id, op,
            request_hash, state, committed_project_revision, result_json)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'committed',$9,$10)",
        &[
            &tenant_id,
            &project_id,
            &new_id(),
            &actor_id,
            &client_id,
            &request_id,
            &op,
            &request_hash,
            &committed_revision,
            result,
        ],
    )
    .await?;
    Ok(())
}

async fn current_review(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    evidence: &LoadedEvidence,
    evidence_id: &str,
    policy: &str,
) -> PgResult<ReviewPolicy> {
    let bundle_hash = evidence.digest.as_str();
    let row = tx
        .query_opt(
            "SELECT id, author_actor_id, author_person_id, state, evidence_id,
                    execution_id, artifact_digest, execution_result_digest,
                    contract_hash, governance_binding
             FROM awr_team.review_rounds
             WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 AND bundle_hash=$4
             ORDER BY round_index DESC LIMIT 1",
            &[&tenant_id, &project_id, &work_id, &bundle_hash],
        )
        .await?;
    match row {
        None => Ok(ReviewPolicy {
            required: true,
            author_may_self_approve: false,
            approved: false,
            reviewer_is_author: false,
        }),
        Some(row) => {
            let round_id: String = row.get(0);
            let author: String = row.get(1);
            let author_person: Option<String> = row.get(2);
            let state: String = row.get(3);
            let round_evidence_id: Option<String> = row.get(4);
            let round_exec_id: Option<String> = row.get(5);
            let round_art_digest: Option<String> = row.get(6);
            let round_res_digest: Option<String> = row.get(7);
            let round_contract_hash: String = row.get(8);
            let round_governance_binding: Option<String> = row.get(9);
            let active_snapshot_id: String = tx
                .query_opt(
                    "SELECT COALESCE(active_snapshot_id, '') FROM awr_team.projects
                     WHERE tenant_id=$1 AND id=$2",
                    &[&tenant_id, &project_id],
                )
                .await?
                .map(|r| r.get(0))
                .unwrap_or_default();
            let governance_ok = if !active_snapshot_id.is_empty() {
                Box::pin(crate::governance::current_binding(
                    tx,
                    tenant_id,
                    project_id,
                    &active_snapshot_id,
                    work_id,
                ))
                .await
                .is_ok_and(|expected| expected == round_governance_binding)
            } else {
                round_governance_binding.is_none()
            };
            let round_contract_ok = round_contract_hash == evidence.contract_hash;
            let round_pins_ok = round_exec_id
                .as_deref()
                .is_none_or(|x| Some(x) == evidence.execution_id.as_deref())
                && round_art_digest
                    .as_deref()
                    .is_none_or(|x| Some(x) == evidence.output_digest.as_deref())
                && round_res_digest
                    .as_deref()
                    .is_none_or(|x| Some(x) == evidence.execution_result_digest.as_deref());
            // Revalidate the round's bound evidence inside the completion
            // transaction so an active duplicate with the same digest cannot
            // reuse an approval whose pinned or historical evidence was revoked.
            let round_evidence_valid = if let Some(pinned_eid) = round_evidence_id.as_deref() {
                pinned_eid == evidence_id
                    && tx
                        .query_opt(
                            "SELECT status, revoked_at IS NOT NULL FROM awr_team.evidence
                             WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                            &[&tenant_id, &project_id, &pinned_eid],
                        )
                        .await?
                        .is_some_and(|r| r.get::<_, String>(0) == "active" && !r.get::<_, bool>(1))
            } else {
                tx.query_one(
                    "SELECT EXISTS(SELECT 1 FROM awr_team.evidence
                       WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                         AND digest=$4 AND status='active' AND revoked_at IS NULL)
                     AND NOT EXISTS(SELECT 1 FROM awr_team.evidence
                       WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
                         AND digest=$4 AND (status<>'active' OR revoked_at IS NOT NULL))",
                    &[&tenant_id, &project_id, &work_id, &bundle_hash],
                )
                .await?
                .get(0)
            };
            // Pin the round first, then read ITS latest decision only: require
            // an actual approving decision bound to this work & bundle with a
            // policy-compatible independence class and approval basis.
            let decision_row = tx
                .query_opt(
                    "SELECT decision, reviewer_actor_id, reviewer_person_id, work_id,
                            bundle_hash, independence_kind, approval_basis
                     FROM awr_team.review_decisions d
                     WHERE d.tenant_id=$1 AND d.project_id=$2 AND d.review_round_id=$3
                     ORDER BY d.created_at DESC, d.id DESC LIMIT 1",
                    &[&tenant_id, &project_id, &round_id],
                )
                .await?;
            let (decision_ok, reviewer_is_author) = match decision_row {
                None => (false, false),
                Some(d) => {
                    let dec: String = d.get(0);
                    let reviewer: String = d.get(1);
                    let reviewer_person: Option<String> = d.get(2);
                    let dec_work: String = d.get(3);
                    let dec_bundle: String = d.get(4);
                    let independence: String = d.get(5);
                    let basis: String = d.get(6);
                    let matches_author = author_matches_or_ambiguous_readonly(
                        tx,
                        tenant_id,
                        project_id,
                        &author,
                        author_person.as_deref(),
                        &reviewer,
                        reviewer_person.as_deref(),
                    )
                    .await?;
                    let team_independent_invalid = independence == "team_independent"
                        && (matches_author || reviewer_person.is_none());
                    let ok = dec == "approve"
                        && dec_work == work_id
                        && dec_bundle == bundle_hash
                        && matches!(
                            independence.as_str(),
                            "team_independent" | "personal_self_review"
                        )
                        && basis == approval_basis(&independence)
                        && !(independence == "personal_self_review"
                            && !self_review_permitted(policy))
                        && !team_independent_invalid;
                    (ok, matches_author)
                }
            };
            Ok(ReviewPolicy {
                required: true,
                author_may_self_approve: self_review_permitted(policy),
                approved: state == "approved"
                    && round_contract_ok
                    && governance_ok
                    && round_pins_ok
                    && round_evidence_valid
                    && decision_ok,
                reviewer_is_author,
            })
        }
    }
}

/// The relationships already recorded for one actor. Conflicting active
/// bindings never select a person by row order. Display names are exposed only
/// for an unambiguous, currently active person.
pub(crate) struct ResolvedPerson {
    actor_id: String,
    kind: String,
    bindings: std::collections::BTreeSet<String>,
    active_names: std::collections::BTreeMap<String, String>,
}

impl ResolvedPerson {
    fn person_id(&self) -> Option<&str> {
        match self.bindings.len() {
            0 if self.kind == "human" => Some(&self.actor_id),
            1 => self.bindings.first().map(String::as_str),
            _ => None,
        }
    }

    pub(crate) fn active_person(&self) -> Option<(&str, &str)> {
        let person_id = self.person_id()?;
        let display_name = self.active_names.get(person_id)?;
        Some((person_id, display_name))
    }

    /// The recorded actor kind: `agent`, `human` or `system`. It is a property of
    /// the actor row itself, independent of whether a person resolved.
    pub(crate) fn kind(&self) -> &str {
        &self.kind
    }

    pub(crate) fn has_conflicting_bindings(&self) -> bool {
        self.bindings.len() > 1
    }
}

/// Read-only batch counterpart of `resolve_person_id`. It uses the same actor
/// kind, active-binding and human fallback rules without creating persons.
pub(crate) async fn resolve_person_ids(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    actor_ids: &[String],
) -> PgResult<std::collections::BTreeMap<String, ResolvedPerson>> {
    let mut resolved = std::collections::BTreeMap::new();
    if actor_ids.is_empty() {
        return Ok(resolved);
    }
    let rows = tx
        .query(
            "SELECT a.id,a.kind,b.person_id,p.display_name,p.status
             FROM awr_team.actors a
             LEFT JOIN awr_team.person_agent_bindings b
               ON b.tenant_id=$1 AND b.project_id=$2 AND b.agent_id=a.id AND b.status='active'
             LEFT JOIN awr_team.persons p
               ON p.tenant_id=$1 AND p.project_id=$2
              AND p.id=COALESCE(b.person_id,CASE WHEN a.kind='human' THEN a.id END)
             WHERE a.tenant_id=$1 AND a.id=ANY($3)
             ORDER BY a.id,b.id",
            &[&tenant_id, &project_id, &actor_ids],
        )
        .await?;
    for row in rows {
        let actor_id: String = row.get(0);
        let person_id: Option<String> = row.get(2);
        let display_name: Option<String> = row.get(3);
        let person_status: Option<String> = row.get(4);
        let entry = resolved
            .entry(actor_id.clone())
            .or_insert_with(|| ResolvedPerson {
                actor_id,
                kind: row.get(1),
                bindings: std::collections::BTreeSet::new(),
                active_names: std::collections::BTreeMap::new(),
            });
        if let Some(person_id) = person_id {
            entry.bindings.insert(person_id.clone());
            if person_status.as_deref() == Some("active") {
                if let Some(display_name) = display_name {
                    entry.active_names.insert(person_id, display_name);
                }
            }
        } else if entry.kind == "human" && person_status.as_deref() == Some("active") {
            if let Some(display_name) = display_name {
                entry
                    .active_names
                    .insert(entry.actor_id.clone(), display_name);
            }
        }
    }
    Ok(resolved)
}

/// Read-only author-vs-reviewer independence check.
/// Returns `true` when the reviewer matches the author actor/person OR when the
/// author has conflicting active person bindings (fail-closed; never falls back
/// to the raw actor ID when multiple active bindings exist).
pub(crate) async fn author_matches_or_ambiguous_readonly(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    author_actor: &str,
    author_person_pin: Option<&str>,
    reviewer_actor: &str,
    reviewer_person: Option<&str>,
) -> PgResult<bool> {
    if reviewer_actor == author_actor {
        return Ok(true);
    }
    if let Some(pinned) = author_person_pin
        && reviewer_person == Some(pinned)
    {
        return Ok(true);
    }
    let actor_ids = [author_actor.to_owned()];
    let resolved = resolve_person_ids(tx, tenant_id, project_id, &actor_ids).await?;
    let Some(entry) = resolved.get(author_actor) else {
        return Ok(reviewer_person == Some(author_actor));
    };
    if entry.bindings.len() > 1 {
        return Ok(true);
    }
    if let Some(bound_person) = entry.bindings.first() {
        return Ok(reviewer_person == Some(bound_person.as_str()));
    }
    Ok(reviewer_person == Some(author_actor))
}

/// Resolve the responsible person for an actor.
/// Humans map to a persons row with the same id (created if needed).
/// Agents require an active person_agent_bindings row — another agent of the
/// same person is still that person (WS-018 independence).
pub(crate) async fn resolve_person_id(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    actor_id: &str,
) -> PgResult<String> {
    let actor_ids = [actor_id.to_owned()];
    let resolved = resolve_person_ids(tx, tenant_id, project_id, &actor_ids).await?;
    let resolved = resolved.get(actor_id).ok_or(PgError::Forbidden)?;
    let person_id = resolved.person_id().ok_or(PgError::Forbidden)?.to_owned();
    if resolved.bindings.is_empty() && resolved.kind == "human" {
        tx.execute(
            "INSERT INTO awr_team.persons(tenant_id,project_id,id,display_name,status)
             SELECT $1,$2,a.id,COALESCE(NULLIF(trim(a.display_name), ''), a.id),'active'
             FROM awr_team.actors a
             WHERE a.tenant_id=$1 AND a.id=$3
             ON CONFLICT (tenant_id, project_id, id) DO NOTHING",
            &[&tenant_id, &project_id, &actor_id],
        )
        .await?;
    }
    Ok(person_id)
}

pub(crate) fn self_review_permitted(completion_policy: &str) -> bool {
    matches!(
        completion_policy,
        "trusted_execution_and_author_self_review"
    )
}

/// The locator must identify a web resource. Its existence and submission
/// status still depend on the authorized observation.
pub(crate) fn valid_pr_url(raw: &str) -> bool {
    if raw.len() > 512
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    // URL parsing alone repairs missing slashes and empty authorities.
    let Some((scheme, rest)) = raw.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !authority.is_empty()
        && !authority.contains('@')
        && url::Url::parse(raw)
            .is_ok_and(|url| url.has_host() && !url.path().trim_matches('/').is_empty())
}

fn is_git_sha(s: &str) -> bool {
    s.len() == 40
        && s.bytes().all(|b| b.is_ascii_hexdigit())
        && s.bytes().all(|b| !b.is_ascii_uppercase())
}

fn validate_observed_at(raw: &str) -> PgResult<&str> {
    // Accept RFC3339-like timestamps; PG casts to timestamptz. Reject empties/controls.
    let s = raw.trim();
    if s.is_empty() || s.len() > 64 || s.chars().any(char::is_control) {
        return Err(PgError::Protocol("observed_at must be RFC3339".into()));
    }
    // Minimal shape: YYYY-MM-DDThh:mm:ss...Z or with offset
    let bytes = s.as_bytes();
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return Err(PgError::Protocol("observed_at must be RFC3339".into()));
    }
    Ok(s)
}

async fn invalidate_open_rounds_for_contract(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    contract_hash: &str,
) -> PgResult<()> {
    // Keep rejected/approved history; only open rounds for mismatched contract are invalidated.
    tx.execute(
        "UPDATE awr_team.review_rounds SET state='invalidated'
         WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
           AND state='open' AND contract_hash<>$4",
        &[&tenant_id, &project_id, &work_id, &contract_hash],
    )
    .await?;
    Ok(())
}

async fn invalidate_open_rounds(
    tx: &tokio_postgres::Transaction<'_>,
    tenant_id: &str,
    project_id: &str,
    work_id: &str,
    new_bundle: &str,
) -> PgResult<()> {
    tx.execute(
        "UPDATE awr_team.review_rounds SET state='invalidated'
         WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3
           AND state IN ('open','approved') AND bundle_hash <> $4
           AND NOT EXISTS(SELECT 1 FROM awr_team.completion_receipts accepted
             WHERE accepted.tenant_id=$1 AND accepted.project_id=$2 AND accepted.work_id=$3
               AND accepted.approved_by_json->>'review_round_id'=awr_team.review_rounds.id)",
        &[&tenant_id, &project_id, &work_id, &new_bundle],
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod resolved_person_tests {
    use super::*;

    fn person(kind: &str, bindings: &[&str], names: &[(&str, &str)]) -> ResolvedPerson {
        ResolvedPerson {
            actor_id: "actor-1".into(),
            kind: kind.into(),
            bindings: bindings.iter().map(|id| (*id).to_owned()).collect(),
            active_names: names
                .iter()
                .map(|(id, name)| ((*id).to_owned(), (*name).to_owned()))
                .collect(),
        }
    }

    // `resolve_person_id` (review independence, admission, simulated members) refuses an agent that
    // has no active binding. An agent never becomes a person of its own id, even when a persons row
    // with that id exists and is active.
    #[test]
    fn an_agent_without_an_active_binding_is_nobody() {
        let agent = person("agent", &[], &[("actor-1", "Same Id Person")]);
        assert_eq!(agent.person_id(), None);
        assert_eq!(agent.active_person(), None);
    }

    #[test]
    fn a_human_without_bindings_is_its_own_person() {
        let human = person("human", &[], &[("actor-1", "Human Name")]);
        assert_eq!(human.person_id(), Some("actor-1"));
        assert_eq!(human.active_person(), Some(("actor-1", "Human Name")));
    }

    // The recorded binding comes first for either kind, as in the original single-actor lookup.
    #[test]
    fn exactly_one_active_binding_selects_that_person() {
        for kind in ["agent", "human"] {
            let bound = person(kind, &["person-9"], &[("person-9", "Owner")]);
            assert_eq!(bound.person_id(), Some("person-9"), "{kind}");
            assert_eq!(bound.active_person(), Some(("person-9", "Owner")), "{kind}");
        }
    }

    #[test]
    fn conflicting_active_bindings_never_select_a_person() {
        for kind in ["agent", "human"] {
            let conflicted = person(
                kind,
                &["person-1", "person-2"],
                &[("person-1", "First"), ("person-2", "Second")],
            );
            assert_eq!(conflicted.person_id(), None, "{kind}");
            assert_eq!(conflicted.active_person(), None, "{kind}");
        }
    }

    // A person that is not active has no name entry, so the identity is resolved but never named.
    #[test]
    fn a_resolved_person_without_an_active_name_is_not_named() {
        let departed = person("agent", &["person-9"], &[]);
        assert_eq!(departed.person_id(), Some("person-9"));
        assert_eq!(departed.active_person(), None);
    }
}
