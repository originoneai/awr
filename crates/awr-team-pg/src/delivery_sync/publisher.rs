//! Recoverable metadata publication, independent of contract activation.
use super::*;
use crate::source::{SoleSourceBinding, SoleSourceKind, SourceFile, SourceStore};
use crate::workstream_auth::ReaderAuthority;
use awr_source::{
    DeliveryCompletionReference, DeliverySourceNote, LockedSourceFile, PublishPrepOptions,
    SoleSourceLocation, SourceFileIdentity, fingerprint, prepare_delivery_source_note,
    prepare_publish_from_ledger_bytes,
};
use awr_team::{Action, WorkstreamBundle};
use serde_json::json;
use std::{collections::BTreeSet, path::Path};
use tokio_postgres::{Row, Transaction};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareDeliverySourcePublication {
    pub request_id: String,
    pub read_set: DeliveryReadSet,
    pub candidate_digest: String,
    pub expected_selection_version: String,
    pub expected_metadata_revision: String,
    pub expected_source_fingerprint: String,
    pub completion_receipt_id: Option<String>,
    pub lease_seconds: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryPublicationStep {
    pub request_id: String,
    pub read_set: DeliveryReadSet,
    pub publication_id: String,
    pub fence: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewDeliveryPublicationLease {
    pub step: DeliveryPublicationStep,
    pub lease_seconds: i32,
}

struct BoundSource {
    location: SoleSourceLocation,
    files: Vec<SourceFile>,
    initial_fingerprint: String,
}

fn source_ledger_error(error: awr_source::Error, relative: &str) -> PgError {
    if let Some((actual, limit)) = awr_source::ledger_size_limit_exceeded(&error) {
        return PgError::source_ledger_too_large(relative, actual, limit);
    }
    PgError::SourceDivergence
}

impl BoundSource {
    async fn load(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        snapshot: &str,
    ) -> PgResult<Self> {
        let row = tx
            .query_opt(
                "SELECT source_ref_json FROM awr_team.source_snapshots
            WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant, &project, &snapshot],
            )
            .await?
            .ok_or(PgError::SourceDivergence)?;
        let source: Value = row.get(0);
        let binding: SoleSourceBinding = serde_json::from_value(
            source
                .get("sole_source")
                .cloned()
                .ok_or(PgError::SourceDivergence)?,
        )
        .map_err(|_| PgError::SourceDivergence)?;
        if binding.kind != SoleSourceKind::ServerDirectory {
            return Err(PgError::Unsupported(
                "delivery metadata writer supports only the bound server-directory YAML source"
                    .into(),
            ));
        }
        let files: Vec<_> = crate::source::files_from_ref(&source)?
            .into_iter()
            .map(|(path, bytes)| SourceFile { path, bytes })
            .collect();
        if SourceStore::validate_generated_publish_package(&files)? != binding {
            return Err(PgError::SourceDivergence);
        }
        let relative = binding
            .ledger_relative_path
            .as_deref()
            .ok_or(PgError::SourceDivergence)?;
        let location = SoleSourceLocation::server_directory(&binding.locator, relative)
            .map_err(|_| PgError::SourceDivergence)?;
        if !relative.ends_with(".yaml") && !relative.ends_with(".yml") {
            return Err(PgError::Unsupported(
                "delivery metadata writer requires a YAML ledger".into(),
            ));
        }
        let initial = files
            .iter()
            .find(|f| f.path == relative)
            .ok_or(PgError::SourceDivergence)?;
        Ok(Self {
            location,
            initial_fingerprint: fingerprint(&initial.bytes),
            files,
        })
    }

    fn relative(&self) -> &str {
        self.location
            .ledger_relative_path
            .as_deref()
            .expect("validated source binding")
    }

    fn open(&self) -> awr_core::Result<LockedSourceFile> {
        LockedSourceFile::open(Path::new(&self.location.locator), self.relative())
    }

    /// Reparse actual bytes and read actual referenced specs through confined opens.
    /// The immutable active package remains the contract/graph authority.
    fn reindex(&self, project: &str, bytes: &[u8]) -> PgResult<Value> {
        awr_core::ensure_public_bytes(bytes).map_err(|_| PgError::SourceDivergence)?;
        let baseline: WorkstreamBundle = serde_json::from_slice(
            &self
                .files
                .iter()
                .find(|f| f.path == crate::source::WORKSTREAMS_FILE)
                .ok_or(PgError::SourceDivergence)?
                .bytes,
        )
        .map_err(|_| PgError::SourceDivergence)?;
        let package = prepare_publish_from_ledger_bytes(
            &self.location,
            Path::new(&self.location.locator),
            bytes,
            project,
            &PublishPrepOptions {
                baseline: Some(baseline.clone()),
                completion_policy: None,
                // A delivery note never changes governance; only contract digests are compared here.
                governance: None,
            },
        )
        .map_err(|_| PgError::SourceDivergence)?;
        let actual: Vec<_> = package
            .files
            .iter()
            .map(|f| SourceFile {
                path: f.path.clone(),
                bytes: f.bytes.clone(),
            })
            .collect();
        SourceStore::validate_generated_publish_package(&actual).map_err(|error| match error {
            error @ PgError::SourcePackageTooLarge { .. } => error,
            _ => PgError::SourceDivergence,
        })?;
        if package.bundle_digest != baseline.hash().map_err(|_| PgError::SourceDivergence)?
            || package.referenced_specs.iter().any(|spec| {
                self.files
                    .iter()
                    .find(|f| f.path == spec.path)
                    .is_none_or(|f| f.bytes != spec.content)
            })
        {
            return Err(PgError::SourceDivergence);
        }
        Ok(json!({"source_fingerprint":package.source_version_digest,
            "bundle_digest":package.bundle_digest,"graph_digest":package.graph_digest,
            "ledger_identity_digest":package.ledger_identity_digest,"parser_version":package.parser_version,
            "referenced_specs_digest":hash(&json!(package.referenced_specs))?,
            "referenced_spec_count":package.referenced_specs.len()}))
    }
}

fn lease(seconds: i32) -> PgResult<()> {
    if !(5..=300).contains(&seconds) {
        return Err(invalid());
    }
    Ok(())
}

fn source_fingerprint(value: &str) -> PgResult<()> {
    digest(value.strip_prefix("sha256:").ok_or_else(invalid)?)
}

async fn current_note(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    set: &DeliveryReadSet,
    publication: &str,
    metadata: i64,
    expected_digest: &str,
    expected_selection: i64,
    completion: Option<&str>,
) -> PgResult<DeliverySourceNote> {
    let (candidate, selected, snapshot, ownership, fence_current, selection_version) =
        snapshots::selection(tx, tenant, project, &set.work_id)
            .await
            .map_err(|err| match err {
                PgError::SourceDivergence => PgError::EvidenceInvalid,
                other => other,
            })?
            .ok_or(PgError::InactiveCandidate)?;
    auth::bind_candidate(tenant, project, set, &candidate.binding)?;
    if selected != expected_digest
        || (snapshot != auth.snapshot && completion.is_none())
        || ownership != version(&set.ownership_version)?
        || !fence_current
        || selection_version != expected_selection
    {
        return Err(PgError::PreconditionsChanged);
    }
    if completion.is_some() {
        completion::require_contracts(
            tx,
            tenant,
            project,
            &set.work_id,
            &snapshot,
            &auth.snapshot,
            &set.contract_hash,
        )
        .await?;
    }
    let rows = tx.query("SELECT f.id,i.id,f.envelope_json::text,f.slot,h.slot,h.connector_id,h.generation,
            i.connector_id,i.state,i.receipt_json::text,
            x.id,x.connector_id,x.generation,x.binding_digest,x.selection_version,x.source_snapshot_id,
            c.fact_source,i.event_id,i.input_digest
        FROM awr_team.delivery_fact_heads h
        JOIN awr_team.delivery_facts f ON f.tenant_id=h.tenant_id AND f.project_id=h.project_id AND f.id=h.fact_id
        JOIN awr_team.delivery_inbox i ON i.tenant_id=f.tenant_id AND i.project_id=f.project_id AND i.id=f.inbox_id
        JOIN awr_team.delivery_inspections x ON x.tenant_id=i.tenant_id AND x.project_id=i.project_id AND x.id=i.inspection_id
        JOIN awr_team.delivery_connectors c ON c.tenant_id=h.tenant_id AND c.project_id=h.project_id AND c.id=h.connector_id
        WHERE h.tenant_id=$1 AND h.project_id=$2 AND h.work_id=$3 AND f.slot=h.slot AND h.generation=x.generation
          AND i.connector_id=h.connector_id AND x.connector_id=i.connector_id AND i.state='applied'
          AND x.binding_digest=$4 AND x.source_snapshot_id=$5 AND x.ownership_version=$6
          AND x.selection_version=$7 AND x.coordinator_epoch=$8 AND c.enabled
          AND c.work_id=h.work_id AND c.workstream_id=$9
          AND c.version=x.connector_version AND c.coordinator_epoch=x.coordinator_epoch
        ORDER BY h.connector_id,h.slot LIMIT 33",
        &[&tenant,&project,&set.work_id,&selected,&set.source_snapshot_id,&ownership,&selection_version,&auth.epoch,&set.workstream_id.to_string()]).await?;
    if rows.len() > 32 {
        return Err(PgError::ResponseTooLarge);
    }
    let mut facts = Vec::new();
    let mut receipt_set = BTreeSet::new();
    for r in rows {
        let fact_id: String = r.get(0);
        let inbox_id: String = r.get(1);
        let env_text: String = r.get(2);
        let fact_slot: String = r.get(3);
        let head_slot: String = r.get(4);
        let head_conn: String = r.get(5);
        let head_gen: i64 = r.get(6);
        let inbox_conn: String = r.get(7);
        let inbox_state: String = r.get(8);
        let receipt_text: String = r.get(9);
        let insp_id: String = r.get(10);
        let insp_conn: String = r.get(11);
        let insp_gen: i64 = r.get(12);
        let insp_digest: String = r.get(13);
        let insp_sel_ver: i64 = r.get(14);
        let insp_snap: String = r.get(15);
        let conn_fact_source: String = r.get(16);
        let inbox_event_id: String = r.get(17);
        let inbox_input_digest: String = r.get(18);
        let Ok(envelope) = serde_json::from_str::<DeliveryEnvelope>(&env_text) else {
            continue;
        };
        if envelope.validate().is_err()
            || envelope
                .record
                .validate_against(&candidate.binding)
                .is_err()
            || !inbox::validate_inbox_fact(&inbox::InboxFactValidation {
                inbox_id: &inbox_id,
                inbox_connector_id: &inbox_conn,
                inbox_event_id: &inbox_event_id,
                inbox_input_digest: &inbox_input_digest,
                inbox_state: &inbox_state,
                inspection_id: &insp_id,
                inspection_connector_id: &insp_conn,
                inspection_generation: insp_gen,
                inspection_binding_digest: &insp_digest,
                inspection_selection_version: insp_sel_ver,
                inspection_source_snapshot_id: &insp_snap,
                receipt_text: &receipt_text,
                fact_id: &fact_id,
                fact_slot: &fact_slot,
                envelope: &envelope,
                expected_fact_source: Some(&conn_fact_source),
                head_connector_id: Some(&head_conn),
                head_slot: Some(&head_slot),
                head_generation: Some(head_gen),
                require_applied: true,
                allow_string_recorded_at: false,
            })
            || !inbox::validate_inbox_receipt_batch_in_tx(
                tx,
                tenant,
                project,
                &inbox_id,
                &set.work_id,
                &receipt_text,
            )
            .await?
        {
            continue;
        }
        facts.push(fact_id);
        receipt_set.insert(inbox_id);
    }
    let receipts: Vec<String> = receipt_set.into_iter().collect();
    let completion_reference = if let Some(id) = completion {
        identity(id)?;
        Some(completion_reference(tx, tenant, project, set, &candidate, &selected, id).await?)
    } else {
        None
    };
    if facts.is_empty() && completion_reference.is_none() {
        return Err(PgError::EvidenceInvalid);
    }
    let note = DeliverySourceNote {
        version: 1,
        publication_id: publication.into(),
        work_external_key: candidate.binding.work_id.as_str().to_owned(),
        // The note names the snapshot of the read set it describes. Publication requires that
        // snapshot to be the current one; reading an earlier publication of a delivered work
        // checks the note under the snapshot it was written for.
        contract_snapshot_id: set.source_snapshot_id.clone(),
        candidate_id: candidate.binding.candidate_id.as_str().to_owned(),
        candidate_version: candidate.binding.candidate_version.clone(),
        candidate_digest: selected,
        selection_version: selection_version.to_string(),
        metadata_revision: metadata.to_string(),
        observation_receipt_ids: receipts,
        fact_ids: facts,
        completion_reference,
    };
    // The source key may differ from the domain work ID.
    let external: String = tx
        .query_one(
            "SELECT external_key FROM awr_team.work_items
        WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
            &[&tenant, &project, &set.work_id],
        )
        .await?
        .get(0);
    let note = DeliverySourceNote {
        work_external_key: external,
        ..note
    };
    note.validate().map_err(|_| invalid())?;
    Ok(note)
}

async fn completion_reference(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    set: &DeliveryReadSet,
    candidate: &DeliveryCandidate,
    selected: &str,
    id: &str,
) -> PgResult<DeliveryCompletionReference> {
    let row = tx.query_opt("SELECT e.id,e.digest,e.input_digest,e.output_digest,e.execution_result_digest,
        e.payload_json,a.id,a.sha256,a.content,a.state,a.byte_length FROM awr_team.work_runtime w
        JOIN awr_team.completion_receipts c ON c.tenant_id=w.tenant_id AND c.project_id=w.project_id AND c.id=w.selected_completion_id
        JOIN awr_team.evidence e ON e.tenant_id=c.tenant_id AND e.project_id=c.project_id AND e.id=c.evidence_id
        JOIN awr_team.artifacts a ON a.tenant_id=e.tenant_id AND a.project_id=e.project_id AND a.id=e.artifact_id
        LEFT JOIN awr_team.executions x ON x.tenant_id=c.tenant_id AND x.project_id=c.project_id AND x.id=c.execution_id
        WHERE w.tenant_id=$1 AND w.project_id=$2 AND w.scope_id='main' AND w.work_id=$3
          AND w.state='completed' AND NOT w.recovery_blocked AND c.id=$4 AND c.scope_id='main'
          AND c.work_id=$3 AND e.work_id=$3 AND c.contract_hash=$5 AND e.contract_hash=$5
          AND c.delivery_candidate_digest=$6 AND c.result_digest=e.digest AND c.evidence_bundle_hash=e.digest
          AND c.execution_id IS NOT DISTINCT FROM e.execution_id
          AND (c.execution_id IS NULL OR (x.state='succeeded' AND x.scope_id='main' AND x.work_id=$3
            AND x.contract_hash=$5 AND x.input_digest IS NOT DISTINCT FROM e.input_digest
            AND x.result_digest=e.execution_result_digest))",
        &[&tenant,&project,&set.work_id,&id,&set.contract_hash,&selected]).await?.ok_or(PgError::EvidenceInvalid)?;
    let input: Option<String> = row.get(2);
    let output: Option<String> = row.get(3);
    let result: Option<String> = row.get(4);
    let payload: Value = row.get(5);
    let evidence_digest = crate::review::evidence_digest(
        &set.work_id,
        &set.contract_hash,
        input.as_deref(),
        output.as_deref(),
        result.as_deref(),
        &payload,
    )?;
    let artifact_id: String = row.get(6);
    let sha: String = row.get(7);
    let content: Vec<u8> = row
        .get::<_, Option<Vec<u8>>>(8)
        .ok_or(PgError::EvidenceInvalid)?;
    if row.get::<_, String>(1) != evidence_digest
        || row.get::<_, String>(9) != "finalized"
        || fingerprint(&content) != format!("sha256:{sha}")
        || row.get::<_, i64>(10) != content.len() as i64
        || output.as_deref() != Some(sha.as_str())
    {
        return Err(PgError::EvidenceInvalid);
    }
    completion::verify_artifacts(
        tx,
        tenant,
        project,
        candidate,
        selected,
        completion::AcceptedEvidence {
            payload: &payload,
            artifact_id: Some(&artifact_id),
            output_digest: output.as_deref(),
        },
        None,
    )
    .await?;
    Ok(DeliveryCompletionReference {
        receipt_id: id.into(),
        evidence_id: row.get(0),
        result_digest: evidence_digest,
        artifact_id,
        artifact_sha256: sha,
    })
}

struct Journal {
    id: String,
    set: DeliveryReadSet,
    actor: String,
    client: String,
    authority: String,
    note: DeliverySourceNote,
    identity: SourceFileIdentity,
    before: Vec<u8>,
    after: Vec<u8>,
    before_fingerprint: String,
    after_fingerprint: String,
    projection: Value,
    phase: String,
    fence: i64,
    live: bool,
    confirmation: Option<Value>,
    written: bool,
}

impl Journal {
    async fn load(tx: &Transaction<'_>, tenant: &str, project: &str, id: &str) -> PgResult<Self> {
        let row = tx.query_opt("SELECT j.*,expires_at>clock_timestamp() AS lease_live
            FROM awr_team.delivery_source_publications j WHERE tenant_id=$1 AND project_id=$2 AND id=$3 FOR UPDATE",
            &[&tenant,&project,&id]).await?.ok_or(PgError::InactiveCandidate)?;
        Self::from_row(&row)
    }

    fn from_row(row: &Row) -> PgResult<Self> {
        let j = Self {
            id: row.get("id"),
            set: serde_json::from_value(row.get("read_set_json"))
                .map_err(|_| PgError::SourceDivergence)?,
            actor: row.get("actor_id"),
            client: row.get("client_id"),
            authority: row.get("authority_binding"),
            note: serde_json::from_value(row.get("note_json"))
                .map_err(|_| PgError::SourceDivergence)?,
            identity: serde_json::from_value(row.get("filesystem_identity_json"))
                .map_err(|_| PgError::SourceDivergence)?,
            before: row.get("before_bytes"),
            after: row.get("after_bytes"),
            before_fingerprint: row.get("before_fingerprint"),
            after_fingerprint: row.get("after_fingerprint"),
            projection: row.get("projection_json"),
            phase: row.get("phase"),
            fence: row.get("fence"),
            live: row.get("lease_live"),
            confirmation: row.get("confirmation_json"),
            written: row.get("source_written_observed"),
        };
        j.note.validate().map_err(|_| PgError::SourceDivergence)?;
        if fingerprint(&j.before) != j.before_fingerprint
            || fingerprint(&j.after) != j.after_fingerprint
            || j.note.publication_id != j.id
            || j.note.contract_snapshot_id != j.set.source_snapshot_id
            || j.note.candidate_digest != row.get::<_, String>("candidate_digest")
            || version(&j.note.selection_version)? != row.get::<_, i64>("selection_version")
            || version(&j.note.metadata_revision)? != row.get::<_, i64>("metadata_revision")
            || j.set.work_id != row.get::<_, String>("work_id")
            || j.set.source_snapshot_id != row.get::<_, String>("source_snapshot_id")
        {
            return Err(PgError::SourceDivergence);
        }
        Ok(j)
    }

    async fn require(
        &self,
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        step: &DeliveryPublicationStep,
        require_live: bool,
        require_note: bool,
    ) -> PgResult<()> {
        if self.actor != auth.actor_id || self.client != auth.client_id {
            return Err(PgError::Forbidden);
        }
        if json!(self.set) != json!(step.read_set)
            || self.authority != auth::authority_binding(auth, &step.read_set)?
        {
            return Err(PgError::PreconditionsChanged);
        }
        if self.fence != version(&step.fence)? {
            return Err(PgError::StaleFence);
        }
        if require_live && !self.live {
            return Err(PgError::LeaseExpired);
        }
        if self.phase == "confirmed" || self.phase == "conflict" && require_note {
            return Err(PgError::PreconditionsChanged);
        }
        let row = tx
            .query_one(
                "SELECT pending_publication_id,last_fence FROM awr_team.delivery_source_cursors
            WHERE tenant_id=$1 AND project_id=$2 AND source_snapshot_id=$3 FOR UPDATE",
                &[&tenant, &project, &self.set.source_snapshot_id],
            )
            .await?;
        if row.get::<_, Option<String>>(0).as_deref() != Some(self.id.as_str())
            || row.get::<_, i64>(1) != self.fence
        {
            return Err(PgError::StaleFence);
        }
        if require_note {
            self.require_note(tx, tenant, project, auth).await?;
        }
        Ok(())
    }

    async fn require_note(
        &self,
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
    ) -> PgResult<()> {
        let actual = current_note(
            tx,
            tenant,
            project,
            auth,
            &self.set,
            &self.id,
            version(&self.note.metadata_revision)?,
            &self.note.candidate_digest,
            version(&self.note.selection_version)?,
            self.note
                .completion_reference
                .as_ref()
                .map(|c| c.receipt_id.as_str()),
        )
        .await?;
        if actual != self.note {
            return Err(PgError::PreconditionsChanged);
        }
        Ok(())
    }

    fn summary(&self) -> Value {
        json!({"publication_id":self.id,"phase":self.phase,"work_id":self.set.work_id,
            "contract_snapshot_id":self.set.source_snapshot_id,"metadata_revision":self.note.metadata_revision,
            "candidate_digest":self.note.candidate_digest,"selection_version":self.note.selection_version,
            "before_fingerprint":self.before_fingerprint,"after_fingerprint":self.after_fingerprint,
            "fence":self.fence.to_string(),"lease_live":self.live,
            "confirmation":self.confirmation,"source_written_observed":self.written,
            "source_synchronized_at_commit":self.phase=="confirmed"})
    }
}

async fn mark(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    id: &str,
    phase: &str,
    code: Option<&str>,
    observed: Option<&str>,
    confirmation: Option<&Value>,
) -> PgResult<()> {
    tx.execute(
        "UPDATE awr_team.delivery_source_publications SET phase=$4,failure_code=$5,
        observed_fingerprint=$6,confirmation_json=$7,updated_at=clock_timestamp(),
        source_written_observed=source_written_observed OR $4 IN ('source_written','confirmed')
            OR COALESCE($6=after_fingerprint,false)
        WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
        &[
            &tenant,
            &project,
            &id,
            &phase,
            &code,
            &observed,
            &confirmation,
        ],
    )
    .await?;
    Ok(())
}

impl DeliverySyncStore {
    /// Persist the exact before/after intent before any source-byte effect.
    pub async fn prepare_source_publication(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: PrepareDeliverySourcePublication,
    ) -> PgResult<Value> {
        self.prepare_source_publication_inner(tenant, project, bearer, request, None)
            .await
    }

    pub(super) async fn prepare_source_publication_guarded(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: PrepareDeliverySourcePublication,
        worker: &DeliverySyncLease,
    ) -> PgResult<Value> {
        self.prepare_source_publication_inner(tenant, project, bearer, request, Some(worker))
            .await
    }

    async fn prepare_source_publication_inner(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: PrepareDeliverySourcePublication,
        worker: Option<&DeliverySyncLease>,
    ) -> PgResult<Value> {
        bounded(&request)?;
        digest(&request.candidate_digest)?;
        source_fingerprint(&request.expected_source_fingerprint)?;
        lease(request.lease_seconds)?;
        let metadata = version(&request.expected_metadata_revision)?;
        let selection = version(&request.expected_selection_version)?;
        if selection <= 0 || metadata < 0 {
            return Err(invalid());
        }
        let set = &request.read_set;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let auth = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::AccessManageProject,
            None,
        )
        .await?;
        let op = "delivery.source.prepare";
        if let Some(worker) = worker {
            pump::require(&tx, tenant, project, &auth, worker, None).await?;
        }
        let (hash, replayed) = auth::replay(
            &tx,
            tenant,
            project,
            &auth,
            set,
            op,
            &request.request_id,
            &request,
        )
        .await?;
        if let Some(result) = replayed {
            tx.commit().await?;
            return Ok(result);
        }
        let bound = BoundSource::load(&tx, tenant, project, &auth.snapshot).await?;
        tx.execute("INSERT INTO awr_team.delivery_source_cursors(tenant_id,project_id,source_snapshot_id,confirmed_fingerprint)
            VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING", &[&tenant,&project,&auth.snapshot,&bound.initial_fingerprint]).await?;
        let cursor=tx.query_one("SELECT metadata_revision,confirmed_fingerprint,last_fence,pending_publication_id
            FROM awr_team.delivery_source_cursors WHERE tenant_id=$1 AND project_id=$2 AND source_snapshot_id=$3 FOR UPDATE",
            &[&tenant,&project,&auth.snapshot]).await?;
        if cursor.get::<_, Option<String>>(3).is_some() {
            return Err(PgError::ResourceConflict);
        }
        if cursor.get::<_, i64>(0) != metadata
            || cursor.get::<_, String>(1) != request.expected_source_fingerprint
        {
            return Err(PgError::PreconditionsChanged);
        }
        let guard = bound.open().map_err(|_| PgError::SourceDivergence)?;
        let before = guard
            .read(awr_source::SERVER_LEDGER_READ_CAP)
            .map_err(|error| source_ledger_error(error, bound.relative()))?;
        if fingerprint(&before) != request.expected_source_fingerprint {
            return Err(PgError::SourceDivergence);
        }
        bound.reindex(project, &before)?;
        let id = crate::tx::new_id();
        let next = metadata
            .checked_add(1)
            .ok_or(PgError::PreconditionsChanged)?;
        let fence = cursor
            .get::<_, i64>(2)
            .checked_add(1)
            .ok_or(PgError::PreconditionsChanged)?;
        // Observation refreshes preserve a real selected completion only while
        // its contract/evidence and current repository inclusion remain valid.
        // This never creates a receipt or upgrades an observation to acceptance.
        let mut completion = request.completion_receipt_id.clone();
        if completion.is_none() && worker.is_some() {
            if let Some(row) = tx.query_opt("SELECT selected_completion_id FROM awr_team.work_runtime
                WHERE tenant_id=$1 AND project_id=$2 AND scope_id='main' AND work_id=$3
                  AND state='completed' AND NOT recovery_blocked AND selected_completion_id IS NOT NULL",
                &[&tenant,&project,&set.work_id]).await?
            {
                let receipt: String = row.get(0);
                let candidate = snapshots::selection(&tx, tenant, project, &set.work_id)
                    .await
                    .map_err(|err| match err {
                        PgError::SourceDivergence => PgError::EvidenceInvalid,
                        other => other,
                    })?
                    .ok_or(PgError::InactiveCandidate)?
                    .0;
                if acceptance::current(&tx, tenant, project, set, &receipt,
                    &request.candidate_digest, selection).await?
                    && integration::current_target_contains(&tx, tenant, project, set, &candidate, selection).await?
                {
                    completion = Some(receipt);
                }
            }
        }
        let note = current_note(
            &tx,
            tenant,
            project,
            &auth,
            set,
            &id,
            next,
            &request.candidate_digest,
            selection,
            completion.as_deref(),
        )
        .await?;
        let patch =
            prepare_delivery_source_note(&before, &note, awr_source::SERVER_LEDGER_READ_CAP)
                .map_err(|error| source_ledger_error(error, bound.relative()))?;
        let projection = bound.reindex(project, &patch.after_bytes)?;
        if guard
            .read(awr_source::SERVER_LEDGER_READ_CAP)
            .map_err(|error| source_ledger_error(error, bound.relative()))?
            != before
        {
            return Err(PgError::SourceDivergence);
        }
        tx.execute("INSERT INTO awr_team.delivery_source_publications(tenant_id,project_id,id,source_snapshot_id,work_id,
            actor_id,client_id,authority_binding,read_set_json,candidate_digest,selection_version,metadata_revision,note_json,
            filesystem_identity_json,before_fingerprint,after_fingerprint,before_bytes,after_bytes,projection_json,fence,expires_at)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,clock_timestamp()+make_interval(secs=>$21::integer))",
            &[&tenant,&project,&id,&auth.snapshot,&set.work_id,&auth.actor_id,&auth.client_id,&auth::authority_binding(&auth,set)?,
            &json!(set),&request.candidate_digest,&selection,&next,&json!(note),&json!(guard.identity()),
            &patch.before_fingerprint,&patch.after_fingerprint,&patch.before_bytes,&patch.after_bytes,&projection,&fence,&request.lease_seconds]).await?;
        tx.execute(
            "UPDATE awr_team.delivery_source_cursors SET pending_publication_id=$4,last_fence=$5
            WHERE tenant_id=$1 AND project_id=$2 AND source_snapshot_id=$3",
            &[&tenant, &project, &auth.snapshot, &id, &fence],
        )
        .await?;
        let data = Journal::load(&tx, tenant, project, &id).await?.summary();
        if let Some(worker) = worker {
            pump::bind_publication(&tx, tenant, project, &auth, worker, &id).await?;
        }
        let result = auth::finish(
            &tx,
            tenant,
            project,
            &auth,
            set,
            op,
            &request.request_id,
            &hash,
            data,
        )
        .await?;
        tx.commit().await?;
        Ok(result)
    }

    /// Same intent/owner, a new monotonic fence. No expired worker is revived.
    pub async fn renew_source_publication(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: RenewDeliveryPublicationLease,
    ) -> PgResult<Value> {
        self.renew_source_publication_inner(tenant, project, bearer, request, None)
            .await
    }

    pub(super) async fn renew_source_publication_guarded(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: RenewDeliveryPublicationLease,
        worker: &DeliverySyncLease,
    ) -> PgResult<Value> {
        self.renew_source_publication_inner(tenant, project, bearer, request, Some(worker))
            .await
    }

    async fn renew_source_publication_inner(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: RenewDeliveryPublicationLease,
        worker: Option<&DeliverySyncLease>,
    ) -> PgResult<Value> {
        bounded(&request)?;
        lease(request.lease_seconds)?;
        let step = &request.step;
        identity(&step.publication_id)?;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let auth = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            &step.read_set,
            Action::AccessManageProject,
            None,
        )
        .await?;
        let op = "delivery.source.renew";
        pump::publication_guard(&tx, tenant, project, &auth, &step.publication_id, worker).await?;
        let (hash, replayed) = auth::replay(
            &tx,
            tenant,
            project,
            &auth,
            &step.read_set,
            op,
            &step.request_id,
            &request,
        )
        .await?;
        if let Some(result) = replayed {
            tx.commit().await?;
            return Ok(result);
        }
        let j = Journal::load(&tx, tenant, project, &step.publication_id).await?;
        j.require(&tx, tenant, project, &auth, step, false, true)
            .await?;
        let fence = j.fence.checked_add(1).ok_or(PgError::StaleFence)?;
        tx.execute("UPDATE awr_team.delivery_source_publications SET fence=$4,
            expires_at=clock_timestamp()+make_interval(secs=>$5::integer),updated_at=clock_timestamp()
            WHERE tenant_id=$1 AND project_id=$2 AND id=$3", &[&tenant,&project,&j.id,&fence,&request.lease_seconds]).await?;
        tx.execute(
            "UPDATE awr_team.delivery_source_cursors SET last_fence=$4
            WHERE tenant_id=$1 AND project_id=$2 AND source_snapshot_id=$3",
            &[&tenant, &project, &auth.snapshot, &fence],
        )
        .await?;
        let data = Journal::load(&tx, tenant, project, &j.id).await?.summary();
        let result = auth::finish(
            &tx,
            tenant,
            project,
            &auth,
            &step.read_set,
            op,
            &step.request_id,
            &hash,
            data,
        )
        .await?;
        tx.commit().await?;
        Ok(result)
    }

    /// Observe first: before may be written, after is never written again.
    pub async fn write_source_publication(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: DeliveryPublicationStep,
    ) -> PgResult<Value> {
        self.publication_step(tenant, project, bearer, request, false, None)
            .await
    }

    /// Reindex the actual resulting bytes; never creates a source approval,
    /// activates a contract, finalizes work or treats an external merge as done.
    pub async fn confirm_source_publication(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: DeliveryPublicationStep,
    ) -> PgResult<Value> {
        self.publication_step(tenant, project, bearer, request, true, None)
            .await
    }

    pub(super) async fn publication_step_guarded(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: DeliveryPublicationStep,
        confirm: bool,
        worker: &DeliverySyncLease,
    ) -> PgResult<Value> {
        self.publication_step(tenant, project, bearer, request, confirm, Some(worker))
            .await
    }

    async fn publication_step(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: DeliveryPublicationStep,
        confirm: bool,
        worker: Option<&DeliverySyncLease>,
    ) -> PgResult<Value> {
        bounded(&request)?;
        identity(&request.publication_id)?;
        let set = &request.read_set;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let auth = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::AccessManageProject,
            None,
        )
        .await?;
        if worker.is_some() {
            crate::workstream_auth::authorize_domain_action(
                &auth,
                Action::WorkRead,
                Some(set.workstream_id),
                Some(&set.work_id),
            )?;
        }
        let op = if confirm {
            "delivery.source.confirm"
        } else {
            "delivery.source.write"
        };
        pump::publication_guard(&tx, tenant, project, &auth, &request.publication_id, worker)
            .await?;
        let (hash, replayed) = auth::replay(
            &tx,
            tenant,
            project,
            &auth,
            set,
            op,
            &request.request_id,
            &request,
        )
        .await?;
        if let Some(result) = replayed {
            tx.commit().await?;
            return Ok(result);
        }
        let j = Journal::load(&tx, tenant, project, &request.publication_id).await?;
        j.require(&tx, tenant, project, &auth, &request, true, true)
            .await?;
        let bound = BoundSource::load(&tx, tenant, project, &auth.snapshot).await?;
        // The handle and project authority locks remain held through the effect
        // and its confirmation. The source lock is nonblocking to avoid inversion.
        let source_guard = bound.open();
        let (phase, code, observed, confirmation) = match &source_guard {
            Err(_) => ("failed", Some("source_unavailable"), None, None),
            Ok(guard) if guard.verify_identity(&j.identity).is_err() => {
                ("conflict", Some("source_identity_changed"), None, None)
            }
            Ok(guard) => {
                self.apply_observed_source(
                    &tx, tenant, project, &auth, &bound, &guard, &j, confirm, worker,
                )
                .await?
            }
        };
        mark(
            &tx,
            tenant,
            project,
            &j.id,
            phase,
            code,
            observed.as_deref(),
            confirmation.as_ref(),
        )
        .await?;
        if phase == "confirmed" {
            if let Some(worker) = worker {
                pump::finish_source(
                    &tx,
                    tenant,
                    project,
                    &auth,
                    worker,
                    &j.id,
                    confirmation.as_ref().ok_or(PgError::SourceDivergence)?,
                )
                .await?;
            }
            tx.execute("UPDATE awr_team.delivery_source_cursors SET metadata_revision=$4,confirmed_fingerprint=$5,pending_publication_id=NULL
                WHERE tenant_id=$1 AND project_id=$2 AND source_snapshot_id=$3 AND pending_publication_id=$6 AND last_fence=$7",
                &[&tenant,&project,&auth.snapshot,&version(&j.note.metadata_revision)?,&j.after_fingerprint,&j.id,&j.fence]).await?;
        }
        let mut data = Journal::load(&tx, tenant, project, &j.id).await?.summary();
        data["failure_code"] = json!(code);
        data["observed_fingerprint"] = json!(observed);
        let result = auth::finish(
            &tx,
            tenant,
            project,
            &auth,
            set,
            op,
            &request.request_id,
            &hash,
            data,
        )
        .await?;
        tx.commit().await?;
        drop(source_guard);
        Ok(result)
    }

    async fn apply_observed_source(
        &self,
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        bound: &BoundSource,
        guard: &LockedSourceFile,
        j: &Journal,
        confirm: bool,
        worker: Option<&DeliverySyncLease>,
    ) -> PgResult<(
        &'static str,
        Option<&'static str>,
        Option<String>,
        Option<Value>,
    )> {
        let mut actual = match guard.read(awr_source::SERVER_LEDGER_READ_CAP) {
            Ok(bytes) => bytes,
            Err(error) if awr_source::ledger_size_limit_exceeded(&error).is_some() => {
                return Err(source_ledger_error(error, bound.relative()));
            }
            Err(_) => return Ok(("failed", Some("source_unavailable"), None, None)),
        };
        let mut observed = fingerprint(&actual);
        if observed != j.before_fingerprint && observed != j.after_fingerprint {
            return Ok(("conflict", Some("source_drift"), Some(observed), None));
        }
        if observed == j.before_fingerprint {
            if j.written {
                return Ok(("conflict", Some("source_drift"), Some(observed), None));
            }
            if confirm {
                return Ok(("pending", None, Some(observed), None));
            }
            if let Err(error) = bound.reindex(project, &actual) {
                if matches!(error, PgError::SourcePackageTooLarge { .. }) {
                    return Err(error);
                }
                return Ok(("conflict", Some("projection_changed"), Some(observed), None));
            }
            if let Some(worker) = worker {
                pump::publication_guard(tx, tenant, project, auth, &j.id, Some(worker)).await?;
            }
            if let Err(error) = guard.replace(
                &j.before_fingerprint,
                &j.after,
                awr_source::SERVER_LEDGER_READ_CAP,
            ) {
                if awr_source::ledger_size_limit_exceeded(&error).is_some() {
                    return Err(source_ledger_error(error, bound.relative()));
                }
                let observed = guard
                    .read(awr_source::SERVER_LEDGER_READ_CAP)
                    .ok()
                    .map(|b| fingerprint(&b));
                let phase = if observed.as_deref() == Some(&j.after_fingerprint) {
                    "source_written"
                } else if observed.as_deref() == Some(&j.before_fingerprint) {
                    "failed"
                } else {
                    "conflict"
                };
                return Ok((phase, Some("write_failed"), observed, None));
            }
            // A successful replacement is a known effect even if a subsequent
            // read or projection check fails. Retain it with the phase commit.
            tx.execute(
                "UPDATE awr_team.delivery_source_publications SET source_written_observed=true
                WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant, &project, &j.id],
            )
            .await?;
            let bytes = match guard.read(awr_source::SERVER_LEDGER_READ_CAP) {
                Ok(bytes) => bytes,
                Err(error) if awr_source::ledger_size_limit_exceeded(&error).is_some() => {
                    return Err(source_ledger_error(error, bound.relative()));
                }
                Err(_) => return Ok(("failed", Some("source_unavailable"), None, None)),
            };
            actual = bytes;
            observed = fingerprint(&actual);
        }
        if observed != j.after_fingerprint {
            return Ok(("conflict", Some("source_drift"), Some(observed), None));
        }
        let live: bool = tx
            .query_one(
                "SELECT expires_at>clock_timestamp() FROM awr_team.delivery_source_publications
            WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant, &project, &j.id],
            )
            .await?
            .get(0);
        if !live {
            return Ok((
                "source_written",
                Some("lease_expired"),
                Some(observed),
                None,
            ));
        }
        if let Some(worker) = worker {
            pump::publication_guard(tx, tenant, project, auth, &j.id, Some(worker)).await?;
        }
        if !confirm {
            return Ok(("source_written", None, Some(observed), None));
        }
        let proof = match bound.reindex(project, &actual) {
            Ok(proof) if proof == j.projection => proof,
            Err(error @ PgError::SourcePackageTooLarge { .. }) => return Err(error),
            _ => return Ok(("conflict", Some("projection_changed"), Some(observed), None)),
        };
        let unchanged = match guard.read(awr_source::SERVER_LEDGER_READ_CAP) {
            Ok(bytes) => bytes == actual,
            Err(error) if awr_source::ledger_size_limit_exceeded(&error).is_some() => {
                return Err(source_ledger_error(error, bound.relative()));
            }
            Err(_) => false,
        };
        if !unchanged || guard.verify_identity(&j.identity).is_err() {
            return Ok(("conflict", Some("source_drift"), Some(observed), None));
        }
        // Refresh current candidate, selected observations and domain receipt
        // after reindexing, before committing the synchronized metadata cursor.
        j.require_note(tx, tenant, project, auth).await?;
        let live: bool = tx
            .query_one(
                "SELECT expires_at>clock_timestamp() FROM awr_team.delivery_source_publications
            WHERE tenant_id=$1 AND project_id=$2 AND id=$3",
                &[&tenant, &project, &j.id],
            )
            .await?
            .get(0);
        if !live {
            return Ok((
                "source_written",
                Some("lease_expired"),
                Some(observed),
                None,
            ));
        }
        if let Some(worker) = worker {
            pump::publication_guard(tx, tenant, project, auth, &j.id, Some(worker)).await?;
        }
        Ok((
            "confirmed",
            None,
            Some(observed),
            Some(json!({"publication_id":j.id,
            "contract_snapshot_id":auth.snapshot,"metadata_revision":j.note.metadata_revision,
            "candidate_digest":j.note.candidate_digest,"selection_version":j.note.selection_version,
            "source_fingerprint":j.after_fingerprint,"projection":proof,
            "completion_reference":j.note.completion_reference,"source_synchronized_at_commit":true,
            "contract_activated":false,"work_finalized":false,
            "effect_basis":"this_publication_operation; not current_work_state",
            "operation_effects":{"source_metadata_written":true,"contract_activated":false,"work_finalized":false}})),
        ))
    }

    /// Withdraw only after observing the exact unwritten before image. A
    /// changed candidate can be replanned without stealing an unknown effect.
    pub async fn abandon_source_publication(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        request: DeliveryPublicationStep,
    ) -> PgResult<Value> {
        bounded(&request)?;
        identity(&request.publication_id)?;
        let set = &request.read_set;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let auth = auth::admit(
            &tx,
            tenant,
            project,
            bearer,
            set,
            Action::AccessManageProject,
            None,
        )
        .await?;
        let op = "delivery.source.abandon";
        pump::publication_guard(&tx, tenant, project, &auth, &request.publication_id, None).await?;
        let (hash, replayed) = auth::replay(
            &tx,
            tenant,
            project,
            &auth,
            set,
            op,
            &request.request_id,
            &request,
        )
        .await?;
        if let Some(result) = replayed {
            tx.commit().await?;
            return Ok(result);
        }
        let j = Journal::load(&tx, tenant, project, &request.publication_id).await?;
        j.require(&tx, tenant, project, &auth, &request, false, false)
            .await?;
        let bound = BoundSource::load(&tx, tenant, project, &auth.snapshot).await?;
        let guard = bound.open().map_err(|_| PgError::SourceDivergence)?;
        guard
            .verify_identity(&j.identity)
            .map_err(|_| PgError::SourceDivergence)?;
        let actual = guard
            .read(awr_source::SERVER_LEDGER_READ_CAP)
            .map_err(|error| source_ledger_error(error, bound.relative()))?;
        if j.written || fingerprint(&actual) != j.before_fingerprint {
            return Err(PgError::SourceDivergence);
        }
        mark(
            &tx,
            tenant,
            project,
            &j.id,
            "conflict",
            Some("withdrawn"),
            Some(&j.before_fingerprint),
            None,
        )
        .await?;
        tx.execute("UPDATE awr_team.delivery_source_cursors SET pending_publication_id=NULL
            WHERE tenant_id=$1 AND project_id=$2 AND source_snapshot_id=$3 AND pending_publication_id=$4",
            &[&tenant,&project,&auth.snapshot,&j.id]).await?;
        let mut data = Journal::load(&tx, tenant, project, &j.id).await?.summary();
        data["failure_code"] = json!("withdrawn");
        data["source_bytes_written"] = json!(false);
        let result = auth::finish(
            &tx,
            tenant,
            project,
            &auth,
            set,
            op,
            &request.request_id,
            &hash,
            data,
        )
        .await?;
        tx.commit().await?;
        Ok(result)
    }

    /// Read history and present physical-source currentness without changing
    /// database state, files, claims, approvals or contract activation.
    pub async fn source_publication_status(
        &self,
        tenant: &str,
        project: &str,
        bearer: &str,
        work: &str,
    ) -> PgResult<Value> {
        identity(work)?;
        let mut client = self.pool.get().await?;
        crate::check_schema(&client).await?;
        let tx = client.transaction().await?;
        let mut auth = crate::workstream_auth::authenticate(&tx, tenant, project, bearer).await?;
        crate::delegation_auth::resolve_agent_delegation(
            &tx,
            &mut auth,
            project,
            Some(work),
            None,
            Some(Action::WorkRead),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0),
        )
        .await?;
        let result =
            Self::source_publication_status_in_tx(&tx, tenant, project, &auth, work).await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(crate) async fn source_publication_status_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        work: &str,
    ) -> PgResult<Value> {
        Self::source_publication_read_in_tx(tx, tenant, project, auth, work, true).await
    }

    pub(crate) async fn source_publication_observation_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        work: &str,
    ) -> PgResult<Value> {
        Self::source_publication_read_in_tx(tx, tenant, project, auth, work, false).await
    }

    async fn source_publication_read_in_tx(
        tx: &Transaction<'_>,
        tenant: &str,
        project: &str,
        auth: &ReaderAuthority,
        work: &str,
        include_history: bool,
    ) -> PgResult<Value> {
        let (binding, ownership) =
            crate::workstream_read::work_binding(tx, tenant, project, auth, work).await?;
        crate::workstream_auth::authorize_domain_action(
            auth,
            Action::WorkRead,
            Some(binding.workstream_id),
            Some(work),
        )?;
        let contract:String=tx.query_one("SELECT contract_hash FROM awr_team.work_contracts
            WHERE tenant_id=$1 AND project_id=$2 AND snapshot_id=$3 AND scope_id='main' AND work_id=$4",
            &[&tenant,&project,&auth.snapshot,&work]).await?.get(0);
        let set = DeliveryReadSet {
            work_id: work.into(),
            workstream_id: binding.workstream_id,
            coordinator_epoch: auth.epoch.clone(),
            source_snapshot_id: auth.snapshot.clone(),
            authority_version: auth
                .catalog
                .get(binding.workstream_id)?
                .authority_version
                .to_string(),
            ownership_version: ownership.to_string(),
            contract_hash: contract,
        };
        let bound = BoundSource::load(tx, tenant, project, &auth.snapshot).await?;
        let cursor=tx.query_opt("SELECT metadata_revision,confirmed_fingerprint,pending_publication_id
            FROM awr_team.delivery_source_cursors WHERE tenant_id=$1 AND project_id=$2 AND source_snapshot_id=$3",
            &[&tenant,&project,&auth.snapshot]).await?;
        let (metadata, confirmed, pending) = cursor
            .map(|r| {
                (
                    r.get::<_, i64>(0),
                    r.get::<_, String>(1),
                    r.get::<_, Option<String>>(2),
                )
            })
            .unwrap_or((0, bound.initial_fingerprint.clone(), None));
        let physical =
            awr_source::read_under_root(Path::new(&bound.location.locator), bound.relative()).ok();
        let actual_fingerprint = physical.as_ref().map(|b| fingerprint(b));
        let projection_current = physical
            .as_ref()
            .is_some_and(|b| bound.reindex(project, b).is_ok());
        let rows=tx.query("SELECT j.*,expires_at>clock_timestamp() AS lease_live FROM awr_team.delivery_source_publications j
            WHERE tenant_id=$1 AND project_id=$2 AND work_id=$3 ORDER BY created_at DESC,id DESC LIMIT 33",
            &[&tenant,&project,&work]).await?;
        let truncated = rows.len() > 32;
        let mut history = Vec::new();
        let mut synchronized = false;
        let mut carried: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
        for row in rows.into_iter().take(32) {
            let j = Journal::from_row(&row)?;
            // A publication written under an earlier snapshot still describes a delivered work
            // whose contract the later activations left alone.
            let snapshot_current = if j.phase == "confirmed" {
                match carried.get(&j.set.source_snapshot_id) {
                    Some(known) => *known,
                    None => {
                        let known = completion::carried_across_snapshots(
                            tx,
                            tenant,
                            project,
                            work,
                            &j.set.source_snapshot_id,
                            &auth.snapshot,
                        )
                        .await?;
                        carried.insert(j.set.source_snapshot_id.clone(), known);
                        known
                    }
                }
            } else {
                false
            };
            let current = j.phase == "confirmed"
                && snapshot_current
                && projection_current
                && actual_fingerprint.as_deref() == Some(confirmed.as_str())
                && physical.as_ref().is_some_and(|b| {
                    prepare_delivery_source_note(b, &j.note, awr_source::SERVER_LEDGER_READ_CAP)
                        .is_ok_and(|patch| patch.after_bytes == *b)
                })
                && LockedSourceFile::observe(
                    Path::new(&bound.location.locator),
                    bound.relative(),
                    &j.identity,
                    awr_source::SERVER_LEDGER_READ_CAP,
                )
                .is_ok_and(|bytes| physical.as_ref() == Some(&bytes))
                && j.require_note(tx, tenant, project, auth).await.is_ok();
            synchronized |= current;
            if synchronized && !include_history {
                break;
            }
            if include_history {
                let mut item = j.summary();
                item["source_current"] = json!(current);
                item["failure_code"] = json!(row.get::<_, Option<String>>("failure_code"));
                history.push(item);
            }
        }
        let result = json!({"work_id":work,"read_set":set,"metadata_revision":metadata.to_string(),
            "confirmed_fingerprint":confirmed,"source_fingerprint":actual_fingerprint,
            "source_observation":if physical.is_some(){"observed"}else{"unavailable"},
            "projection_current":projection_current,"cursor_current":actual_fingerprint.as_deref()==Some(confirmed.as_str()),
            "pending_publication_id":pending,"history":history,"history_truncated":truncated,
            "source_synchronized":synchronized,"acceptance_ready":false,"execution_authorized":false});
        if serde_json::to_vec(&result).map_err(|_| invalid())?.len() > 262144 {
            return Err(PgError::ResponseTooLarge);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod package_limit_tests {
    use super::*;

    // Server-directory sole-source locators are POSIX-only by design.
    #[cfg(unix)]
    #[test]
    fn generated_delivery_reparse_accepts_more_than_the_upload_file_limit() {
        let root = std::env::temp_dir().join(format!("awr-delivery-package-{}", ulid::Ulid::new()));
        std::fs::create_dir(&root).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        let ledger = serde_json::to_vec(&json!({
            "workstreams":{"version":1,"definitions":[{
                "id":"00000000000000000000000001","external_key":"alpha","title":"Alpha",
                "state":"active","authority_version":1,"goal_keys":["alpha"],"acceptance_contracts":[]
            }]},
            "goals":[{"id":"alpha","title":"Alpha","status":"active"}],
            "work_items":[{
                "id":"a","title":"Synthetic large contract","status":"planned","workstream":"alpha",
                "goals":["alpha"],"acceptance":["x".repeat(1_100_000)],"paths":["src"],"depends_on":[]
            }]
        }))
        .unwrap();
        let location = SoleSourceLocation::server_directory(&root, "ledger.yaml").unwrap();
        let package = prepare_publish_from_ledger_bytes(
            &location,
            &root,
            &ledger,
            "reader-project",
            &PublishPrepOptions::default(),
        )
        .unwrap();
        assert!(
            package
                .files
                .iter()
                .find(|file| file.path == crate::source::WORKSTREAMS_FILE)
                .unwrap()
                .bytes
                .len()
                > crate::MAX_FILE_BYTES
        );
        let bound = BoundSource {
            location: package.source_location.clone(),
            files: package
                .files
                .iter()
                .map(|file| SourceFile {
                    path: file.path.clone(),
                    bytes: file.bytes.clone(),
                })
                .collect(),
            initial_fingerprint: package.source_version_digest.clone(),
        };
        let proof = bound.reindex("reader-project", &ledger).unwrap();
        assert_eq!(proof["referenced_spec_count"], 0);
        std::fs::remove_dir_all(root).unwrap();
    }
}
