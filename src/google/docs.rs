use reqwest::Method;
use serde_json::{Value, json};

use super::{ApiResult, GoogleClients, url_encode_segment};

#[derive(Clone)]
pub struct DocsApi {
    pub client: GoogleClients,
}

#[derive(Debug, Default, Clone)]
pub struct DocumentGetOptions {
    pub fields: Option<String>,
    pub include_tabs_content: Option<bool>,
    pub suggestions_view_mode: Option<String>,
    pub comments_view_mode: Option<String>,
}

impl DocsApi {
    pub async fn get(&self, document_id: &str, opts: DocumentGetOptions) -> ApiResult<Value> {
        let url = format!(
            "{}/v1/documents/{}",
            self.client.endpoints.docs,
            url_encode_segment(document_id)
        );
        let mut query = Vec::new();
        if let Some(fields) = opts.fields {
            query.push(("fields", fields));
        }
        if let Some(inc) = opts.include_tabs_content {
            query.push(("includeTabsContent", inc.to_string()));
        }
        if let Some(svm) = opts.suggestions_view_mode {
            query.push(("suggestionsViewMode", svm));
        }
        if let Some(cvm) = opts.comments_view_mode {
            query.push(("commentsViewMode", cvm));
        }
        self.client
            .request_json(Method::GET, &url, &query, None)
            .await
    }

    pub async fn batch_update(
        &self,
        document_id: &str,
        requests: &[Value],
        write_control: Option<Value>,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/v1/documents/{}:batchUpdate",
            self.client.endpoints.docs,
            url_encode_segment(document_id)
        );
        let mut body = json!({ "requests": requests });
        if let Some(wc) = write_control {
            body["writeControl"] = wc;
        }
        self.client
            .request_json(Method::POST, &url, &[], Some(&body))
            .await
    }

    pub async fn create(&self, title: &str) -> ApiResult<Value> {
        let url = format!("{}/v1/documents", self.client.endpoints.docs);
        let body = json!({ "title": title });
        self.client
            .request_json(Method::POST, &url, &[], Some(&body))
            .await
    }
}
