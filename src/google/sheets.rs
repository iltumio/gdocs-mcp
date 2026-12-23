use reqwest::Method;
use serde_json::{Value, json};

use super::{ApiResult, GoogleClients, url_encode_segment};

#[derive(Clone)]
pub struct SheetsApi {
    pub client: GoogleClients,
}

impl SheetsApi {
    pub async fn get(
        &self,
        spreadsheet_id: &str,
        query: &[(&str, String)],
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/v4/spreadsheets/{}",
            self.client.endpoints.sheets,
            url_encode_segment(spreadsheet_id)
        );
        self.client.request_json(Method::GET, &url, query, None).await
    }

    pub async fn create(&self, body: &Value) -> ApiResult<Value> {
        let url = format!("{}/v4/spreadsheets", self.client.endpoints.sheets);
        self.client
            .request_json(Method::POST, &url, &[], Some(body))
            .await
    }

    pub async fn batch_update(
        &self,
        spreadsheet_id: &str,
        requests: &[Value],
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/v4/spreadsheets/{}:batchUpdate",
            self.client.endpoints.sheets,
            url_encode_segment(spreadsheet_id)
        );
        let body = json!({ "requests": requests });
        self.client
            .request_json(Method::POST, &url, &[], Some(&body))
            .await
    }

    pub async fn values_get(
        &self,
        spreadsheet_id: &str,
        range: &str,
        query: &[(&str, String)],
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/v4/spreadsheets/{}/values/{}",
            self.client.endpoints.sheets,
            url_encode_segment(spreadsheet_id),
            url_encode_segment(range)
        );
        self.client.request_json(Method::GET, &url, query, None).await
    }

    pub async fn values_update(
        &self,
        spreadsheet_id: &str,
        range: &str,
        query: &[(&str, String)],
        body: &Value,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/v4/spreadsheets/{}/values/{}",
            self.client.endpoints.sheets,
            url_encode_segment(spreadsheet_id),
            url_encode_segment(range)
        );
        self.client
            .request_json(Method::PUT, &url, query, Some(body))
            .await
    }

    pub async fn values_batch_update(
        &self,
        spreadsheet_id: &str,
        body: &Value,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/v4/spreadsheets/{}/values:batchUpdate",
            self.client.endpoints.sheets,
            url_encode_segment(spreadsheet_id)
        );
        self.client
            .request_json(Method::POST, &url, &[], Some(body))
            .await
    }

    pub async fn values_append(
        &self,
        spreadsheet_id: &str,
        range: &str,
        query: &[(&str, String)],
        body: &Value,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/v4/spreadsheets/{}/values/{}:append",
            self.client.endpoints.sheets,
            url_encode_segment(spreadsheet_id),
            url_encode_segment(range)
        );
        self.client
            .request_json(Method::POST, &url, query, Some(body))
            .await
    }

    pub async fn values_clear(
        &self,
        spreadsheet_id: &str,
        range: &str,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/v4/spreadsheets/{}/values/{}:clear",
            self.client.endpoints.sheets,
            url_encode_segment(spreadsheet_id),
            url_encode_segment(range)
        );
        self.client
            .request_json(Method::POST, &url, &[], Some(&json!({})))
            .await
    }

    pub async fn sheets_copy_to(
        &self,
        spreadsheet_id: &str,
        sheet_id: i64,
        destination_spreadsheet_id: &str,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/v4/spreadsheets/{}/sheets/{sheet_id}:copyTo",
            self.client.endpoints.sheets,
            url_encode_segment(spreadsheet_id)
        );
        let body = json!({ "destinationSpreadsheetId": destination_spreadsheet_id });
        self.client
            .request_json(Method::POST, &url, &[], Some(&body))
            .await
    }
}
