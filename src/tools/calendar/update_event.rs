use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::{ToolError, ToolResult};
use crate::mcp::{ToolContext, ToolRegistry};
use crate::tools::calendar::helpers::{
    AttendeeInput, EventDateTime, SendUpdates, default_calendar_id, event_date_time_schema,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateEventArgs {
    #[serde(default = "default_calendar_id")]
    calendar_id: String,
    event_id: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    location: Option<String>,
    #[serde(default)]
    start: Option<EventDateTime>,
    #[serde(default)]
    end: Option<EventDateTime>,
    #[serde(default)]
    attendees: Option<Vec<AttendeeInput>>,
    #[serde(default)]
    send_updates: SendUpdates,
}

pub fn register(registry: &mut ToolRegistry) {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["eventId"],
        "properties": {
            "calendarId": {
                "type": "string",
                "default": "primary",
                "description": "Calendar ID. Defaults to \"primary\"."
            },
            "eventId": {
                "type": "string",
                "description": "The event ID to update (from listEvents)."
            },
            "summary": {
                "type": "string",
                "description": "New event title."
            },
            "description": {
                "type": "string",
                "description": "New event description."
            },
            "location": {
                "type": "string",
                "description": "New location."
            },
            "start": event_date_time_schema("New start time."),
            "end": event_date_time_schema("New end time."),
            "attendees": {
                "type": "array",
                "description": "Replaces the entire attendee list. To add one, fetch the event first.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["email"],
                    "properties": {
                        "email": {
                            "type": "string"
                        },
                        "optional": {
                            "type": "boolean"
                        }
                    }
                }
            },
            "sendUpdates": {
                "type": "string",
                "enum": ["all", "externalOnly", "none"],
                "default": "none",
                "description": "Whether to email attendees about the change."
            }
        }
    });

    registry.add(
        "updateEvent",
        "Updates an existing Google Calendar event with PATCH semantics — only the fields you provide are changed; everything else stays the same. Common uses: reschedule (set start+end), retitle (set summary), add/remove attendees (set attendees array which fully replaces).",
        schema,
        execute,
    );
}

async fn execute(raw_args: Value, ctx: ToolContext) -> ToolResult<String> {
    let args: UpdateEventArgs = serde_json::from_value(raw_args)
        .map_err(|e| ToolError::user(format!("Invalid parameters: {e}")))?;

    if let Some(ref start) = args.start {
        start.validate()?;
    }
    if let Some(ref end) = args.end {
        end.validate()?;
    }

    tracing::info!(
        "Patching event {} on calendar {}",
        args.event_id,
        args.calendar_id
    );

    let mut request_body = Map::new();
    if let Some(summary) = args.summary {
        request_body.insert("summary".to_string(), json!(summary));
    }
    if let Some(description) = args.description {
        request_body.insert("description".to_string(), json!(description));
    }
    if let Some(location) = args.location {
        request_body.insert("location".to_string(), json!(location));
    }
    if let Some(start) = args.start {
        request_body.insert(
            "start".to_string(),
            serde_json::to_value(&start)
                .map_err(|e| ToolError::internal(format!("Failed to serialize start: {e}")))?,
        );
    }
    if let Some(end) = args.end {
        request_body.insert(
            "end".to_string(),
            serde_json::to_value(&end)
                .map_err(|e| ToolError::internal(format!("Failed to serialize end: {e}")))?,
        );
    }
    if let Some(attendees) = args.attendees {
        request_body.insert(
            "attendees".to_string(),
            serde_json::to_value(&attendees)
                .map_err(|e| ToolError::internal(format!("Failed to serialize attendees: {e}")))?,
        );
    }

    if request_body.is_empty() {
        return Err(ToolError::user(
            "No fields provided to update. Pass at least one of summary, description, location, start, end, or attendees.",
        ));
    }

    let query = vec![("sendUpdates", args.send_updates.as_str().to_string())];

    let event = ctx
        .google
        .calendar()
        .events_patch(
            &args.calendar_id,
            &args.event_id,
            &query,
            &Value::Object(request_body),
        )
        .await
        .map_err(|err| {
            tracing::error!("Error updating event: {}", err);
            match err.status {
                Some(404) => ToolError::user(format!(
                    "Event not found: {} on calendar {}.",
                    args.event_id, args.calendar_id
                )),
                Some(403) => ToolError::user(
                    "Permission denied. Confirm the calendar.events scope was granted.",
                ),
                Some(400) => {
                    let msg = if err.message.is_empty() {
                        "Bad request"
                    } else {
                        err.message.as_str()
                    };
                    ToolError::user(format!("Calendar rejected the update: {msg}."))
                }
                _ => {
                    let msg = if err.message.is_empty() {
                        "Unknown error"
                    } else {
                        err.message.as_str()
                    };
                    ToolError::user(format!("Failed to update event: {msg}"))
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
    if let Some(updated) = event.get("updated") {
        out.insert("updated".to_string(), updated.clone());
    }
    let event_id_str = event
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or(&args.event_id);
    out.insert(
        "message".to_string(),
        json!(format!("Event {event_id_str} updated.")),
    );

    serde_json::to_string_pretty(&Value::Object(out))
        .map_err(|e| ToolError::internal(format!("Failed to serialize response: {e}")))
}
