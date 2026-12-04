use super::*;
use awr_core::{HostActor, HostEditOrigin, OrdinaryCompletionKind, OrdinaryWorkPolicy, Revision};
use awr_runtime::{HostChange, HostSaveRequest};
use awr_store::Store;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Cancelled,
    Completed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    work: String,
    status: Status,
    reason: String,
    expected_revision: Revision,
    source_fingerprint: String,
    request_key: String,
    confirmed_at: i64,
}

impl Edit {
    fn apply(self, entry: crate::LocalProject) -> Result<Value> {
        if awr_source::has_team_binding(&entry.root) {
            return Err(Error::RuleViolation(
                "This project uses Team authority.".into(),
            ));
        }
        let database = entry.root.join(".awr/state.db").canonicalize()?;
        if !database.starts_with(&entry.root) {
            return Err(Error::RuleViolation(
                "runtime database escapes the project root".into(),
            ));
        }
        let mut store = Store::open_existing(&database)?;
        let project = store.project_by_root(&entry.root)?;
        if Some(project.id.to_string()) != entry.project_id {
            return Err(Error::SourceConflict(
                "registered project identity changed".into(),
            ));
        }
        let work = bounded_key(&self.work, "work key")?;
        let change = match self.status {
            Status::Cancelled => HostChange::CancelWork {
                work,
                source_fingerprint: self.source_fingerprint,
            },
            Status::Completed => {
                let target = store.work_item(project.id, &work)?;
                let policy =
                    OrdinaryWorkPolicy::from_config(&target.source.config)?.ok_or_else(|| {
                        Error::RuleViolation(
                            "This task requires engineering completion evidence.".into(),
                        )
                    })?;
                HostChange::ConfirmOrdinary {
                    work,
                    source_fingerprint: self.source_fingerprint,
                    policy_fingerprint: policy.fingerprint()?,
                    kind: OrdinaryCompletionKind::UserConfirmation,
                    basis: self.reason.clone(),
                    confirmed_at: self.confirmed_at,
                    artifacts: vec![],
                }
            }
        };
        let request = HostSaveRequest {
            version: 1,
            request_key: self.request_key,
            actor: HostActor {
                host: "project-hub".into(),
                subject: "local-user".into(),
                origin: HostEditOrigin::Human,
            },
            reason: self.reason,
            change,
        };
        let report = awr_runtime::host_save(
            &mut store,
            &entry.root,
            request,
            self.expected_revision,
            None,
        )?;
        if let Some(error) = report.failure {
            return Err(error);
        }
        Ok(
            json!({"ok":true,"data":{"project_revision":report.value["project_revision"], "request_key":report.value["request_key"]}}),
        )
    }
}

pub(super) async fn save(
    RoutePath(key): RoutePath<String>,
    State(server): State<Arc<Server>>,
    headers: HeaderMap,
    Json(edit): Json<Edit>,
) -> Response {
    if headers
        .get("x-awr-project-progress-overview")
        .is_none_or(|v| v != "1")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(_permit) = server.capacity.try_acquire() else {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            Error::Storage("local viewer is busy; retry shortly".into()),
        );
    };
    let dir = server.dir.clone();
    let result =
        tokio::task::spawn_blocking(move || edit.apply(registry::select(&dir, &key)?)).await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => failure(StatusCode::CONFLICT, error),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
