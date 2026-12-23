use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::{ToolError, ToolResult};
use crate::mcp::{ToolContext, ToolRegistry};
use crate::tools::calendar::helpers::{
    AttendeeInput, EventDateTime, SendUpdates, default_calendar_id, event_date_time_schema,
    random_uuid_v4,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateEventArgs {
    #[serde(default = "default_calendar_id")]
    calendar_id: String,
    summary: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    location: Option<String>,
    start: EventDateTime,
    end: EventDateTime,
    #[serde(default)]
    attendees: Option<Vec<AttendeeInput>>,
    #[serde(default)]
    send_updates: SendUpdates,
    #[serde(default)]
    conference_data: bool,
}

pub fn register(registry: &mut ToolRegistry) {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["summary", "start", "end"],
        "properties": {
            "calendarId": {
                "type": "string",
                "default": "primary",
                "description": "Calendar ID. Defaults to \"primary\"."
            },
            "summary": {
                "type": "string",
                "description": "Event title."
            },
            "description": {
                "type": "string",
                "description": "Event description / notes."
            },
            "location": {
                "type": "string",
                "description": "Physical address or location string."
            },
            "start": event_date_time_schema("Event start. Provide dateTime or date."),
            "end": event_date_time_schema("Event end. Provide dateTime or date. For all-day events, end.date is exclusive."),
            "attendees": {
                "type": "array",
                "description": "List of attendees to invite.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["email"],
                    "properties": {
                        "email": {
                            "type": "string",
                            "description": "Attendee email address."
                        },
                        "optional": {
                            "type": "boolean",
                            "description": "Mark attendee as optional."
                        }
                    }
                }
            },
            "sendUpdates": {
                "type": "string",
                "enum": ["all", "externalOnly", "none"],
                "default": "none",
                "description": "Whether to send email invitations: \"all\" sends to everyone, \"externalOnly\" only to non-domain attendees, \"none\" sends nothing (default)."
            },
            "conferenceData": {
                "type": "boolean",
                "default": false,
                "description": "If true, attaches an automatically generated Google Meet link to the event."
            }
        }
    });

    registry.add(
        "createEvent",
        "Creates a new event on a Google Calendar. Supports timed events (start/end with dateTime) and all-day events (start/end with date). Set sendUpdates to email invitations to attendees.",
        schema,
        execute,
    );
}

async fn execute(raw_args: Value, ctx: ToolContext) -> ToolResult<String> {
    let args: CreateEventArgs = serde_json::from_value(raw_args)
        .map_err(|e| ToolError::user(format!("Invalid parameters: {e}")))?;

    args.start.validate()?;
    args.end.validate()?;

    tracing::info!(
        "Creating event \"{}\" on calendar {}",
        args.summary,
        args.calendar_id
    );

    let mut query: Vec<(&str, String)> = vec![("sendUpdates", args.send_updates.as_str().to_string())];
    if args.conference_data {
        query.push(("conferenceDataVersion", "1".to_string()));
    }

    let mut body = Map::new();
    body.insert("summary".to_string(), json!(args.summary));
    if let Some(description) = args.description {
        body.insert("description".to_string(), json!(description));
    }
    if let Some(location) = args.location {
        body.insert("location".to_string(), json!(location));
    }
    body.insert(
        "start".to_string(),
        serde_json::to_value(&args.start)
            .map_err(|e| ToolError::internal(format!("Failed to serialize start: {e}")))?,
    );
    body.insert(
        "end".to_string(),
        serde_json::to_value(&args.end)
            .map_err(|e| ToolError::internal(format!("Failed to serialize end: {e}")))?,
    );
    if let Some(attendees) = args.attendees {
        body.insert(
            "attendees".to_string(),
            serde_json::to_value(&attendees)
                .map_err(|e| ToolError::internal(format!("Failed to serialize attendees: {e}")))?,
        );
    }
    if args.conference_data {
        body.insert(
            "conferenceData".to_string(),
            json!({
                "createRequest": {
                    "requestId": format!("mcp-{}", random_uuid_v4()),
                    "conferenceSolutionKey": { "type": "hangoutsMeet" }
                }
            }),
        );
    }

    let event = ctx
        .google
        .calendar()
        .events_insert(&args.calendar_id, &query, &Value::Object(body))
        .await
        .map_err(|err| {
            tracing::error!("Error creating event: {}", err);
            match err.status {
                Some(404) => {
                    ToolError::user(format!("Calendar not found (ID: {}).", args.calendar_id))
                }
                Some(403) => ToolError::user(
                    "Permission denied. Confirm the calendar.events scope was granted.",
                ),
                Some(400) => {
                    let msg = if err.message.is_empty() {
                        "Bad request"
                    } else {
                        err.message.as_str()
                    };
                    ToolError::user(format!(
                        "Calendar rejected the event: {msg}. Check that start/end formats are valid RFC3339."
                    ))
                }
                _ => {
                    let msg = if err.message.is_empty() {
                        "Unknown error"
                    } else {
                        err.message.as_str()
                    };
                    ToolError::user(format!("Failed to create event: {msg}"))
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
    out.insert(
        "hangoutLink".to_string(),
        event.get("hangoutLink").cloned().unwrap_or(Value::Null),
    );
    let attendee_count = event
        .get("attendees")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    out.insert("attendees".to_string(), json!(attendee_count));
    let summary_str = event
        .get("summary")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    out.insert(
        "message".to_string(),
        json!(format!("Event \"{summary_str}\" created.")),
    );

    serde_json::to_string_pretty(&Value::Object(out))
        .map_err(|e| ToolError::internal(format!("Failed to serialize response: {e}")))
}
