use crate::team::binding;
use awr_core::{Error, Result};
use clap::Subcommand;
use serde_json::json;
use std::path::Path;

#[derive(Debug, Subcommand)]
pub enum PersonalCommand {
    /// Add a private local task, note, or scratch item (never published automatically).
    Add {
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        body: String,
        /// Optional Team or local work key/ID to anchor this personal item to.
        #[arg(long)]
        work: Option<String>,
        /// Item kind: task, note, or scratch.
        #[arg(long, default_value = "task")]
        kind: String,
    },
    /// List private local items for this binding.
    ///
    /// Older items without a binding remain available with AWR_MODE=personal.
    List {
        #[arg(long)]
        work: Option<String>,
        /// Filter by status: open, done, promoted, or all.
        #[arg(long, default_value = "open")]
        status: String,
    },
    /// Show one private local item by ID.
    Show { id: String },
    /// Mark a private local item as done.
    Done { id: String },
}

pub fn run(root: &Path, command: &PersonalCommand, json_output: bool) -> Result<()> {
    let root = root.canonicalize()?;
    let binding = binding::load_project_binding(&root)?;
    let store = binding::open_companion(&root, binding.as_ref())?;
    match command {
        PersonalCommand::Add {
            title,
            body,
            work,
            kind,
        } => {
            let item = store.add_note(title, body, work.as_deref(), kind)?;
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"ok": true, "item": item}))?
                );
            } else {
                println!("Added personal {} [{}]: {}", item.kind, item.id, item.title);
            }
            Ok(())
        }
        PersonalCommand::List { work, status } => {
            let filter_status = match status.as_str() {
                "all" => None,
                "open" | "done" | "promoted" => Some(status.as_str()),
                other => {
                    return Err(Error::InvalidInput(format!(
                        "invalid status filter '{other}'; use open, done, promoted, or all"
                    )));
                }
            };
            let items = store.list_notes(work.as_deref(), filter_status)?;
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "count": items.len(),
                        "items": items
                    }))?
                );
            } else if items.is_empty() {
                println!("No personal items found.");
            } else {
                for item in &items {
                    let anchor = item
                        .work_ref
                        .as_deref()
                        .map(|w| format!(" ({w})"))
                        .unwrap_or_default();
                    println!(
                        "[{}] ({}/{}) {}{}",
                        item.id, item.kind, item.status, item.title, anchor
                    );
                }
            }
            Ok(())
        }
        PersonalCommand::Show { id } => {
            let item = store
                .get_note(id)?
                .ok_or_else(|| Error::NotFound(format!("personal item {id}")))?;
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"ok": true, "item": item}))?
                );
            } else {
                println!("ID:     {}", item.id);
                println!("Kind:   {}", item.kind);
                println!("Status: {}", item.status);
                if let Some(w) = &item.work_ref {
                    println!("Work:   {w}");
                }
                if let Some(p) = &item.promoted_ref {
                    println!("Promoted: {p}");
                }
                println!("Title:  {}", item.title);
                if !item.body.is_empty() {
                    println!("\n{}", item.body);
                }
            }
            Ok(())
        }
        PersonalCommand::Done { id } => {
            let item = store.mark_note_done(id)?;
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"ok": true, "item": item}))?
                );
            } else {
                println!("Marked personal item [{}] done: {}", item.id, item.title);
            }
            Ok(())
        }
    }
}
