use reqwest::Method;
use serde_json::Value;

use super::{ApiResult, GoogleClients, url_encode_segment};

#[derive(Clone)]
pub struct ScriptApi {
    pub client: GoogleClients,
}

impl ScriptApi {
    pub async fn projects_create(&self, body: &Value) -> ApiResult<Value> {
        let url = format!("{}/v1/projects", self.client.endpoints.script);
        self.client
            .request_json(Method::POST, &url, &[], Some(body))
            .await
    }

    pub async fn projects_get_content(&self, script_id: &str) -> ApiResult<Value> {
        let url = format!(
            "{}/v1/projects/{}/content",
            self.client.endpoints.script,
            url_encode_segment(script_id)
        );
        self.client.request_json(Method::GET, &url, &[], None).await
    }

    pub async fn projects_update_content(&self, script_id: &str, body: &Value) -> ApiResult<Value> {
        let url = format!(
            "{}/v1/projects/{}/content",
            self.client.endpoints.script,
            url_encode_segment(script_id)
        );
        self.client
            .request_json(Method::PUT, &url, &[], Some(body))
            .await
    }

    pub async fn scripts_run(&self, script_id: &str, body: &Value) -> ApiResult<Value> {
        let url = format!(
            "{}/v1/scripts/{}:run",
            self.client.endpoints.script,
            url_encode_segment(script_id)
        );
        self.client
            .request_json(Method::POST, &url, &[], Some(body))
            .await
    }
}
