use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::mcp::{ToolContext, ToolRegistry};
use crate::tools::calendar::helpers::{SendUpdates, default_calendar_id};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeleteEventArgs {
    #[serde(default = "default_calendar_id")]
    calendar_id: String,
    event_id: String,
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
                "description": "The event ID to delete (from listEvents)."
            },
            "sendUpdates": {
                "type": "string",
                "enum": ["all", "externalOnly", "none"],
                "default": "none",
                "description": "Whether to email cancellation notices to attendees."
            }
        }
    });

    registry.add(
        "deleteEvent",
        "Deletes an event from a Google Calendar. This is permanent — the event is removed, not trashed. Use sendUpdates to email cancellations to attendees.",
        schema,
        execute,
    );
}

async fn execute(raw_args: Value, ctx: ToolContext) -> ToolResult<String> {
    let args: DeleteEventArgs = serde_json::from_value(raw_args)
        .map_err(|e| ToolError::user(format!("Invalid parameters: {e}")))?;

    tracing::info!(
        "Deleting event {} from calendar {}",
        args.event_id,
        args.calendar_id
    );

    let query = vec![("sendUpdates", args.send_updates.as_str().to_string())];

    ctx.google
        .calendar()
        .events_delete(&args.calendar_id, &args.event_id, &query)
        .await
        .map_err(|err| {
            tracing::error!("Error deleting event: {}", err);
            match err.status {
                Some(404) => ToolError::user(format!("Event not found: {}.", args.event_id)),
                Some(410) => {
                    ToolError::user(format!("Event {} was already deleted.", args.event_id))
                }
                Some(403) => ToolError::user(
                    "Permission denied. Confirm the calendar.events scope was granted.",
                ),
                _ => {
                    let msg = if err.message.is_empty() {
                        "Unknown error"
                    } else {
                        err.message.as_str()
                    };
                    ToolError::user(format!("Failed to delete event: {msg}"))
                }
            }
        })?;

    let result = json!({
        "success": true,
        "eventId": args.event_id,
        "calendarId": args.calendar_id,
        "message": format!("Event {} deleted from calendar {}.", args.event_id, args.calendar_id),
    });

    serde_json::to_string_pretty(&result)
        .map_err(|e| ToolError::internal(format!("Failed to serialize response: {e}")))
}
