use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use awr_team_pg::{RegisteredProject, WorkstreamReadStore};

use super::ProjectBinding;

/// Dynamic in-memory project binding registry backed by static `service.toml`
/// configuration and lazy PostgreSQL discovery (M2-2).
///
/// Newly created projects become immediately routable without editing TOML or
/// restarting `awr-server`, including across multi-replica deployments.
#[derive(Clone)]
pub(crate) struct ProjectRegistry {
    bindings: Arc<RwLock<BTreeMap<String, ProjectBinding>>>,
    titles: Arc<RwLock<BTreeMap<String, String>>>,
    known_tenants: Arc<Vec<String>>,
}

impl ProjectRegistry {
    pub(crate) fn from_bindings(list: Vec<ProjectBinding>) -> Self {
        let mut bindings = BTreeMap::new();
        let mut tenants = BTreeSet::new();
        for p in list {
            tenants.insert(p.tenant_id.clone());
            bindings.insert(p.key.clone(), p);
        }
        Self {
            bindings: Arc::new(RwLock::new(bindings)),
            titles: Arc::new(RwLock::new(BTreeMap::new())),
            known_tenants: Arc::new(tenants.into_iter().collect()),
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<ProjectBinding> {
        self.bindings
            .read()
            .ok()
            .and_then(|map| map.get(key).cloned())
    }

    #[cfg(test)]
    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.bindings
            .read()
            .ok()
            .is_some_and(|map| map.contains_key(key))
    }

    pub(crate) fn values(&self) -> Vec<ProjectBinding> {
        self.bindings
            .read()
            .map(|map| map.values().cloned().collect())
            .unwrap_or_default()
    }

    pub(crate) fn title_for(&self, key: &str) -> Option<String> {
        self.titles
            .read()
            .ok()
            .and_then(|map| map.get(key).cloned())
    }

    pub(crate) fn known_tenants(&self) -> &[String] {
        &self.known_tenants
    }

    /// Returns the sole configured tenant when unambiguous.
    pub(crate) fn primary_tenant(&self) -> Option<&str> {
        if self.known_tenants.len() == 1 {
            Some(self.known_tenants[0].as_str())
        } else {
            None
        }
    }

    pub(crate) fn insert_registered(&self, project: &RegisteredProject) {
        let mut existing_key: Option<String> = None;
        if let Ok(mut map) = self.bindings.write() {
            if let Some((key, _)) = map.iter().find(|(_, b)| {
                b.tenant_id == project.tenant_id && b.project_id == project.project_id
            }) {
                existing_key = Some(key.clone());
            } else {
                map.insert(
                    project.key.clone(),
                    ProjectBinding {
                        key: project.key.clone(),
                        tenant_id: project.tenant_id.clone(),
                        project_id: project.project_id.clone(),
                    },
                );
            }
        }
        let title_key = existing_key.unwrap_or_else(|| project.key.clone());
        if let Some(title) = project.title.as_ref().filter(|t| !t.is_empty()) {
            if let Ok(mut titles) = self.titles.write() {
                titles.entry(title_key).or_insert_with(|| title.clone());
            }
        }
    }

    pub(crate) fn remove_project(&self, tenant_id: &str, project_id: &str) {
        let mut removed_keys = Vec::new();
        if let Ok(mut map) = self.bindings.write() {
            map.retain(|key, binding| {
                let drop = binding.tenant_id == tenant_id && binding.project_id == project_id;
                if drop {
                    removed_keys.push(key.clone());
                }
                !drop
            });
        }
        if !removed_keys.is_empty() {
            if let Ok(mut titles) = self.titles.write() {
                for key in removed_keys {
                    titles.remove(&key);
                }
            }
        }
    }

    fn contains_project_id(&self, tenant_id: &str, project_id: &str) -> bool {
        self.bindings.read().ok().is_some_and(|map| {
            map.values()
                .any(|b| b.tenant_id == tenant_id && b.project_id == project_id)
        })
    }

    /// Fast cache lookup with lazy PostgreSQL discovery across configured tenants.
    pub(crate) async fn resolve(
        &self,
        store: &WorkstreamReadStore,
        key: &str,
    ) -> Option<ProjectBinding> {
        if let Some(binding) = self.get(key) {
            return Some(binding);
        }
        if !awr_team_pg::is_valid_project_key(key) {
            return None;
        }
        let registry = store.project_registry();
        for tenant_id in self.known_tenants.iter() {
            if let Ok(Some(found)) = registry.lookup_by_key(tenant_id, key).await {
                if self.contains_project_id(&found.tenant_id, &found.project_id) {
                    continue;
                }
                self.insert_registered(&found);
                return Some(ProjectBinding {
                    key: found.key,
                    tenant_id: found.tenant_id,
                    project_id: found.project_id,
                });
            }
        }
        None
    }

    /// Best-effort sync of all active projects for one tenant from PostgreSQL.
    pub(crate) async fn sync_tenant(&self, store: &WorkstreamReadStore, tenant_id: &str) {
        if tenant_id.is_empty() || !self.known_tenants.iter().any(|t| t == tenant_id) {
            return;
        }
        if let Ok(projects) = store
            .project_registry()
            .list_tenant_projects(tenant_id)
            .await
        {
            let active_ids: BTreeSet<String> =
                projects.iter().map(|p| p.project_id.clone()).collect();
            if !active_ids.is_empty() {
                let mut pruned_keys = Vec::new();
                if let Ok(mut map) = self.bindings.write() {
                    map.retain(|key, binding| {
                        let keep = binding.tenant_id != tenant_id
                            || active_ids.contains(&binding.project_id);
                        if !keep {
                            pruned_keys.push(key.clone());
                        }
                        keep
                    });
                }
                if !pruned_keys.is_empty() {
                    if let Ok(mut titles) = self.titles.write() {
                        for key in pruned_keys {
                            titles.remove(&key);
                        }
                    }
                }
            }
            for project in projects {
                self.insert_registered(&project);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_caches_static_and_dynamic_bindings_with_titles() {
        let reg = ProjectRegistry::from_bindings(vec![ProjectBinding {
            key: "alpha".into(),
            tenant_id: "tenant-a".into(),
            project_id: "proj-alpha".into(),
        }]);
        assert_eq!(reg.primary_tenant(), Some("tenant-a"));
        assert!(reg.contains_key("alpha"));
        assert!(!reg.contains_key("beta"));

        reg.insert_registered(&RegisteredProject {
            key: "beta".into(),
            tenant_id: "tenant-a".into(),
            project_id: "proj-beta".into(),
            title: Some("Beta Platform".into()),
        });
        assert!(reg.contains_key("beta"));
        assert_eq!(reg.title_for("beta").as_deref(), Some("Beta Platform"));
        assert_eq!(reg.values().len(), 2);
    }

    #[test]
    fn primary_tenant_is_none_when_multiple_tenants_configured() {
        let reg = ProjectRegistry::from_bindings(vec![
            ProjectBinding {
                key: "a".into(),
                tenant_id: "tenant-a".into(),
                project_id: "p1".into(),
            },
            ProjectBinding {
                key: "b".into(),
                tenant_id: "tenant-b".into(),
                project_id: "p2".into(),
            },
        ]);
        assert_eq!(reg.primary_tenant(), None);
        assert_eq!(reg.known_tenants(), &["tenant-a", "tenant-b"]);
    }

    #[test]
    fn insert_registered_does_not_duplicate_aliased_static_project_id() {
        let reg = ProjectRegistry::from_bindings(vec![ProjectBinding {
            key: "zzz".into(),
            tenant_id: "reader-tenant".into(),
            project_id: "reader-project".into(),
        }]);
        reg.insert_registered(&RegisteredProject {
            key: "p".into(),
            tenant_id: "reader-tenant".into(),
            project_id: "reader-project".into(),
            title: Some("Reader Project".into()),
        });
        assert_eq!(reg.values().len(), 1);
        assert!(reg.contains_key("zzz"));
        assert!(!reg.contains_key("p"));
        assert_eq!(reg.title_for("zzz").as_deref(), Some("Reader Project"));

        reg.remove_project("reader-tenant", "reader-project");
        assert!(reg.values().is_empty());
        assert!(!reg.contains_key("zzz"));
        assert_eq!(reg.title_for("zzz"), None);
    }
}
