//! On-demand, operation-specific views of the actual MCP tool catalog.
//! This module never supplies project values or relaxes the catalog schema.
use super::*;

pub(super) const TOOL_NAME: &str = "awr_team_input_contract";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ContractError {
    InvalidInput,
    UnknownOperation,
}

pub(super) fn tool() -> Tool {
    let schema = json!({
        "type":"object",
        "additionalProperties":false,
        "required":["protocol_version","tool","op"],
        "properties":{
            "protocol_version":{"type":"integer","const":1},
            "tool":{"type":"string","enum":["awr_team_query","awr_team_command"]},
            "op":{"type":"string","minLength":1,"maxLength":128,
                "description":"An operation advertised by the selected tool's current properties.op.enum."}
        }
    });
    Tool::new(
        TOOL_NAME,
        "Read one compact operation input contract from the current MCP tool catalog. Use this only when current guidance lacks a matching command_base or the operation shape is unclear; it is not an extra step for every call. The response never invents current IDs, versions, digests or material facts: follow its value_sources and refresh real state. It grants no permission, admission, replay or acceptance.",
        schema.as_object().unwrap().clone(),
    )
    .with_annotations(
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
    )
}

pub(super) fn describe(input: &Value, catalog: &[Tool]) -> Result<Value, ContractError> {
    if input.get("protocol_version") != Some(&json!(1))
        || input.as_object().is_none_or(|object| object.len() != 3)
    {
        return Err(ContractError::InvalidInput);
    }
    let tool_name = input
        .get("tool")
        .and_then(Value::as_str)
        .filter(|name| matches!(*name, "awr_team_query" | "awr_team_command"))
        .ok_or(ContractError::InvalidInput)?;
    let op = input
        .get("op")
        .and_then(Value::as_str)
        .filter(|op| !op.is_empty() && op.len() <= 128 && !op.chars().any(char::is_control))
        .ok_or(ContractError::InvalidInput)?;
    let tool = catalog
        .iter()
        .find(|tool| tool.name == tool_name)
        .ok_or(ContractError::InvalidInput)?;
    let schema = Value::Object((*tool.input_schema).clone());
    if !schema["properties"]["op"]["enum"]
        .as_array()
        .is_some_and(|operations| operations.contains(&json!(op)))
    {
        return Err(ContractError::UnknownOperation);
    }
    let projected = project(&schema, op)?;
    let value_sources = value_sources(tool_name, op, &projected);
    let prefer = if op == "work.rework.resolve" {
        "Use one fresh work.admission for the header and open escalation. Only the authorized human can choose and explain a decision."
    } else {
        "If fresh work.prepare guidance contains a matching action.command_base, keep it unchanged and fill only action.caller_slots."
    };
    Ok(json!({
        "protocol":"awr-team-mcp-input-contract-v1",
        "protocol_version":1,
        "tool":tool_name,
        "op":op,
        "schema_source":"current tools/list inputSchema",
        "schema_projection":{"validation_equivalent":true,"omitted_annotations":["description"]},
        "schema":projected,
        "value_sources":value_sources,
        "usage":{
            "when":"Use on demand when a matching fresh command_base is absent or the selected operation shape is unclear.",
            "prefer":prefer,
            "not_required_per_call":true,
            "dynamic_values_included":false,
            "authority_granted":false
        },
        "read_only":true,
        "execution_authorized":false
    }))
}

pub(super) fn public_error(input: &Value) -> Value {
    if describe(input, &super::catalog()) == Err(ContractError::UnknownOperation) {
        return json!({
            "code":"UnsupportedOperation",
            "message":"the operation is not advertised by the selected tool's current catalog",
            "invalid_field":"/op",
            "next_step":"Read tools/list or awr_team_query capabilities, select an advertised operation for this exact tool, then request its contract. Do not substitute a similarly named query or command."
        });
    }
    json!({
        "code":"InvalidInput",
        "message":"input-contract fields or bounds are invalid",
        "next_step":"Send exactly protocol_version=1, tool=awr_team_query or awr_team_command, and one advertised operation name in op."
    })
}

/// Resolve only catalog conditions selected by the fixed operation. The result
/// remains the same schema with inactive operation branches removed.
fn project(schema: &Value, op: &str) -> Result<Value, ContractError> {
    let mut result = schema.clone();
    let op_schema = result["properties"]["op"]
        .as_object_mut()
        .ok_or(ContractError::InvalidInput)?;
    op_schema.remove("enum");
    op_schema.insert("const".into(), json!(op));
    let branches = result
        .as_object_mut()
        .and_then(|object| object.remove("allOf"))
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    let mut active = Vec::new();
    for branch in branches {
        match operation_condition(&branch, op) {
            Some(true) => {
                if let Some(selected) = branch.get("then") {
                    active.push(selected.clone());
                }
            }
            Some(false) => {
                if let Some(selected) = branch.get("else") {
                    active.push(selected.clone());
                }
            }
            None => active.push(branch),
        }
    }
    if !active.is_empty() {
        result["allOf"] = json!(active);
    }
    if schema["properties"]["op"]["enum"]
        .as_array()
        .is_none_or(|operations| !operations.contains(&json!(op)))
    {
        return Err(ContractError::UnknownOperation);
    }
    compact_closed_command_args(&mut result);
    remove_descriptions(&mut result);
    Ok(result)
}

fn operation_condition(branch: &Value, op: &str) -> Option<bool> {
    let condition = branch.get("if")?;
    if !condition["required"]
        .as_array()
        .is_some_and(|required| required.contains(&json!("op")))
    {
        return None;
    }
    let operation = &condition["properties"]["op"];
    if let Some(expected) = operation.get("const") {
        return Some(expected == op);
    }
    operation
        .get("enum")
        .and_then(Value::as_array)
        .map(|operations| operations.contains(&json!(op)))
}

/// A closed operation branch rejects every arg not declared in its own
/// `properties`. Root properties outside that set are therefore unreachable.
/// Keep the branch object constraints, intersect every retained field with its
/// root constraint, and carry over non-conflicting root object constraints.
/// Any shape that does not satisfy these proof conditions stays unmodified.
fn compact_closed_command_args(schema: &mut Value) -> bool {
    let Some(root_args) = schema["properties"].get("args").cloned() else {
        return false;
    };
    let Some(branches) = schema.get("allOf").and_then(Value::as_array) else {
        return false;
    };
    let candidates = branches
        .iter()
        .enumerate()
        .filter_map(|(index, branch)| {
            let object = branch.as_object()?;
            if object.len() != 1 {
                return None;
            }
            let properties = object.get("properties")?.as_object()?;
            if properties.len() != 1 {
                return None;
            }
            let args = properties.get("args")?;
            (args["type"] == "object"
                && args["additionalProperties"] == false
                && args["properties"].is_object())
            .then(|| (index, args.clone()))
        })
        .collect::<Vec<_>>();
    if candidates.len() != 1 {
        return false;
    }
    let (index, branch_args) = candidates.into_iter().next().unwrap();
    let Some(compact) = intersect_closed_args(&root_args, &branch_args) else {
        return false;
    };
    schema["properties"]["args"] = compact;
    let branches = schema["allOf"].as_array_mut().unwrap();
    branches.remove(index);
    if branches.is_empty() {
        schema.as_object_mut().unwrap().remove("allOf");
    }
    true
}

fn intersect_closed_args(root: &Value, branch: &Value) -> Option<Value> {
    let mut root = root.clone();
    let mut branch = branch.clone();
    remove_descriptions(&mut root);
    remove_descriptions(&mut branch);
    let root_object = root.as_object()?;
    let root_properties = root_object.get("properties")?.as_object()?;
    let branch_object = branch.as_object_mut()?;
    // These keywords depend on which sibling schema evaluated a property.
    // Moving them into the closed branch can change that evaluated-property
    // set even when the visible `properties` maps look compatible.
    for keyword in ["patternProperties", "unevaluatedProperties"] {
        if root_object.contains_key(keyword) || branch_object.contains_key(keyword) {
            return None;
        }
    }
    let declared_by_branch = branch_object.get("properties")?.as_object()?;
    let branch_only_field = declared_by_branch
        .keys()
        .any(|name| !root_properties.contains_key(name));
    if branch_only_field
        && root_object
            .get("additionalProperties")
            .is_some_and(|additional| additional != true)
    {
        // In the original intersection, the root rejects or constrains this
        // branch-declared field. Declaring it in a merged schema would exempt
        // it from the root's additionalProperties rule.
        return None;
    }
    let allowed = {
        let branch_properties = branch_object.get_mut("properties")?.as_object_mut()?;
        for (name, branch_field) in branch_properties.iter_mut() {
            if let Some(root_field) = root_properties.get(name)
                && root_field != branch_field
            {
                *branch_field = json!({"allOf":[root_field.clone(),branch_field.clone()]});
            }
        }
        branch_properties.keys().cloned().collect::<Vec<_>>()
    };
    for (key, root_value) in root_object {
        if matches!(key.as_str(), "properties" | "description") {
            continue;
        }
        match branch_object.get(key) {
            None => {
                branch_object.insert(key.clone(), root_value.clone());
            }
            Some(branch_value) if branch_value == root_value => {}
            Some(_) => {
                let mut restricted_root = root.clone();
                restricted_root["properties"] = Value::Object(
                    allowed
                        .iter()
                        .cloned()
                        .filter_map(|name| {
                            root_properties
                                .get(&name)
                                .cloned()
                                .map(|value| (name, value))
                        })
                        .collect(),
                );
                return Some(json!({"allOf":[restricted_root,branch]}));
            }
        }
    }
    Some(branch)
}

pub(super) fn remove_descriptions(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.remove("description");
            for child in object.values_mut() {
                remove_descriptions(child);
            }
        }
        Value::Array(values) => values.iter_mut().for_each(remove_descriptions),
        _ => {}
    }
}

fn required_args(schema: &Value) -> std::collections::BTreeSet<String> {
    let mut fields = std::collections::BTreeSet::new();
    if let Some(required) = schema["properties"]["args"]["required"].as_array() {
        fields.extend(required.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    for branch in schema["allOf"].as_array().into_iter().flatten() {
        if let Some(required) = branch["properties"]["args"]["required"].as_array() {
            fields.extend(required.iter().filter_map(Value::as_str).map(str::to_owned));
        }
    }
    fields
}

fn value_sources(tool: &str, op: &str, schema: &Value) -> Value {
    let fields = required_args(schema);
    let has = |names: &[&str]| names.iter().any(|name| fields.contains(*name));
    let mut sources = Vec::new();
    let mut classified = std::collections::BTreeSet::new();
    if tool == "awr_team_command" && op == "delivery.route.reuse" {
        classified.extend(
            [
                "template_id",
                "template_version",
                "source_connector_version",
                "connector_id",
            ]
            .map(str::to_owned),
        );
        sources.push(json!({
            "fields":["template_id","template_version","source_connector_version"],
            "read_op":"delivery.routes",
            "pointers":{"template_id":"/data/items/*/template_id","template_version":"/data/items/*/template_version",
                "source_connector_version":"/data/items/*/source_connector_version"},
            "freshness":"Select one current template for this exact work; refresh after version or authority changes. Registration may follow settled implementation or review before delivery effects; any selected candidate must match the template resource."
        }));
        sources.push(json!({"fields":["connector_id"],"source":"caller_stable_identifier",
            "rule":"Choose one new project-unique connector name for this task. Preserve it and request_id after an uncertain response; inspect delivery.neutral.outcome before retry."}));
    }
    if tool == "awr_team_command" {
        let header_source = if op == "work.rework.resolve" {
            "work.admission"
        } else {
            "work.prepare"
        };
        sources.push(json!({
            "fields":["workstream_id","work_id","coordinator_epoch","expected_project_revision",
                "expected_authority_version","expected_ownership_version","expected_contract_hash"],
            "read_op":header_source,
            "pointers":{
                "workstream_id":"/workstream_id","work_id":"/data/work_id",
                "coordinator_epoch":"/coordinator_epoch","expected_project_revision":"/project_revision",
                "expected_authority_version":"/authority_version",
                "expected_ownership_version":"/data/ownership_version",
                "expected_contract_hash":"/data/contract_hash"},
            "freshness":"Use one fresh response for the whole header; refresh after related state or authority changes."
        }));
    }
    if op == "work.rework.resolve" {
        classified.extend(["escalation_id", "decision", "note"].map(str::to_owned));
        sources.push(json!({
            "fields":["escalation_id"],"read_op":"work.admission",
            "pointer":"/data/rework_escalation/escalation_id",
            "freshness":"Use the escalation on this work only while data.rework_escalation.status is open and data.can_resolve_rework is true."
        }));
        sources.push(json!({
            "fields":["decision","note"],"source":"authorized_human_decision",
            "read_op":"work.admission","choices":"/data/rework_escalation/choices",
            "rule":"Choose one listed decision and give its reason in note. Only increase_budget permits one more rework. No decision approves the work."
        }));
    }
    if op == "decision.respond" {
        classified.extend(["session_id", "expected_session_version"].map(str::to_owned));
        sources.push(json!({
            "fields":["session_id","expected_session_version"],
            "read_op":"decisions.list",
            "pointers":{"session_id":"/data/items/*/response_session/session_id",
                "expected_session_version":"/data/items/*/response_session/session_version"},
            "navigation":"The question's session_id belongs to the requester. Follow the selected item's response_session.next_query for work.prepare on its work_id. Reuse only your own active session there. If next_command is session.start, start your own session on that work, use the returned session_id and session_version, then refresh work.prepare. No claim is required. Leave other work and its claims unchanged.",
            "freshness":"If response_session is absent, recheck the question, baseline and permission before proceeding. Refresh a changed session with session.inspect on that same work_id."
        }));
    } else if has(&["session_id", "expected_session_version"]) {
        classified.extend(["session_id", "expected_session_version"].map(str::to_owned));
        sources.push(json!({
            "fields":["session_id","expected_session_version"],
            "read_op":"session.inspect",
            "pointers":{"session_id":"/data/items/*/session_id","expected_session_version":"/data/items/*/session_version"},
            "navigation":"Select the actual owned session from work.next or a successful session receipt, then inspect that session.",
            "freshness":"A later successful receipt may advance session_version; reinspect instead of reusing an older value."
        }));
    }
    if fields.contains("context_hash") {
        classified.insert("context_hash".to_owned());
        sources.push(json!({
            "fields":["context_hash"],"read_op":"work.prepare","pointer":"/data/context_hash",
            "freshness":"Use the hash from the context actually consumed. session.inspect context_hash is historical."
        }));
    }
    if has(&["decision_id", "expected_decision_version"]) {
        classified.extend(["decision_id", "expected_decision_version"].map(str::to_owned));
        sources.push(json!({"fields":["decision_id","expected_decision_version"],
            "read_op":"decisions.list",
            "pointers":{"decision_id":"/data/items/*/decision_id","expected_decision_version":"/data/items/*/decision_version"},
            "freshness":"Use the exact question's work_id and current version. Its session_id identifies the requester. Supply your own active session for the same work_id. An answer never grants execution authority or formal acceptance."}));
    }
    if op == "decision.request" {
        classified.extend(
            [
                "request_key",
                "question",
                "impact",
                "allowed_responder_person_ids",
            ]
            .map(str::to_owned),
        );
        sources.push(json!({"fields":["request_key"],"source":"caller_stable_identifier",
            "rule":"Keep the same ordinary-question key and content across reconnects. Inspect decisions.list or command.inspect after an uncertain response before proposing a different question."}));
        sources.push(json!({"fields":["question","impact"],"source":"caller_observed_business_request",
            "rule":"Describe the exact question and its effect on the project in product language. Do not include credentials or raw diagnostics."}));
        sources.push(json!({"fields":["allowed_responder_person_ids"],"source":"current_verified_project_members",
            "rule":"Use explicit person IDs from current responsibility or authorized membership records. Do not derive an identity from a display name or grant permissions through this list."}));
    }
    if matches!(op, "decision.respond" | "decision.cancel") {
        classified.insert("reply".to_owned());
        sources.push(json!({"fields":["reply"],"source":"caller_observed_answer_or_withdrawal",
            "rule":"Answer or withdraw only the exact selected question. General chat consent cannot answer another question. Wait for the service receipt before reporting a confirmed outcome."}));
    }
    if op == "delivery.reopen" {
        classified.extend(
            ["expected_work_version", "expected_completion_id", "reason"].map(str::to_owned),
        );
        sources.push(json!({
            "fields":["expected_work_version","expected_completion_id"],"read_op":"work.prepare",
            "pointers":{"expected_work_version":"/data/runtime/work_version",
                "expected_completion_id":"/data/runtime/selected_completion_id"},
            "freshness":"Use the completed work's current selection and version from the same read as the header. If the selection changed, reassess the correction. For an uncertain result, check command.inspect with the original request_id first."
        }));
        sources.push(json!({
            "fields":["reason"],"source":"caller_observed_business_request",
            "rule":"A supervisor with delivery.finalize must explain what needs correction. Reopening requires new evidence for the work and completed downstream work that follows its current version. Follow each contract’s execution and review requirements. Valid fixed deliveries remain pinned."
        }));
    } else if has(&["expected_responsibility_version", "expected_work_version"]) {
        classified.extend(
            ["expected_responsibility_version", "expected_work_version"].map(str::to_owned),
        );
        sources.push(json!({
            "fields":["expected_responsibility_version","expected_work_version"],
            "read_op":"work.prepare",
            "pointers":{"expected_responsibility_version":"/data/responsibility/version",
                "expected_work_version":"/data/runtime/work_version"},
            "freshness":"Use the current preparation. Only intake may use \"0\" when data.runtime is absent; never default an existing runtime."
        }));
    }
    if has(&[
        "claim_id",
        "expected_fence",
        "expected_lease_version",
        "fence",
        "lease_version",
    ]) {
        classified.extend(
            [
                "claim_id",
                "expected_fence",
                "expected_lease_version",
                "fence",
                "lease_version",
            ]
            .map(str::to_owned),
        );
        sources.push(json!({
            "fields":["claim_id","expected_fence or fence","expected_lease_version or lease_version"],
            "read_op":"claim.inspect",
            "pointers":{"claim_id":"/data/claim_id","fence":"/data/fence","lease_version":"/data/lease_version"},
            "freshness":"Inspect the exact current claim using claim_id plus work_id or session_id. A replayed acquire receipt is not current lease state."
        }));
    }
    if has(&["execution_id", "expected_execution_version"]) {
        classified.extend(["execution_id", "expected_execution_version"].map(str::to_owned));
        sources.push(json!({
            "fields":["execution_id","expected_execution_version"],
            "read_op":"execution.inspect",
            "pointers":{"execution_id":"/data/execution_id","expected_execution_version":"/data/execution_version"},
            "freshness":"Use the exact current execution or its latest successful receipt. Inspection never authorizes execution."
        }));
    }
    if fields.contains("source_snapshot_id") {
        classified.insert("source_snapshot_id".to_owned());
        sources.push(json!({
            "fields":["source_snapshot_id"],"read_op":"work.prepare","pointer":"/source_snapshot_id",
            "freshness":"Use the same fresh preparation as the command header."
        }));
    }
    if op == "execution.prepare" {
        classified.extend(["input_digest", "declared_scope"].map(str::to_owned));
        sources.push(json!({
            "fields":["input_digest","declared_scope"],
            "read_op":"work.prepare",
            "source":"Measure the actual inputs and declare every intended change within the task and claim.",
            "scope_limit":"/data/visible_contract/scope_paths",
            "freshness":super::DELIVERED_TARGET_GUIDANCE
        }));
    }
    if op == "execution.report" {
        classified.insert("observed_paths".to_owned());
        sources.push(json!({
            "fields":["observed_paths","baseline_transition"],
            "source":"Report every actual change during this run, including imported paths and deletions. Compare workspace_before_revision to workspace_after_revision and include uncommitted and transient effects. Optional Git attribution grants no scope exception.",
            "contribution_paths":super::CONTRIBUTION_PATHS,
            "contribution_trees":super::CONTRIBUTION_TREES,
            "freshness":super::DELIVERED_TARGET_GUIDANCE
        }));
    }
    if op == "delivery.candidate.select" {
        classified.extend(["expected_selected_digest", "candidate"].map(str::to_owned));
        sources.push(json!({
            "fields":["expected_selected_digest","candidate"],
            "read_op":"delivery.submission.describe",
            "pointers":{"expected_selected_digest":"/data/stored_selection/binding_digest or null",
                "binding_values":"/data/binding_values","args_schema":"/data/command/args_schema"},
            "material_inputs":"Measure the actual published immutable revision, target precondition, manifest bytes, SHA-256 values and byte lengths; descriptions do not supply those facts.",
            "freshness":super::DELIVERED_TARGET_GUIDANCE
        }));
    }
    if op == "delivery.source.prepare" {
        classified.extend(
            [
                "candidate_digest",
                "expected_selection_version",
                "expected_metadata_revision",
                "expected_source_fingerprint",
            ]
            .map(str::to_owned),
        );
        sources.push(json!({
            "fields":["candidate_digest","expected_selection_version"],
            "read_op":"delivery.submission.describe",
            "pointers":{"candidate_digest":"/data/stored_selection/binding_digest",
                "expected_selection_version":"/data/stored_selection/selection_version"},
            "freshness":"The stored selection must still be current."
        }));
        sources.push(json!({
            "fields":["expected_metadata_revision","expected_source_fingerprint"],
            "read_op":"delivery.source.status",
            "pointers":{"expected_metadata_revision":"/data/metadata_revision",
                "expected_source_fingerprint":"/data/confirmed_fingerprint"},
            "freshness":"Use the current observed source status; unavailable or divergent source is not an inferred fingerprint."
        }));
    }
    if matches!(op, "evidence.submit" | "delivery.evidence.submit") {
        let payload = if op == "evidence.submit" {
            "payload"
        } else {
            "delivery_payload"
        };
        classified.extend(
            [
                payload,
                "dirty_tree",
                "artifact_text",
                "artifact_hex",
                "input_digest",
                "execution_id",
            ]
            .map(str::to_owned),
        );
        sources.push(json!({
            "fields":[payload,"dirty_tree","artifact_text or artifact_hex","input_digest","execution_id"],
            "source":"caller-observed workspace plus the exact current execution",
            "freshness":format!("Submit actual bytes and state. Simulated-member evidence requires the actual execution_id. Do not invent digests or artifact identifiers. For a workspace-settled execution, evidence you want reviewed must declare {payload}.output_digest and store an artifact whose sha256 both equal the output digest the execution reported.")
        }));
        sources.push(json!({
            "fields":[format!("{payload}.check"),format!("{payload}.verified_checks"),format!("{payload}.failed_checks")],
            "read_op":"work.prepare",
            "pointer":"/data/published_contract/verification_requirements",
            "source":"Match names to the actual verification record for this execution and artifact. Never infer results from the requirements.",
            "rule":verification_guidance(payload),
            "freshness":"If only the name was omitted, append evidence for the same verified output with a new request_id. If the original response is uncertain, use command.inspect first. Reverify changed output before a new review."
        }));
    }
    if op == "delivery.evidence.submit" {
        sources.push(json!({
            "fields":["delivery_payload.delivery_candidate_digest"],
            "source":"successful delivery.candidate.select receipt",
            "pointer":"/receipt/data/candidate_digest",
            "freshness":"Bind the exact selected candidate; reselect changed material before new evidence."
        }));
    }
    if matches!(op, "review.open" | "delivery.submit_and_request_review") {
        classified.insert("evidence_id".to_owned());
        sources.push(json!({
            "fields":["evidence_id"],"source":"successful evidence submission receipt",
            "pointer":"/receipt/data/evidence_id",
            "freshness":"Use the primary evidence under review, then refresh the session version. Do not resend the evidence payload as review args. Evidence from the executor of a workspace-settled execution is refused here, with the failing reasons, unless its declared output digest and stored artifact sha256 both equal the output the execution reported."
        }));
    }
    if matches!(op, "review.accept" | "review.return" | "review.decide") {
        sources.push(json!({
            "fields":["findings[].criterion_ref","findings[].rule_ref"],
            "read_op":"work.prepare",
            "pointers":{
                "criterion_ref":"/data/finding_references/acceptance/*",
                "rule_ref":"/data/finding_references/hard_rules/*"
            },
            "freshness":"Use a non-null reference at the same index as the matching data.published_contract entry in this response. Refresh after changes. Otherwise quote one exact entry of at most 2048 UTF-8 bytes in criterion or rule. Never send both forms for the same field. Explain the issue in summary and counterexample."
        }));
    }
    if matches!(
        op,
        "execution.report"
            | "evidence.submit"
            | "delivery.evidence.submit"
            | "review.open"
            | "delivery.submit_and_request_review"
    ) {
        let fields = match op {
            "execution.report" => json!(["output_digest"]),
            "evidence.submit" | "delivery.evidence.submit" => {
                json!(["artifact_text or artifact_hex"])
            }
            _ => json!(["evidence_id"]),
        };
        sources.push(json!({
            "fields":fields,
            "source":"For Git review, ensure the independent reviewer can obtain the exact commit from an authorized source or a safe, verifiable bundle. A local SHA alone cannot supply the object. Never send credentials or update the shared target to make a review possible."
        }));
    }
    if tool == "awr_team_query" && op == "claim.inspect" {
        sources.push(json!({
            "fields":["claim_id","work_id or session_id"],
            "source":"the selected work/session navigation and the actual claim receipt",
            "freshness":"Both the record selector and a work-or-session selector are required; inspection grants no execution authority."
        }));
    }
    if tool == "awr_team_query" && op == "decisions.list" {
        sources.push(json!({
            "fields":["work_id","decision_id"],
            "source":"optional selectors from the persisted question",
            "navigation":"Omit work_id to find questions across authorized work. For decision.respond use the selected item's response_session and its work_id. The item's session_id identifies the requester."
        }));
    }
    if op == "handoff.propose" {
        classified.extend(["handoff_id", "kind"].map(str::to_owned));
        sources.push(json!({
            "fields":["kind","to_person_name","to_person_id"],
            "source":"the intended transfer and recipient",
            "rule":"Supply exactly one recipient. Use to_person_name for an exact member name or to_person_id for a known person ID. Do not guess an ID from an agent account. If no unique eligible recipient is confirmed, clarify the recipient before proceeding. The receiver must inspect and accept."
        }));
        sources.push(json!({
            "fields":["handoff_id"],
            "source_type":"new_request_identity",
            "rule":"Create one new stable handoff identifier for this proposal and retain it for its receipts. It is not a material fact and must not be copied from examples or another handoff."
        }));
    }
    if matches!(
        op,
        "handoff.inspect"
            | "handoff.accept"
            | "handoff.reject"
            | "handoff.cancel"
            | "handoff.timeout"
    ) {
        classified.extend(["handoff_id", "expected_handoff_version"].map(str::to_owned));
        sources.push(json!({
            "fields":["handoff_id","expected_handoff_version"],
            "source":"successful handoff.propose receipt, refreshed by the latest successful handoff.inspect receipt",
            "pointers":{"handoff_id":"/receipt/data/handoff_id","expected_handoff_version":"/receipt/data/version"},
            "freshness":"Use the latest receipt for this exact handoff. A proposal or inspection of another handoff is not a selector."
        }));
    }
    if op == "handoff.accept" {
        classified.extend(
            [
                "inspection_request_id",
                "acceptor_person_id",
                "successor_execution",
            ]
            .map(str::to_owned),
        );
        sources.push(json!({
            "fields":["inspection_request_id","acceptor_person_id","successor_execution"],
            "source":"the same authenticated member/client/session's successful handoff.inspect receipt",
            "pointers":{"inspection_request_id":"/receipt/data/inspection_request_id","acceptor_person_id":"/receipt/data/consumption/member_person_id","successor_execution":"/receipt/data/consumption/execution_instance"},
            "freshness":"Reinspect after package, session, authority, fence or related work changes; the read-only query catalog is not a consumption receipt."
        }));
        sources.push(json!({
            "fields":["expected_current_fence"],
            "read_op":"work.prepare",
            "pointer":"/data/runtime/last_fence",
            "freshness":"Required whenever runtime exists. Omit or use null only when the fresh preparation has no runtime."
        }));
    }
    if op == "delivery.integration.prepare" {
        classified.extend(
            [
                "connector_id",
                "connector_version",
                "candidate_digest",
                "selection_version",
                "evidence_id",
                "review_round_id",
                "review_decision_id",
                "operation",
            ]
            .map(str::to_owned),
        );
        sources.push(json!({
            "fields":["connector_id","connector_version"],
            "read_op":"delivery.neutral.inspect",
            "pointers":{"connector_id":"/data/connectors/*/connector_id","connector_version":"/data/connectors/*/connector_version"},
            "freshness":"Select the configured connector for this work whose current_epoch and enabled facts are true; do not combine values from different connector entries."
        }));
        sources.push(json!({
            "fields":["candidate_digest","selection_version"],
            "read_op":"delivery.submission.describe",
            "pointers":{"candidate_digest":"/data/stored_selection/binding_digest","selection_version":"/data/stored_selection/selection_version"},
            "freshness":"The stored selection must be current for this exact work."
        }));
        sources.push(json!({
            "fields":["evidence_id","review_round_id","review_decision_id"],
            "read_op":"review.inspect",
            "navigation":"Use the actual round_id from the successful review-opening receipt as review_round_id, then inspect that exact round.",
            "pointers":{"evidence_id":"/data/review/evidence_id","review_round_id":"/data/review/round_id","review_decision_id":"/data/review/decisions/*/decision_id"},
            "freshness":"Select the actual current approving decision bound to that evidence and round; never combine identifiers from different reviews."
        }));
        sources.push(json!({
            "fields":["operation"],
            "source":"selected operation contract literal",
            "pointer":"/schema/properties/args/properties/operation/enum",
            "rule":"Use only the advertised literal; it is not a provider fact."
        }));
    }
    if op == "delivery.integration.reject_prepared" {
        classified.insert("integration_id".to_owned());
        sources.push(json!({
            "fields":["integration_id"],
            "source":"successful delivery.integration.prepare receipt",
            "pointer":"/receipt/data/integration_id",
            "freshness":"Reject only the exact still-prepared integration intent; inspect it through delivery.integration.inspect when state is uncertain."
        }));
    }
    let unclassified_required_fields = fields.difference(&classified).cloned().collect::<Vec<_>>();
    json!({
        "values":sources,
        "unclassified_required_fields":unclassified_required_fields,
        "rule":"No current value is embedded in this static contract. Read the named current state and preserve JSON decimal strings for versions and fences. A required field without an explicit source above has source=unknown: consult the operation's current authoritative read or successful receipt and stop if its provenance cannot be established. Never infer that an unclassified field is caller-observed, material or literal, and never fabricate it."
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(tool: &str, op: &str) -> Value {
        json!({"protocol_version":1,"tool":tool,"op":op})
    }

    fn contract(tool: &str, op: &str) -> Value {
        describe(&request(tool, op), &super::super::catalog()).unwrap()
    }

    fn required(contract: &Value) -> std::collections::BTreeSet<String> {
        required_args(&contract["schema"])
    }

    #[test]
    fn every_multiplexed_operation_has_one_bounded_catalog_projection() {
        let catalog = super::super::catalog();
        assert_eq!(
            WorkstreamQuery::OPERATIONS.len() + WorkstreamCommand::OPERATIONS.len(),
            121
        );
        for (tool, operations) in [
            ("awr_team_query", WorkstreamQuery::OPERATIONS),
            ("awr_team_command", WorkstreamCommand::OPERATIONS),
        ] {
            let full = catalog.iter().find(|entry| entry.name == tool).unwrap();
            let full_bytes = serde_json::to_vec(&full.input_schema).unwrap().len();
            for op in operations {
                let value = describe(&request(tool, op), &catalog).unwrap();
                assert_eq!(value["schema"]["properties"]["op"]["const"], *op);
                let bytes = serde_json::to_vec(&value).unwrap().len();
                assert!(bytes < full_bytes, "{tool}/{op}: {bytes} >= {full_bytes}");
                assert!(bytes < 49_152, "{tool}/{op}: {bytes}");
            }
        }
    }

    #[test]
    fn reopening_binds_the_current_completion_and_requires_a_bounded_reason() {
        let value = contract("awr_team_command", "delivery.reopen");
        let args = &value["schema"]["properties"]["args"];
        assert_eq!(args["additionalProperties"], false);
        assert_eq!(
            args["required"],
            json!([
                "session_id",
                "expected_session_version",
                "expected_work_version",
                "expected_completion_id",
                "reason"
            ])
        );
        assert_eq!(args["properties"].as_object().unwrap().len(), 5);
        assert_eq!(
            value["value_sources"]["unclassified_required_fields"],
            json!([])
        );
        assert!(
            value["value_sources"]["values"]
                .as_array()
                .unwrap()
                .iter()
                .any(|source| {
                    source["read_op"] == "work.prepare"
                        && source["pointers"]["expected_work_version"]
                            == "/data/runtime/work_version"
                        && source["pointers"]["expected_completion_id"]
                            == "/data/runtime/selected_completion_id"
                })
        );
        let check =
            |input: &Value| super::super::input_diagnostics::shape_issue(input, args, "/args");
        let valid = json!({"session_id":"session","expected_session_version":"1",
            "expected_work_version":"4","expected_completion_id":"receipt",
            "reason":"雪".repeat(1365) + "!"});
        assert!(check(&valid).is_none());
        for (key, invalid) in [
            ("expected_work_version", json!("0")),
            ("expected_completion_id", json!("receipt\n")),
            ("expected_completion_id", json!("雪".repeat(43))),
            ("reason", json!(" \n\t")),
            ("reason", json!("reason\0")),
            ("reason", json!("雪".repeat(1366))),
        ] {
            let mut input = valid.clone();
            input[key] = invalid;
            assert_eq!(
                check(&input).unwrap()["invalid_field"],
                format!("/args/{key}")
            );
        }
        let mut spoofed = valid;
        spoofed["actor_id"] = json!("private-sentinel");
        let issue = check(&spoofed).unwrap();
        assert_eq!(issue["constraint"], "unexpected_field");
        assert!(!issue.to_string().contains("private-sentinel"));
    }

    #[test]
    fn rework_resolution_uses_the_current_admission_and_an_explicit_human_decision() {
        let value = contract("awr_team_command", "work.rework.resolve");
        let args = &value["schema"]["properties"]["args"];
        assert_eq!(args["additionalProperties"], false);
        assert_eq!(
            args["required"],
            json!(["escalation_id", "decision", "note"])
        );
        assert_eq!(args["properties"].as_object().unwrap().len(), 3);
        assert_eq!(value["usage"]["authority_granted"], false);
        assert_eq!(
            value["value_sources"]["unclassified_required_fields"],
            json!([])
        );
        let sources = value["value_sources"]["values"].as_array().unwrap();
        assert!(
            sources
                .iter()
                .all(|source| source["read_op"] == "work.admission")
        );
        assert!(sources.iter().any(|source| {
            source["pointers"]["expected_ownership_version"] == "/data/ownership_version"
                && source["pointers"]["expected_contract_hash"] == "/data/contract_hash"
        }));
        assert!(sources.iter().any(|source| {
            source["pointer"] == "/data/rework_escalation/escalation_id"
                && source["freshness"]
                    .as_str()
                    .unwrap()
                    .contains("can_resolve_rework")
        }));
        assert!(sources.iter().any(|source| {
            source["source"] == "authorized_human_decision"
                && source["choices"] == "/data/rework_escalation/choices"
        }));
    }

    #[test]
    fn compact_report_distinguishes_retained_work_from_import_effects() {
        let report = contract("awr_team_command", "execution.report");
        let guide = report["value_sources"]["values"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["fields"] == json!(["observed_paths", "baseline_transition"]))
            .unwrap();
        assert!(
            guide["source"]
                .as_str()
                .unwrap()
                .contains("workspace_before_revision")
        );
        let properties = &report["schema"]["properties"]["args"]["properties"]["baseline_transition"]
            ["properties"];
        let trees = &properties["contribution_trees"];
        assert_eq!(trees["required"], json!(["imported", "result"]));
        assert_eq!(trees["additionalProperties"], false);
        assert!(trees.get("description").is_none());
        let paths = guide["contribution_paths"].as_str().unwrap();
        assert!(paths.contains("imported_revision to workspace_after_revision"));
        assert!(paths.contains("retained local changes"));
        assert!(
            guide["contribution_trees"]
                .as_str()
                .unwrap()
                .contains("^{tree}")
        );
    }

    #[test]
    fn all_operation_results_fit_the_dual_content_mcp_budget() {
        let catalog = super::super::catalog();
        let mut largest = ("", "", 0, 0);
        for (tool, operations) in [
            ("awr_team_query", WorkstreamQuery::OPERATIONS),
            ("awr_team_command", WorkstreamCommand::OPERATIONS),
        ] {
            for op in operations {
                let value = describe(&request(tool, op), &catalog).unwrap();
                let value_bytes = serde_json::to_vec(&value).unwrap().len();
                let wire_bytes = serde_json::to_vec(&CallToolResult::structured(value))
                    .unwrap()
                    .len();
                if wire_bytes > largest.3 {
                    largest = (tool, op, value_bytes, wire_bytes);
                }
                assert!(wire_bytes < 49_152, "{tool}/{op}: {wire_bytes}");
                if matches!(*op, "session.checkpoint" | "execution.report") {
                    assert!(wire_bytes < 32_768, "{tool}/{op}: {wire_bytes}");
                    eprintln!("{op}: value={value_bytes} dual_content_wire={wire_bytes}");
                }
                let invalid_op = super::super::input_diagnostics::shape_issue(
                    &json!("not-an-advertised-operation"),
                    &describe(&request(tool, op), &catalog).unwrap()["schema"]["properties"]["op"],
                    "/op",
                )
                .unwrap();
                assert_eq!(invalid_op["constraint"], "const", "{tool}/{op}");
            }
        }
        eprintln!(
            "largest input contract: {}/{} value={} dual_content_wire={}",
            largest.0, largest.1, largest.2, largest.3
        );
    }

    #[test]
    fn every_query_projection_changes_only_selected_conditions_and_annotations() {
        let catalog = super::super::catalog();
        let query = catalog
            .iter()
            .find(|entry| entry.name == "awr_team_query")
            .unwrap();
        let source = Value::Object((*query.input_schema).clone());
        for op in WorkstreamQuery::OPERATIONS {
            let mut expected = source.clone();
            expected["properties"]["op"]
                .as_object_mut()
                .unwrap()
                .remove("enum");
            expected["properties"]["op"]["const"] = json!(op);
            let branches = expected.as_object_mut().unwrap().remove("allOf").unwrap();
            let active = branches
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|branch| match operation_condition(branch, op) {
                    Some(true) => branch.get("then").cloned(),
                    Some(false) => branch.get("else").cloned(),
                    None => Some(branch.clone()),
                })
                .collect::<Vec<_>>();
            if !active.is_empty() {
                expected["allOf"] = json!(active);
            }
            remove_descriptions(&mut expected);
            let actual = &describe(&request("awr_team_query", op), &catalog).unwrap()["schema"];
            assert_eq!(actual, &expected, "{op}: query validation changed");
        }
    }

    #[test]
    fn every_command_projection_preserves_root_and_branch_constraint_intersections() {
        let catalog = super::super::catalog();
        let command = catalog
            .iter()
            .find(|entry| entry.name == "awr_team_command")
            .unwrap();
        let mut root_args = command.input_schema["properties"]["args"].clone();
        remove_descriptions(&mut root_args);
        for op in WorkstreamCommand::OPERATIONS {
            let value = describe(&request("awr_team_command", op), &catalog).unwrap();
            let actual = &value["schema"]["properties"]["args"];
            let closed = command.input_schema["allOf"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|branch| operation_condition(branch, op) == Some(true))
                .filter_map(|branch| branch.get("then"))
                .filter_map(|then| then["properties"].get("args"))
                .filter(|args| {
                    args["type"] == "object"
                        && args["additionalProperties"] == false
                        && args["properties"].is_object()
                })
                .collect::<Vec<_>>();
            assert_eq!(
                closed.len(),
                1,
                "{op}: every advertised command must have one closed args schema"
            );
            let mut branch = closed[0].clone();
            remove_descriptions(&mut branch);
            assert_eq!(actual["type"], branch["type"], "{op}: type changed");
            assert_eq!(
                actual["additionalProperties"], branch["additionalProperties"],
                "{op}: closure changed"
            );
            assert_eq!(
                actual["required"], branch["required"],
                "{op}: required fields changed"
            );
            let actual_fields = actual["properties"].as_object().unwrap();
            let branch_fields = branch["properties"].as_object().unwrap();
            assert_eq!(
                actual_fields.keys().collect::<Vec<_>>(),
                branch_fields.keys().collect::<Vec<_>>(),
                "{op}: allowed fields changed"
            );
            for (name, branch_field) in branch_fields {
                let root_field = &root_args["properties"][name];
                let expected = if root_field == branch_field {
                    branch_field.clone()
                } else {
                    json!({"allOf":[root_field.clone(),branch_field.clone()]})
                };
                assert_eq!(
                    actual_fields[name], expected,
                    "{op}/{name}: intersection changed"
                );
            }
        }
    }

    fn synthetic_args_schema(root: Value, branch: Value) -> Value {
        json!({
            "type":"object",
            "properties":{"args":root},
            "allOf":[{"properties":{"args":branch}}]
        })
    }

    #[test]
    fn future_property_evaluation_shapes_fail_safe_without_compaction() {
        let root_closed = json!({
            "type":"object",
            "additionalProperties":false,
            "properties":{"root_field":{"type":"string"}}
        });
        let branch_with_extra = json!({
            "type":"object",
            "additionalProperties":false,
            "required":["branch_only"],
            "properties":{"branch_only":{"type":"string"}}
        });
        let mut additional = synthetic_args_schema(root_closed.clone(), branch_with_extra);
        let before = additional.clone();
        assert!(!compact_closed_command_args(&mut additional));
        assert_eq!(additional, before);
        let rejection = super::super::input_diagnostics::shape_issue(
            &json!({"branch_only":"would-be-accepted-after-unsafe-merge"}),
            &additional["properties"]["args"],
            "/args",
        )
        .unwrap();
        assert_eq!(rejection["constraint"], "unexpected_field");

        for (label, root, branch) in [
            (
                "root-pattern-properties",
                json!({"type":"object","properties":{"known":{"type":"string"}},
                    "patternProperties":{"^x-":{"type":"string"}}}),
                json!({"type":"object","additionalProperties":false,
                    "properties":{"known":{"type":"string"}}}),
            ),
            (
                "branch-pattern-properties",
                json!({"type":"object","properties":{"known":{"type":"string"}}}),
                json!({"type":"object","additionalProperties":false,
                    "properties":{"known":{"type":"string"}},
                    "patternProperties":{"^x-":{"type":"string"}}}),
            ),
            (
                "root-unevaluated-properties",
                json!({"type":"object","properties":{"known":{"type":"string"}},
                    "unevaluatedProperties":false}),
                json!({"type":"object","additionalProperties":false,
                    "properties":{"known":{"type":"string"}}}),
            ),
            (
                "branch-unevaluated-properties",
                json!({"type":"object","properties":{"known":{"type":"string"}}}),
                json!({"type":"object","additionalProperties":false,
                    "properties":{"known":{"type":"string"}},
                    "unevaluatedProperties":false}),
            ),
        ] {
            let mut schema = synthetic_args_schema(root, branch);
            let before = schema.clone();
            assert!(
                !compact_closed_command_args(&mut schema),
                "{label}: unsafe compaction"
            );
            assert_eq!(schema, before, "{label}: fail-safe schema changed");
        }
    }

    fn field_issue(value: &Value, schema: &Value) -> Option<Value> {
        if let Some(branches) = schema["allOf"].as_array() {
            return branches.iter().find_map(|branch| {
                super::super::input_diagnostics::shape_issue(value, branch, "/args/session_id")
            });
        }
        super::super::input_diagnostics::shape_issue(value, schema, "/args/session_id")
    }

    #[test]
    fn review_family_projections_retain_utf8_byte_and_control_rejections() {
        for op in [
            "review.open",
            "delivery.submit_and_request_review",
            "review.accept",
            "review.return",
            "review.decide",
            "work.rework",
            "work.complete",
            "delivery.finalize",
        ] {
            let value = contract("awr_team_command", op);
            let schema = &value["schema"]["properties"]["args"]["properties"]["session_id"];
            let oversized = field_issue(&json!("雪".repeat(43)), schema).unwrap();
            assert_eq!(
                oversized["constraint"], "x-identity-utf8.maxUtf8Bytes",
                "{op}: 129-byte identity was accepted"
            );
            let control = field_issue(&json!("session\n"), schema).unwrap();
            assert_eq!(
                control["constraint"], "x-identity-utf8.rejectControls",
                "{op}: control character was accepted"
            );
        }
    }

    #[test]
    fn representative_native_rejections_discover_required_nesting_and_shapes() {
        let cases = [
            (
                "task.claim_available",
                &[
                    "session_id",
                    "expected_session_version",
                    "expected_responsibility_version",
                    "expected_work_version",
                    "ttl_seconds",
                ][..],
            ),
            (
                "execution.start",
                &[
                    "session_id",
                    "expected_session_version",
                    "execution_id",
                    "expected_execution_version",
                    "expected_work_version",
                    "claim_id",
                    "expected_fence",
                    "expected_lease_version",
                    "execution_mode",
                ],
            ),
            (
                "execution.report",
                &[
                    "session_id",
                    "expected_session_version",
                    "execution_id",
                    "expected_execution_version",
                    "outcome",
                    "observed_paths",
                    "note",
                ],
            ),
            (
                "delivery.source.prepare",
                &[
                    "source_snapshot_id",
                    "candidate_digest",
                    "expected_selection_version",
                    "expected_metadata_revision",
                    "expected_source_fingerprint",
                    "lease_seconds",
                ],
            ),
            (
                "delivery.candidate.select",
                &[
                    "source_snapshot_id",
                    "session_id",
                    "claim_id",
                    "fence",
                    "lease_version",
                    "candidate",
                ],
            ),
            (
                "delivery.evidence.submit",
                &[
                    "session_id",
                    "expected_session_version",
                    "delivery_payload",
                    "dirty_tree",
                ],
            ),
            (
                "delivery.submit_and_request_review",
                &["session_id", "expected_session_version", "evidence_id"],
            ),
        ];
        for (op, expected) in cases {
            let value = contract("awr_team_command", op);
            let actual = required(&value);
            for &field in expected {
                assert!(actual.contains(field), "{op}: missing {field}");
            }
        }

        let checkpoint = contract("awr_team_command", "session.checkpoint");
        let summary = &checkpoint["schema"]["properties"]["args"]["properties"]["progress"]["properties"]
            ["summary"];
        assert_eq!(summary["minLength"], 1);
        assert_eq!(summary["maxLength"], 2048);
        assert_eq!(summary["x-max-utf8-bytes"], 2048);
        assert_eq!(summary["x-nonblank-utf8"], true);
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
        let report = contract("awr_team_command", "execution.report");
        assert_eq!(
            report["schema"]["properties"]["args"]["allOf"][0]["then"]["required"],
            json!(["output_digest"])
        );
        let candidate = contract("awr_team_command", "delivery.candidate.select");
        assert_eq!(
            candidate["schema"]["properties"]["args"]["properties"]["candidate"]["required"],
            json!(["binding", "manifest"])
        );
        assert!(
            candidate["schema"]["properties"]["args"]["properties"]
                .get("expected_selected_digest")
                .is_some()
        );

        let session_end = contract("awr_team_command", "session.end");
        let session_end_args = &session_end["schema"]["properties"]["args"];
        assert_eq!(session_end_args["additionalProperties"], false);
        assert_eq!(
            session_end_args["required"],
            json!(["session_id", "expected_session_version"])
        );
        assert_eq!(
            session_end_args["properties"]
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
        let session_schema = &session_end_args["properties"]["session_id"];
        assert_eq!(
            field_issue(&json!("雪".repeat(43)), session_schema).unwrap()["constraint"],
            "x-identity-utf8.maxUtf8Bytes"
        );
        assert_eq!(
            field_issue(&json!("session\n"), session_schema).unwrap()["constraint"],
            "x-identity-utf8.rejectControls"
        );
        assert!(!session_end_args.to_string().contains("source_locator"));
    }

    #[test]
    fn optional_nulls_and_operation_conditions_match_backend_inputs() {
        let facts = json!({
            "outcome":"failed","input_digest":"a".repeat(64),"output_digest":null,
            "environment_digest":"b".repeat(64),"observed_paths":[],"note":"failed",
            "executor_stopped":null
        });
        let accepted = [
            (
                "task.assign",
                json!({"assignee_person_id":"person","expected_responsibility_version":"0",
                    "session_id":null,"expected_session_version":null}),
            ),
            (
                "task.assign",
                json!({"assignee_person_id":"person","expected_responsibility_version":"0",
                    "session_id":null}),
            ),
            (
                "task.assign",
                json!({"assignee_person_id":"person","expected_responsibility_version":"0",
                    "expected_session_version":null}),
            ),
            (
                "execution.attest",
                json!({"session_id":"session","expected_session_version":"1",
                    "execution_id":"execution","expected_execution_version":"1",
                    "reviewed_receipt_id":null,"facts":facts}),
            ),
            (
                "execution.reconcile",
                json!({"session_id":"session","expected_session_version":"1",
                    "execution_id":"execution","expected_execution_version":"1",
                    "expected_work_version":"1","reviewed_receipt_id":null,
                    "clear_recovery_block":false,"previous_epoch_recovery":null,"facts":facts}),
            ),
            (
                "handoff.propose",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","kind":"execution","to_person_id":"person",
                    "package":null,"proposed_successor":null,"proposer_execution_id":null,
                    "proposer_fence":null,"expires_at_ms":null,"now_ms":null}),
            ),
            (
                "handoff.inspect",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","expected_handoff_version":"1",
                    "inspector_person_id":"person","now_ms":null}),
            ),
            (
                "handoff.accept",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","expected_handoff_version":"1",
                    "acceptor_person_id":"person",
                    "successor_execution":{"kind":"person","person_id":"person"},
                    "inspection_request_id":"inspect-request","prior_execution_stopped":null,
                    "prior_reconciled":null,"context_reprepared":null,
                    "expected_current_fence":null,"now_ms":null}),
            ),
            (
                "handoff.reject",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","expected_handoff_version":"1",
                    "by_person_id":"person","reason":"rejected","now_ms":null}),
            ),
            (
                "handoff.cancel",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","expected_handoff_version":"1",
                    "by_person_id":"person","reason":"cancelled","now_ms":null}),
            ),
            (
                "handoff.timeout",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","expected_handoff_version":"1","now_ms":null}),
            ),
            (
                "delivery.register_pr",
                json!({"session_id":"session","expected_session_version":"1",
                    "repository":"owner/repo","pr_number":1,"pr_url":"https://example.test/pr/1",
                    "head_sha":"a".repeat(40),"fact_source":"operator_recorded_observation",
                    "observed_at":"2026-01-01T00:00:00Z","merge_sha":null,
                    "test_evidence_id":null,"author_actor_id":null,"owner_person_id":null,
                    "executor_actor_id":null,"gh_submitted":null,"gh_approved":null,"gh_merged":null}),
            ),
            (
                "delivery.observe_pr",
                json!({"session_id":"session","expected_session_version":"1",
                    "delivery_id":"delivery","expected_head_sha":"a".repeat(40),
                    "fact_source":"operator_recorded_observation","observed_at":"x".repeat(65),
                    "gh_approved":null,"gh_merged":null,"merge_sha":null}),
            ),
            (
                "delivery.connector.configure",
                json!({"source_snapshot_id":"snapshot","expected_connector_version":"0",
                    "mapping":{"connector_id":"connector","provider":"git","resource":"repo",
                        "principal_actor_id":"actor","principal_client_id":"client",
                        "fact_source":"caller_declared","enabled":true,"source_locator":null}}),
            ),
            (
                "delivery.route.configure",
                json!({"source_snapshot_id":"snapshot","template_id":"team-repository",
                    "expected_template_version":"0","source_connector_id":"connector",
                    "source_connector_version":"1","enabled":true}),
            ),
            (
                "delivery.candidate.select",
                json!({"source_snapshot_id":"snapshot","session_id":"session","claim_id":"claim",
                    "fence":"1","lease_version":"1","expected_selected_digest":null,
                    "candidate":{"binding":{},"manifest":{}}}),
            ),
            (
                "delivery.source.prepare",
                json!({"source_snapshot_id":"snapshot","candidate_digest":"a".repeat(64),
                    "expected_selection_version":"1","expected_metadata_revision":"1",
                    "expected_source_fingerprint":format!("sha256:{}", "b".repeat(64)),
                    "completion_receipt_id":null,"lease_seconds":5}),
            ),
            (
                "evidence.submit",
                json!({"session_id":"session","expected_session_version":"1","payload":{},
                    "dirty_tree":false,"artifact_text":"report","artifact_hex":null}),
            ),
            (
                "delivery.evidence.submit",
                json!({"session_id":"session","expected_session_version":"1",
                    "delivery_payload":{"delivery_candidate_digest":"a".repeat(64)},
                    "dirty_tree":false,"artifact_text":null,"artifact_hex":"00"}),
            ),
        ];
        for (op, args) in accepted {
            let contract = contract("awr_team_command", op);
            let issue = super::super::input_diagnostics::shape_issue(
                &args,
                &contract["schema"]["properties"]["args"],
                "/args",
            );
            assert!(issue.is_none(), "{op}: {issue:?}");
        }

        for (op, args, field, constraint) in [
            (
                "task.assign",
                json!({"assignee_person_id":"person","expected_responsibility_version":"0",
                    "session_id":"session","expected_session_version":null}),
                "/args/expected_session_version",
                "type",
            ),
            (
                "handoff.accept",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","expected_handoff_version":"1",
                    "acceptor_person_id":"person",
                    "successor_execution":{"kind":"person","person_id":"person"},
                    "prior_execution_stopped":null,"prior_reconciled":null,
                    "context_reprepared":null,"expected_current_fence":null,"now_ms":null}),
                "/args/inspection_request_id",
                "required",
            ),
            (
                "handoff.accept",
                json!({"session_id":"session","expected_session_version":"1",
                    "handoff_id":"handoff","expected_handoff_version":"1",
                    "acceptor_person_id":"person",
                    "successor_execution":{"kind":"person","person_id":"person"},
                    "inspection_request_id":null,"prior_execution_stopped":null,
                    "prior_reconciled":null,"context_reprepared":null,
                    "expected_current_fence":null,"now_ms":null}),
                "/args/inspection_request_id",
                "type",
            ),
            (
                "execution.attest",
                json!({"session_id":"session","expected_session_version":"1",
                    "execution_id":"execution","expected_execution_version":"1",
                    "facts":{"outcome":"succeeded","input_digest":"a".repeat(64),
                        "environment_digest":"b".repeat(64),"observed_paths":[],"note":"done"}}),
                "/args/facts/output_digest",
                "required",
            ),
            (
                "delivery.register_pr",
                json!({"session_id":"session","expected_session_version":"1",
                    "repository":"owner/repo","pr_number":1,"pr_url":"https://example.test/pr/1",
                    "head_sha":"a".repeat(40),"fact_source":"operator_recorded_observation",
                    "observed_at":"x".repeat(65)}),
                "/args/observed_at",
                "maxLength",
            ),
            (
                "evidence.submit",
                json!({"session_id":"session","expected_session_version":"1","payload":{},
                    "dirty_tree":false,"artifact_text":"report","artifact_hex":"00"}),
                "/args/artifact_hex",
                "type",
            ),
            (
                "delivery.evidence.submit",
                json!({"session_id":"session","expected_session_version":"1",
                    "delivery_payload":{"delivery_candidate_digest":"a".repeat(64)},
                    "dirty_tree":false,"artifact_text":"report","artifact_hex":"00"}),
                "/args/artifact_hex",
                "type",
            ),
        ] {
            let contract = contract("awr_team_command", op);
            let issue = super::super::input_diagnostics::shape_issue(
                &args,
                &contract["schema"]["properties"]["args"],
                "/args",
            )
            .unwrap_or_else(|| panic!("{op}: expected {field} {constraint}"));
            assert_eq!(issue["invalid_field"], field, "{op}");
            assert_eq!(issue["constraint"], constraint, "{op}");
        }

        let register = contract("awr_team_command", "delivery.register_pr");
        let observed_at = &register["schema"]["properties"]["args"]["properties"]["observed_at"];
        let register_limit = &observed_at["allOf"][1];
        assert_eq!(register_limit["maxLength"], 64);
        assert_eq!(register_limit["x-max-utf8-bytes"], 64);
        let over_bytes = "雪".repeat(22);
        assert_eq!(over_bytes.chars().count(), 22);
        assert_eq!(over_bytes.len(), 66);
        let issue = super::super::input_diagnostics::shape_issue(
            &json!({"session_id":"session","expected_session_version":"1",
                "repository":"owner/repo","pr_number":1,
                "pr_url":"https://example.test/pr/1","head_sha":"a".repeat(40),
                "fact_source":"operator_recorded_observation","observed_at":over_bytes}),
            &register["schema"]["properties"]["args"],
            "/args",
        )
        .unwrap();
        assert_eq!(issue["invalid_field"], "/args/observed_at");
        assert_eq!(issue["constraint"], "x-max-utf8-bytes");
        assert_eq!(issue["maximum_bytes"], 64);

        let observe = contract("awr_team_command", "delivery.observe_pr");
        assert!(
            observe["schema"]["properties"]["args"]["properties"]["observed_at"]
                .get("x-max-utf8-bytes")
                .is_none()
        );
    }

    #[test]
    fn decision_response_uses_the_selected_questions_own_work_and_responder_session() {
        let list = contract("awr_team_query", "decisions.list");
        assert!(
            list["value_sources"]
                .to_string()
                .contains("response_session")
        );
        let reply = contract("awr_team_command", "decision.respond");
        let sources = &reply["value_sources"];
        assert_eq!(sources["unclassified_required_fields"], json!([]));
        let session = sources["values"]
            .as_array()
            .unwrap()
            .iter()
            .find(|source| source["fields"] == json!(["session_id", "expected_session_version"]))
            .unwrap();
        assert_eq!(session["read_op"], "decisions.list");
        assert_eq!(
            session["pointers"]["session_id"],
            "/data/items/*/response_session/session_id"
        );
        assert_eq!(
            session["pointers"]["expected_session_version"],
            "/data/items/*/response_session/session_version"
        );
        let guidance = session["navigation"].as_str().unwrap();
        for fragment in [
            "requester",
            "response_session.next_query",
            "work_id",
            "session.start",
            "No claim is required",
            "other work",
        ] {
            assert!(guidance.contains(fragment), "{fragment}: {guidance}");
        }
        for op in ["decision.request", "decision.cancel"] {
            let value = contract("awr_team_command", op);
            assert!(
                !value["value_sources"]
                    .to_string()
                    .contains("response_session")
            );
        }
    }

    #[test]
    fn claim_inspect_exposes_record_and_work_or_session_selectors() {
        let value = contract("awr_team_query", "claim.inspect");
        let constraints = value["schema"]["allOf"].as_array().unwrap();
        assert!(
            constraints
                .iter()
                .any(|branch| branch["required"] == json!(["claim_id"]))
        );
        assert!(constraints.iter().any(|branch| {
            branch["anyOf"] == json!([{"required":["work_id"]},{"required":["session_id"]}])
        }));
        assert!(
            value["value_sources"]
                .to_string()
                .contains("actual claim receipt")
        );
    }

    #[test]
    fn route_registry_discovery_and_configuration_keep_runtime_selectors_and_closed_args() {
        let configure = contract("awr_team_command", "delivery.route.configure");
        let args = &configure["schema"]["properties"]["args"];
        let valid = json!({"source_snapshot_id":"snapshot","template_id":"repository",
            "expected_template_version":"0","source_connector_id":"connector",
            "source_connector_version":"1","enabled":true});
        assert_eq!(args["additionalProperties"], false);
        for missing in [
            "source_snapshot_id",
            "template_id",
            "expected_template_version",
            "source_connector_id",
            "source_connector_version",
            "enabled",
        ] {
            let mut incomplete = valid.clone();
            incomplete.as_object_mut().unwrap().remove(missing);
            assert!(
                super::super::input_diagnostics::shape_issue(&incomplete, args, "/args").is_some(),
                "{missing}"
            );
        }
        let mut extra = valid;
        extra["principal_actor_id"] = json!("invented-worker");
        assert!(super::super::input_diagnostics::shape_issue(&extra, args, "/args").is_some());
        let query = contract("awr_team_query", "delivery.routes");
        let schema = &query["schema"];
        let valid_query = json!({"protocol_version":1,"op":"delivery.routes","work_id":"work","limit":1,
            "max_context_bytes":4096});
        assert!(super::super::input_diagnostics::shape_issue(&valid_query, schema, "").is_none());
        assert!(schema["allOf"].as_array().unwrap().iter().any(|branch| {
            branch["required"] == json!(["work_id"])
                && branch["not"]["required"] == json!(["session_id"])
        }));
        for invalid in [
            json!({"protocol_version":1,"op":"delivery.routes"}),
            json!({"protocol_version":1,"op":"delivery.routes","work_id":"work","session_id":"session"}),
        ] {
            assert!(
                serde_json::from_value::<WorkstreamQuery>(invalid)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
    }

    #[test]
    fn route_reuse_contract_sources_versions_from_discovery_and_never_accepts_worker_identity() {
        let reuse = contract("awr_team_command", "delivery.route.reuse");
        assert_eq!(
            reuse["value_sources"]["unclassified_required_fields"],
            json!([])
        );
        assert!(
            reuse["value_sources"]
                .to_string()
                .contains("delivery.routes")
        );
        let args = &reuse["schema"]["properties"]["args"];
        let valid = json!({"source_snapshot_id":"snapshot","template_id":"route","template_version":"1",
            "source_connector_version":"1","connector_id":"new-task-mapping"});
        assert!(super::super::input_diagnostics::shape_issue(&valid, args, "/args").is_none());
        let mut forged = valid;
        forged["principal_actor_id"] = json!("forged-worker");
        assert!(super::super::input_diagnostics::shape_issue(&forged, args, "/args").is_some());
        let description = super::super::catalog()
            .into_iter()
            .find(|t| t.name == "awr_team_command")
            .unwrap()
            .description
            .unwrap();
        assert!(description.contains("keep registered mappings"));
        assert!(description.contains("Reuse missing mappings before delivery effects"));
        assert!(description.contains("report-only work needs no route"));
    }

    #[test]
    fn evidence_contracts_source_check_names_without_supplying_results() {
        for (op, payload) in [
            ("evidence.submit", "payload"),
            ("delivery.evidence.submit", "delivery_payload"),
        ] {
            let input = contract("awr_team_command", op);
            let sources = &input["value_sources"];
            assert_eq!(sources["unclassified_required_fields"], json!([]), "{op}");
            let names = sources["values"]
                .as_array()
                .unwrap()
                .iter()
                .find(|source| {
                    source["pointer"] == "/data/published_contract/verification_requirements"
                })
                .unwrap();
            assert_eq!(names["read_op"], "work.prepare");
            assert_eq!(
                names["fields"],
                json!([
                    format!("{payload}.check"),
                    format!("{payload}.verified_checks"),
                    format!("{payload}.failed_checks")
                ])
            );
            let rule = names["rule"].as_str().unwrap();
            assert!(rule.contains(&format!("{payload}.passed")));
            assert!(rule.contains("actually passed"));
            assert!(rule.contains("must match the execution"));
            assert!(rule.contains("submit separate evidence"));
            assert!(rule.contains("omit passed"));
            assert!(rule.contains("passed alone cannot satisfy a named check"));
            assert!(rule.contains("completion.inspect data.five_facts.verified"));
            assert!(rule.contains("missing_required_checks"));
            assert!(!sources.to_string().contains("passed=true"));
            assert_eq!(
                sources
                    .to_string()
                    .contains("delivery_payload.delivery_candidate_digest"),
                op == "delivery.evidence.submit"
            );
        }
        let report = contract("awr_team_command", "execution.report");
        assert!(
            !report["value_sources"]
                .to_string()
                .contains("verified_checks")
        );
    }

    #[test]
    fn decision_inputs_select_current_entries_without_transcribing_them() {
        for op in ["review.accept", "review.return", "review.decide"] {
            let value = contract("awr_team_command", op);
            let item = &value["schema"]["properties"]["args"]["properties"]["findings"]["items"];
            let source = value["value_sources"]["values"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["pointers"].get("criterion_ref").is_some())
                .unwrap();
            assert_eq!(source["read_op"], "work.prepare");
            for (field, entries, prefix) in [
                ("criterion", "acceptance", "a"),
                ("rule", "hard_rules", "r"),
            ] {
                let key = format!("{field}_ref");
                assert_eq!(
                    source["pointers"][&key],
                    format!("/data/finding_references/{entries}/*")
                );
                assert_eq!(
                    item["properties"][&key]["pattern"],
                    format!("^{prefix}-[0-9a-f]{{16}}$")
                );
                assert!(
                    item["not"]["anyOf"]
                        .as_array()
                        .unwrap()
                        .contains(&json!({"required":[field,key]}))
                );
            }
        }
    }

    #[test]
    fn evidence_and_review_contracts_state_the_digest_binding_rule() {
        for op in [
            "execution.report",
            "evidence.submit",
            "delivery.evidence.submit",
            "review.open",
            "delivery.submit_and_request_review",
        ] {
            let sources = contract("awr_team_command", op)["value_sources"].to_string();
            assert!(
                sources.contains("obtain the exact commit")
                    && sources.contains("Never send credentials"),
                "{op}"
            );
        }
        for op in ["evidence.submit", "delivery.evidence.submit"] {
            let sources = contract("awr_team_command", op)["value_sources"].to_string();
            assert!(
                sources.contains("store an artifact whose sha256 both equal the output digest the execution reported"),
                "{op}"
            );
        }
        for op in ["review.open", "delivery.submit_and_request_review"] {
            let sources = contract("awr_team_command", op)["value_sources"].to_string();
            assert!(
                sources.contains("declared output digest and stored artifact sha256 both equal the output the execution reported"),
                "{op}"
            );
        }
    }

    #[test]
    fn query_projection_selects_both_then_and_else_constraints() {
        let artifact = contract("awr_team_query", "artifact.content");
        assert!(
            artifact["schema"]["allOf"]
                .as_array()
                .unwrap()
                .iter()
                .any(|branch| {
                    branch["properties"]["max_context_bytes"]["maximum"]
                        == WorkstreamQuery::MAX_ARTIFACT_BYTES
                })
        );
        let capabilities = contract("awr_team_query", "capabilities");
        let constraints = capabilities["schema"]["allOf"].as_array().unwrap();
        assert!(
            constraints
                .iter()
                .any(|branch| { branch["properties"]["max_context_bytes"]["type"] == "null" })
        );
        assert!(constraints.iter().all(|branch| branch.get("if").is_none()));
    }

    #[test]
    fn handoff_and_integration_sources_are_receipt_bound_or_explicitly_unknown() {
        let proposal = contract("awr_team_command", "handoff.propose");
        let args = &proposal["schema"]["properties"]["args"];
        assert_eq!(
            args["oneOf"],
            json!([{"required":["to_person_name"]},{"required":["to_person_id"]}])
        );
        assert_eq!(
            args["properties"]["to_person_name"]["x-max-utf8-bytes"],
            512
        );
        assert!(
            !args["required"]
                .as_array()
                .unwrap()
                .contains(&json!("to_person_id"))
        );
        assert!(
            proposal["value_sources"]
                .to_string()
                .contains("to_person_name")
        );
        let handoff = contract("awr_team_command", "handoff.accept");
        let handoff_sources = &handoff["value_sources"];
        let handoff_text = handoff_sources.to_string();
        assert!(handoff_text.contains("/receipt/data/handoff_id"));
        assert!(handoff_text.contains("/receipt/data/version"));
        assert!(handoff_text.contains("/receipt/data/inspection_request_id"));
        assert!(handoff_text.contains("/data/runtime/last_fence"));
        assert_eq!(handoff_sources["unclassified_required_fields"], json!([]));
        assert!(handoff_text.contains("/receipt/data/consumption/member_person_id"));
        assert!(handoff_text.contains("/receipt/data/consumption/execution_instance"));

        let integration = contract("awr_team_command", "delivery.integration.prepare");
        let integration_sources = &integration["value_sources"];
        let integration_text = integration_sources.to_string();
        for pointer in [
            "/data/connectors/*/connector_version",
            "/data/stored_selection/binding_digest",
            "/data/review/evidence_id",
            "/data/review/round_id",
            "/data/review/decisions/*/decision_id",
        ] {
            assert!(integration_text.contains(pointer), "missing {pointer}");
        }
        assert_eq!(
            integration_sources["unclassified_required_fields"],
            json!([])
        );
        assert!(!integration_text.contains("remain caller-observed"));
        assert!(integration_text.contains("source=unknown"));
    }

    #[test]
    fn unknown_and_malformed_requests_are_bounded_without_echoing_values() {
        let catalog = super::super::catalog();
        assert_eq!(
            describe(&request("awr_team_command", "private-unknown-op"), &catalog),
            Err(ContractError::UnknownOperation)
        );
        let error = public_error(&request("awr_team_command", "private-unknown-op"));
        assert_eq!(error["code"], "UnsupportedOperation");
        assert_eq!(error["invalid_field"], "/op");
        assert!(!error.to_string().contains("private-unknown-op"));
        assert_eq!(
            public_error(&json!({
                "protocol_version":0,
                "tool":"awr_team_command",
                "op":"private-unknown-op"
            }))["code"],
            "InvalidInput"
        );
        assert_eq!(
            describe(
                &json!({"protocol_version":1,"tool":"bad","op":"capabilities"}),
                &catalog
            ),
            Err(ContractError::InvalidInput)
        );
    }
}
