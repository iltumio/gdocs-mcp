use reqwest::Method;
use serde_json::Value;

use super::{ApiResult, GoogleClients, url_encode_segment};

#[derive(Clone)]
pub struct DriveApi {
    pub client: GoogleClients,
}

impl DriveApi {
    pub async fn files_list(&self, query: &[(&str, String)]) -> ApiResult<Value> {
        let url = format!("{}/drive/v3/files", self.client.endpoints.drive);
        self.client
            .request_json(Method::GET, &url, query, None)
            .await
    }

    pub async fn files_get(&self, file_id: &str, query: &[(&str, String)]) -> ApiResult<Value> {
        let url = format!(
            "{}/drive/v3/files/{}",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        self.client
            .request_json(Method::GET, &url, query, None)
            .await
    }

    pub async fn files_get_media(
        &self,
        file_id: &str,
        supports_all_drives: bool,
    ) -> ApiResult<(bytes::Bytes, Option<String>)> {
        let url = format!(
            "{}/drive/v3/files/{}",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        let mut query = vec![("alt", "media".to_string())];
        if supports_all_drives {
            query.push(("supportsAllDrives", "true".to_string()));
        }
        self.client.request_bytes(Method::GET, &url, &query).await
    }

    pub async fn files_get_media_stream(
        &self,
        file_id: &str,
        supports_all_drives: bool,
    ) -> ApiResult<reqwest::Response> {
        let url = format!(
            "{}/drive/v3/files/{}",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        let mut query = vec![("alt", "media".to_string())];
        if supports_all_drives {
            query.push(("supportsAllDrives", "true".to_string()));
        }
        self.client.request_stream(Method::GET, &url, &query).await
    }

    pub async fn files_export(
        &self,
        file_id: &str,
        mime_type: &str,
    ) -> ApiResult<(bytes::Bytes, Option<String>)> {
        let url = format!(
            "{}/drive/v3/files/{}/export",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        let query = vec![("mimeType", mime_type.to_string())];
        self.client.request_bytes(Method::GET, &url, &query).await
    }

    pub async fn files_export_stream(
        &self,
        file_id: &str,
        mime_type: &str,
    ) -> ApiResult<reqwest::Response> {
        let url = format!(
            "{}/drive/v3/files/{}/export",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        let query = vec![("mimeType", mime_type.to_string())];
        self.client.request_stream(Method::GET, &url, &query).await
    }

    pub async fn files_create(
        &self,
        query: &[(&str, String)],
        metadata: &Value,
    ) -> ApiResult<Value> {
        let url = format!("{}/drive/v3/files", self.client.endpoints.drive);
        self.client
            .request_json(Method::POST, &url, query, Some(metadata))
            .await
    }

    pub async fn files_create_multipart(
        &self,
        query: &[(&str, String)],
        metadata: &Value,
        media_mime: &str,
        media_bytes: &[u8],
    ) -> ApiResult<Value> {
        let url = format!("{}/upload/drive/v3/files", self.client.endpoints.drive);
        let mut q = query.to_vec();
        q.push(("uploadType", "multipart".to_string()));
        self.client
            .request_multipart_related(Method::POST, &url, &q, metadata, media_mime, media_bytes)
            .await
    }

    pub async fn files_update(
        &self,
        file_id: &str,
        query: &[(&str, String)],
        metadata: &Value,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/drive/v3/files/{}",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        self.client
            .request_json(Method::PATCH, &url, query, Some(metadata))
            .await
    }

    pub async fn files_update_media(
        &self,
        file_id: &str,
        query: &[(&str, String)],
        media_mime: &str,
        media_bytes: &[u8],
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/upload/drive/v3/files/{}",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        let mut q = query.to_vec();
        q.push(("uploadType", "media".to_string()));
        self.client
            .request_media_upload(Method::PATCH, &url, &q, media_mime, media_bytes)
            .await
    }

    pub async fn files_update_multipart(
        &self,
        file_id: &str,
        query: &[(&str, String)],
        metadata: &Value,
        media_mime: &str,
        media_bytes: &[u8],
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/upload/drive/v3/files/{}",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        let mut q = query.to_vec();
        q.push(("uploadType", "multipart".to_string()));
        self.client
            .request_multipart_related(Method::PATCH, &url, &q, metadata, media_mime, media_bytes)
            .await
    }

    pub async fn files_copy(
        &self,
        file_id: &str,
        query: &[(&str, String)],
        metadata: &Value,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/drive/v3/files/{}/copy",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        self.client
            .request_json(Method::POST, &url, query, Some(metadata))
            .await
    }

    pub async fn files_delete(&self, file_id: &str, query: &[(&str, String)]) -> ApiResult<Value> {
        let url = format!(
            "{}/drive/v3/files/{}",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        self.client
            .request_json(Method::DELETE, &url, query, None)
            .await
    }

    pub async fn permissions_create(
        &self,
        file_id: &str,
        query: &[(&str, String)],
        body: &Value,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/drive/v3/files/{}/permissions",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        self.client
            .request_json(Method::POST, &url, query, Some(body))
            .await
    }

    pub async fn permissions_delete(
        &self,
        file_id: &str,
        permission_id: &str,
        query: &[(&str, String)],
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/drive/v3/files/{}/permissions/{}",
            self.client.endpoints.drive,
            url_encode_segment(file_id),
            url_encode_segment(permission_id)
        );
        self.client
            .request_json(Method::DELETE, &url, query, None)
            .await
    }

    pub async fn comments_list(&self, file_id: &str, query: &[(&str, String)]) -> ApiResult<Value> {
        let url = format!(
            "{}/drive/v3/files/{}/comments",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        self.client
            .request_json(Method::GET, &url, query, None)
            .await
    }

    pub async fn comments_get(
        &self,
        file_id: &str,
        comment_id: &str,
        query: &[(&str, String)],
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/drive/v3/files/{}/comments/{}",
            self.client.endpoints.drive,
            url_encode_segment(file_id),
            url_encode_segment(comment_id)
        );
        self.client
            .request_json(Method::GET, &url, query, None)
            .await
    }

    pub async fn comments_create(
        &self,
        file_id: &str,
        query: &[(&str, String)],
        body: &Value,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/drive/v3/files/{}/comments",
            self.client.endpoints.drive,
            url_encode_segment(file_id)
        );
        self.client
            .request_json(Method::POST, &url, query, Some(body))
            .await
    }

    pub async fn comments_update(
        &self,
        file_id: &str,
        comment_id: &str,
        query: &[(&str, String)],
        body: &Value,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/drive/v3/files/{}/comments/{}",
            self.client.endpoints.drive,
            url_encode_segment(file_id),
            url_encode_segment(comment_id)
        );
        self.client
            .request_json(Method::PATCH, &url, query, Some(body))
            .await
    }

    pub async fn comments_delete(&self, file_id: &str, comment_id: &str) -> ApiResult<Value> {
        let url = format!(
            "{}/drive/v3/files/{}/comments/{}",
            self.client.endpoints.drive,
            url_encode_segment(file_id),
            url_encode_segment(comment_id)
        );
        self.client
            .request_json(Method::DELETE, &url, &[], None)
            .await
    }

    pub async fn replies_create(
        &self,
        file_id: &str,
        comment_id: &str,
        query: &[(&str, String)],
        body: &Value,
    ) -> ApiResult<Value> {
        let url = format!(
            "{}/drive/v3/files/{}/comments/{}/replies",
            self.client.endpoints.drive,
            url_encode_segment(file_id),
            url_encode_segment(comment_id)
        );
        self.client
            .request_json(Method::POST, &url, query, Some(body))
            .await
    }
}
