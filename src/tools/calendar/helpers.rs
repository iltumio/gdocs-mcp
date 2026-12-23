use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventDateTime {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
}

impl EventDateTime {
    pub fn validate(&self) -> ToolResult<()> {
        let has_date_time = self.date_time.as_deref().is_some_and(|s| !s.is_empty());
        let has_date = self.date.as_deref().is_some_and(|s| !s.is_empty());
        if !has_date_time && !has_date {
            return Err(ToolError::user(
                "Provide either dateTime (timed event) or date (all-day event).",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttendeeInput {
    pub email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub optional: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SendUpdates {
    All,
    ExternalOnly,
    #[default]
    None,
}

impl SendUpdates {
    pub fn as_str(self) -> &'static str {
        match self {
            SendUpdates::All => "all",
            SendUpdates::ExternalOnly => "externalOnly",
            SendUpdates::None => "none",
        }
    }
}

pub fn default_calendar_id() -> String {
    "primary".to_string()
}

pub fn event_date_time_schema(description: &str) -> Value {
    json!({
        "type": "object",
        "description": description,
        "properties": {
            "dateTime": {
                "type": "string",
                "description": "RFC3339 timestamp with timezone offset, e.g. \"2026-04-15T14:00:00-08:00\". Use this for timed events."
            },
            "date": {
                "type": "string",
                "description": "ISO date \"YYYY-MM-DD\" for all-day events. Use instead of dateTime."
            },
            "timeZone": {
                "type": "string",
                "description": "IANA timezone like \"America/Los_Angeles\". Optional when dateTime has an offset."
            }
        }
    })
}

pub fn random_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{}-{}-{}-{}-{}",
        hex::encode(&bytes[0..4]),
        hex::encode(&bytes[4..6]),
        hex::encode(&bytes[6..8]),
        hex::encode(&bytes[8..10]),
        hex::encode(&bytes[10..16]),
    )
}
