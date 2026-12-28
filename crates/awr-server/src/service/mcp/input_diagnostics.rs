//! Bounded advice for an already rejected input, using only known schema fields.
//! This is not a JSON Schema validator, admission gate or request transformation.
use super::*;

pub(in crate::service) fn add_input_diagnostic(error: &mut Value, input: &Value, write: bool) {
    if error["code"] != "InvalidInput" || error.get("invalid_field").is_some() {
        return;
    }
    let name = if write {
        "awr_team_command"
    } else {
        "awr_team_query"
    };
    let schema = catalog()
        .into_iter()
        .find(|tool| tool.name == name)
        .unwrap()
        .input_schema;
    // Report all missing ordinary inputs together. The closed schema also
    // lists optional fields, which are not instructions to invent values.
    if write && input["op"] == "execution.report" {
        if let Some(report) = schema["allOf"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|branch| branch["if"]["properties"]["op"]["const"] == "execution.report")
        {
            let args = &input["args"];
            let required = &report["then"]["properties"]["args"]["required"];
            let missing: Vec<_> = required
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .chain((args["outcome"] == "succeeded").then_some("output_digest"))
                .filter(|field| args[*field].is_null())
                .collect();
            error["report_guidance"] = json!({
                "missing_args": missing,
                "next_action": "Use awr team execution report --help in a bound checkout. For raw commands, read execution.inspect and session.inspect for current versions. Report actual paths and a note. Success requires the exact artifact digest. When terminal_reporting is present, follow its settlement instructions. Omit baseline_transition unless a Git baseline was actually imported."
            });
        }
    }
    let Some(detail) = shape_issue(input, &Value::Object((*schema).clone()), "") else {
        // The selected operation can add required fields, a closed args shape,
        // or a const-conditioned args constraint. Domain checks stay authoritative.
        let op = input.get("op").and_then(Value::as_str);
        for branch in schema["allOf"].as_array().into_iter().flatten() {
            if branch["if"]["properties"]["op"]["const"].as_str() != op || op.is_none() {
                continue;
            }
            if let Some(detail) = shape_issue(input, &branch["then"], "") {
                attach(error, detail, write);
                return;
            }
            if let Some(args) = input.get("args") {
                if let Some(detail) =
                    conditional_args_issue(args, &branch["then"]["properties"]["args"], "/args")
                {
                    attach(error, detail, write);
                    return;
                }
            }
        }
        return;
    };
    attach(error, detail, write);
}

/// Only the publish decoder can establish that this call stopped before
/// dispatch. A previous use of the same request ID may still have effects.
pub(super) fn add_publish_decode_diagnostic(error: &mut Value, input: &Value) {
    if error["code"] != "InvalidInput" || error.get("invalid_field").is_some() {
        return;
    }
    let schema = catalog()
        .into_iter()
        .find(|tool| tool.name == "awr_team_planning_publish")
        .unwrap()
        .input_schema;
    let detail = shape_issue(input, &Value::Object((*schema).clone()), "");
    if let Some(issue) = detail {
        attach(error, issue, true);
    }
    error["message"] = json!("The plan publication input could not be decoded.");
    error["request_reserved"] = json!(false);
    error["publication_performed"] = json!(false);
    error["activation_performed"] = json!(false);
    error["next_step"] = json!(
        "This call did not reserve, publish or activate. If the request ID was used before, check planning.outcome and preserve its original intent. For a new request, use only fields in the publish tool schema. Verify current impact before confirming activation."
    );
}

fn attach(error: &mut Value, detail: Value, write: bool) {
    error
        .as_object_mut()
        .unwrap()
        .extend(detail.as_object().unwrap().clone());
    if !write {
        let next_action = if detail["invalid_field"] == "/protocol_version" {
            "Include top-level protocol_version=1 as an integer alongside op, then resubmit the read query."
        } else {
            "Correct the indicated field using the discovered query schema, then resubmit the read query."
        };
        error["action_guidance"] = json!({
            "condition":"The read query's input shape was rejected.",
            "basis":detail,
            "next_action":next_action,
            "recheck":"After correcting inputs. Current permission and state checks still apply; no execution or command replay is authorized."
        });
        return;
    }
    if detail["invalid_field"] == "/args/progress/summary"
        && let (Some(actual), Some(limit)) = (
            detail["actual_bytes"].as_u64(),
            detail["maximum_bytes"].as_u64(),
        )
    {
        error["message"] = json!(format!(
            "progress.summary uses {actual} UTF-8 bytes. The limit is {limit} bytes."
        ));
        if error.get("next_step").is_none() {
            error["next_step"] = json!(format!(
                "Shorten progress.summary to at most {limit} UTF-8 bytes and resubmit the checkpoint. Keep the key result and any blocker."
            ));
        }
        return;
    }
    if detail.get("expected_item").is_some() {
        let field = detail["invalid_field"].as_str().unwrap_or("/");
        error["message"] = json!(if let Some(limit) = detail["maximum_bytes"].as_u64() {
            format!("Shorten {field} to at most {limit} UTF-8 bytes.")
        } else if let Some(index) = detail["item_index"].as_u64() {
            format!(
                "Correct item {} at {field}. Use the fields and allowed values in expected_item.",
                index + 1
            )
        } else if let Some(limit) = detail["maximum_items"].as_u64() {
            format!("Provide at most {limit} items at {field}.")
        } else if let Some(limit) = detail["minimum_items"].as_u64() {
            format!("Provide at least {limit} items at {field}.")
        } else {
            format!("Provide an array at {field}. Each entry must match expected_item.")
        });
    }
    // Preserve existing actionable guidance, including session-resume instructions
    // and the decimal-string wire format. Add advice only when it was absent.
    if error.get("next_step").is_none() {
        error["next_step"] = json!(
            "Correct this field using the selected operation's discovered input schema. After an uncertain command outcome, inspect the original request before retrying."
        );
    }
}

fn issue(path: &str, constraint: &str) -> Value {
    json!({"invalid_field":if path.is_empty() { "/" } else { path },"constraint":constraint})
}

fn object_keys_issue(input: &Value, schema: &Value, path: &str) -> Option<Value> {
    if let Some(fields) = schema["required"].as_array() {
        for field in fields.iter().filter_map(Value::as_str) {
            if input.is_object() && input.get(field).is_none() {
                return Some(issue(&format!("{path}/{field}"), "required"));
            }
        }
    }
    if schema["additionalProperties"] == false {
        if let (Some(values), Some(fields)) = (input.as_object(), schema["properties"].as_object())
        {
            if values.keys().any(|key| !fields.contains_key(key)) {
                let mut detail = issue(path, "unexpected_field");
                // Unknown names can themselves be secrets. Return the container
                // and its fixed, public field set instead of echoing any key.
                detail["expected_fields"] = json!(fields.keys().collect::<Vec<_>>());
                return Some(detail);
            }
        }
    }
    None
}

// These limits bound diagnostic work only. Exhaustion leaves the original refusal intact.
const ARRAY_ITEM_BUDGET: usize = 256;
const MAX_DIAGNOSTIC_DEPTH: usize = 8;

fn with_item_shape(mut detail: Value, item: &Value, index: Option<usize>) -> Value {
    // A deeper array already identified the failing entry. Always use the public
    // catalog for advice, including when the submitted object has unknown keys.
    if detail.get("expected_item").is_none() {
        if let Some(index) = index {
            detail["item_index"] = json!(index);
        }
        let mut expected = json!({});
        for key in [
            "type",
            "required",
            "additionalProperties",
            "enum",
            "minLength",
            "maxLength",
            "x-max-utf8-bytes",
            "properties",
        ] {
            if let Some(value) = item.get(key) {
                expected[key] = value.clone();
                if serde_json::to_vec(&expected).is_ok_and(|bytes| bytes.len() > 512) {
                    expected.as_object_mut().unwrap().remove(key);
                }
            }
        }
        detail["expected_item"] = expected;
    }
    detail
}

pub(super) fn shape_issue(input: &Value, schema: &Value, path: &str) -> Option<Value> {
    let mut remaining = ARRAY_ITEM_BUDGET;
    inspect_shape(input, schema, path, false, &mut remaining)
}

fn inspect_shape(
    input: &Value,
    schema: &Value,
    path: &str,
    in_item: bool,
    remaining: &mut usize,
) -> Option<Value> {
    if path.matches('/').count() > MAX_DIAGNOSTIC_DEPTH {
        return None;
    }
    if let Some(detail) = object_keys_issue(input, schema, path) {
        return Some(detail);
    }
    // The flat vocabulary includes fields from other operations. Check the
    // selected command's keys before suggesting how to format any of them.
    if path.is_empty()
        && let Some(op) = input["op"].as_str()
        && let Some(args) = input.get("args")
        && let Some(branches) = schema["allOf"].as_array()
    {
        for branch in branches {
            let selected = &branch["then"]["properties"]["args"];
            if branch["if"]["properties"]["op"]["const"] == op
                && selected["additionalProperties"] == false
                && let Some(detail) = object_keys_issue(args, selected, "/args")
            {
                return Some(detail);
            }
        }
    }
    if let Some(kind) = schema.get("type") {
        let matches = |name: &str| match name {
            "object" => input.is_object(),
            "array" => input.is_array(),
            "string" => input.is_string(),
            "boolean" => input.is_boolean(),
            "integer" => input.is_i64() || input.is_u64(),
            "null" => input.is_null(),
            _ => true,
        };
        let valid = if let Some(name) = kind.as_str() {
            matches(name)
        } else {
            kind.as_array()
                .is_none_or(|kinds| kinds.iter().filter_map(Value::as_str).any(matches))
        };
        if !valid {
            let detail = issue(path, "type");
            return Some(if schema["items"].is_object() {
                with_item_shape(detail, &schema["items"], None)
            } else {
                detail
            });
        }
    }
    if let Some(values) = input.as_array()
        && let Some(item) = schema.get("items").filter(|item| item.is_object())
    {
        let count = values.len() as u64;
        for (key, bound) in [("minItems", "minimum_items"), ("maxItems", "maximum_items")] {
            if let Some(limit) = schema[key].as_u64()
                && if key == "minItems" {
                    count < limit
                } else {
                    count > limit
                }
            {
                let mut detail = issue(path, key);
                detail[bound] = json!(limit);
                return Some(with_item_shape(detail, item, None));
            }
        }
        for (index, value) in values.iter().enumerate() {
            if *remaining == 0 {
                break;
            }
            *remaining -= 1;
            if let Some(detail) =
                inspect_shape(value, item, &format!("{path}/{index}"), true, remaining)
            {
                return Some(with_item_shape(detail, item, Some(index)));
            }
        }
    }
    if let Some(expected) = schema.get("const") {
        if input != expected {
            return Some(issue(path, "const"));
        }
    }
    if let Some(choices) = schema["enum"].as_array() {
        if !choices.contains(input) {
            return Some(issue(path, "enum"));
        }
    }
    if let Some(text) = input.as_str() {
        // JSON Schema lengths count Unicode scalars. Do not switch this default
        // to bytes; unrelated fields publish character bounds.
        let length = text.chars().count() as u64;
        for (key, bad) in [
            (
                "minLength",
                schema["minLength"].as_u64().is_some_and(|n| length < n),
            ),
            (
                "maxLength",
                schema["maxLength"].as_u64().is_some_and(|n| length > n),
            ),
        ] {
            if bad {
                return Some(issue(path, key));
            }
        }
        if schema["x-max-utf8-bytes"]
            .as_u64()
            .is_some_and(|bound| text.len() as u64 > bound)
        {
            let mut detail = issue(path, "x-max-utf8-bytes");
            detail["maximum_bytes"] = schema["x-max-utf8-bytes"].clone();
            return Some(detail);
        }
        // Parser byte, trim, and NUL rules apply only where the selected schema
        // sets x-nonblank-utf8. The numeric bounds stay character counts above.
        if schema.get("x-nonblank-utf8").and_then(Value::as_bool) == Some(true) {
            let bytes = text.len() as u64;
            if schema["minLength"]
                .as_u64()
                .is_some_and(|bound| bytes < bound)
            {
                return Some(issue(path, "minLength"));
            }
            if schema["maxLength"]
                .as_u64()
                .is_some_and(|bound| bytes > bound)
            {
                return Some(issue(path, "maxLength"));
            }
            if text.trim().is_empty() {
                return Some(issue(path, "minLength"));
            }
            if text.contains('\0') {
                return Some(issue(path, "pattern"));
            }
        }
        // Identity fields can opt into byte, control and edge whitespace checks separately.
        if let Some(identity) = schema.get("x-identity-utf8").and_then(Value::as_object) {
            if identity
                .get("maxUtf8Bytes")
                .and_then(Value::as_u64)
                .is_some_and(|bound| text.len() as u64 > bound)
            {
                let mut detail = issue(path, "x-identity-utf8.maxUtf8Bytes");
                detail["maximum_bytes"] = identity["maxUtf8Bytes"].clone();
                return Some(detail);
            }
            if identity.get("rejectControls").and_then(Value::as_bool) == Some(true)
                && text.chars().any(char::is_control)
            {
                return Some(issue(path, "x-identity-utf8.rejectControls"));
            }
            if identity
                .get("rejectEdgeWhitespace")
                .and_then(Value::as_bool)
                == Some(true)
                && text != text.trim()
            {
                return Some(issue(path, "x-identity-utf8.rejectEdgeWhitespace"));
            }
        }
        let bad_pattern = match schema["pattern"].as_str() {
            Some("^[0-9a-f]{64}$") => {
                text.len() != 64
                    || !text
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            }
            Some("^(0|[1-9][0-9]*)$") => !decimal(text, true),
            Some("^[1-9][0-9]*$") => !decimal(text, false),
            Some(NOTE_CONTROLS_EXCEPT_TAB_LF) => text
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\n')),
            _ => false,
        };
        if bad_pattern {
            return Some(issue(path, "pattern"));
        }
    }
    let below_minimum =
        input.as_i64().is_some_and(|n| n < 0) && schema["minimum"].as_u64().is_some();
    let outside_unsigned_bounds = input.as_u64().is_some_and(|number| {
        schema["minimum"].as_u64().is_some_and(|n| number < n)
            || schema["maximum"].as_u64().is_some_and(|n| number > n)
    });
    if below_minimum || outside_unsigned_bounds {
        let mut detail = issue(path, "bounds");
        for bound in ["minimum", "maximum"] {
            if let Some(value) = schema.get(bound) {
                detail[bound] = value.clone();
            }
        }
        return Some(detail);
    }
    // Preserve the checkpoint summary's byte-specific feedback before inspecting lists.
    if path == "/args/progress"
        && let Some(summary) = input.get("summary")
        && let Some(field) = schema["properties"].get("summary")
        && let Some(mut detail) = shape_issue(summary, field, "/args/progress/summary")
    {
        // Report the byte bound even when ASCII text also exceeds maxLength.
        if let (Some(text), Some(limit)) = (summary.as_str(), field["x-max-utf8-bytes"].as_u64())
            && text.len() as u64 > limit
        {
            detail["constraint"] = json!("x-max-utf8-bytes");
            detail["maximum_bytes"] = json!(limit);
            detail["actual_bytes"] = json!(text.len());
        }
        return Some(detail);
    }
    let required = schema["required"].as_array();
    if let Some(fields) = schema["properties"].as_object() {
        for (name, field_schema) in fields {
            if let Some(value) = input.get(name) {
                // Omitted lists default to empty, but an explicit null is not a list.
                if value.is_null()
                    && !required.is_some_and(|r| r.contains(&json!(name)))
                    && !(path == "/args/progress" && field_schema["type"] == "array")
                {
                    continue;
                }
                // Follow catalog keys only. Open payloads and arbitrary maps stay opaque.
                let nested = schema["additionalProperties"] == false
                    && (in_item
                        || field_schema["items"].is_object()
                        || field_schema["additionalProperties"] == false);
                if (path.is_empty() || path == "/args" || nested)
                    && let Some(detail) = inspect_shape(
                        value,
                        field_schema,
                        &format!("{path}/{name}"),
                        in_item,
                        remaining,
                    )
                {
                    return Some(detail);
                }
            }
        }
    }
    for branch in schema["allOf"].as_array().into_iter().flatten() {
        if branch.get("if").is_none()
            && let Some(detail) = inspect_shape(input, branch, path, in_item, remaining)
        {
            return Some(detail);
        }
    }
    if let Some(detail) = conditional_args_issue(input, schema, path) {
        return Some(detail);
    }
    None
}

/// Apply a const- or presence-conditioned constraint on one operation's args object.
/// This reads the same catalog schema; it does not parse or admit the command.
fn conditional_args_issue(args: &Value, args_schema: &Value, path: &str) -> Option<Value> {
    for branch in args_schema["allOf"].as_array()? {
        let Some(required) = branch["if"]["required"].as_array() else {
            continue;
        };
        let names = required
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        if names.is_empty() || names.len() != required.len() {
            continue;
        }
        let matched = names.iter().all(|field| {
            let Some(actual) = args.get(*field) else {
                return false;
            };
            branch["if"]["properties"]
                .get(*field)
                .is_none_or(|schema| shape_issue(actual, schema, "/args").is_none())
        });
        if matched {
            if let Some(detail) = shape_issue(args, &branch["then"], path) {
                return Some(detail);
            }
        }
    }
    None
}

fn decimal(text: &str, zero_allowed: bool) -> bool {
    !text.is_empty()
        && (text.len() == 1 || !text.starts_with('0'))
        && text.bytes().all(|b| b.is_ascii_digit())
        && text
            .parse::<i64>()
            .is_ok_and(|n| n > 0 || zero_allowed && n == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rejected(input: Value, write: bool) -> Value {
        let mut error = json!({"code":"InvalidInput","message":"invalid input"});
        add_input_diagnostic(&mut error, &input, write);
        error
    }

    fn command(args: Value) -> Value {
        json!({"protocol_version":1,"request_id":"request","op":"evidence.submit",
            "workstream_id":"00000000000000000000000001","work_id":"work","coordinator_epoch":"epoch",
            "expected_project_revision":"1","expected_authority_version":"1","expected_ownership_version":"1",
            "expected_contract_hash":"a".repeat(64),"args":args})
    }

    fn checkpoint(args: Value) -> Value {
        let mut input = command(args);
        input["op"] = json!("session.checkpoint");
        input
    }

    fn operation(op: &str, args: Value) -> Value {
        let mut input = command(args);
        input["op"] = json!(op);
        input
    }

    fn checkpoint_args() -> Value {
        json!({
            "session_id":"session",
            "expected_session_version":"1",
            "context_hash":"a".repeat(64),
            "next_action":"Review the focused change",
            "open_loops":["Independent review pending"]
        })
    }

    fn prepare(args: Value) -> Value {
        let mut input = command(args);
        input["op"] = json!("execution.prepare");
        input
    }

    fn prepare_args() -> Value {
        json!({
            "session_id":"session",
            "expected_session_version":"1",
            "claim_id":"claim",
            "expected_fence":"1",
            "expected_lease_version":"1",
            "expected_work_version":"1",
            "input_digest":"a".repeat(64),
            "declared_scope":["src/filter.js", "test/filter.test.js"]
        })
    }

    #[test]
    fn execution_prepare_rejections_guide_missing_fields_and_foreign_args() {
        let mut args = prepare_args();
        args.as_object_mut().unwrap().remove("claim_id");
        args.as_object_mut().unwrap().remove("declared_scope");
        args["claimed_trust"] = Value::Null;
        args["execution_id"] = Value::Null;

        let error = rejected(prepare(args.clone()), true);
        assert_eq!(error["invalid_field"], "/args/claim_id");
        assert_eq!(error["constraint"], "required");

        args["claim_id"] = json!("claim");
        let error = rejected(prepare(args.clone()), true);
        assert_eq!(error["invalid_field"], "/args/declared_scope");
        assert_eq!(error["constraint"], "required");

        args["declared_scope"] = json!(["src/filter.js"]);
        args["private-key-sentinel"] = json!("private-value-sentinel");
        let error = rejected(prepare(args), true);
        assert_eq!(error["invalid_field"], "/args");
        assert_eq!(error["constraint"], "unexpected_field");
        let fields = error["expected_fields"].as_array().unwrap();
        assert_eq!(fields.len(), 8);
        assert!(fields.contains(&json!("claim_id")));
        assert!(fields.contains(&json!("declared_scope")));
        assert!(!fields.contains(&json!("claimed_trust")));
        assert!(!fields.contains(&json!("execution_id")));
        assert!(!error.to_string().contains("private-"));
        assert!(error.to_string().len() < 1024);
    }

    #[test]
    fn execution_prepare_required_fields_are_diagnosed_without_affecting_valid_shapes() {
        for field in prepare_args().as_object().unwrap().keys() {
            let mut args = prepare_args();
            args.as_object_mut().unwrap().remove(field);
            let error = rejected(prepare(args), true);
            assert_eq!(error["invalid_field"], format!("/args/{field}"));
            assert_eq!(error["constraint"], "required");
        }
        for scope in [json!([]), json!(["src/filter.js"])] {
            let mut args = prepare_args();
            args["declared_scope"] = scope;
            assert!(rejected(prepare(args), true).get("invalid_field").is_none());
        }
        for (field, value, constraint) in [
            ("claim_id", Value::Null, "type"),
            ("claim_id", json!(""), "minLength"),
            ("declared_scope", Value::Null, "type"),
            ("declared_scope", json!("private-value-sentinel"), "type"),
            ("input_digest", Value::Null, "type"),
            ("input_digest", json!("private-value-sentinel"), "pattern"),
            ("expected_work_version", json!("0"), "pattern"),
        ] {
            let mut args = prepare_args();
            args[field] = value;
            let error = rejected(prepare(args), true);
            assert_eq!(error["invalid_field"], format!("/args/{field}"));
            assert_eq!(error["constraint"], constraint);
            assert!(!error.to_string().contains("private-"));
        }
    }

    #[test]
    fn checkpoint_rejections_name_missing_fields_and_hide_unknown_args() {
        for field in ["session_id", "context_hash"] {
            let mut args = checkpoint_args();
            args.as_object_mut().unwrap().remove(field);
            let error = rejected(checkpoint(args), true);
            assert_eq!(error["invalid_field"], format!("/args/{field}"));
            assert_eq!(error["constraint"], "required");
        }

        let mut args = checkpoint_args();
        args["private-key-sentinel"] = json!("private-value-sentinel");
        let error = rejected(checkpoint(args), true);
        assert_eq!(error["invalid_field"], "/args");
        assert_eq!(error["constraint"], "unexpected_field");
        assert_eq!(error["expected_fields"].as_array().unwrap().len(), 8);
        assert!(!error.to_string().contains("private-"));
        assert!(error.to_string().len() < 1024);
    }

    #[test]
    fn task_intake_and_session_unknown_args_are_diagnosed_without_echoing_them() {
        let mut start = json!({"conversation_id":"host-conversation"});
        start["private-field-sentinel"] = json!("private-value-sentinel");
        let error = rejected(operation("session.start", start), true);
        assert_eq!(error["invalid_field"], "/args");
        assert_eq!(error["constraint"], "unexpected_field");
        assert_eq!(
            error["expected_fields"],
            json!(["client_info", "conversation_id"])
        );
        assert!(!error.to_string().contains("private-field-sentinel"));
        assert!(!error.to_string().contains("private-value-sentinel"));

        for (op, mut args, expected_count) in [
            (
                "task.assign",
                json!({
                    "assignee_person_id":"person",
                    "expected_responsibility_version":"0"
                }),
                4,
            ),
            (
                "task.accept_assignment",
                json!({
                    "session_id":"session",
                    "expected_session_version":"1",
                    "expected_responsibility_version":"1",
                    "expected_work_version":"0",
                    "ttl_seconds":60,
                    "assignment_request_key":"assignment"
                }),
                6,
            ),
            (
                "task.claim_available",
                json!({
                    "session_id":"session",
                    "expected_session_version":"1",
                    "expected_responsibility_version":"0",
                    "expected_work_version":"0",
                    "ttl_seconds":60
                }),
                5,
            ),
        ] {
            // This reproduces the observed stale client shape. conversation_id
            // is valid only for session.start and must not be reflected back.
            args["conversation_id"] = json!("private-value-sentinel");
            let error = rejected(operation(op, args), true);
            assert_eq!(error["invalid_field"], "/args", "{op}");
            assert_eq!(error["constraint"], "unexpected_field", "{op}");
            assert_eq!(
                error["expected_fields"].as_array().unwrap().len(),
                expected_count,
                "{op}"
            );
            assert!(!error.to_string().contains("conversation_id"), "{op}");
            assert!(
                !error.to_string().contains("private-value-sentinel"),
                "{op}"
            );
            assert!(error.to_string().len() < 1024, "{op}");
        }
    }

    #[test]
    fn task_assign_session_pair_diagnoses_only_the_missing_counterpart() {
        for (provided, value, missing, counterpart, constraint) in [
            (
                "session_id",
                "private-session-value-sentinel",
                "expected_session_version",
                None,
                "required",
            ),
            (
                "expected_session_version",
                "736251",
                "session_id",
                None,
                "required",
            ),
            (
                "session_id",
                "private-session-value-sentinel",
                "expected_session_version",
                Some(Value::Null),
                "type",
            ),
            (
                "expected_session_version",
                "736251",
                "session_id",
                Some(Value::Null),
                "type",
            ),
        ] {
            let mut args = json!({
                "assignee_person_id":"person",
                "expected_responsibility_version":"0"
            });
            args[provided] = json!(value);
            if let Some(counterpart) = counterpart {
                args[missing] = counterpart;
            }
            let error = rejected(operation("task.assign", args), true);
            assert_eq!(error["invalid_field"], format!("/args/{missing}"));
            assert_eq!(error["constraint"], constraint);
            assert!(!error.to_string().contains(provided));
            assert!(!error.to_string().contains(value));
        }

        let base = json!({
            "assignee_person_id":"person",
            "expected_responsibility_version":"0"
        });
        assert!(
            rejected(operation("task.assign", base.clone()), true)
                .get("invalid_field")
                .is_none()
        );
        let mut paired = base.clone();
        paired["session_id"] = json!("session");
        paired["expected_session_version"] = json!("1");
        assert!(
            rejected(operation("task.assign", paired), true)
                .get("invalid_field")
                .is_none()
        );
        for nullable in [
            json!({"session_id":null,"expected_session_version":null}),
            json!({"session_id":null}),
            json!({"expected_session_version":null}),
        ] {
            let mut args = base.clone();
            args.as_object_mut()
                .unwrap()
                .extend(nullable.as_object().unwrap().clone());
            assert!(
                rejected(operation("task.assign", args), true)
                    .get("invalid_field")
                    .is_none()
            );
        }
    }

    #[test]
    fn session_identity_diagnostics_preserve_character_bounds_and_report_runtime_limits() {
        for value in ["a".repeat(128), "é".repeat(64)] {
            let input = operation("session.start", json!({"conversation_id":value}));
            assert!(rejected(input, true).get("invalid_field").is_none());
        }

        let over_bytes = "é".repeat(65);
        let error = rejected(
            operation(
                "session.start",
                json!({"conversation_id":over_bytes.clone()}),
            ),
            true,
        );
        assert_eq!(error["invalid_field"], "/args/conversation_id");
        assert_eq!(error["constraint"], "x-identity-utf8.maxUtf8Bytes");
        assert_eq!(error["maximum_bytes"], 128);
        assert!(!error.to_string().contains(&over_bytes));

        let with_control = "identity\u{0007}sentinel";
        let error = rejected(
            operation("session.start", json!({"conversation_id":with_control})),
            true,
        );
        assert_eq!(error["invalid_field"], "/args/conversation_id");
        assert_eq!(error["constraint"], "x-identity-utf8.rejectControls");
        assert!(!error.to_string().contains(with_control));
    }

    #[test]
    fn command_request_id_uses_the_same_private_runtime_boundary_diagnostic() {
        for value in ["a".repeat(128), "é".repeat(64)] {
            let mut input = operation(
                "session.start",
                json!({"conversation_id":"host-conversation"}),
            );
            input["request_id"] = json!(value);
            assert!(rejected(input, true).get("invalid_field").is_none());
        }

        let over_bytes = "é".repeat(65);
        let mut input = operation(
            "session.start",
            json!({"conversation_id":"host-conversation"}),
        );
        input["request_id"] = json!(over_bytes.clone());
        let error = rejected(input, true);
        assert_eq!(error["invalid_field"], "/request_id");
        assert_eq!(error["constraint"], "x-identity-utf8.maxUtf8Bytes");
        assert_eq!(error["maximum_bytes"], 128);
        assert!(!error.to_string().contains(&over_bytes));

        let with_control = "request\u{0007}sentinel";
        let mut input = operation(
            "session.start",
            json!({"conversation_id":"host-conversation"}),
        );
        input["request_id"] = json!(with_control);
        let error = rejected(input, true);
        assert_eq!(error["invalid_field"], "/request_id");
        assert_eq!(error["constraint"], "x-identity-utf8.rejectControls");
        assert!(!error.to_string().contains(with_control));
    }

    #[test]
    fn checkpoint_summary_reports_utf8_bytes_without_echoing_input() {
        let diagnose = |summary: Value| {
            let mut args = checkpoint_args();
            args["progress"] = json!({"phase":"testing","summary":summary});
            rejected(checkpoint(args), true)
        };
        for exact in ["x".repeat(2048), format!("{}ok", "测".repeat(682))] {
            assert_eq!(exact.len(), 2048);
            assert!(diagnose(json!(exact)).get("invalid_field").is_none());
            let error = diagnose(json!(format!("{exact}!")));
            assert_eq!(error["code"], "InvalidInput");
            assert_eq!(error["invalid_field"], "/args/progress/summary");
            assert_eq!(error["constraint"], "x-max-utf8-bytes");
            assert_eq!(error["maximum_bytes"], 2048);
            assert_eq!(error["actual_bytes"], 2049);
            assert!(error["message"].as_str().unwrap().contains("2049"));
            assert!(
                error["next_step"]
                    .as_str()
                    .unwrap()
                    .contains("2048 UTF-8 bytes")
            );
            assert!(!error.to_string().contains("测"));
            assert!(!error.to_string().contains("xxx"));
        }
        assert!(
            diagnose(json!("checked\nnext\tstep"))
                .get("invalid_field")
                .is_none()
        );
        for (value, constraint) in [
            (json!("checked\r\nnext"), "pattern"),
            (json!(" \t"), "minLength"),
            (json!(null), "type"),
            (json!({"hidden-key":"hidden-value"}), "type"),
        ] {
            let error = diagnose(value);
            assert_eq!(error["invalid_field"], "/args/progress/summary");
            assert_eq!(error["constraint"], constraint);
            assert!(error.get("actual_bytes").is_none());
            assert!(!error.to_string().contains("hidden-"));
        }
    }

    fn checkpoint_tests(tests: Value) -> Value {
        let mut args = checkpoint_args();
        args["progress"] = json!({"phase":"testing","summary":"Checks in progress","tests":tests});
        checkpoint(args)
    }

    #[test]
    fn checkpoint_test_entries_identify_the_first_bad_item_without_echoing_input() {
        let valid = json!({"name":"private-check","outcome":"not_run","reference":null});
        for (entry, suffix, constraint) in [
            (json!("private-check"), "", "type"),
            (
                json!({"name":"private-check","status":"private-value"}),
                "/outcome",
                "required",
            ),
            (
                json!({"name":"private-check","outcome":"private-value"}),
                "/outcome",
                "enum",
            ),
            (json!({"name":false,"outcome":"passed"}), "/name", "type"),
            (
                json!({"name":"private-check","outcome":"failed","private/key~":"private-value"}),
                "",
                "unexpected_field",
            ),
            (
                json!({"name":"private-check","outcome":"passed","reference":42}),
                "/reference",
                "type",
            ),
        ] {
            let error = rejected(
                checkpoint_tests(json!([valid, entry, "private-tail"])),
                true,
            );
            assert_eq!(error["code"], "InvalidInput");
            assert_eq!(
                error["invalid_field"],
                format!("/args/progress/tests/1{suffix}")
            );
            assert_eq!(error["constraint"], constraint);
            assert_eq!(error["item_index"], 1);
            let shape = &error["expected_item"];
            assert_eq!(shape["type"], "object");
            assert_eq!(shape["required"], json!(["name", "outcome"]));
            assert_eq!(shape["additionalProperties"], false);
            assert_eq!(
                shape["properties"]["outcome"]["enum"],
                json!(["passed", "failed", "not_run"])
            );
            assert_eq!(
                shape["properties"]["reference"]["type"],
                json!(["string", "null"])
            );
            assert!(error["message"].as_str().unwrap().contains("item 2"));
            let public = error.to_string();
            assert!(!public.contains("private"));
            assert!(!public.contains("status"));
            assert!(public.len() < 1024);
        }

        let whole = rejected(checkpoint_tests(json!("private-check")), true);
        assert_eq!(whole["invalid_field"], "/args/progress/tests");
        assert_eq!(whole["constraint"], "type");
        assert_eq!(whole["expected_item"]["type"], "object");
        assert!(whole.get("item_index").is_none());
        assert!(!whole.to_string().contains("private"));
    }

    #[test]
    fn checkpoint_list_text_matches_feedback_bounds() {
        let error = rejected(checkpoint_tests(Value::Null), true);
        assert_eq!(error["invalid_field"], "/args/progress/tests");
        assert_eq!(error["constraint"], "type");
        for (name, cause) in [
            ("审".repeat(86), "x-max-utf8-bytes"),
            ("  ".to_string(), "minLength"),
            ("private\u{0007}".to_string(), "pattern"),
        ] {
            let error = rejected(
                checkpoint_tests(json!([{"name":name,"outcome":"passed"}])),
                true,
            );
            assert_eq!(error["invalid_field"], "/args/progress/tests/0/name");
            assert_eq!(error["constraint"], cause);
            if cause == "x-max-utf8-bytes" {
                assert_eq!(error["maximum_bytes"], 256);
                assert!(
                    error["message"]
                        .as_str()
                        .unwrap()
                        .contains("256 UTF-8 bytes")
                );
            }
            assert!(!error.to_string().contains("private"));
        }
        let name = "审".repeat(85) + "a";
        let valid = checkpoint_tests(json!([{"name":name,"outcome":"passed","reference":null}]));
        assert!(rejected(valid, true).get("invalid_field").is_none());
    }

    #[test]
    fn checkpoint_lists_check_cardinality_first_and_preserve_accepted_shapes() {
        let valid = json!({"name":"unit checks","outcome":"passed"});
        for tests in [
            json!([]),
            json!([valid, {"name":"lint","outcome":"failed","reference":"report.txt"}]),
            json!(vec![valid; 8]),
        ] {
            assert!(
                rejected(checkpoint_tests(tests), true)
                    .get("invalid_field")
                    .is_none()
            );
        }
        let input = checkpoint_tests(json!(vec!["private-input"; 9]));
        let error = rejected(input.clone(), true);
        assert_eq!(error["invalid_field"], "/args/progress/tests");
        assert_eq!(error["constraint"], "maxItems");
        assert_eq!(error["maximum_items"], 8);
        assert!(error.get("item_index").is_none());
        assert!(!error.to_string().contains("private"));

        for mut existing in [
            json!({"code":"Forbidden"}),
            json!({"code":"InvalidInput","invalid_field":"/work_id","constraint":"required"}),
        ] {
            let original = existing.clone();
            add_input_diagnostic(&mut existing, &input, true);
            assert_eq!(existing, original);
        }
        let mut args = checkpoint_args();
        args["progress"] = json!({"phase":"testing","summary":"Testing","waits":null,
            "artifacts":[{"label":"private-input"}]});
        let error = rejected(checkpoint(args), true);
        assert_eq!(
            error["invalid_field"],
            "/args/progress/artifacts/0/reference"
        );
        assert_eq!(
            error["expected_item"]["required"],
            json!(["label", "reference"])
        );
        assert!(!error.to_string().contains("private"));
    }

    #[test]
    fn published_array_checks_have_a_shared_budget_and_skip_untyped_content() {
        let list = json!({"type":"array","minItems":1,"items":{"type":"string"}});
        let short = shape_issue(&json!([]), &list, "/args/list").unwrap();
        assert_eq!(short["constraint"], "minItems");
        assert_eq!(short["minimum_items"], 1);
        let mut inputs = vec![json!("value"); ARRAY_ITEM_BUDGET - 1];
        inputs.push(json!(false));
        let nested = json!({"type":"array","items":list});
        let data = json!([inputs]);
        assert!(shape_issue(&data, &nested, "/args/list").is_none());
        let last = shape_issue(&data[0], &list, "/args/list").unwrap();
        assert_eq!(last["item_index"], ARRAY_ITEM_BUDGET - 1);
        assert_eq!(last["expected_item"]["type"], "string");
        assert!(shape_issue(&data, &json!({"type":"array"}), "/args/list").is_none());

        let mut deep = json!(false);
        let mut schema = json!({"type":"string"});
        for _ in 0..=MAX_DIAGNOSTIC_DEPTH {
            deep = json!([deep]);
            schema = json!({"type":"array","items":schema});
        }
        assert!(shape_issue(&deep, &schema, "").is_none());
    }

    #[test]
    fn checkpoint_schema_accepts_required_shape_and_optional_feedback() {
        let schema = catalog()
            .into_iter()
            .find(|tool| tool.name == "awr_team_command")
            .unwrap()
            .input_schema;
        let branch = schema["allOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|branch| branch["if"]["properties"]["op"]["const"] == "session.checkpoint")
            .unwrap();
        let args_schema = &branch["then"]["properties"]["args"];
        assert_eq!(args_schema["additionalProperties"], false);
        assert_eq!(
            args_schema["required"],
            json!([
                "session_id",
                "expected_session_version",
                "context_hash",
                "next_action",
                "open_loops"
            ])
        );
        let fields = args_schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            fields,
            std::collections::BTreeSet::from([
                "client_info",
                "context_hash",
                "expected_session_version",
                "next_action",
                "open_loops",
                "progress",
                "session_id",
                "usage",
            ])
        );

        let required_only = checkpoint(checkpoint_args());
        assert!(rejected(required_only, true).get("invalid_field").is_none());

        let mut optional = checkpoint_args();
        optional["client_info"] = json!({"product":"Synthetic Agent"});
        optional["progress"] = json!({"phase":"testing","summary":"Focused checks are running."});
        optional["usage"] = json!({
            "source":"synthetic-test",
            "source_ref":"unit",
            "counter_id":"counter",
            "scope":"host_session",
            "coverage":"complete",
            "observed_at_unix_ms":1,
            "input_tokens":1
        });
        assert!(
            rejected(checkpoint(optional), true)
                .get("invalid_field")
                .is_none()
        );
    }

    #[test]
    fn evidence_rejection_points_to_required_fields_and_the_closed_container() {
        let args = json!({"session_id":"session","expected_session_version":"1","payload":null,"dirty_tree":false});
        let mut input = command(args.clone());
        input["args"].as_object_mut().unwrap().remove("dirty_tree");
        assert_eq!(rejected(input, true)["invalid_field"], "/args/dirty_tree");
        let mut input = command(args);
        input["args"]["synthetic-secret-key"] = json!("synthetic-secret-value");
        let error = rejected(input, true);
        assert_eq!(error["invalid_field"], "/args");
        assert_eq!(error["constraint"], "unexpected_field");
        assert!(
            error["expected_fields"]
                .as_array()
                .unwrap()
                .contains(&json!("artifact_text"))
        );
        assert!(!error.to_string().contains("synthetic-secret"));
        assert!(error.to_string().len() < 1024);
    }

    #[test]
    fn delivery_evidence_rejections_name_known_fields_without_walking_the_payload() {
        let delivery = |args: Value| {
            let mut input = command(args);
            input["op"] = json!("delivery.evidence.submit");
            input
        };
        let digest = "a".repeat(64);
        let base = json!({"session_id":"session","expected_session_version":"1","dirty_tree":false,
            "delivery_payload":{"delivery_candidate_digest":digest,"passed":true,"note":"kept"}});
        // A valid shape, including preserved unknown payload keys, is not diagnosed.
        assert!(
            rejected(delivery(base.clone()), true)
                .get("invalid_field")
                .is_none()
        );
        // A missing typed payload is named at its known field.
        let mut missing = base.clone();
        missing.as_object_mut().unwrap().remove("delivery_payload");
        let error = rejected(delivery(missing), true);
        assert_eq!(error["invalid_field"], "/args/delivery_payload");
        assert_eq!(error["constraint"], "required");
        // A stringified or scalar payload is a type error, without echoing it.
        for payload in [json!("private-value-sentinel"), Value::Null, json!([])] {
            let mut typed = base.clone();
            typed["delivery_payload"] = payload;
            let error = rejected(delivery(typed), true);
            assert_eq!(error["invalid_field"], "/args/delivery_payload");
            assert_eq!(error["constraint"], "type");
            assert!(!error.to_string().contains("private-value-sentinel"));
        }
        // A missing known digest inside the object is named; arbitrary payload
        // keys are never walked or echoed.
        let mut no_digest = base.clone();
        no_digest["delivery_payload"] = json!({"note":"private-value-sentinel"});
        let error = rejected(delivery(no_digest), true);
        assert_eq!(
            error["invalid_field"],
            "/args/delivery_payload/delivery_candidate_digest"
        );
        assert_eq!(error["constraint"], "required");
        assert!(!error.to_string().contains("private-value-sentinel"));
        // Unknown args fields close at the container without echoing their names.
        let mut unknown = base.clone();
        unknown["private-key-sentinel"] = json!("private-value-sentinel");
        let error = rejected(delivery(unknown), true);
        assert_eq!(error["invalid_field"], "/args");
        assert_eq!(error["constraint"], "unexpected_field");
        let fields = error["expected_fields"].as_array().unwrap();
        assert!(fields.contains(&json!("delivery_payload")));
        assert!(!fields.contains(&json!("payload")));
        assert!(!error.to_string().contains("private-"));
        assert!(error.to_string().len() < 1024);
    }

    #[test]
    fn diagnostics_do_not_echo_values_or_malformed_operation_names() {
        let mut input = command(
            json!({"session_id":"session","expected_session_version":"1","payload":{},"dirty_tree":false}),
        );
        input["expected_project_revision"] = json!("synthetic-secret-value");
        let error = rejected(input.clone(), true);
        assert_eq!(error["invalid_field"], "/expected_project_revision");
        assert_eq!(error["constraint"], "pattern");
        assert!(!error.to_string().contains("synthetic-secret"));
        input["op"] = json!("synthetic-secret-operation");
        input["expected_project_revision"] = json!("1");
        let error = rejected(input, true);
        assert_eq!(error["invalid_field"], "/op");
        assert!(!error.to_string().contains("synthetic-secret"));
    }

    #[test]
    fn malformed_query_bounds_are_precise_and_do_not_replace_validator_diagnostics() {
        for value in [json!(-1), json!(65536)] {
            let error = rejected(
                json!({"protocol_version":1,"op":"work.next","limit":value}),
                false,
            );
            assert_eq!(error["invalid_field"], "/limit");
            assert_eq!(error["constraint"], "bounds");
            assert_eq!(error["minimum"], 1);
            assert_eq!(error["maximum"], 100);
            assert!(
                error["action_guidance"]["next_action"]
                    .as_str()
                    .unwrap()
                    .contains("read query")
            );
            assert!(error.get("next_step").is_none());
        }
        let input = json!({"protocol_version":1,"op":"work.next","max_context_bytes":65536});
        let query: WorkstreamQuery = serde_json::from_value(input.clone()).unwrap();
        let mut error = query
            .validate()
            .unwrap_err()
            .query_input_diagnostic()
            .unwrap();
        let original = error.clone();
        add_input_diagnostic(&mut error, &input, false);
        assert_eq!(error, original);
    }

    #[test]
    fn inspection_requires_its_record_selector_and_generic_payload_is_untouched() {
        for (op, field) in [
            ("review.inspect", "/review_round_id"),
            ("evidence.inspect", "/evidence_id"),
        ] {
            let error = rejected(
                json!({"protocol_version":1,"op":op,"work_id":"work"}),
                false,
            );
            assert_eq!(error["invalid_field"], field);
            assert_eq!(error["constraint"], "required");
        }
        for payload in [
            Value::Null,
            json!(true),
            json!("report"),
            json!([1, 2]),
            json!({"synthetic-secret-key":"synthetic-secret-value"}),
        ] {
            let error = rejected(
                command(
                    json!({"session_id":"session","expected_session_version":"1","payload":payload,"dirty_tree":false}),
                ),
                true,
            );
            assert!(error.get("invalid_field").is_none());
        }
        let mut forbidden = json!({"code":"Forbidden"});
        add_input_diagnostic(&mut forbidden, &json!({}), true);
        assert_eq!(forbidden, json!({"code":"Forbidden"}));
    }

    fn start(args: Value) -> Value {
        let mut input = command(args);
        input["op"] = json!("execution.start");
        input
    }

    fn start_args() -> Value {
        json!({
            "session_id":"session",
            "expected_session_version":"1",
            "execution_id":"execution",
            "expected_execution_version":"1",
            "expected_work_version":"1",
            "claim_id":"claim",
            "expected_fence":"1",
            "expected_lease_version":"1",
            "execution_mode":"caller_managed"
        })
    }

    #[test]
    fn execution_start_missing_mode_names_the_required_field() {
        let mut args = start_args();
        args.as_object_mut().unwrap().remove("execution_mode");
        let error = rejected(start(args), true);
        assert_eq!(error["invalid_field"], "/args/execution_mode");
        assert_eq!(error["constraint"], "required");
        assert!(!error.to_string().contains("private-"));
        assert!(error.to_string().len() < 1024);
    }

    #[test]
    fn execution_start_rejections_name_bounds_types_and_conditional_digests() {
        for field in [
            "session_id",
            "expected_session_version",
            "execution_id",
            "expected_execution_version",
            "expected_work_version",
            "claim_id",
            "expected_fence",
            "expected_lease_version",
            "execution_mode",
        ] {
            let mut args = start_args();
            args.as_object_mut().unwrap().remove(field);
            let error = rejected(start(args), true);
            assert_eq!(error["invalid_field"], format!("/args/{field}"), "{field}");
            assert_eq!(error["constraint"], "required", "{field}");
        }
        for (field, value, constraint) in [
            ("expected_work_version", json!("0"), "pattern"),
            ("expected_fence", json!("0"), "pattern"),
            ("expected_lease_version", json!("0"), "pattern"),
            ("expected_execution_version", json!("0"), "pattern"),
            ("expected_session_version", json!("0"), "pattern"),
            ("execution_id", Value::Null, "type"),
            ("execution_mode", Value::Null, "type"),
            ("claim_id", json!(1), "type"),
            ("expected_fence", json!(1), "type"),
            ("execution_mode", json!("private-value-sentinel"), "enum"),
            (
                "expected_input_digest",
                json!("private-value-sentinel"),
                "pattern",
            ),
        ] {
            let mut args = start_args();
            args[field] = value;
            let error = rejected(start(args), true);
            assert_eq!(error["invalid_field"], format!("/args/{field}"), "{field}");
            assert_eq!(error["constraint"], constraint, "{field}");
            assert!(!error.to_string().contains("private-"));
            assert!(error.to_string().len() < 1024);
        }

        let mut unknown = start_args();
        unknown["private-key-sentinel"] = json!("private-value-sentinel");
        let error = rejected(start(unknown), true);
        assert_eq!(error["invalid_field"], "/args");
        assert_eq!(error["constraint"], "unexpected_field");
        let fields = error["expected_fields"].as_array().unwrap();
        assert_eq!(fields.len(), 10);
        assert!(fields.contains(&json!("execution_mode")));
        assert!(fields.contains(&json!("expected_input_digest")));
        assert!(!error.to_string().contains("private-"));

        let digest = "a".repeat(64);
        for mode in ["caller_managed", "reference_write_v1"] {
            let mut args = start_args();
            args["execution_mode"] = json!(mode);
            let omitted = rejected(start(args.clone()), true);
            args["expected_input_digest"] = Value::Null;
            let null_digest = rejected(start(args.clone()), true);
            args["expected_input_digest"] = json!(digest);
            let supplied = rejected(start(args), true);
            if mode == "caller_managed" {
                assert!(omitted.get("invalid_field").is_none(), "{mode} omitted");
                assert!(null_digest.get("invalid_field").is_none(), "{mode} null");
                assert!(supplied.get("invalid_field").is_none(), "{mode} digest");
            } else {
                assert_eq!(omitted["invalid_field"], "/args/expected_input_digest");
                assert_eq!(omitted["constraint"], "required");
                assert_eq!(null_digest["invalid_field"], "/args/expected_input_digest");
                assert_eq!(null_digest["constraint"], "type");
                assert!(supplied.get("invalid_field").is_none(), "{mode} digest");
            }
        }

        let mut acquire = command(json!({
            "session_id":"session",
            "expected_session_version":"1",
            "expected_work_version":"0",
            "ttl_seconds":60
        }));
        acquire["op"] = json!("claim.acquire");
        assert!(rejected(acquire, true).get("invalid_field").is_none());
        let evidence = command(json!({
            "session_id":"session",
            "expected_session_version":"1",
            "payload":{"note":"measured"},
            "dirty_tree":true,
            "input_digest":null
        }));
        assert!(rejected(evidence, true).get("invalid_field").is_none());
        let mut prepare_zero = prepare_args();
        prepare_zero["expected_work_version"] = json!("0");
        assert_eq!(
            rejected(prepare(prepare_zero), true)["constraint"],
            "pattern"
        );
    }

    #[test]
    fn closed_args_hide_foreign_fields_even_when_their_values_are_malformed() {
        for version in [json!("1"), json!(1), json!("private-version")] {
            let input = operation(
                "session.start",
                json!({
                    "conversation_id":"conversation",
                    "expected_session_version":version
                }),
            );
            let error = rejected(input, true);
            assert_eq!(error["invalid_field"], "/args");
            assert_eq!(error["constraint"], "unexpected_field");
            assert!(!error.to_string().contains("expected_session_version"));
            assert!(!error.to_string().contains("private-"));
        }
        let mut args = checkpoint_args();
        args["expected_session_version"] = json!("private-version");
        let error = rejected(checkpoint(args), true);
        assert_eq!(error["invalid_field"], "/args/expected_session_version");
        assert_eq!(error["constraint"], "pattern");
    }

    #[test]
    fn rework_resolution_diagnostics_distinguish_human_choices_from_review_verdicts() {
        let resolve = |args| rejected(operation("work.rework.resolve", args), true);
        let valid = json!({"escalation_id":"escalation","decision":"increase_budget",
            "note":"One more round\n\tto address the remaining finding."});
        for choice in ["reduce_scope", "increase_budget", "pause_or_cancel"] {
            let mut args = valid.clone();
            args["decision"] = json!(choice);
            assert!(resolve(args).get("invalid_field").is_none(), "{choice}");
        }
        for field in ["escalation_id", "decision", "note"] {
            let mut args = valid.clone();
            args.as_object_mut().unwrap().remove(field);
            let error = resolve(args);
            assert_eq!(error["invalid_field"], format!("/args/{field}"));
            assert_eq!(error["constraint"], "required");
        }
        for field in [
            "session_id",
            "expected_session_version",
            "round_id",
            "actor_id",
        ] {
            let mut args = valid.clone();
            args[field] = json!("private-value-sentinel");
            let error = resolve(args);
            assert_eq!(error["invalid_field"], "/args");
            assert_eq!(error["constraint"], "unexpected_field");
            assert!(!error.to_string().contains("private-"));
        }
        for (field, value, constraint) in [
            ("decision", json!("approve"), "enum"),
            ("decision", json!("reject"), "enum"),
            (
                "escalation_id",
                json!(" private-id"),
                "x-identity-utf8.rejectEdgeWhitespace",
            ),
            (
                "escalation_id",
                json!("private\nid"),
                "x-identity-utf8.rejectControls",
            ),
            (
                "escalation_id",
                json!("雪".repeat(43)),
                "x-identity-utf8.maxUtf8Bytes",
            ),
            ("note", json!(" \n\t"), "minLength"),
            ("note", json!("private-note\r"), "pattern"),
            ("note", json!("雪".repeat(1366)), "maxLength"),
        ] {
            let mut args = valid.clone();
            args[field] = value;
            let error = resolve(args);
            assert_eq!(error["invalid_field"], format!("/args/{field}"));
            assert_eq!(error["constraint"], constraint);
            assert!(!error.to_string().contains("private"));
        }
        let review = operation(
            "review.decide",
            json!({"session_id":"session",
            "expected_session_version":"1","round_id":"round","decision":"increase_budget",
            "reason":"Reviewed"}),
        );
        let error = rejected(review, true);
        assert_eq!(error["invalid_field"], "/args/decision");
        assert_eq!(error["constraint"], "enum");
    }

    #[test]
    fn review_rejections_point_to_note_reason_and_current_session_version_without_values() {
        for (op, args, field, constraint) in [
            (
                "work.rework",
                json!({"session_id":"session","expected_session_version":"1","round_id":"round","reason":"private-value-sentinel"}),
                "/args/note",
                "required",
            ),
            (
                "review.return",
                json!({"session_id":"session","expected_session_version":"1","round_id":"round","note":"private-value-sentinel"}),
                "/args/reason",
                "required",
            ),
            (
                "review.decide",
                json!({"session_id":"session","expected_session_version":"1","round_id":"round","reason":"reviewed","decision":"private-value-sentinel"}),
                "/args/decision",
                "enum",
            ),
            (
                "work.complete",
                json!({"session_id":"session","expected_session_version":"1","evidence_id":"evidence","context_complete":"private-value-sentinel"}),
                "/args/context_complete",
                "type",
            ),
            (
                "work.rework",
                json!({"session_id":"session","expected_session_version":2,"round_id":"round","note":"revised"}),
                "/args/expected_session_version",
                "type",
            ),
        ] {
            let mut input = command(args);
            input["op"] = json!(op);
            let error = rejected(input, true);
            assert_eq!(error["invalid_field"], field, "{op}");
            assert_eq!(error["constraint"], constraint, "{op}");
            assert!(!error.to_string().contains("private-value-sentinel"));
            assert!(error.to_string().len() < 1024);
        }
        let mut input = command(
            json!({"session_id":"session","expected_session_version":"1","round_id":"round","note":"revised","private-key-sentinel":"private-value-sentinel"}),
        );
        input["op"] = json!("work.rework");
        let error = rejected(input.clone(), true);
        assert_eq!(error["invalid_field"], "/args");
        assert_eq!(error["constraint"], "unexpected_field");
        assert_eq!(error["expected_fields"].as_array().unwrap().len(), 4);
        assert!(!error.to_string().contains("private-"));
        let mut state = json!({"code":"ReworkRequiresReturnedReview","action_guidance":{"next_action":"Inspect review.inspect"}});
        let before = state.clone();
        add_input_diagnostic(&mut state, &input, true);
        assert_eq!(state, before);
    }

    fn report(args: Value) -> Value {
        let mut input = command(args);
        input["op"] = json!("execution.report");
        input
    }

    fn report_args(outcome: &str) -> Value {
        let mut args = json!({
            "session_id":"session",
            "expected_session_version":"1",
            "execution_id":"execution",
            "expected_execution_version":"2",
            "outcome":outcome,
            "observed_paths":["src/output.rs"],
            "note":"Recorded the observed result.",
            "output_digest":Value::Null,
            "workspace_settlement":Value::Null,
            "baseline_transition":Value::Null
        });
        if outcome == "succeeded" {
            args["output_digest"] = json!("b".repeat(64));
        }
        args
    }

    #[test]
    fn report_advice_separates_missing_arguments_from_optional_provenance() {
        let input = report(
            json!({"outcome":"succeeded","note":"private text","unexpected":"private field"}),
        );
        let error = rejected(input, true);
        let advice = &error["report_guidance"];
        assert_eq!(
            advice["missing_args"],
            json!([
                "session_id",
                "expected_session_version",
                "execution_id",
                "expected_execution_version",
                "observed_paths",
                "output_digest"
            ])
        );
        let action = advice["next_action"].as_str().unwrap();
        assert!(action.contains("awr team execution report"));
        assert!(action.contains("Omit baseline_transition"));
        assert!(!error.to_string().contains("private"));
        let failed = rejected(report(json!({"outcome":"failed"})), true);
        assert!(
            !failed["report_guidance"]["missing_args"]
                .as_array()
                .unwrap()
                .contains(&json!("output_digest"))
        );
        assert!(
            rejected(command(json!({})), true)
                .get("report_guidance")
                .is_none()
        );
    }

    #[test]
    fn execution_report_schema_names_required_outcome_note_and_closed_branch() {
        let schema = catalog()
            .into_iter()
            .find(|tool| tool.name == "awr_team_command")
            .unwrap()
            .input_schema;
        let flat = &schema["properties"]["args"]["properties"];
        assert_eq!(
            flat["outcome"]["enum"],
            json!(["succeeded", "failed", "cancelled", "unknown"])
        );
        assert_eq!(flat["note"]["minLength"], 1);
        assert_eq!(flat["note"]["maxLength"], 4096);
        assert!(flat["note"].get("x-nonblank-utf8").is_none());
        assert_eq!(flat["output_digest"]["type"], json!(["string", "null"]));
        assert_eq!(flat["output_digest"]["pattern"], "^[0-9a-f]{64}$");
        assert_eq!(
            flat["workspace_settlement"]["type"],
            json!(["object", "null"])
        );
        assert_eq!(
            flat["baseline_transition"]["type"],
            json!(["object", "null"])
        );
        assert_eq!(flat["observed_paths"]["type"], "array");
        assert!(flat["observed_paths"].get("uniqueItems").is_none());
        assert_eq!(
            flat["expected_work_version"]["pattern"],
            "^(0|[1-9][0-9]*)$"
        );
        assert_eq!(flat["input_digest"]["type"], json!(["string", "null"]));
        assert_eq!(flat["execution_id"]["type"], json!(["string", "null"]));
        let report_branch = schema["allOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|branch| branch["if"]["properties"]["op"]["const"] == "execution.report")
            .unwrap();
        let report_args_schema = &report_branch["then"]["properties"]["args"];
        assert_eq!(report_args_schema["additionalProperties"], false);
        assert_eq!(
            report_args_schema["required"],
            json!([
                "session_id",
                "expected_session_version",
                "execution_id",
                "expected_execution_version",
                "outcome",
                "observed_paths",
                "note"
            ])
        );
        assert_eq!(
            report_args_schema["properties"]["execution_id"]["type"],
            "string"
        );
        assert_eq!(
            report_args_schema["properties"]["output_digest"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(
            report_args_schema["properties"]["note"]["x-nonblank-utf8"],
            true
        );
        let succeeded = &report_args_schema["allOf"][0];
        assert_eq!(
            succeeded["if"]["properties"]["outcome"]["const"],
            "succeeded"
        );
        assert_eq!(succeeded["then"]["required"], json!(["output_digest"]));
        assert_eq!(
            succeeded["then"]["properties"]["output_digest"]["type"],
            "string"
        );
        let start_branch = schema["allOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|branch| branch["if"]["properties"]["op"]["const"] == "execution.start")
            .unwrap();
        let start_required = &start_branch["then"]["properties"]["args"]["required"];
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

        for field in [
            "session_id",
            "expected_session_version",
            "execution_id",
            "expected_execution_version",
            "outcome",
            "observed_paths",
            "note",
        ] {
            let mut args = report_args("failed");
            args.as_object_mut().unwrap().remove(field);
            let error = rejected(report(args), true);
            assert_eq!(error["invalid_field"], format!("/args/{field}"), "{field}");
            assert_eq!(error["constraint"], "required", "{field}");
        }
        for outcome in ["failed", "cancelled", "unknown"] {
            let error = rejected(report(report_args(outcome)), true);
            assert!(error.get("invalid_field").is_none(), "{outcome}");
        }
        assert!(
            rejected(report(report_args("succeeded")), true)
                .get("invalid_field")
                .is_none()
        );
        let mut omitted_digest = report_args("succeeded");
        omitted_digest
            .as_object_mut()
            .unwrap()
            .remove("output_digest");
        let missing_digest = rejected(report(omitted_digest), true);
        assert_eq!(missing_digest["invalid_field"], "/args/output_digest");
        assert_eq!(missing_digest["constraint"], "required");
        let mut null_success = report_args("succeeded");
        null_success["output_digest"] = Value::Null;
        let null_digest = rejected(report(null_success), true);
        assert_eq!(null_digest["invalid_field"], "/args/output_digest");
        assert_eq!(null_digest["constraint"], "type");

        for (field, value, constraint) in [
            ("outcome", json!(1), "type"),
            ("outcome", json!("private-outcome-sentinel"), "enum"),
            ("note", json!(""), "minLength"),
            ("note", json!(" \n\t"), "minLength"),
            ("note", json!("private-note-sentinel\u{0000}"), "pattern"),
            ("note", json!("你".repeat(1366)), "maxLength"),
            ("output_digest", json!("private-digest-sentinel"), "pattern"),
            ("observed_paths", Value::Null, "type"),
            ("workspace_settlement", json!("private-settlement"), "type"),
            ("execution_id", Value::Null, "type"),
        ] {
            let mut args = report_args("failed");
            args[field] = value;
            let error = rejected(report(args), true);
            assert_eq!(error["invalid_field"], format!("/args/{field}"), "{field}");
            assert_eq!(error["constraint"], constraint, "{field}:{constraint}");
            let text = error.to_string();
            assert!(!text.contains("private-"));
            assert!(!text.contains("你"));
            assert!(text.len() < 1024);
        }
        let mut exact = report_args("failed");
        exact["note"] = json!(format!("{}x", "你".repeat(1365)));
        assert_eq!(exact["note"].as_str().unwrap().len(), 4096);
        assert!(
            rejected(report(exact), true).get("invalid_field").is_none(),
            "4096 UTF-8 bytes stay inside the parser bound"
        );

        let mut unknown = report_args("unknown");
        unknown["private-key-sentinel"] = json!("private-value-sentinel");
        let error = rejected(report(unknown), true);
        assert_eq!(error["invalid_field"], "/args");
        assert_eq!(error["constraint"], "unexpected_field");
        let fields = error["expected_fields"].as_array().unwrap();
        assert_eq!(fields.len(), 10);
        for name in [
            "outcome",
            "note",
            "output_digest",
            "observed_paths",
            "workspace_settlement",
            "baseline_transition",
        ] {
            assert!(fields.contains(&json!(name)), "{name}");
        }
        assert!(!error.to_string().contains("private-"));

        let mut omitted_failed = report_args("failed");
        omitted_failed
            .as_object_mut()
            .unwrap()
            .remove("output_digest");
        omitted_failed
            .as_object_mut()
            .unwrap()
            .remove("workspace_settlement");
        omitted_failed
            .as_object_mut()
            .unwrap()
            .remove("baseline_transition");
        assert!(
            rejected(report(omitted_failed), true)
                .get("invalid_field")
                .is_none()
        );
        let mut rework = command(json!({
            "session_id":"session",
            "expected_session_version":"1",
            "round_id":"round",
            "note":"你".repeat(1366)
        }));
        rework["op"] = json!("work.rework");
        assert!(
            rejected(rework, true).get("invalid_field").is_none(),
            "character maxLength on unrelated notes stays unchanged"
        );
        let mut acquire = command(json!({
            "session_id":"session",
            "expected_session_version":"1",
            "expected_work_version":"0",
            "ttl_seconds":60
        }));
        acquire["op"] = json!("claim.acquire");
        assert!(rejected(acquire, true).get("invalid_field").is_none());
        let evidence = command(json!({
            "session_id":"session",
            "expected_session_version":"1",
            "payload":{"note":"measured"},
            "dirty_tree":true,
            "input_digest":null
        }));
        assert!(rejected(evidence, true).get("invalid_field").is_none());
        assert!(
            rejected(start(start_args()), true)
                .get("invalid_field")
                .is_none()
        );
    }
}
