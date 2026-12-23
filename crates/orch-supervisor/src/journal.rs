//! The append-only permission decision journal.
//!
//! One JSONL record per accepted answer: who answered, which stream and request, what choice, and
//! when. The supervisor appends the record before it unblocks the backend (ADR 0003).

use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use orch_core::StreamKey;
use orch_core::json::Json;

use crate::supervisor::SupervisorError;
use crate::tasks::Task;

/// The journal file under the workspace's `.orch/`, when configured.
pub(crate) struct Journal {
    path: Option<PathBuf>,
}

impl Journal {
    pub(crate) fn new(path: Option<PathBuf>) -> Self {
        Self { path }
    }

    pub(crate) fn record_permission_answer(
        &self,
        stream: &StreamKey,
        request_id: &str,
        choice: &str,
        answered_by: &str,
    ) -> Result<(), SupervisorError> {
        let record = Json::object(vec![
            ("time", Json::string(utc_now())),
            ("type", Json::string("permission_answer")),
            ("stream", Json::string(stream.as_str())),
            ("request_id", Json::string(request_id)),
            ("choice", Json::string(choice)),
            ("answered_by", Json::string(answered_by)),
        ]);
        self.append(&record)
    }

    pub(crate) fn record_send(
        &self,
        stream: &StreamKey,
        action: &str,
        text: &str,
        sent_by: &str,
    ) -> Result<(), SupervisorError> {
        let mut fields = vec![
            ("time", Json::string(utc_now())),
            ("type", Json::string("action")),
            ("action", Json::string(action)),
            ("stream", Json::string(stream.as_str())),
            ("sent_by", Json::string(sent_by)),
        ];
        if !text.is_empty() {
            fields.push(("text", Json::string(text)));
        }
        self.append(&Json::object(fields))
    }

    pub(crate) fn record_chief_access(
        &self,
        actor: &str,
        policy: &str,
        rules: &[String],
        overrides: &orch_backend::PermissionRules,
    ) -> Result<(), SupervisorError> {
        let record = Json::object(vec![
            ("time", Json::string(utc_now())),
            ("type", Json::string("chief_access")),
            ("actor", Json::string(actor)),
            ("policy", Json::string(policy)),
            ("permission_rules", Json::array(rules.iter().cloned().map(Json::string).collect())),
            ("overrides", crate::protocol::permission_rules_to_json(overrides)),
        ]);
        self.append(&record)
    }

    pub(crate) fn record_task(
        &self,
        actor: &str,
        action: &str,
        task: &Task,
        position: Option<usize>,
    ) -> Result<(), SupervisorError> {
        let mut fields = vec![
            ("time", Json::string(utc_now())),
            ("type", Json::string("task")),
            ("action", Json::string(action)),
            ("actor", Json::string(actor)),
            ("task", crate::protocol::task_to_json(task)),
        ];
        if let Some(position) = position {
            fields.push(("position", Json::integer(i64::try_from(position).unwrap_or(i64::MAX))));
        }
        self.append(&Json::object(fields))
    }

    pub(crate) fn record_notice(&self, from: &str, message: &str) -> Result<(), SupervisorError> {
        let record = Json::object(vec![
            ("time", Json::string(utc_now())),
            ("type", Json::string("notice")),
            ("from", Json::string(from)),
            ("message", Json::string(message)),
        ]);
        self.append(&record)
    }

    pub(crate) fn record_host_shutdown(&self, actor: &str) -> Result<(), SupervisorError> {
        let record = Json::object(vec![
            ("time", Json::string(utc_now())),
            ("type", Json::string("action")),
            ("action", Json::string("shutdown_host")),
            ("actor", Json::string(actor)),
        ]);
        self.append(&record)
    }

    fn append(&self, record: &Json) -> Result<(), SupervisorError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let mut line = record.to_json_string();
        line.push('\n');
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|error| {
                SupervisorError::new(format!("cannot create journal directory `{}`: {error}", parent.display()))
            })?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|error| SupervisorError::new(format!("cannot open journal `{}`: {error}", path.display())))?;
        file.write_all(line.as_bytes())
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_data())
            .map_err(|error| SupervisorError::new(format!("cannot append to journal `{}`: {error}", path.display())))
    }
}

fn utc_now() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    format_utc(seconds)
}

/// Formats unix seconds as `YYYY-MM-DDTHH:MM:SSZ`.
fn format_utc(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let in_day = seconds.rem_euclid(86_400);
    let hour = in_day / 3_600;
    let minute = (in_day % 3_600) / 60;
    let second = in_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Converts days since 1970-01-01 to a proleptic Gregorian (year, month, day).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days.saturating_add(719_468);
    let era = if z >= 0 { z } else { z.saturating_sub(146_096) } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year = year.saturating_add(1);
    }
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_timestamps() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(90_061), "1970-01-02T01:01:01Z");
        assert_eq!(format_utc(1_709_164_800), "2024-02-29T00:00:00Z");
    }
}
