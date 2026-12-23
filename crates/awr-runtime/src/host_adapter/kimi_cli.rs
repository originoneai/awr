//! Kimi Code CLI named controlled adapter.
//!
//! Process start/stop/reconnect are not claimed without verified host receipts;
//! operators continue via L0 ExternalExecutionReport and Kimi hook callbacks.
use super::{
    AdapterActionOutcome, AdapterForensics, AdapterStatus, ExecutionHostAdapter,
    NativeExecutionHandle, supported, unsupported,
};
use awr_core::{
    AdapterCapability, AdapterCapabilityMatrix, AdapterControlMode, AdapterId,
    ExternalExecutionReport, Result,
};
use std::collections::BTreeSet;
use std::sync::RwLock;

#[derive(Debug, Default)]
struct LiveState {
    handles: BTreeSet<String>,
    reports: Vec<ExternalExecutionReport>,
}

pub struct KimiCliAdapter {
    matrix: AdapterCapabilityMatrix,
    state: RwLock<LiveState>,
}

impl KimiCliAdapter {
    pub fn new() -> Self {
        let matrix = AdapterCapabilityMatrix {
            adapter_id: AdapterId::new("kimi_cli").expect("static id"),
            display_name: "Kimi Code CLI".into(),
            control_mode: AdapterControlMode::NamedControlled,
            capabilities: BTreeSet::from([
                AdapterCapability::StatusRead,
                AdapterCapability::ResultForensics,
            ]),
            auto_startable: false,
            human_continuation:
                "Kimi Code CLI native auto-start/stop is not integrated yet. Continue in Kimi Code CLI and report phases via L0 ExternalExecutionReport."
                    .into(),
        };
        matrix.validate().expect("kimi matrix");
        Self {
            matrix,
            state: RwLock::new(LiveState::default()),
        }
    }

    pub fn observed_status(&self, execution_id: &str) -> Option<AdapterStatus> {
        let state = self.state.read().ok()?;
        if let Some(report) = state
            .reports
            .iter()
            .rev()
            .find(|r| r.execution_id.to_string() == execution_id)
        {
            return Some(AdapterStatus {
                execution_id: execution_id.into(),
                phase: format!("{:?}", report.phase).to_ascii_lowercase(),
                verified: true,
                basis: "kimi_cli_l0_external_report".into(),
                summary: "Kimi Code CLI status from retained ExternalExecutionReport".into(),
            });
        }
        if !state.handles.contains(execution_id) {
            return None;
        }
        Some(AdapterStatus {
            execution_id: execution_id.into(),
            phase: "unknown".into(),
            verified: false,
            basis: "kimi_cli_in_memory_handle_unverified".into(),
            summary:
                "No native Kimi Code CLI observation; continue via L0 report or inspect original execution"
                    .into(),
        })
    }

    pub fn forensics_for(&self, execution_id: &str) -> AdapterForensics {
        let state = self.state.read().unwrap();
        let refs: Vec<String> = state
            .reports
            .iter()
            .filter(|r| r.execution_id.to_string() == execution_id)
            .flat_map(|r| r.detail_references.clone())
            .collect();
        AdapterForensics {
            execution_id: execution_id.into(),
            references: refs,
            summary: "Kimi Code CLI result forensics from retained L0 reports".into(),
        }
    }
}

impl Default for KimiCliAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl ExecutionHostAdapter for KimiCliAdapter {
    fn matrix(&self) -> &AdapterCapabilityMatrix {
        &self.matrix
    }

    fn start(&self, _handle: &NativeExecutionHandle) -> Result<AdapterActionOutcome> {
        Ok(unsupported(&self.matrix, AdapterCapability::Start))
    }

    fn status(&self, handle: &NativeExecutionHandle) -> Result<AdapterActionOutcome> {
        match self.observed_status(&handle.execution_id) {
            Some(status) if status.verified => Ok(supported(format!(
                "kimi_cli status_read verified phase={}",
                status.phase
            ))),
            Some(status) => Ok(supported(format!(
                "kimi_cli status_read unknown/unverified ({})",
                status.basis
            ))),
            None => Ok(supported(
                "kimi_cli status_read: no observation; inspect original execution before retry",
            )),
        }
    }

    fn confirm_stop(&self, _handle: &NativeExecutionHandle) -> Result<AdapterActionOutcome> {
        Ok(unsupported(
            &self.matrix,
            AdapterCapability::StopConfirmation,
        ))
    }

    fn reconnect_resume(&self, _handle: &NativeExecutionHandle) -> Result<AdapterActionOutcome> {
        Ok(unsupported(
            &self.matrix,
            AdapterCapability::ReconnectResume,
        ))
    }

    fn result_forensics(&self, handle: &NativeExecutionHandle) -> Result<AdapterActionOutcome> {
        let f = self.forensics_for(&handle.execution_id);
        Ok(supported(format!(
            "kimi_cli result_forensics: {} refs",
            f.references.len()
        )))
    }

    fn accept_l0_report(&self, report: &ExternalExecutionReport) -> Result<AdapterActionOutcome> {
        report.validate()?;
        let mut state = self.state.write().expect("kimi state");
        state.handles.insert(report.execution_id.to_string());
        state.reports.push(report.clone());
        Ok(supported(
            "kimi_cli accepted supplemental L0 external report",
        ))
    }
}
