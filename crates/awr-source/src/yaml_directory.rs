//! Sharded YAML ledger directory adapter (`yaml-directory-v1`).
//!
//! Discovers `.yaml` / `.yml` files inside a registered ledger directory so large
//! ledgers can be split by workstream, milestone, goal, or individual work item
//! without single-file write amplification or Git merge conflicts.
use crate::{
    LedgerMapping, Locator, Manifest, ParseContext, SourceAdapter, SourceSnapshot, SourceSpec,
    YamlLedgerAdapter, locator::git,
};
use awr_core::{DiagnosticLocation, Error, ProjectionBatch, Result, SourceDiagnostic};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn yaml_path(path: &Path) -> bool {
    path.extension()
        .and_then(|v| v.to_str())
        .is_some_and(|v| v.eq_ignore_ascii_case("yaml") || v.eq_ignore_ascii_case("yml"))
}

fn visible(path: &Path) -> bool {
    path.components()
        .all(|part| !part.as_os_str().to_string_lossy().starts_with('.'))
}

fn recursive_option(spec: &SourceSpec) -> Result<bool> {
    match spec.options.get("recursive") {
        None => Ok(true),
        Some(toml::Value::Boolean(flag)) => Ok(*flag),
        Some(_) => Err(Error::InvalidInput(
            "yaml-directory-v1 option 'recursive' must be a boolean".into(),
        )),
    }
}

fn mapping_for_directory_spec(spec: &SourceSpec) -> Result<LedgerMapping> {
    let mut stripped = spec.clone();
    stripped.options.remove("recursive");
    LedgerMapping::from_spec(&stripped)
}

fn is_single_item_document(doc: &Value, mapping: &LedgerMapping) -> bool {
    let Some(obj) = doc.as_object() else {
        return false;
    };
    if obj.contains_key("work_items")
        || obj.contains_key("goals")
        || obj.contains_key("plans")
        || obj.contains_key("evidence")
        || obj.contains_key("workstreams")
    {
        return false;
    }
    let id_key = mapping.source_field("id");
    let title_key = mapping.source_field("title");
    let has_id =
        obj.contains_key(id_key) || obj.contains_key("id") || obj.contains_key("work_id");
    let has_title = obj.contains_key(title_key) || obj.contains_key("title");
    has_id && has_title
}

pub struct YamlDirectoryAdapter;

impl YamlDirectoryAdapter {
    pub fn source_identity(
        &self,
        root: &Path,
        manifest: &Manifest,
        spec: &SourceSpec,
        child: &Locator,
    ) -> Result<String> {
        match (Locator::from_spec(root, manifest, spec)?, child) {
            (Locator::Git { revision, .. }, Locator::Git { path, .. }) => Locator::Git {
                revision,
                path: path.clone(),
            }
            .identity(),
            _ => child.identity(),
        }
    }
}

impl SourceAdapter for YamlDirectoryAdapter {
    fn name(&self) -> &'static str {
        "yaml-directory-v1"
    }

    fn discover(
        &self,
        root: &Path,
        manifest: &Manifest,
        spec: &SourceSpec,
    ) -> Result<Vec<Locator>> {
        if spec.domain != "ledger" {
            return Err(Error::InvalidInput(
                "yaml-directory-v1 requires the ledger domain".into(),
            ));
        }
        let recursive = recursive_option(spec)?;
        let _ = mapping_for_directory_spec(spec)?;
        let mut files = match Locator::from_spec(root, manifest, spec)? {
            Locator::File(directory) => {
                if !directory.is_dir() {
                    return Err(Error::InvalidInput(
                        "yaml-directory-v1 source must be a directory".into(),
                    ));
                }
                let mut pending = vec![directory];
                let mut files = vec![];
                while let Some(directory) = pending.pop() {
                    for entry in crate::open_dir_exact(&directory)?
                        .entries()
                        .map_err(|e| Error::SourceUnavailable(e.to_string()))?
                    {
                        let entry = entry.map_err(|e| Error::SourceUnavailable(e.to_string()))?;
                        if entry.file_name().to_string_lossy().starts_with('.') {
                            continue;
                        }
                        let kind = entry
                            .file_type()
                            .map_err(|e| Error::SourceUnavailable(e.to_string()))?;
                        // Symlink children are not implicit new authority roots.
                        if kind.is_dir() && recursive {
                            pending.push(directory.join(entry.file_name()));
                        } else if kind.is_file() && yaml_path(Path::new(&entry.file_name())) {
                            files.push(Locator::File(directory.join(entry.file_name())));
                        }
                        if files.len() + pending.len() > 4096 {
                            return Err(Error::BudgetExceeded {
                                required: files.len() + pending.len(),
                                budget: 4096,
                            });
                        }
                    }
                }
                files
            }
            Locator::Git { revision, path } => git_yaml_files(root, &revision, &path, recursive)?,
            Locator::Project { .. } => {
                return Err(Error::Unsupported(
                    "yaml-directory-v1 sources require a file:// or git:// locator".into(),
                ));
            }
        };
        files.sort_by_key(|locator| match locator {
            Locator::File(path) => path.to_string_lossy().into_owned(),
            Locator::Git { path, .. } => path.to_string_lossy().into_owned(),
            Locator::Project { path, .. } => path.to_string_lossy().into_owned(),
        });
        Ok(files)
    }

    fn parse(
        &self,
        snapshot: &SourceSnapshot,
        context: &ParseContext<'_>,
        spec: &SourceSpec,
    ) -> Result<ProjectionBatch> {
        crate::limits::check_source_size_only(&snapshot.bytes, crate::YAML_READ_CAP)?;
        if spec.domain != "ledger" {
            return Err(Error::InvalidInput(
                "yaml-directory-v1 requires the ledger domain".into(),
            ));
        }
        let mapping = mapping_for_directory_spec(spec)?;
        let yaml: serde_yaml_ng::Value = serde_yaml_ng::from_str(snapshot.text()?).map_err(
            |error| {
                Error::InvalidSource(Box::new(SourceDiagnostic {
                    details: None,
                    message: "invalid YAML ledger shard document".into(),
                    location: DiagnosticLocation {
                        locator: Some(snapshot.locator.clone()),
                        line: error.location().map(|p| p.line()),
                        column: error.location().map(|p| p.column()),
                        ..Default::default()
                    },
                    rule: "yaml.syntax".into(),
                    repair: "Check indentation, matching brackets and quotes at this location; quote text containing ': ' or use a block scalar (|).".into(),
                }))
            },
        )?;
        let document = serde_json::to_value(yaml)?;
        if document.is_null() {
            return Ok(ProjectionBatch::default());
        }
        let single_item = is_single_item_document(&document, &mapping);
        let decoded = if single_item {
            json!({ "work_items": [document] })
        } else {
            document
        };
        let mut batch =
            YamlLedgerAdapter::parse_decoded(snapshot, context, &mapping, false, decoded)?;
        if single_item {
            for item in &mut batch.work_items {
                if item.meta.source_ref.pointer.as_deref() == Some("/work_items/0") {
                    item.meta.source_ref.pointer = Some(String::new());
                }
            }
        }
        Ok(batch)
    }
}

fn git_yaml_files(
    root: &Path,
    revision: &str,
    path: &Path,
    recursive: bool,
) -> Result<Vec<Locator>> {
    let commit = git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ],
    )?;
    let commit = std::str::from_utf8(&commit)
        .map_err(|e| Error::InvalidInput(e.to_string()))?
        .trim();
    let prefix = git(root, &["rev-parse", "--show-prefix"])?;
    let prefix = std::str::from_utf8(&prefix)
        .map_err(|e| Error::InvalidInput(e.to_string()))?
        .trim_end_matches('\n');
    let relative = path
        .components()
        .filter_map(|part| match part {
            std::path::Component::Normal(value) => Some(
                value
                    .to_str()
                    .ok_or_else(|| Error::InvalidInput("Git path must be UTF-8".into())),
            ),
            _ => None,
        })
        .collect::<Result<Vec<_>>>()?
        .join("/");
    let object = format!("{commit}:{prefix}{relative}");
    if git(root, &["cat-file", "-t", &object])? != b"tree\n" {
        return Err(Error::InvalidInput(
            "Git yaml-directory-v1 source must be a tree".into(),
        ));
    }
    let args = if recursive {
        vec!["ls-tree", "-r", "-z", &object]
    } else {
        vec!["ls-tree", "-z", &object]
    };
    let listing = git(root, &args)?;
    let mut files = vec![];
    for record in listing
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let record =
            std::str::from_utf8(record).map_err(|e| Error::InvalidInput(e.to_string()))?;
        let (entry, name) = record
            .split_once('\t')
            .ok_or_else(|| Error::SourceUnavailable("invalid Git tree entry".into()))?;
        let mut meta = entry.split_whitespace();
        let mode = meta.next().unwrap_or("");
        let kind = meta.next().unwrap_or("");
        if kind != "blob" || (mode != "100644" && mode != "100755") {
            continue;
        }
        let rel = PathBuf::from(name);
        if visible(&rel) && yaml_path(&rel) {
            files.push(Locator::Git {
                revision: commit.into(),
                path: path.join(rel),
            });
        }
        if files.len() > 4096 {
            return Err(Error::BudgetExceeded {
                required: files.len(),
                budget: 4096,
            });
        }
    }
    Ok(files)
}
