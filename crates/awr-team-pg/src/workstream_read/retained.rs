//! Display-only metadata retained during personal-project migration.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

fn checked_json(row: &tokio_postgres::Row) -> PgResult<Value> {
    let id: String = row.get(0);
    let bytes: Option<Vec<u8>> = row.get(3);
    let bytes = bytes.ok_or_else(|| PgError::SnapshotDrift(id.clone()))?;
    if row.get::<_, String>(2) != "finalized"
        || row.get::<_, String>(1) != crate::source::sha256_hex(&bytes)
        || row.get::<_, i64>(4) != bytes.len() as i64
        || bytes.len() > WorkstreamQuery::MAX_ARTIFACT_BYTES
    {
        return Err(PgError::SnapshotDrift(id));
    }
    serde_json::from_slice(&bytes).map_err(|_| PgError::SnapshotDrift(id))
}

fn historical_owner<'a>(value: &'a Value, work: &str) -> Option<&'a str> {
    if value["format"] != "awr-personal-history-v1"
        || value["work_id"] != work
        || value["historical_only"] != true
        || value["live_claims_imported"] != false
    {
        return None;
    }
    value["original_source_row"]["owner"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Call only with the already-authorized page. A current responsibility row,
/// including an explicit unassignment, always takes precedence over history.
pub(super) async fn owners(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    works: &[String],
) -> PgResult<BTreeMap<String, Value>> {
    let rows = tx
        .query(
            "SELECT DISTINCT a.id,a.sha256,a.state,a.content,a.byte_length,e.work_id
         FROM awr_team.artifacts a JOIN awr_team.evidence e
           ON (e.tenant_id,e.project_id,e.artifact_id)=(a.tenant_id,a.project_id,a.id)
         WHERE a.tenant_id=$1 AND a.project_id=$2 AND e.work_id=ANY($3)
           AND a.id='personal-history-' || e.work_id
           AND NOT EXISTS(SELECT 1 FROM awr_team.task_responsibilities t
             WHERE (t.tenant_id,t.project_id,t.work_id)=(e.tenant_id,e.project_id,e.work_id))",
            &[&tenant, &project, &works],
        )
        .await?;
    let mut result = BTreeMap::new();
    for row in rows {
        let work: String = row.get(5);
        let value = checked_json(&row)?;
        if let Some(name) = historical_owner(&value, &work) {
            result.insert(
                work,
                json!({"name":name,"provenance":"historical",
                "artifact_id":row.get::<_,String>(0),"sha256":row.get::<_,String>(1)}),
            );
        }
    }
    Ok(result)
}

fn normalize_legacy_goal_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("file://") {
        if let Some(idx) = rest.find("/docs/") {
            return rest[idx + 1..].to_owned();
        }
        if let Some((path_part, frag)) = rest.split_once('#') {
            let file_name = path_part.rsplit('/').next().unwrap_or(path_part);
            if !file_name.is_empty() {
                return format!("{file_name}#{frag}");
            }
        }
        if let Some(file_name) = rest.rsplit('/').next().filter(|s| !s.is_empty()) {
            return file_name.to_owned();
        }
    }
    trimmed.to_owned()
}

fn legacy_goal_matches_ref(entry_key: &str, goal_ref: &str) -> bool {
    if entry_key == goal_ref {
        return true;
    }
    let norm_entry = normalize_legacy_goal_key(entry_key);
    let norm_ref = normalize_legacy_goal_key(goal_ref);
    if norm_entry == norm_ref {
        return true;
    }
    if entry_key.starts_with("file://")
        && (entry_key.ends_with(&format!("/{goal_ref}")) || entry_key.ends_with(goal_ref))
    {
        return true;
    }
    if goal_ref.starts_with("file://")
        && (goal_ref.ends_with(&format!("/{entry_key}")) || goal_ref.ends_with(entry_key))
    {
        return true;
    }
    false
}

fn extract_markdown_goal_titles(
    files: &[Value],
    goals: &BTreeSet<String>,
) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    let Ok(restored) = crate::source::files_from_ref(&json!({"files": files})) else {
        return result;
    };
    let mut heading_by_slug: BTreeMap<String, String> = BTreeMap::new();
    for (path, bytes) in &restored {
        let lower_path = path.to_ascii_lowercase();
        if !(lower_path.ends_with("goals.md") || lower_path.ends_with("goal.md")) {
            continue;
        }
        let text = String::from_utf8_lossy(bytes);
        for line in text.lines() {
            let trimmed = line.trim();
            if !trimmed.starts_with('#') {
                continue;
            }
            let heading = trimmed.trim_start_matches('#').trim();
            if heading.is_empty() {
                continue;
            }
            let slug: String = heading
                .to_lowercase()
                .chars()
                .map(|c| if c.is_whitespace() { '-' } else { c })
                .collect();
            heading_by_slug
                .entry(slug.clone())
                .or_insert_with(|| heading.to_owned());
            heading_by_slug
                .entry(format!("{path}#{slug}").to_lowercase())
                .or_insert_with(|| heading.to_owned());
        }
    }
    for goal in goals {
        if let Some((_, frag)) = goal.split_once('#') {
            let frag_key = frag.trim().to_lowercase();
            let full_key = normalize_legacy_goal_key(goal).to_lowercase();
            if let Some(title) = heading_by_slug
                .get(&full_key)
                .or_else(|| heading_by_slug.get(&frag_key))
            {
                result.insert(goal.clone(), title.clone());
            }
        }
    }
    result
}

/// Authorized read of legacy retained `personal-project-goals` artifact when a
/// migrated project's registered ledger does not embed a `goals:` section.
pub(super) async fn legacy_personal_goals(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
) -> PgResult<Vec<awr_core::Goal>> {
    let streams: Vec<String> = auth
        .catalog
        .workstreams
        .iter()
        .filter(|s| {
            auth.access
                .authorize(&auth.catalog, s.id, WorkstreamAction::Read)
                .is_ok()
        })
        .map(|s| s.id.to_string())
        .collect();
    let row = tx
        .query_opt(
            "SELECT DISTINCT a.id,a.sha256,a.state,a.content,a.byte_length
         FROM awr_team.artifacts a JOIN awr_team.evidence e
           ON (e.tenant_id,e.project_id,e.artifact_id)=(a.tenant_id,a.project_id,a.id)
         JOIN awr_team.workstream_snapshot_ownership o
           ON (o.tenant_id,o.project_id,o.work_id)=(e.tenant_id,e.project_id,e.work_id)
         WHERE a.tenant_id=$1 AND a.project_id=$2 AND a.id='personal-project-goals'
           AND o.snapshot_id=$3 AND o.workstream_id=ANY($4)",
            &[&tenant, &project, &auth.snapshot, &streams],
        )
        .await?;
    let Some(row) = row else {
        return Ok(Vec::new());
    };
    let value = checked_json(&row)?;
    let Some(entries) = value.as_array() else {
        return Ok(Vec::new());
    };
    let mut seen = BTreeSet::new();
    let mut goals = Vec::new();
    for entry in entries {
        if entry["project_id"] != project {
            continue;
        }
        if entry.get("active").and_then(Value::as_i64) == Some(0) {
            continue;
        }
        let payload_obj: Option<Value> = entry.get("payload_json").and_then(|v| match v {
            Value::String(s) => serde_json::from_str(s).ok(),
            Value::Object(_) => Some(v.clone()),
            _ => None,
        });
        let raw_key = entry
            .get("external_key")
            .and_then(Value::as_str)
            .or_else(|| {
                payload_obj
                    .as_ref()
                    .and_then(|p| p.get("external_key"))
                    .and_then(Value::as_str)
            })
            .or_else(|| entry.get("id").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(raw_key) = raw_key else {
            continue;
        };
        let key = normalize_legacy_goal_key(raw_key);
        if key.is_empty() || key.len() > 128 || key.chars().any(char::is_control) {
            continue;
        }
        if !seen.insert(key.clone()) {
            continue;
        }
        let title = entry
            .get("title")
            .and_then(Value::as_str)
            .or_else(|| {
                payload_obj
                    .as_ref()
                    .and_then(|p| p.get("title"))
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&key)
            .to_owned();
        let status = entry
            .get("status")
            .and_then(Value::as_str)
            .or_else(|| {
                payload_obj
                    .as_ref()
                    .and_then(|p| p.get("status"))
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("active")
            .to_owned();
        let success_criteria: Vec<String> = payload_obj
            .as_ref()
            .and_then(|p| p.get("success_criteria"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let summary = payload_obj
            .as_ref()
            .and_then(|p| p.get("summary"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        goals.push(awr_core::Goal {
            meta: awr_core::ProjectionMeta {
                id: awr_core::Id::from(1),
                external_key: key,
                revision: 1,
                source_ref: awr_core::SourceRef {
                    source_id: awr_core::Id::from(1),
                    locator: "artifact://personal-project-goals".into(),
                    source_revision: 1,
                    source_fingerprint: String::new(),
                    pointer: None,
                    start_line: None,
                    end_line: None,
                    section_fingerprint: None,
                },
            },
            title,
            status,
            priority: payload_obj
                .as_ref()
                .and_then(|p| p.get("priority"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            success_criteria,
            summary,
        });
    }
    Ok(goals)
}

/// The global retained catalog has its own evidence/work authorization. Only
/// names referenced by this authorized graph page are returned to its caller.
pub(super) async fn goal_titles(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    auth: &ReaderAuthority,
    goals: &BTreeSet<String>,
) -> PgResult<BTreeMap<String, String>> {
    if goals.is_empty() {
        return Ok(BTreeMap::new());
    }
    let streams: Vec<String> = auth
        .catalog
        .workstreams
        .iter()
        .filter(|s| {
            auth.access
                .authorize(&auth.catalog, s.id, WorkstreamAction::Read)
                .is_ok()
        })
        .map(|s| s.id.to_string())
        .collect();
    let row = tx
        .query_opt(
            "SELECT DISTINCT a.id,a.sha256,a.state,a.content,a.byte_length
         FROM awr_team.artifacts a JOIN awr_team.evidence e
           ON (e.tenant_id,e.project_id,e.artifact_id)=(a.tenant_id,a.project_id,a.id)
         JOIN awr_team.workstream_snapshot_ownership o
           ON (o.tenant_id,o.project_id,o.work_id)=(e.tenant_id,e.project_id,e.work_id)
         WHERE a.tenant_id=$1 AND a.project_id=$2 AND a.id='personal-project-goals'
           AND o.snapshot_id=$3 AND o.workstream_id=ANY($4)",
            &[&tenant, &project, &auth.snapshot, &streams],
        )
        .await?;
    let mut result = BTreeMap::new();
    if let Some(row) = row {
        let value = checked_json(&row)?;
        if let Some(entries) = value.as_array() {
            for entry in entries {
                if entry["project_id"] != project {
                    continue;
                }
                let Some(title) = entry["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                for key in ["id", "external_key"] {
                    if let Some(entry_key) =
                        entry[key].as_str().map(str::trim).filter(|s| !s.is_empty())
                    {
                        for requested in goals {
                            if legacy_goal_matches_ref(entry_key, requested) {
                                result
                                    .entry(requested.clone())
                                    .or_insert_with(|| title.to_owned());
                            }
                        }
                    }
                }
            }
        }
    }
    // Registered Team workstream ledgers store goals inside the active source snapshot.
    // Fill any requested goal titles not already provided by legacy retained artifacts.
    if result.len() < goals.len() {
        let files = super::active_source_files(tx, tenant, project).await?;
        if !files.is_empty() {
            if let Ok(registered) = crate::source::registered_goal_ledger(&files) {
                for goal in registered {
                    let key = goal.meta.external_key.trim();
                    let title = goal.title.trim();
                    if !key.is_empty() && !title.is_empty() {
                        for requested in goals {
                            if legacy_goal_matches_ref(key, requested) {
                                result
                                    .entry(requested.clone())
                                    .or_insert_with(|| title.to_owned());
                            }
                        }
                    }
                }
            }
            if result.len() < goals.len() {
                for (requested, title) in extract_markdown_goal_titles(&files, goals) {
                    result.entry(requested).or_insert(title);
                }
            }
        }
    }
    Ok(result)
}

/// Extract display-only Strategy A historical provenance and non-blocking
/// historical dependency links for the already-authorized graph page.
pub(super) async fn historical_ledger_metadata(
    tx: &Transaction<'_>,
    tenant: &str,
    project: &str,
    works: &[String],
) -> PgResult<BTreeMap<String, awr_source::HistoricalLedgerWorkMeta>> {
    if works.is_empty() {
        return Ok(BTreeMap::new());
    }
    let files = super::active_source_files(tx, tenant, project).await?;
    if files.is_empty() {
        return Ok(BTreeMap::new());
    }
    let Ok(mut all) = crate::source::registered_ledger_history(&files) else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    for work in works {
        if let Some(meta) = all.remove(work) {
            out.insert(work.clone(), meta);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_only_display_attribution_for_its_exact_work() {
        let mut value = json!({"format":"awr-personal-history-v1","work_id":"a",
            "historical_only":true,"live_claims_imported":false,
            "original_source_row":{"owner":" historic-developer "}});
        assert_eq!(historical_owner(&value, "a"), Some("historic-developer"));
        assert_eq!(historical_owner(&value, "other"), None);
        value["live_claims_imported"] = json!(true);
        assert_eq!(historical_owner(&value, "a"), None);
        value["live_claims_imported"] = json!(false);
        value["original_source_row"]["owner"] = json!("  ");
        assert_eq!(historical_owner(&value, "a"), None);
    }
}
