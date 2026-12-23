use reqwest::Method;
use serde_json::Value;

use super::{ApiResult, GoogleClients, url_encode_segment};

#[derive(Clone)]
pub struct CalendarApi {
    pub client: GoogleClients,
}

impl CalendarApi {
    pub async fn events_list(
        &self,
        calendar_id: &str,
        query: &[(&str, String)],
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/calendar/v3/calendars/{}/events",
            self.client.endpoints.calendar,
            url_encode_segment(calendar_id)
        );
        self.client
            .request_json(Method::GET, &url, query, None)
            .await
    }

    pub async fn events_insert(
        &self,
        calendar_id: &str,
        query: &[(&str, String)],
        body: &Value,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/calendar/v3/calendars/{}/events",
            self.client.endpoints.calendar,
            url_encode_segment(calendar_id)
        );
        self.client
            .request_json(Method::POST, &url, query, Some(body))
            .await
    }

    pub async fn events_patch(
        &self,
        calendar_id: &str,
        event_id: &str,
        query: &[(&str, String)],
        body: &Value,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/calendar/v3/calendars/{}/events/{}",
            self.client.endpoints.calendar,
            url_encode_segment(calendar_id),
            url_encode_segment(event_id)
        );
        self.client
            .request_json(Method::PATCH, &url, query, Some(body))
            .await
    }

    pub async fn events_delete(
        &self,
        calendar_id: &str,
        event_id: &str,
        query: &[(&str, String)],
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/calendar/v3/calendars/{}/events/{}",
            self.client.endpoints.calendar,
            url_encode_segment(calendar_id),
            url_encode_segment(event_id)
        );
        self.client
            .request_json(Method::DELETE, &url, query, None)
            .await
    }

    pub async fn events_quick_add(
        &self,
        calendar_id: &str,
        query: &[(&str, String)],
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/calendar/v3/calendars/{}/events/quickAdd",
            self.client.endpoints.calendar,
            url_encode_segment(calendar_id)
        );
        self.client
            .request_json(Method::POST, &url, query, None)
            .await
    }
}
