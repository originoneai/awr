use super::QueryRequest;
use super::binding::{TeamBinding, validate_bearer_token};
use crate::cli_failure::{CliFailure, CliResult};
use awr_core::{Error, now_millis};
use awr_store::LocalCompanionStore;
use awr_store::companion::{OutboxEnqueueError, OutboxEntry, OutboxEntryDraft, OutboxState};
use awr_team::RemoteProfile;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::path::Path;
use std::time::Duration;
use ureq::http::{HeaderValue, Request};
use url::Url;

const TIMEOUT: Duration = Duration::from_secs(35);
const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;
pub(super) const MAX_RETRIES: u32 = 3;

#[derive(Debug, Clone)]
pub(super) struct TeamServerCapabilities {
    pub supports_command_inspect: bool,
    #[allow(dead_code)]
    pub supports_receipt_contract: bool,
    #[allow(dead_code)]
    pub raw: Value,
}

pub(super) struct OutboxContext<'a> {
    pub store: &'a LocalCompanionStore,
    pub project_key: &'a str,
    pub actor_id: Option<&'a str>,
    pub client_id: Option<&'a str>,
    pub work_id: &'a str,
    pub workstream_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub semantic_summary: &'a str,
}

pub(super) struct TeamClient {
    query_url: Url,
    command_url: Url,
    planning_suggest_url: Url,
    token: String,
    authorization: HeaderValue,
    agent: ureq::Agent,
    capabilities_cache: RefCell<Option<TeamServerCapabilities>>,
    binding_tenant_id: Option<String>,
    binding_project_id: Option<String>,
    binding_actor_id: Option<String>,
    binding_client_id: Option<String>,
}

impl TeamClient {
    pub(super) fn new(profile: &RemoteProfile) -> CliResult<Self> {
        let query_url = query_url(profile)?;
        let command_url = command_url(profile)?;
        let planning_suggest_url = planning_suggest_url(profile)?;
        let invalid_credential = || {
            Error::InvalidInput(format!(
                "set {} to a nonempty valid Bearer credential",
                profile.credential_env
            ))
        };
        let token = std::env::var(&profile.credential_env).map_err(|_| invalid_credential())?;
        // RFC 6750 b64token. Never trim a credential into a different credential.
        if validate_bearer_token(&token).is_err() {
            return Err(invalid_credential().into());
        }
        Self::with_urls_and_token(query_url, command_url, planning_suggest_url, token)
    }

    pub(super) fn from_binding(project: &Path, binding: &TeamBinding) -> CliResult<Self> {
        let query_url = binding.query_url()?;
        let command_url = binding.command_url()?;
        let planning_suggest_url = binding.planning_suggest_url()?;
        let token = binding.read_bearer_token(project)?;
        let mut client =
            Self::with_urls_and_token(query_url, command_url, planning_suggest_url, token)?;
        client.binding_tenant_id = binding.tenant_id.clone();
        client.binding_project_id = binding.project_id.clone();
        client.binding_actor_id = binding.actor_id.clone();
        client.binding_client_id = binding.client_id.clone();
        Ok(client)
    }

    pub(super) fn with_urls_and_token(
        query_url: Url,
        command_url: Url,
        planning_suggest_url: Url,
        token: String,
    ) -> CliResult<Self> {
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| Error::InvalidInput("invalid Team Bearer credential".into()))?;
        authorization.set_sensitive(true);
        Ok(Self {
            query_url,
            command_url,
            planning_suggest_url,
            token,
            authorization,
            agent: agent(effective_timeout()),
            capabilities_cache: RefCell::new(None),
            binding_tenant_id: None,
            binding_project_id: None,
            binding_actor_id: None,
            binding_client_id: None,
        })
    }

    pub(super) fn negotiate_capabilities(&self) -> CliResult<TeamServerCapabilities> {
        if let Some(cached) = self.capabilities_cache.borrow().clone() {
            return Ok(cached);
        }
        let raw = self.query(&QueryRequest::new("capabilities"))?;
        let caps = parse_capabilities(&raw);
        *self.capabilities_cache.borrow_mut() = Some(caps.clone());
        Ok(caps)
    }

    pub(super) fn inspect_command(
        &self,
        request_id: &str,
        work_id: &str,
        workstream_id: Option<&str>,
    ) -> CliResult<Value> {
        let mut payload = json!({
            "protocol_version": 1,
            "op": "command.inspect",
            "request_id": request_id,
            "work_id": work_id,
        });
        if let Some(ws) = workstream_id.filter(|s| !s.trim().is_empty()) {
            payload["workstream_id"] = json!(ws);
        }
        self.query_raw(&payload)
    }

    /// Persists a mutating Team command in the durable local outbox BEFORE sending,
    /// handles transient timeouts/503s via `capabilities` + `command.inspect` reconciliation
    /// before any replay, stops immediately and purges shared cache on revocation,
    /// and caches committed receipts locally.
    pub(super) fn execute_command_with_outbox(
        &self,
        cmd: &Value,
        ctx: Option<&OutboxContext<'_>>,
    ) -> CliResult<Value> {
        let Some(ctx) = ctx else {
            return self.execute_stateless_with_inspect_retry(cmd);
        };
        let req_id = cmd["request_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| Error::InvalidInput("Team command requires request_id".into()))?;
        let op = cmd["op"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| Error::InvalidInput("Team command requires op".into()))?;

        // 1. Pre-send persistence (atomic, idempotent for identical payload).
        let expected_versions = json!({
            "project_revision": cmd.get("expected_project_revision").cloned().unwrap_or(Value::Null),
            "authority_version": cmd.get("expected_authority_version").cloned().unwrap_or(Value::Null),
            "ownership_version": cmd.get("expected_ownership_version").cloned().unwrap_or(Value::Null),
            "session_version": cmd.pointer("/args/expected_session_version").cloned().unwrap_or(Value::Null),
        });
        let draft = OutboxEntryDraft {
            request_id: req_id.to_owned(),
            project_key: ctx.project_key.to_owned(),
            actor_id: ctx.actor_id.map(str::to_owned),
            client_id: ctx.client_id.map(str::to_owned),
            work_id: ctx.work_id.to_owned(),
            session_id: ctx.session_id.map(str::to_owned),
            op: op.to_owned(),
            semantic_summary: ctx.semantic_summary.to_owned(),
            payload: cmd.clone(),
            expected_versions,
            ttl_ms: None,
        };
        let entry = ctx.store.enqueue_outbox(&draft).map_err(|err| match err {
            OutboxEnqueueError::OutboxFull(full) => CliFailure::client(
                "OutboxFull",
                "Local Team outbox is full; reconcile pending commands with `awr team sync-outbox` before issuing new side effects.",
                serde_json::to_value(full).unwrap_or_else(|_| json!({})),
            ),
            OutboxEnqueueError::Store(e) => e.into(),
        })?;

        // 2. If this request_id already has a cached committed receipt (same payload verified above),
        // return it without sending a duplicate command.
        if entry.state == OutboxState::Committed {
            if let Some(cached) = ctx.store.get_cached_receipt(req_id)? {
                if let Ok(receipt) = serde_json::from_str::<Value>(&cached.receipt_json) {
                    return Ok(json!({
                        "ok": true,
                        "replayed": true,
                        "cached_receipt": true,
                        "receipt": receipt,
                    }));
                }
            }
        }

        self.send_persisted_entry(&entry, ctx.store, ctx.workstream_id, false)
    }

    /// Reconciles one persisted outbox entry: checks TTL, queries `command.inspect` before any
    /// replay, commits reconciled receipts, handles revocation purge, or replays with bounded backoff.
    pub(super) fn reconcile_outbox_entry(
        &self,
        entry: &OutboxEntry,
        store: &LocalCompanionStore,
    ) -> CliResult<Value> {
        let payload: Value = serde_json::from_str(&entry.payload_json)
            .map_err(|e| Error::Storage(format!("corrupt outbox payload JSON: {e}")))?;
        let workstream_id = payload
            .get("workstream_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.send_persisted_entry(entry, store, workstream_id.as_deref(), true)
    }

    fn send_persisted_entry(
        &self,
        initial_entry: &OutboxEntry,
        store: &LocalCompanionStore,
        workstream_id: Option<&str>,
        always_inspect_first: bool,
    ) -> CliResult<Value> {
        let req_id = initial_entry.request_id.as_str();
        let work_id = initial_entry.work_id.as_str();
        let wire_payload: Value = serde_json::from_str(&initial_entry.payload_json)
            .map_err(|e| Error::Storage(format!("invalid persisted outbox payload: {e}")))?;
        let mut entry = initial_entry.clone();

        for attempt in 0..=MAX_RETRIES {
            let now = now_millis()?;
            if now > entry.expires_at {
                let _ = store.mark_outbox_manual_check(
                    req_id,
                    "outbox entry exceeded TTL; automatic replay stopped",
                );
                return Err(CliFailure::client(
                    "OutboxExpired",
                    "Queued Team command exceeded its TTL and was marked manual_check; inspect remote state before retrying.",
                    json!({
                        "request_id": req_id,
                        "work_id": work_id,
                        "outbox_state": "manual_check",
                    }),
                ));
            }

            // Whenever recovering an in-flight entry, reconciling, or retrying after a timeout/503,
            // ALWAYS inspect before replaying!
            let must_inspect =
                always_inspect_first || attempt > 0 || entry.state == OutboxState::InFlight;
            if must_inspect {
                match self.inspect_before_replay(store, &entry, workstream_id)? {
                    InspectOutcome::Committed(response) => return Ok(response),
                    InspectOutcome::SafeToReplay => {}
                    InspectOutcome::TransientInspectFailure(err) => {
                        if attempt < MAX_RETRIES {
                            let delay = retry_backoff_ms(req_id, attempt);
                            let next_at = now.saturating_add(delay as i64);
                            let _ = store.mark_outbox_retry_scheduled(
                                req_id,
                                next_at,
                                &failure_summary(&err),
                            );
                            std::thread::sleep(Duration::from_millis(delay));
                            continue;
                        }
                        let next_at = now.saturating_add(retry_backoff_ms(req_id, attempt) as i64);
                        let _ = store.mark_outbox_retry_scheduled(
                            req_id,
                            next_at,
                            &failure_summary(&err),
                        );
                        return Err(attach_outbox_details(err, req_id, work_id, "pending"));
                    }
                }
            }

            entry = store.mark_outbox_in_flight(req_id)?;
            match self.command_raw(&wire_payload) {
                Ok(response) => {
                    if entry.op == "execution.report" {
                        super::workflow::confirm_execution_report(store, &wire_payload, &response)?;
                    }
                    let receipt = response.get("receipt").unwrap_or(&response);
                    if response.get("ok") == Some(&Value::Bool(false))
                        || receipt.get("ok") == Some(&Value::Bool(false))
                    {
                        let _ = store.mark_outbox_manual_check(
                            req_id,
                            "Team command returned ok=false in HTTP 200 payload",
                        );
                        return Ok(response);
                    }
                    let rev = extract_revision_value(&response);
                    let _ = store.mark_outbox_committed(
                        req_id,
                        Some(req_id),
                        rev.as_deref(),
                        receipt,
                    )?;
                    return Ok(response);
                }
                Err(failure) => {
                    if entry.op == "session.checkpoint"
                        && let CliFailure::TeamRemote {
                            status: Some(status),
                            ..
                        } = &failure
                    {
                        // Fail closed if this cannot be saved. Revocation handling
                        // must still run even if the local store is unavailable.
                        let _ = store.note_checkpoint_rejection(req_id, *status);
                    }
                    if is_revocation_or_auth_ended(&failure) {
                        return Err(handle_revocation_purge(store, req_id, work_id, failure)?);
                    }
                    if is_transient_transport_or_503(&failure) {
                        if attempt < MAX_RETRIES {
                            let delay = retry_backoff_ms(req_id, attempt);
                            let next_at = now_millis()?.saturating_add(delay as i64);
                            let _ = store.mark_outbox_retry_scheduled(
                                req_id,
                                next_at,
                                &failure_summary(&failure),
                            );
                            std::thread::sleep(Duration::from_millis(delay));
                            continue;
                        }
                        // Final check: the last timed-out attempt may have committed on the server.
                        // Preserve a final manual-check or revocation decision.
                        if let InspectOutcome::Committed(reconciled) =
                            self.inspect_before_replay(store, &entry, workstream_id)?
                        {
                            return Ok(reconciled);
                        }
                        let next_at =
                            now_millis()?.saturating_add(retry_backoff_ms(req_id, attempt) as i64);
                        let _ = store.mark_outbox_retry_scheduled(
                            req_id,
                            next_at,
                            &failure_summary(&failure),
                        );
                        return Err(attach_outbox_details(failure, req_id, work_id, "pending"));
                    }
                    // Non-transient rejection / optimistic-concurrency conflict: stop immediately.
                    let _ = store.mark_outbox_conflict(req_id, &failure_summary(&failure));
                    return Err(failure);
                }
            }
        }

        Err(CliFailure::client(
            "TeamRetryExhausted",
            "Team command retries exhausted; run `awr team sync-outbox` to reconcile.",
            json!({
                "request_id": req_id,
                "work_id": work_id,
                "outbox_state": "pending",
            }),
        ))
    }

    fn inspect_before_replay(
        &self,
        store: &LocalCompanionStore,
        entry: &OutboxEntry,
        workstream_id: Option<&str>,
    ) -> CliResult<InspectOutcome> {
        let req_id = entry.request_id.as_str();
        let work_id = entry.work_id.as_str();

        let caps = match self.negotiate_capabilities() {
            Ok(caps) => caps,
            Err(failure) => {
                if is_revocation_or_auth_ended(&failure) {
                    return Err(handle_revocation_purge(store, req_id, work_id, failure)?);
                }
                if is_transient_transport_or_503(&failure) {
                    return Ok(InspectOutcome::TransientInspectFailure(failure));
                }
                let _ = store.mark_outbox_manual_check(
                    req_id,
                    "could not negotiate server capabilities for command.inspect",
                );
                return Err(CliFailure::client(
                    "TeamInspectUnavailable",
                    "Could not verify idempotent command.inspect support; stopped automatic replay and marked outbox entry manual_check.",
                    json!({
                        "request_id": req_id,
                        "work_id": work_id,
                        "outbox_state": "manual_check",
                    }),
                ));
            }
        };

        if !caps.supports_command_inspect {
            // Server does not advertise idempotent command.inspect: fall back to a read-only
            // observation rather than blindly replaying a potentially committed mutation.
            let readonly_check = self.readonly_confirmation_fallback(entry, workstream_id);
            let _ = store.mark_outbox_manual_check(
                req_id,
                "server does not advertise command.inspect; blind replay blocked",
            );
            return Err(CliFailure::client(
                "TeamInspectUnsupported",
                "Team server does not advertise idempotent command.inspect; performed read-only check instead of blind replay and marked entry manual_check.",
                json!({
                    "request_id": req_id,
                    "work_id": work_id,
                    "outbox_state": "manual_check",
                    "readonly_confirmation": readonly_check,
                }),
            ));
        }

        let inspected = match self.inspect_command(req_id, work_id, workstream_id) {
            Ok(val) => val,
            Err(failure) => {
                if is_revocation_or_auth_ended(&failure) {
                    return Err(handle_revocation_purge(store, req_id, work_id, failure)?);
                }
                if is_transient_transport_or_503(&failure) {
                    return Ok(InspectOutcome::TransientInspectFailure(failure));
                }
                let _ = store.mark_outbox_manual_check(req_id, &failure_summary(&failure));
                return Err(attach_outbox_details(
                    failure,
                    req_id,
                    work_id,
                    "manual_check",
                ));
            }
        };

        let state = inspected
            .pointer("/data/state")
            .or_else(|| inspected.get("state"))
            .and_then(Value::as_str);
        match state {
            Some("committed") => {
                let payload_val = serde_json::from_str::<Value>(&entry.payload_json).ok();
                let expected_actor = entry
                    .actor_id
                    .as_deref()
                    .or(self.binding_actor_id.as_deref())
                    .or_else(|| caps_identity_field(&caps.raw, "actor_id"));
                let expected_client = entry
                    .client_id
                    .as_deref()
                    .or(self.binding_client_id.as_deref())
                    .or_else(|| caps_identity_field(&caps.raw, "client_id"));
                let effective_tenant = self
                    .binding_tenant_id
                    .as_deref()
                    .or_else(|| caps_identity_field(&caps.raw, "tenant_id"));
                let effective_project = self
                    .binding_project_id
                    .as_deref()
                    .or_else(|| caps_identity_field(&caps.raw, "project_id"));
                match verify_committed_inspect_receipt(
                    &inspected,
                    req_id,
                    &entry.op,
                    work_id,
                    workstream_id,
                    expected_actor,
                    expected_client,
                    Some(&entry.payload_hash),
                    payload_val.as_ref(),
                    effective_tenant,
                    effective_project,
                ) {
                    Ok(receipt) => {
                        if entry.op == "execution.report" {
                            let command = payload_val.as_ref().ok_or_else(|| {
                                Error::Storage("Invalid queued execution report".into())
                            })?;
                            super::workflow::confirm_execution_report(
                                store,
                                command,
                                &inspected["data"],
                            )?;
                        }
                        let rev = extract_revision_value(&receipt)
                            .or_else(|| extract_revision_value(&inspected));
                        let _ = store.mark_outbox_committed(
                            req_id,
                            Some(req_id),
                            rev.as_deref(),
                            &receipt,
                        )?;
                        Ok(InspectOutcome::Committed(json!({
                            "ok": true,
                            "replayed": true,
                            "reconciled": true,
                            "reconcile_state": "committed",
                            "receipt": receipt,
                        })))
                    }
                    Err(reason) => {
                        let diag = format!(
                            "command.inspect returned committed, but receipt verification failed: {reason}"
                        );
                        let _ = store.mark_outbox_manual_check(req_id, &diag);
                        Err(CliFailure::client(
                            "TeamReceiptVerificationFailed",
                            "Team command.inspect receipt did not match local pending command intent; stopped replay and preserved unsent draft as manual_check.",
                            json!({
                                "request_id": req_id,
                                "work_id": work_id,
                                "expected_op": entry.op,
                                "inspect_state": "committed",
                                "verification_error": reason,
                                "outbox_state": "manual_check",
                                "draft_preserved": true,
                            }),
                        ))
                    }
                }
            }
            Some("committed_by_other_client") => {
                let data = inspected
                    .get("data")
                    .filter(|v| v.is_object())
                    .unwrap_or(&inspected);
                let remote_op = data.get("op").and_then(Value::as_str);
                let remote_work_id = data.get("work_id").and_then(Value::as_str);
                let remote_rev = extract_revision_value(data);
                let replayable = data.get("replayable_by_caller").and_then(Value::as_bool);
                let diag = format!(
                    "command.inspect returned committed_by_other_client (remote_op={remote_op:?}, local_op={}, replayable_by_caller={replayable:?}); lacking same-client payload proof, stopped replay and preserved unsent draft as manual_check",
                    entry.op
                );
                let _ = store.mark_outbox_manual_check(req_id, &diag);
                Err(CliFailure::client(
                    "TeamReceiptCommittedByOtherClient",
                    "Another client committed this request_id without same-client payload proof (replayable_by_caller=false); stopped automatic replay and preserved the local unsent draft as manual_check.",
                    json!({
                        "request_id": req_id,
                        "work_id": work_id,
                        "expected_op": entry.op,
                        "remote_op": remote_op,
                        "remote_work_id": remote_work_id,
                        "committed_project_revision": remote_rev,
                        "replayable_by_caller": replayable,
                        "epoch_matches_current": data.get("epoch_matches_current").cloned().unwrap_or(Value::Null),
                        "ownership_matches_current": data.get("ownership_matches_current").cloned().unwrap_or(Value::Null),
                        "inspect_state": "committed_by_other_client",
                        "outbox_state": "manual_check",
                        "draft_preserved": true,
                    }),
                ))
            }
            Some("expired") => {
                let _ = store.mark_outbox_manual_check(
                    req_id,
                    "command.inspect returned expired; automatic replay stopped",
                );
                Err(CliFailure::client(
                    "TeamReceiptExpired",
                    "Server reported command receipt expired; stopped automatic replay and marked entry manual_check.",
                    json!({
                        "request_id": req_id,
                        "work_id": work_id,
                        "outbox_state": "manual_check",
                    }),
                ))
            }
            Some("unknown") => Ok(InspectOutcome::SafeToReplay),
            other => {
                let _ = store.mark_outbox_manual_check(
                    req_id,
                    &format!("ambiguous command.inspect state: {other:?}"),
                );
                Err(CliFailure::client(
                    "TeamInspectAmbiguous",
                    "command.inspect returned an unrecognized state; stopped automatic replay and marked entry manual_check.",
                    json!({
                        "request_id": req_id,
                        "work_id": work_id,
                        "inspect_state": other,
                        "outbox_state": "manual_check",
                    }),
                ))
            }
        }
    }

    fn readonly_confirmation_fallback(
        &self,
        entry: &OutboxEntry,
        workstream_id: Option<&str>,
    ) -> Value {
        let mut query = if let Some(sid) = &entry.session_id {
            json!({
                "protocol_version": 1,
                "op": "session.inspect",
                "work_id": entry.work_id,
                "session_id": sid,
            })
        } else {
            json!({
                "protocol_version": 1,
                "op": "work.observe",
                "work_id": entry.work_id,
            })
        };
        if let Some(ws) = workstream_id.filter(|s| !s.trim().is_empty()) {
            query["workstream_id"] = json!(ws);
        }
        match self.query_raw(&query) {
            Ok(val) => json!({"ok": true, "op": query["op"], "observed": val}),
            Err(err) => json!({"ok": false, "op": query["op"], "error": failure_summary(&err)}),
        }
    }

    fn execute_stateless_with_inspect_retry(&self, cmd: &Value) -> CliResult<Value> {
        let req_id = cmd.get("request_id").and_then(Value::as_str);
        let work_id = cmd.get("work_id").and_then(Value::as_str);
        let workstream_id = cmd.get("workstream_id").and_then(Value::as_str);
        for attempt in 0..=MAX_RETRIES {
            if attempt > 0 {
                let (Some(rid), Some(wid)) = (req_id, work_id) else {
                    break;
                };
                let caps = self.negotiate_capabilities()?;
                if !caps.supports_command_inspect {
                    return Err(CliFailure::client(
                        "TeamInspectUnsupported",
                        "Team server does not advertise idempotent command.inspect; refusing blind replay.",
                        json!({"request_id": rid, "work_id": wid}),
                    ));
                }
                let inspected = self.inspect_command(rid, wid, workstream_id)?;
                let state = inspected
                    .pointer("/data/state")
                    .or_else(|| inspected.get("state"))
                    .and_then(Value::as_str);
                match state {
                    Some("committed") => {
                        let expected_op = cmd.get("op").and_then(Value::as_str).unwrap_or("");
                        let expected_actor = self
                            .binding_actor_id
                            .as_deref()
                            .or_else(|| caps_identity_field(&caps.raw, "actor_id"));
                        let expected_client = self
                            .binding_client_id
                            .as_deref()
                            .or_else(|| caps_identity_field(&caps.raw, "client_id"));
                        let effective_tenant = self
                            .binding_tenant_id
                            .as_deref()
                            .or_else(|| caps_identity_field(&caps.raw, "tenant_id"));
                        let effective_project = self
                            .binding_project_id
                            .as_deref()
                            .or_else(|| caps_identity_field(&caps.raw, "project_id"));
                        match verify_committed_inspect_receipt(
                            &inspected,
                            rid,
                            expected_op,
                            wid,
                            workstream_id,
                            expected_actor,
                            expected_client,
                            None,
                            Some(cmd),
                            effective_tenant,
                            effective_project,
                        ) {
                            Ok(receipt) => {
                                return Ok(json!({
                                    "ok": true,
                                    "replayed": true,
                                    "reconciled": true,
                                    "reconcile_state": "committed",
                                    "receipt": receipt,
                                }));
                            }
                            Err(reason) => {
                                return Err(CliFailure::client(
                                    "TeamReceiptVerificationFailed",
                                    "Team command.inspect receipt did not match local pending command intent; refusing automatic reconciliation.",
                                    json!({
                                        "request_id": rid,
                                        "work_id": wid,
                                        "expected_op": expected_op,
                                        "inspect_state": "committed",
                                        "verification_error": reason,
                                    }),
                                ));
                            }
                        }
                    }
                    Some("committed_by_other_client") => {
                        let data = inspected
                            .get("data")
                            .filter(|v| v.is_object())
                            .unwrap_or(&inspected);
                        let remote_op = data.get("op").and_then(Value::as_str);
                        return Err(CliFailure::client(
                            "TeamReceiptCommittedByOtherClient",
                            "Another client committed this request_id without same-client payload proof; refusing automatic reconciliation or replay.",
                            json!({
                                "request_id": rid,
                                "work_id": wid,
                                "expected_op": cmd.get("op").and_then(Value::as_str),
                                "remote_op": remote_op,
                                "replayable_by_caller": data.get("replayable_by_caller").cloned().unwrap_or(Value::Null),
                                "inspect_state": "committed_by_other_client",
                            }),
                        ));
                    }
                    Some("unknown") => {}
                    _ => {
                        return Err(CliFailure::client(
                            "TeamReceiptExpired",
                            "command.inspect did not confirm safe replay; inspect remote state before retrying.",
                            json!({"request_id": rid, "work_id": wid, "inspect_state": state}),
                        ));
                    }
                }
            }
            match self.command_raw(cmd) {
                Ok(resp) => return Ok(resp),
                Err(failure) => {
                    if is_revocation_or_auth_ended(&failure)
                        || !is_transient_transport_or_503(&failure)
                    {
                        return Err(failure);
                    }
                    if attempt < MAX_RETRIES {
                        let delay = retry_backoff_ms(req_id.unwrap_or("stateless"), attempt);
                        std::thread::sleep(Duration::from_millis(delay));
                        continue;
                    }
                    return Err(failure);
                }
            }
        }
        self.command_raw(cmd)
    }

    pub(super) fn query(&self, query: &QueryRequest) -> CliResult<Value> {
        let body = serde_json::to_vec(query).expect("query request serializes");
        self.post_json(&self.query_url, &body)
    }

    pub(super) fn query_raw(&self, payload: &Value) -> CliResult<Value> {
        let body = serde_json::to_vec(payload)
            .map_err(|e| Error::InvalidInput(format!("invalid query JSON: {e}")))?;
        self.post_json(&self.query_url, &body)
    }

    pub(super) fn command_raw(&self, payload: &Value) -> CliResult<Value> {
        let body = serde_json::to_vec(payload)
            .map_err(|e| Error::InvalidInput(format!("invalid command JSON: {e}")))?;
        self.post_json(&self.command_url, &body)
    }

    pub(super) fn planning_suggest(&self, payload: &Value) -> CliResult<Value> {
        let body = serde_json::to_vec(payload)
            .map_err(|e| Error::InvalidInput(format!("invalid planning suggest JSON: {e}")))?;
        self.post_json(&self.planning_suggest_url, &body)
    }

    pub(super) fn post_raw_url(&self, url: &Url, payload: &Value) -> CliResult<Value> {
        let body = serde_json::to_vec(payload)
            .map_err(|e| Error::InvalidInput(format!("invalid request JSON: {e}")))?;
        self.post_json(url, &body)
    }

    fn post_json(&self, url: &Url, body: &[u8]) -> CliResult<Value> {
        let request = Request::post(url.as_str())
            .header("Authorization", self.authorization.clone())
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .body(body)
            .map_err(|_| Error::InvalidInput("invalid Team service address or headers".into()))?;
        let response = self.agent.run(request).map_err(transport_error)?;
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            return Err(CliFailure::client(
                "TeamRedirect",
                "Team redirects are not followed; check the remote service base address",
                json!({"http_status":status}),
            ));
        }
        if response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .is_some_and(|n| n > MAX_RESPONSE_BYTES)
        {
            return Err(response_too_large());
        }
        let bytes = response
            .into_body()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_vec()
            .map_err(transport_error)?;
        let parsed = serde_json::from_slice::<Value>(&bytes);
        if status == 200 {
            return parsed.map_err(|_| {
                CliFailure::invalid_team_response("expected a JSON query result", status)
            });
        }
        if (200..300).contains(&status) {
            return Err(CliFailure::invalid_team_response(
                "expected HTTP 200 with a query result",
                status,
            ));
        }
        let mut report = parsed.map_err(|_| CliFailure::client("TeamHttpError",
            "Team service returned a non-JSON HTTP error; check the remote base address and service",
            json!({"http_status":status})))?;
        let valid = report.as_object().is_some_and(|object| {
            object
                .get("code")
                .and_then(Value::as_str)
                .is_some_and(|code| {
                    !code.is_empty() && code.len() <= 128 && !code.chars().any(char::is_control)
                })
                && object.get("message").is_none_or(Value::is_string)
        });
        if !valid {
            return Err(CliFailure::invalid_team_response(
                "invalid Team error object",
                status,
            ));
        }
        redact(&mut report, &self.token);
        Err(CliFailure::remote(report, status))
    }
}

enum InspectOutcome {
    Committed(Value),
    SafeToReplay,
    TransientInspectFailure(CliFailure),
}

const WORKSTREAM_RECEIPT_PROTOCOL: &str = "awr-team-workstream-command-v1";

#[allow(clippy::too_many_arguments)]
fn verify_committed_inspect_receipt(
    inspected: &Value,
    expected_request_id: &str,
    expected_op: &str,
    expected_work_id: &str,
    expected_workstream_id: Option<&str>,
    expected_actor_id: Option<&str>,
    expected_client_id: Option<&str>,
    expected_payload_hash: Option<&str>,
    expected_payload: Option<&Value>,
    binding_tenant_id: Option<&str>,
    binding_project_id: Option<&str>,
) -> std::result::Result<Value, String> {
    let data = inspected
        .get("data")
        .filter(|v| v.is_object())
        .unwrap_or(inspected);

    if data.get("replayable_by_caller").and_then(Value::as_bool) == Some(false) {
        return Err("receipt is marked replayable_by_caller=false".into());
    }
    if data.get("epoch_matches_current").and_then(Value::as_bool) == Some(false) {
        return Err("receipt coordinator epoch does not match current epoch".into());
    }
    if data
        .get("ownership_matches_current")
        .and_then(Value::as_bool)
        == Some(false)
    {
        return Err("receipt ownership version does not match current ownership".into());
    }

    let Some(receipt) = data
        .get("receipt")
        .or_else(|| inspected.get("receipt"))
        .filter(|v| v.is_object())
    else {
        return Err("committed inspect response is missing a verifiable receipt object".into());
    };

    let actual_req_id = receipt
        .get("request_id")
        .or_else(|| data.get("request_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "receipt is missing request_id".to_owned())?;
    if actual_req_id != expected_request_id {
        return Err(format!(
            "receipt request_id `{actual_req_id}` does not match local `{expected_request_id}`"
        ));
    }

    let actual_op = receipt
        .get("op")
        .or_else(|| data.get("op"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "receipt is missing op".to_owned())?;
    if actual_op != expected_op {
        return Err(format!(
            "receipt op `{actual_op}` does not match local pending op `{expected_op}`"
        ));
    }

    let actual_work_id = receipt
        .get("work_id")
        .or_else(|| data.get("work_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "receipt is missing work_id".to_owned())?;
    if actual_work_id != expected_work_id {
        return Err(format!(
            "receipt work_id `{actual_work_id}` does not match local `{expected_work_id}`"
        ));
    }

    if let Some(exp_ws) = expected_workstream_id.filter(|s| !s.trim().is_empty())
        && let Some(actual_ws) = receipt
            .get("workstream_id")
            .or_else(|| data.get("workstream_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        && actual_ws != exp_ws
    {
        return Err(format!(
            "receipt workstream_id `{actual_ws}` does not match local `{exp_ws}`"
        ));
    }

    if let Some(exp_contract) = expected_payload
        .and_then(|p| p.get("expected_contract_hash"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        && let Some(actual_contract) = receipt
            .get("contract_hash")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        && actual_contract != exp_contract
    {
        return Err(format!(
            "receipt contract_hash `{actual_contract}` does not match local `{exp_contract}`"
        ));
    }

    if let Some(exp_actor) = expected_actor_id.filter(|s| !s.trim().is_empty())
        && let Some(actual_actor) = receipt
            .get("actor_id")
            .or_else(|| data.get("actor_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        && actual_actor != exp_actor
    {
        return Err(format!(
            "receipt actor_id `{actual_actor}` does not match local `{exp_actor}`"
        ));
    }

    if let Some(exp_client) = expected_client_id.filter(|s| !s.trim().is_empty())
        && let Some(actual_client) = receipt
            .get("client_id")
            .or_else(|| data.get("client_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        && actual_client != exp_client
    {
        return Err(format!(
            "receipt client_id `{actual_client}` does not match local `{exp_client}`"
        ));
    }

    if let Some(actual_hash) = receipt
        .get("request_hash")
        .or_else(|| data.get("request_hash"))
        .or_else(|| receipt.get("payload_hash"))
        .or_else(|| data.get("payload_hash"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let mut allowed_hashes: Vec<String> = Vec::new();
        if let Some(local_hash) = expected_payload_hash.filter(|s| !s.trim().is_empty()) {
            allowed_hashes.push(local_hash.to_owned());
        }
        if let Some(payload) = expected_payload {
            if let Ok(h) = awr_team::request_hash(payload) {
                allowed_hashes.push(h);
            }
            if let (Some(tenant), Some(project), Some(actor), Some(client)) = (
                binding_tenant_id,
                binding_project_id,
                expected_actor_id,
                expected_client_id,
            ) && let Ok(server_hash) = awr_team::request_hash(&json!({
                "protocol": WORKSTREAM_RECEIPT_PROTOCOL,
                "tenant": tenant,
                "project": project,
                "actor": actor,
                "client": client,
                "command": payload,
            })) {
                allowed_hashes.push(server_hash);
            }
        }
        if !allowed_hashes
            .iter()
            .any(|expected| expected.eq_ignore_ascii_case(actual_hash.trim()))
        {
            if binding_tenant_id.is_none() || binding_project_id.is_none() {
                return Err(format!(
                    "cannot verify server-salted request_hash `{actual_hash}` without trusted tenant_id/project_id; run `awr team join --force` or upgrade server capabilities"
                ));
            }
            return Err(format!(
                "receipt request_hash `{actual_hash}` does not match local pending command intent digest"
            ));
        }
    }

    Ok(receipt.clone())
}

fn caps_identity_field<'a>(caps: &'a Value, field: &str) -> Option<&'a str> {
    caps.pointer(&format!("/identity/{field}"))
        .or_else(|| caps.get(field))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
}

pub(super) fn parse_capabilities(raw: &Value) -> TeamServerCapabilities {
    let supports_receipt_contract = raw
        .get("receipt_contract")
        .is_some_and(|v| !v.is_null() && *v != Value::Bool(false));
    let supports_command_inspect = supports_receipt_contract
        || raw.get("command_status_query").and_then(Value::as_str) == Some("command.inspect")
        || raw
            .get("queries")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|q| q == "command.inspect"));
    TeamServerCapabilities {
        supports_command_inspect,
        supports_receipt_contract,
        raw: raw.clone(),
    }
}

pub(super) fn retry_backoff_ms(request_id: &str, attempt: u32) -> u64 {
    let base_ms = std::env::var("AWR_TEAM_RETRY_BASE_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|v| v.clamp(1, 5_000))
        .unwrap_or(200);
    let exp = base_ms.saturating_mul(1u64 << attempt.min(5)).min(5_000);
    let digest = Sha256::digest(format!("{request_id}:{attempt}").as_bytes());
    let jitter_window = (exp / 4).max(1);
    let jitter = u16::from_be_bytes([digest[0], digest[1]]) as u64 % jitter_window;
    exp.saturating_add(jitter)
}

pub(super) fn is_transient_transport_or_503(failure: &CliFailure) -> bool {
    match failure {
        CliFailure::TeamRemote {
            report,
            status: None,
        } => matches!(
            report.get("code").and_then(Value::as_str),
            Some("TeamTimeout" | "TeamTransport")
        ),
        CliFailure::TeamRemote {
            status: Some(status),
            ..
        } => matches!(*status, 429 | 502 | 503 | 504),
        CliFailure::Local(_) => false,
    }
}

pub(super) fn is_revocation_or_auth_ended(failure: &CliFailure) -> bool {
    match failure {
        CliFailure::TeamRemote {
            report,
            status: Some(401 | 403),
        } => {
            let _ = report;
            true
        }
        CliFailure::TeamRemote { report, .. } => matches!(
            report.get("code").and_then(Value::as_str),
            Some(
                "AgentAuthorizationExpired"
                    | "Forbidden"
                    | "Unauthorized"
                    | "AccessRevoked"
                    | "AuthorizationRevoked"
            )
        ),
        CliFailure::Local(_) => false,
    }
}

fn failure_summary(failure: &CliFailure) -> String {
    match failure {
        CliFailure::Local(e) => format!("{}: {}", e.code(), e),
        CliFailure::TeamRemote { report, status } => {
            let code = report
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("TeamRemoteError");
            let msg = report
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("remote error");
            match status {
                Some(s) => format!("{code} (HTTP {s}): {msg}"),
                None => format!("{code}: {msg}"),
            }
        }
    }
}

fn handle_revocation_purge(
    store: &LocalCompanionStore,
    req_id: &str,
    work_id: &str,
    original: CliFailure,
) -> awr_core::Result<CliFailure> {
    let purge = store.purge_current_profile_on_revocation()?;
    Ok(CliFailure::client(
        "TeamAccessRevoked",
        "Team access ended (authorization revoked or expired). Automatic retries stopped and cached shared receipts were cleared; local private drafts were preserved unsent.",
        json!({
            "request_id": req_id,
            "work_id": work_id,
            "access_revoked": true,
            "revoked_outbox_count": purge.revoked_outbox_count,
            "deleted_receipt_count": purge.deleted_receipt_count,
            "preserved_notes_count": purge.preserved_notes_count,
            "original_error": failure_summary(&original),
        }),
    ))
}

fn attach_outbox_details(
    mut failure: CliFailure,
    req_id: &str,
    work_id: &str,
    outbox_state: &str,
) -> CliFailure {
    if let CliFailure::TeamRemote { report, .. } = &mut failure {
        if !report.get("details").is_some_and(Value::is_object) {
            report["details"] = json!({});
        }
        report["details"]["request_id"] = json!(req_id);
        report["details"]["work"] = json!(work_id);
        report["details"]["outbox_state"] = json!(outbox_state);
    }
    failure
}

fn extract_revision_value(value: &Value) -> Option<String> {
    for ptr in [
        "/receipt/committed_project_revision",
        "/committed_project_revision",
        "/receipt/project_revision",
        "/project_revision",
    ] {
        if let Some(v) = value.pointer(ptr) {
            if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                return Some(s.to_owned());
            }
            if let Some(n) = v.as_u64() {
                return Some(n.to_string());
            }
        }
    }
    None
}

fn effective_timeout() -> Duration {
    std::env::var("AWR_TEAM_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|ms| Duration::from_millis(ms.clamp(100, TIMEOUT.as_millis() as u64)))
        .unwrap_or(TIMEOUT)
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(timeout))
        .user_agent(concat!("awr/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn query_url(profile: &RemoteProfile) -> awr_core::Result<Url> {
    service_url(profile, "query")
}

fn command_url(profile: &RemoteProfile) -> awr_core::Result<Url> {
    service_url(profile, "command")
}

fn planning_suggest_url(profile: &RemoteProfile) -> awr_core::Result<Url> {
    service_url(profile, "planning/suggest")
}

fn service_url(profile: &RemoteProfile, endpoint: &str) -> awr_core::Result<Url> {
    profile.validate().map_err(crate::remote::team_err)?;
    if matches!(profile.project_key.as_str(), "." | "..") {
        return Err(Error::InvalidInput(
            "project key cannot be a URL dot segment".into(),
        ));
    }
    let mut url = Url::parse(&profile.endpoint)
        .map_err(|_| Error::InvalidInput("invalid Team service base address".into()))?;
    let prefix = url.path().trim_end_matches('/').to_owned();
    url.set_path(&prefix);
    let mut segments = url
        .path_segments_mut()
        .map_err(|_| Error::InvalidInput("invalid Team service base path".into()))?;
    segments
        .pop_if_empty()
        .extend(["v1", "projects", &profile.project_key]);
    for segment in endpoint.split('/').filter(|s| !s.is_empty()) {
        segments.push(segment);
    }
    drop(segments);
    Ok(url)
}

fn response_too_large() -> CliFailure {
    CliFailure::client(
        "TeamResponseTooLarge",
        "Team response exceeds the client transport limit",
        json!({"limit_bytes":MAX_RESPONSE_BYTES}),
    )
}

fn transport_error(error: ureq::Error) -> CliFailure {
    match error {
        ureq::Error::Timeout(_) => CliFailure::client(
            "TeamTimeout",
            "Team query timed out",
            json!({"timeout_seconds":TIMEOUT.as_secs()}),
        ),
        ureq::Error::BodyExceedsLimit(_) => response_too_large(),
        error => {
            let reason = match error {
                ureq::Error::HostNotFound => "dns",
                ureq::Error::Tls(_) | ureq::Error::Rustls(_) => "tls",
                ureq::Error::Io(_) => "io",
                ureq::Error::Protocol(_) => "http_protocol",
                _ => "connection",
            };
            CliFailure::client(
                "TeamTransport",
                "could not complete the Team query; check the service and remote configuration",
                json!({"reason":reason}),
            )
        }
    }
}

fn redact(value: &mut Value, token: &str) {
    match value {
        Value::String(text) => *text = text.replace(token, "[redacted]"),
        Value::Array(items) => items.iter_mut().for_each(|v| redact(v, token)),
        Value::Object(object) => {
            // Also guard unexpected diagnostic keys that reflect a credential.
            *object = std::mem::take(object)
                .into_iter()
                .map(|(key, mut value)| {
                    redact(&mut value, token);
                    (key.replace(token, "[redacted]"), value)
                })
                .collect();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_addresses_preserve_prefixes_and_encode_one_alias_segment() {
        let mut profile = RemoteProfile {
            name: "test".into(),
            endpoint: String::new(),
            project_key: "demo".into(),
            credential_env: "AWR_TEST_TOKEN".into(),
            protocol_version: 1,
        };
        for (base, path) in [
            ("https://example.invalid", "/v1/projects/demo/query"),
            (
                "https://example.invalid/awr///",
                "/awr/v1/projects/demo/query",
            ),
            (
                "https://example.invalid/proxy//a%20b/",
                "/proxy//a%20b/v1/projects/demo/query",
            ),
            ("https://example.invalid/mcp", "/mcp/v1/projects/demo/query"),
        ] {
            profile.endpoint = base.into();
            assert_eq!(query_url(&profile).unwrap().path(), path);
        }
        profile.endpoint = "https://example.invalid/awr/".into();
        profile.project_key = "a/b c%2f中文".into();
        assert_eq!(
            query_url(&profile).unwrap().path(),
            "/awr/v1/projects/a%2Fb%20c%252f%E4%B8%AD%E6%96%87/query"
        );
        assert_eq!(
            planning_suggest_url(&profile).unwrap().path(),
            "/awr/v1/projects/a%2Fb%20c%252f%E4%B8%AD%E6%96%87/planning/suggest"
        );
        for alias in [".", ".."] {
            profile.project_key = alias.into();
            assert!(query_url(&profile).is_err());
        }
        assert_eq!(agent(TIMEOUT).config().max_redirects(), 0);
        assert_eq!(TIMEOUT, Duration::from_secs(35));
    }

    #[test]
    fn the_global_deadline_applies_while_reading_a_response_body() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (release, held_body) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            assert!(socket.read(&mut [0; 4096]).unwrap() > 0);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{")
                .unwrap();
            // Hold the incomplete body until the client finishes, with a bounded failure path.
            let _ = held_body.recv_timeout(Duration::from_secs(5));
        });
        let mut response = agent(Duration::from_secs(1))
            .get(format!("http://{address}"))
            .call()
            .unwrap();
        let error = response.body_mut().read_to_vec().unwrap_err();
        assert!(matches!(error, ureq::Error::Timeout(_)), "{error:?}");
        release.send(()).unwrap();
        server.join().unwrap();
    }
}
