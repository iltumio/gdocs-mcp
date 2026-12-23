use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rand::RngCore;

use crate::auth::{AuthProvider, StaticTokenProvider};
use crate::google::GoogleClients;

#[derive(Clone)]
pub struct PendingDownload {
    pub file_id: String,
    /// AES-256-GCM encrypted access token — never stored in plaintext.
    pub encrypted_access_token: String,
    pub export_mime: Option<String>,
    pub file_name: String,
    pub mime_type: String,
    pub is_workspace: bool,
    pub expires_at: Instant,
}

pub struct DownloadTokenInput {
    pub file_id: String,
    pub access_token: String,
    pub export_mime: Option<String>,
    pub file_name: String,
    pub mime_type: String,
    pub is_workspace: bool,
}

pub struct DownloadProxy {
    key: [u8; 32],
    pending: Mutex<HashMap<String, PendingDownload>>,
}

impl Default for DownloadProxy {
    fn default() -> Self {
        Self::new()
    }
}

impl DownloadProxy {
    pub fn new() -> Self {
        let mut key = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut key);
        Self {
            key,
            pending: Mutex::new(HashMap::new()),
        }
    }

    fn encrypt(&self, plaintext: &str) -> String {
        let cipher = Aes256Gcm::new_from_slice(&self.key).expect("32-byte key");
        let mut iv = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut iv);
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&iv), plaintext.as_bytes())
            .expect("AES-GCM encrypt");
        // iv (12) + ciphertext (includes 16-byte auth tag at end)
        format!("{}{}", hex::encode(iv), hex::encode(ciphertext))
    }

    fn decrypt(&self, blob: &str) -> Option<String> {
        if blob.len() < 24 + 32 {
            return None;
        }
        let iv = hex::decode(&blob[..24]).ok()?;
        let ct = hex::decode(&blob[24..]).ok()?;
        let cipher = Aes256Gcm::new_from_slice(&self.key).ok()?;
        let pt = cipher.decrypt(Nonce::from_slice(&iv), ct.as_ref()).ok()?;
        String::from_utf8(pt).ok()
    }

    pub fn create_download_token(&self, input: DownloadTokenInput) -> String {
        let mut token_bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut token_bytes);
        let token = hex::encode(token_bytes);
        let entry = PendingDownload {
            file_id: input.file_id,
            encrypted_access_token: self.encrypt(&input.access_token),
            export_mime: input.export_mime,
            file_name: input.file_name,
            mime_type: input.mime_type,
            is_workspace: input.is_workspace,
            expires_at: Instant::now() + Duration::from_secs(60),
        };
        let mut guard = self.pending.lock().unwrap();
        let now = Instant::now();
        guard.retain(|_, v| v.expires_at > now);
        guard.insert(token.clone(), entry);
        token
    }

    pub fn take_entry(&self, token: &str) -> Option<(PendingDownload, String)> {
        let mut guard = self.pending.lock().unwrap();
        let entry = guard.remove(token)?;
        if entry.expires_at < Instant::now() {
            return None;
        }
        let access_token = self.decrypt(&entry.encrypted_access_token)?;
        Some((entry, access_token))
    }

    pub fn pending_count(&self) -> usize {
        self.pending.lock().unwrap().len()
    }

    pub async fn handle_download(&self, http: &reqwest::Client, token: &str) -> Response {
        let Some((entry, access_token)) = self.take_entry(token) else {
            return (StatusCode::GONE, "Download link expired or invalid.").into_response();
        };

        let clients = GoogleClients::new(
            http.clone(),
            Arc::new(AuthProvider::Static(StaticTokenProvider::new(access_token))),
        );

        let safe_name = entry.file_name.replace('"', "\\\"");
        let disposition = format!("attachment; filename=\"{safe_name}\"");

        let stream_res = if entry.is_workspace {
            if let Some(ref export_mime) = entry.export_mime {
                clients
                    .drive()
                    .files_export_stream(&entry.file_id, export_mime)
                    .await
            } else {
                clients
                    .drive()
                    .files_get_media_stream(&entry.file_id, true)
                    .await
            }
        } else {
            clients
                .drive()
                .files_get_media_stream(&entry.file_id, true)
                .await
        };

        let resp = match stream_res {
            Ok(r) => r,
            Err(e) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    format!("Failed to fetch file from Google Drive: {e}"),
                )
                    .into_response();
            }
        };

        let content_type = entry
            .export_mime
            .as_deref()
            .filter(|_| entry.is_workspace)
            .unwrap_or(&entry.mime_type);

        let body = Body::from_stream(resp.bytes_stream());
        let mut response = Response::new(body);
        if let Ok(v) = HeaderValue::from_str(&disposition) {
            response
                .headers_mut()
                .insert(header::CONTENT_DISPOSITION, v);
        }
        if let Ok(v) = HeaderValue::from_str(content_type) {
            response.headers_mut().insert(header::CONTENT_TYPE, v);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_encrypts_access_token_and_is_one_time() {
        let proxy = DownloadProxy::new();
        let token = proxy.create_download_token(DownloadTokenInput {
            file_id: "file-1".to_string(),
            access_token: "ya29.super-secret".to_string(),
            export_mime: None,
            file_name: "report.pdf".to_string(),
            mime_type: "application/pdf".to_string(),
            is_workspace: false,
        });

        {
            let guard = proxy.pending.lock().unwrap();
            let stored = guard.get(&token).unwrap();
            assert!(!stored.encrypted_access_token.contains("ya29.super-secret"));
        }

        let (entry, decrypted) = proxy.take_entry(&token).unwrap();
        assert_eq!(entry.file_id, "file-1");
        assert_eq!(decrypted, "ya29.super-secret");
        assert!(proxy.take_entry(&token).is_none());
    }
}
