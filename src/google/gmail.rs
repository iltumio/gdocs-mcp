use reqwest::Method;
use serde_json::{Value, json};

use super::{ApiResult, GoogleClients, url_encode_segment};

#[derive(Clone)]
pub struct GmailApi {
    pub client: GoogleClients,
}

impl GmailApi {
    pub async fn messages_list(&self, query: &[(&str, String)]) -> ApiResult<Value> {
        let url = format!("{}/gmail/v1/users/me/messages", self.client.endpoints.gmail);
        self.client
            .request_json(Method::GET, &url, query, None)
            .await
    }

    pub async fn messages_get(&self, id: &str, query: &[(&str, String)]) -> ApiResult<Value> {
        let url = format!(
            "{}/gmail/v1/users/me/messages/{}",
            self.client.endpoints.gmail,
            url_encode_segment(id)
        );
        self.client
            .request_json(Method::GET, &url, query, None)
            .await
    }

    pub async fn messages_send(&self, body: &Value) -> ApiResult<Value> {
        let url = format!(
            "{}/gmail/v1/users/me/messages/send",
            self.client.endpoints.gmail
        );
        self.client
            .request_json(Method::POST, &url, &[], Some(body))
            .await
    }

    pub async fn messages_trash(&self, id: &str) -> ApiResult<Value> {
        let url = format!(
            "{}/gmail/v1/users/me/messages/{}/trash",
            self.client.endpoints.gmail,
            url_encode_segment(id)
        );
        self.client
            .request_json(Method::POST, &url, &[], Some(&json!({})))
            .await
    }

    pub async fn messages_modify(&self, id: &str, body: &Value) -> ApiResult<Value> {
        let url = format!(
            "{}/gmail/v1/users/me/messages/{}/modify",
            self.client.endpoints.gmail,
            url_encode_segment(id)
        );
        self.client
            .request_json(Method::POST, &url, &[], Some(body))
            .await
    }

    pub async fn attachments_get(&self, message_id: &str, attachment_id: &str) -> ApiResult<Value> {
        let url = format!(
            "{}/gmail/v1/users/me/messages/{}/attachments/{}",
            self.client.endpoints.gmail,
            url_encode_segment(message_id),
            url_encode_segment(attachment_id)
        );
        self.client.request_json(Method::GET, &url, &[], None).await
    }

    pub async fn labels_list(&self) -> ApiResult<Value> {
        let url = format!("{}/gmail/v1/users/me/labels", self.client.endpoints.gmail);
        self.client.request_json(Method::GET, &url, &[], None).await
    }

    pub async fn drafts_list(&self, query: &[(&str, String)]) -> ApiResult<Value> {
        let url = format!("{}/gmail/v1/users/me/drafts", self.client.endpoints.gmail);
        self.client
            .request_json(Method::GET, &url, query, None)
            .await
    }

    pub async fn drafts_get(&self, id: &str, query: &[(&str, String)]) -> ApiResult<Value> {
        let url = format!(
            "{}/gmail/v1/users/me/drafts/{}",
            self.client.endpoints.gmail,
            url_encode_segment(id)
        );
        self.client
            .request_json(Method::GET, &url, query, None)
            .await
    }

    pub async fn drafts_create(&self, body: &Value) -> ApiResult<Value> {
        let url = format!("{}/gmail/v1/users/me/drafts", self.client.endpoints.gmail);
        self.client
            .request_json(Method::POST, &url, &[], Some(body))
            .await
    }

    pub async fn drafts_update(&self, id: &str, body: &Value) -> ApiResult<Value> {
        let url = format!(
            "{}/gmail/v1/users/me/drafts/{}",
            self.client.endpoints.gmail,
            url_encode_segment(id)
        );
        self.client
            .request_json(Method::PUT, &url, &[], Some(body))
            .await
    }

    pub async fn drafts_send(&self, body: &Value) -> ApiResult<Value> {
        let url = format!(
            "{}/gmail/v1/users/me/drafts/send",
            self.client.endpoints.gmail
        );
        self.client
            .request_json(Method::POST, &url, &[], Some(body))
            .await
    }

    pub async fn drafts_delete(&self, id: &str) -> ApiResult<Value> {
        let url = format!(
            "{}/gmail/v1/users/me/drafts/{}",
            self.client.endpoints.gmail,
            url_encode_segment(id)
        );
        self.client
            .request_json(Method::DELETE, &url, &[], None)
            .await
    }
}
