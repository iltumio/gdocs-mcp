use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::{ToolError, ToolResult};
use crate::mcp::{ToolContext, ToolRegistry};
use crate::tools::calendar::helpers::{SendUpdates, default_calendar_id};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct QuickAddEventArgs {
    #[serde(default = "default_calendar_id")]
    calendar_id: String,
    text: String,
    #[serde(default)]
    send_updates: SendUpdates,
}

pub fn register(registry: &mut ToolRegistry) {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["text"],
        "properties": {
            "calendarId": {
                "type": "string",
                "default": "primary",
                "description": "Calendar ID. Defaults to \"primary\"."
            },
            "text": {
                "type": "string",
                "description": "Natural-language description of the event. Google parses the title and time from this string."
            },
            "sendUpdates": {
                "type": "string",
                "enum": ["all", "externalOnly", "none"],
                "default": "none",
                "description": "Whether to email invitations (rarely useful for quick add)."
            }
        }
    });

    registry.add(
        "quickAddEvent",
        "Creates a calendar event from a natural-language string using Google Calendar's quick-add parser. Examples: \"Lunch with Sarah tomorrow at 12pm\", \"Dentist appointment next Tuesday 3-4pm\", \"Team standup every weekday 9am\". Faster than createEvent when you don't need attendees, descriptions, or precise control over fields.",
        schema,
        execute,
    );
}

async fn execute(raw_args: Value, ctx: ToolContext) -> ToolResult<String> {
    let args: QuickAddEventArgs = serde_json::from_value(raw_args)
        .map_err(|e| ToolError::user(format!("Invalid parameters: {e}")))?;

    tracing::info!(
        "Quick-adding event on {}: \"{}\"",
        args.calendar_id,
        args.text
    );

    let query = vec![
        ("text", args.text.clone()),
        ("sendUpdates", args.send_updates.as_str().to_string()),
    ];

    let event = ctx
        .google
        .calendar()
        .events_quick_add(&args.calendar_id, &query)
        .await
        .map_err(|err| {
            tracing::error!("Error quick-adding event: {}", err);
            match err.status {
                Some(404) => {
                    ToolError::user(format!("Calendar not found (ID: {}).", args.calendar_id))
                }
                Some(403) => ToolError::user(
                    "Permission denied. Confirm the calendar.events scope was granted.",
                ),
                Some(400) => ToolError::user(format!(
                    "Calendar could not parse \"{}\" as an event. Try a clearer time format.",
                    args.text
                )),
                _ => {
                    let msg = if err.message.is_empty() {
                        "Unknown error"
                    } else {
                        err.message.as_str()
                    };
                    ToolError::user(format!("Failed to quick-add event: {msg}"))
                }
            }
        })?;

    let mut out = Map::new();
    out.insert("success".to_string(), Value::Bool(true));
    if let Some(id) = event.get("id") {
        out.insert("id".to_string(), id.clone());
    }
    if let Some(summary) = event.get("summary") {
        out.insert("summary".to_string(), summary.clone());
    }
    if let Some(start) = event.get("start") {
        out.insert("start".to_string(), start.clone());
    }
    if let Some(end) = event.get("end") {
        out.insert("end".to_string(), end.clone());
    }
    if let Some(html_link) = event.get("htmlLink") {
        out.insert("htmlLink".to_string(), html_link.clone());
    }
    let summary_str = event
        .get("summary")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    out.insert(
        "message".to_string(),
        json!(format!(
            "Event \"{}\" created from \"{}\".",
            summary_str, args.text
        )),
    );

    serde_json::to_string_pretty(&Value::Object(out))
        .map_err(|e| ToolError::internal(format!("Failed to serialize response: {e}")))
}
