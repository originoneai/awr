use crate::{Checkpoint, Claim, Error, Id, Result, Revision, Session, WorkStatus};
use serde::{Deserialize, Serialize};

pub const CHECKPOINT_LIMITATION: &str = "Progress record only: context hash and caller identity are not independently verified. Saving a checkpoint does not update source-backed work or prove tests passed or work completed.";

pub const INCOMPLETE_CONTEXT_GUIDANCE: &str = "Context has gaps (see `gaps`). Save a checkpoint marked incomplete and list each gap as an open loop.";

/// Stable host conversation identity, independent of any MCP transport connection.
/// `client` is an MCP namespace, distinct from the hook dialect in `ClientBinding`.
/// HTTP supplies its authenticated registry client; stdio supplies `stdio`.
/// CLI values are caller-supplied and do not themselves prove authentication.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct McpSessionBinding {
    pub client: String,
    pub conversation: String,
}
impl McpSessionBinding {
    pub fn validate(&self) -> crate::Result<()> {
        crate::ensure_public_data(self)?;
        if self.client.trim().is_empty()
            || self.client.len() > 128
            || self.conversation.trim().is_empty()
            || self.conversation.len() > 512
            || self
                .client
                .chars()
                .chain(self.conversation.chars())
                .any(char::is_control)
        {
            return Err(crate::Error::InvalidInput(
                "invalid MCP client/conversation identity".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpOperation {
    pub id: Id,
    pub client: String,
    pub request_id: String,
    pub tool: String,
    pub fingerprint: String,
    pub expected_revision: crate::Revision,
    pub started_revision: crate::Revision,
    pub status: String,
    pub result: Option<serde_json::Value>,
    pub is_error: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpWait {
    pub id: Id,
    pub client: String,
    pub session_id: Id,
    pub checkpoint_id: Id,
    pub question: String,
    pub status: String,
    pub reply: Option<String>,
    pub created_at: i64,
    pub revision: crate::Revision,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointDraft {
    pub context_hash: String,
    pub digest: String,
    pub next_action: String,
    pub open_loops: Vec<String>,
    pub changed_entities: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactDraft {
    pub artifact_type: String,
    pub locator: String,
    pub sha256: String,
    pub size: u64,
    pub mime: String,
    pub source_event_id: Id,
}

pub fn is_sha256_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionDraft {
    pub work_item_key: Option<String>,
    pub agent_id: String,
    pub provider: String,
    pub model: String,
    pub branch_id: Option<Id>,
    pub claim: bool,
    pub claim_ttl_ms: Option<u64>,
}

/// A project policy's request that recorded work extends the live claims of the session that did it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaimRenewal {
    /// A live claim runs to at least this long from the moment of the work; it is never shortened.
    pub ttl_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStarted {
    pub session: Session,
    pub claim: Option<Claim>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResumeClaim {
    #[default]
    Inherit,
    Acquire,
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionResumeDraft {
    pub from_session_id: Id,
    pub checkpoint_id: Option<Id>,
    pub agent_id: String,
    pub provider: String,
    pub model: String,
    pub claim: ResumeClaim,
    pub claim_ttl_ms: Option<u64>,
    pub prepared_context_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionResumed {
    pub from_session: Session,
    pub session: Session,
    pub checkpoint: Option<Checkpoint>,
    pub claim: Option<Claim>,
    pub closed_claim_ids: Vec<Id>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Handoff {
    pub from_session: Session,
    pub to_session: Option<Session>,
    pub checkpoint: Checkpoint,
    pub closed_claim_ids: Vec<Id>,
    pub transferred_claim: Option<Claim>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionOutcome {
    Ended,
    Interrupted,
    Incomplete,
}
impl SessionOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ended => "ended",
            Self::Interrupted => "interrupted",
            Self::Incomplete => "incomplete",
        }
    }
}
impl Claim {
    pub fn active_at(&self, at: i64) -> bool {
        self.status == "active"
            && self.released_at.is_none()
            && self.expires_at.is_none_or(|end| end > at)
    }
}

/// Maximum accepted `--resume-after` Unix millisecond timestamp (`9999-12-31T23:59:59.999Z`).
pub const MAX_RESUME_AFTER_MS: i64 = 253_402_300_799_999;
pub const MAX_INTERRUPT_REASON_BYTES: usize = 64;

/// Optional interruption metadata recorded on `session checkpoint` or `session end --outcome interrupted`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionInterruption {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupt_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_after: Option<i64>,
}

impl SessionInterruption {
    pub fn is_empty(&self) -> bool {
        self.interrupt_reason.is_none() && self.resume_after.is_none()
    }

    pub fn normalized(mut self) -> Result<Option<Self>> {
        if let Some(reason) = self.interrupt_reason.take() {
            let trimmed = reason.trim().to_owned();
            if trimmed.is_empty()
                || trimmed.len() > MAX_INTERRUPT_REASON_BYTES
                || trimmed.chars().any(char::is_control)
            {
                return Err(Error::InvalidInput(format!(
                    "interrupt_reason (--interrupt-reason) must be nonblank and at most {MAX_INTERRUPT_REASON_BYTES} bytes without control characters"
                )));
            }
            crate::ensure_public_text(&trimmed)?;
            self.interrupt_reason = Some(trimmed);
        }
        if let Some(ts) = self.resume_after {
            if !(1..=MAX_RESUME_AFTER_MS).contains(&ts) {
                return Err(Error::InvalidInput(
                    "resume_after (--resume-after) must be a positive Unix millisecond timestamp or RFC 3339 timestamp with timezone (for example 2026-04-12T18:00:00Z)"
                        .into(),
                ));
            }
        }
        if self.is_empty() {
            Ok(None)
        } else {
            Ok(Some(self))
        }
    }
}

/// Summary of an unresumed interrupted session surfaced by `recovery inspect`, `status`, and `ready --include-resumable`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InterruptedSessionSummary {
    pub session_id: Id,
    pub work_item_id: Option<Id>,
    pub work_key: Option<String>,
    pub work_title: Option<String>,
    pub work_priority: Option<String>,
    pub work_status: Option<WorkStatus>,
    pub branch_id: Option<Id>,
    pub agent_id: String,
    pub provider: String,
    pub model: String,
    pub ended_at: Option<i64>,
    pub end_project_revision: Option<Revision>,
    pub interrupt_reason: Option<String>,
    pub resume_after: Option<i64>,
    pub resume_after_utc: Option<String>,
    pub resumable_now: bool,
    pub checkpoint_id: Option<Id>,
    pub next_action: Option<String>,
    pub open_loops: Vec<String>,
}

/// Unresumed interrupted sessions grouped by whether their `resume_after` window has passed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InterruptedSessionsReport {
    pub observed_at: i64,
    pub resumable_now: Vec<InterruptedSessionSummary>,
    pub resumable_later: Vec<InterruptedSessionSummary>,
    pub total: usize,
}

/// Parses `--resume-after` from either a positive Unix millisecond integer or an RFC 3339 timestamp
/// with timezone (`Z` or `+HH:MM`/`-HH:MM`), never echoing rejected text.
pub fn parse_resume_after(raw: &str) -> Result<i64> {
    let invalid = || {
        Error::InvalidInput(
            "resume_after (--resume-after) must be a positive Unix millisecond timestamp or RFC 3339 timestamp with timezone (for example 2026-04-12T18:00:00Z)"
                .into(),
        )
    };
    let text = raw.trim();
    if text.is_empty() {
        return Err(invalid());
    }
    if text.bytes().all(|b| b.is_ascii_digit()) {
        let millis = text.parse::<i64>().map_err(|_| invalid())?;
        if !(1..=MAX_RESUME_AFTER_MS).contains(&millis) {
            return Err(invalid());
        }
        return Ok(millis);
    }
    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return Err(invalid());
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(invalid());
    }
    let parse_u32 = |slice: &str| -> Result<u32> {
        if !slice.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        slice.parse::<u32>().map_err(|_| invalid())
    };
    let year = parse_u32(&text[0..4])? as i64;
    let month = parse_u32(&text[5..7])?;
    let day = parse_u32(&text[8..10])?;
    let hour = parse_u32(&text[11..13])?;
    let minute = parse_u32(&text[14..16])?;
    let second = parse_u32(&text[17..19])?;
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return Err(invalid());
    }
    let mut rest = &text[19..];
    let millis_frac: i64 = if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        if frac_len == 0 || frac_len > 9 {
            return Err(invalid());
        }
        let frac = &after_dot[..frac_len];
        rest = &after_dot[frac_len..];
        let mut padded = [b'0'; 3];
        for (idx, b) in frac.bytes().take(3).enumerate() {
            padded[idx] = b;
        }
        std::str::from_utf8(&padded)
            .map_err(|_| invalid())?
            .parse::<i64>()
            .map_err(|_| invalid())?
    } else {
        0
    };
    let offset_seconds: i64 = match rest {
        "Z" | "z" => 0,
        _ => {
            let ob = rest.as_bytes();
            if ob.len() != 6 || !matches!(ob[0], b'+' | b'-') || ob[3] != b':' {
                return Err(invalid());
            }
            let sign: i64 = if ob[0] == b'+' { 1 } else { -1 };
            let oh = parse_u32(&rest[1..3])? as i64;
            let om = parse_u32(&rest[4..6])? as i64;
            if oh > 23 || om > 59 {
                return Err(invalid());
            }
            sign * (oh * 3600 + om * 60)
        }
    };
    let days = days_from_civil(year, month, day);
    let local_seconds = days
        .checked_mul(86_400)
        .and_then(|s| s.checked_add((hour as i64) * 3600 + (minute as i64) * 60 + second as i64))
        .ok_or_else(invalid)?;
    let utc_seconds = local_seconds
        .checked_sub(offset_seconds)
        .ok_or_else(invalid)?;
    let utc_millis = utc_seconds
        .checked_mul(1_000)
        .and_then(|ms| ms.checked_add(millis_frac))
        .ok_or_else(invalid)?;
    if !(1..=MAX_RESUME_AFTER_MS).contains(&utc_millis) {
        return Err(invalid());
    }
    Ok(utc_millis)
}

/// Formats a Unix millisecond timestamp as UTC RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ` or with `.mmm`).
pub fn format_rfc3339_utc(millis: i64) -> String {
    let total_secs = millis.div_euclid(1_000);
    let sub_ms = millis.rem_euclid(1_000);
    let days = total_secs.div_euclid(86_400);
    let day_secs = total_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = day_secs / 3600;
    let minute = (day_secs % 3600) / 60;
    let second = day_secs % 60;
    if sub_ms == 0 {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
    } else {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{sub_ms:03}Z")
    }
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

// Howard Hinnant's civil calendar conversion relative to 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + if m <= 2 { 1 } else { 0 }, m as u32, d as u32)
}

#[cfg(test)]
mod resume_after_tests {
    use super::*;

    #[test]
    fn parses_rfc3339_and_unix_millis_and_formats_utc() {
        let ts = parse_resume_after("2026-04-12T18:00:00Z").unwrap();
        assert_eq!(ts, 1_776_016_800_000);
        assert_eq!(format_rfc3339_utc(ts), "2026-04-12T18:00:00Z");
        assert_eq!(parse_resume_after("2026-04-13T02:00:00+08:00").unwrap(), ts);
        assert_eq!(parse_resume_after("2026-04-12T13:00:00-05:00").unwrap(), ts);
        assert_eq!(parse_resume_after("1776016800000").unwrap(), ts);
        let frac = parse_resume_after("2024-02-29T23:59:59.25Z").unwrap();
        assert_eq!(format_rfc3339_utc(frac), "2024-02-29T23:59:59.250Z");
    }

    #[test]
    fn rejects_invalid_resume_after_without_echoing_input() {
        for bad in [
            "",
            "0",
            "-100",
            "2026-02-29T00:00:00Z",
            "2026-04-12T18:00:00",
            "2026-04-12T25:00:00Z",
            "S3CRET-not-a-time",
        ] {
            match parse_resume_after(bad) {
                Err(Error::InvalidInput(msg)) => assert!(!msg.contains("S3CRET"), "{msg}"),
                other => panic!("{bad:?}: expected InvalidInput, got {other:?}"),
            }
        }
    }
}
