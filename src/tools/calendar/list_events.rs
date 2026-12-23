use chrono::{SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::{ToolError, ToolResult};
use crate::mcp::{ToolContext, ToolRegistry};
use crate::tools::calendar::helpers::default_calendar_id;

fn default_max_results() -> i64 {
    25
}

fn default_single_events() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListEventsArgs {
    #[serde(default = "default_calendar_id")]
    calendar_id: String,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    time_min: Option<String>,
    #[serde(default)]
    time_max: Option<String>,
    #[serde(default = "default_max_results")]
    max_results: i64,
    #[serde(default = "default_single_events")]
    single_events: bool,
}

pub fn register(registry: &mut ToolRegistry) {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "calendarId": {
                "type": "string",
                "default": "primary",
                "description": "Calendar ID. Defaults to \"primary\" (the user's main calendar)."
            },
            "q": {
                "type": "string",
                "description": "Free-text search across summary, description, location, and attendees."
            },
            "timeMin": {
                "type": "string",
                "description": "Lower bound (inclusive) as RFC3339 timestamp, e.g. \"2026-04-10T00:00:00-08:00\". Defaults to now."
            },
            "timeMax": {
                "type": "string",
                "description": "Upper bound (exclusive) as RFC3339 timestamp."
            },
            "maxResults": {
                "type": "integer",
                "minimum": 1,
                "maximum": 2500,
                "default": 25,
                "description": "Maximum number of events to return (1-2500). Defaults to 25."
            },
            "singleEvents": {
                "type": "boolean",
                "default": true,
                "description": "If true (default), expands recurring events into individual instances. Set false to receive recurring events as a single record."
            }
        }
    });

    registry.add(
        "listEvents",
        "Lists or searches Google Calendar events. Defaults to the user's primary calendar starting now. Use timeMin/timeMax (RFC3339 timestamps) to bound the window, q for free-text search, and maxResults to cap the count. Returns event IDs needed for updateEvent and deleteEvent.",
        schema,
        execute,
    );
}

async fn execute(raw_args: Value, ctx: ToolContext) -> ToolResult<String> {
    let args: ListEventsArgs = serde_json::from_value(raw_args)
        .map_err(|e| ToolError::user(format!("Invalid parameters: {e}")))?;

    if !(1..=2500).contains(&args.max_results) {
        return Err(ToolError::user("maxResults must be between 1 and 2500."));
    }

    let time_min = args
        .time_min
        .unwrap_or_else(|| Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true));

    tracing::info!(
        "Listing calendar events on {} (timeMin={}, q={})",
        args.calendar_id,
        time_min,
        args.q.as_deref().unwrap_or("none")
    );

    let mut query: Vec<(&str, String)> = vec![
        ("timeMin", time_min),
        ("maxResults", args.max_results.to_string()),
        ("singleEvents", args.single_events.to_string()),
    ];
    if let Some(q) = args.q {
        query.push(("q", q));
    }
    if let Some(time_max) = args.time_max {
        query.push(("timeMax", time_max));
    }
    if args.single_events {
        query.push(("orderBy", "startTime".to_string()));
    }

    let response = ctx
        .google
        .calendar()
        .events_list(&args.calendar_id, &query)
        .await
        .map_err(|err| {
            tracing::error!("Error listing calendar events: {}", err);
            match err.status {
                Some(404) => {
                    ToolError::user(format!("Calendar not found (ID: {}).", args.calendar_id))
                }
                Some(403) => ToolError::user(
                    "Permission denied. Confirm the calendar.events scope was granted during consent.",
                ),
                _ => {
                    let msg = if err.message.is_empty() {
                        "Unknown error"
                    } else {
                        err.message.as_str()
                    };
                    ToolError::user(format!("Failed to list events: {msg}"))
                }
            }
        })?;

    let events: Vec<Value> = response
        .get("items")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .map(|event| {
                    let mut obj = Map::new();
                    if let Some(id) = event.get("id") {
                        obj.insert("id".to_string(), id.clone());
                    }
                    if let Some(status) = event.get("status") {
                        obj.insert("status".to_string(), status.clone());
                    }
                    obj.insert(
                        "summary".to_string(),
                        event.get("summary").cloned().unwrap_or(Value::Null),
                    );
                    obj.insert(
                        "description".to_string(),
                        event.get("description").cloned().unwrap_or(Value::Null),
                    );
                    obj.insert(
                        "location".to_string(),
                        event.get("location").cloned().unwrap_or(Value::Null),
                    );
                    obj.insert(
                        "start".to_string(),
                        event.get("start").cloned().unwrap_or(Value::Null),
                    );
                    obj.insert(
                        "end".to_string(),
                        event.get("end").cloned().unwrap_or(Value::Null),
                    );

                    let attendees: Vec<Value> = event
                        .get("attendees")
                        .and_then(|v| v.as_array())
                        .map(|list| {
                            list.iter()
                                .map(|a| {
                                    let mut a_obj = Map::new();
                                    if let Some(email) = a.get("email") {
                                        a_obj.insert("email".to_string(), email.clone());
                                    }
                                    if let Some(rs) = a.get("responseStatus") {
                                        a_obj.insert("responseStatus".to_string(), rs.clone());
                                    }
                                    a_obj.insert(
                                        "optional".to_string(),
                                        Value::Bool(
                                            a.get("optional")
                                                .and_then(|v| v.as_bool())
                                                .unwrap_or(false),
                                        ),
                                    );
                                    Value::Object(a_obj)
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    obj.insert("attendees".to_string(), Value::Array(attendees));

                    obj.insert(
                        "organizer".to_string(),
                        event
                            .get("organizer")
                            .and_then(|o| o.get("email"))
                            .cloned()
                            .unwrap_or(Value::Null),
                    );
                    obj.insert(
                        "htmlLink".to_string(),
                        event.get("htmlLink").cloned().unwrap_or(Value::Null),
                    );
                    obj.insert(
                        "recurringEventId".to_string(),
                        event
                            .get("recurringEventId")
                            .cloned()
                            .unwrap_or(Value::Null),
                    );
                    Value::Object(obj)
                })
                .collect()
        })
        .unwrap_or_default();

    let result = json!({
        "events": events,
        "count": events.len(),
        "nextPageToken": response.get("nextPageToken").cloned().unwrap_or(Value::Null),
    });

    serde_json::to_string_pretty(&result)
        .map_err(|e| ToolError::internal(format!("Failed to serialize response: {e}")))
}
