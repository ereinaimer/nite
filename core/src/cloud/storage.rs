use super::client::CloudClient;
use super::types::AuthTokens;
use bytes::Bytes;
use std::time::Duration;

const STORAGE_TRANSFER_TIMEOUT: Duration = Duration::from_secs(120);

impl CloudClient {
    /// Resolves an absolute Supabase Storage object endpoint URL.
    pub fn storage_object_url(&self, bucket: &str, object_path: &str) -> String {
        format!(
            "{}/storage/v1/object/{}/{}",
            self.config.supabase_url.trim_end_matches('/'),
            bucket.trim_matches('/'),
            object_path.trim_start_matches('/'),
        )
    }

    async fn send_storage_with_refresh<F>(
        &self,
        tokens: &mut AuthTokens,
        build_req: F,
    ) -> std::result::Result<reqwest::Response, reqwest::Error>
    where
        F: Fn(&str) -> reqwest::RequestBuilder,
    {
        let res = build_req(&tokens.access_token).send().await;
        if let Ok(ref r) = res
            && r.status() == reqwest::StatusCode::UNAUTHORIZED
        {
            tracing::debug!("Received 401 on Storage request; refreshing session...");
            if self.refresh_session_and_store(tokens).await.is_ok() {
                return build_req(&tokens.access_token).send().await;
            }
        }
        res
    }

    /// Uploads (upserts) an object to Supabase Storage with automatic 401 session refresh.
    pub async fn storage_upload_object(
        &self,
        bucket: &str,
        object_path: &str,
        bytes: &[u8],
        content_type: &str,
        tokens: &mut AuthTokens,
    ) -> std::result::Result<reqwest::Response, reqwest::Error> {
        let url = self.storage_object_url(bucket, object_path);
        let payload = Bytes::copy_from_slice(bytes);
        self.send_storage_with_refresh(tokens, |access_token| {
            self.client
                .post(&url)
                .timeout(STORAGE_TRANSFER_TIMEOUT)
                .header("apikey", &self.config.anon_key)
                .header("Authorization", format!("Bearer {access_token}"))
                .header("x-upsert", "true")
                .header("Content-Type", content_type)
                .body(payload.clone())
        })
        .await
    }

    /// Downloads an object from Supabase Storage with automatic 401 session refresh.
    pub async fn storage_download_object(
        &self,
        bucket: &str,
        object_path: &str,
        tokens: &mut AuthTokens,
    ) -> std::result::Result<reqwest::Response, reqwest::Error> {
        let url = self.storage_object_url(bucket, object_path);
        self.send_storage_with_refresh(tokens, |access_token| {
            self.client
                .get(&url)
                .timeout(STORAGE_TRANSFER_TIMEOUT)
                .header("apikey", &self.config.anon_key)
                .header("Authorization", format!("Bearer {access_token}"))
        })
        .await
    }

    /// Deletes an object from Supabase Storage with automatic 401 session refresh.
    pub async fn storage_delete_object(
        &self,
        bucket: &str,
        object_path: &str,
        tokens: &mut AuthTokens,
    ) -> std::result::Result<reqwest::Response, reqwest::Error> {
        let url = self.storage_object_url(bucket, object_path);
        self.send_storage_with_refresh(tokens, |access_token| {
            self.client
                .delete(&url)
                .header("apikey", &self.config.anon_key)
                .header("Authorization", format!("Bearer {access_token}"))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use crate::cloud::client::CloudClient;
    use crate::cloud::types::{AuthTokens, CloudConfig};
    use crate::testing::{TEST_LOCK, use_shared_test_keyring};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    struct CapturedRequest {
        head: String,
        body: Vec<u8>,
    }

    fn read_http_request(stream: &mut TcpStream) -> CapturedRequest {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0, "unexpected EOF before HTTP headers completed");
            raw.extend_from_slice(&buf[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };

        let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
        let content_length = head
            .lines()
            .find_map(|line| {
                let (name, val) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") {
                    val.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);

        while raw.len() < header_end + content_length {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0, "unexpected EOF before HTTP body completed");
            raw.extend_from_slice(&buf[..n]);
        }

        let body = raw[header_end..header_end + content_length].to_vec();
        CapturedRequest { head, body }
    }

    fn write_http_response(
        stream: &mut TcpStream,
        status_line: &str,
        content_type: &str,
        body: &[u8],
    ) {
        let headers = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(headers.as_bytes()).unwrap();
        stream.write_all(body).unwrap();
        stream.flush().unwrap();
    }

    #[test]
    fn test_storage_object_url_trims_slashes() {
        let client = CloudClient::new(CloudConfig {
            supabase_url: "https://example.supabase.co/".to_string(),
            anon_key: "anon".to_string(),
        });
        assert_eq!(
            client.storage_object_url("clipboard-blobs", "/user-1/abc.png.zst"),
            "https://example.supabase.co/storage/v1/object/clipboard-blobs/user-1/abc.png.zst"
        );
    }

    #[test]
    fn test_storage_upload_download_401_refresh_and_delete() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use_shared_test_keyring();
        let _ = crate::cloud::clear_cloud_tokens();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let payload_bytes = b"\x28\xb5\x2f\xfd\x00\x58mock-zstd-blob".to_vec();
        let expected_upload = payload_bytes.clone();
        let download_body = payload_bytes.clone();

        let server_handle = thread::spawn(move || {
            // 1. Upload
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_request(&mut stream);
            assert!(
                req.head.starts_with(
                    "POST /storage/v1/object/clipboard-blobs/user-1/blob.zst HTTP/1.1"
                )
            );
            let lower = req.head.to_ascii_lowercase();
            assert!(lower.contains("apikey: test-anon-key"));
            assert!(lower.contains("authorization: bearer expired-access"));
            assert!(lower.contains("x-upsert: true"));
            assert!(lower.contains("content-type: application/zstd"));
            assert_eq!(req.body, expected_upload);
            write_http_response(
                &mut stream,
                "200 OK",
                "application/json",
                br#"{"Key":"ok"}"#,
            );

            // 2. Download -> 401 Unauthorized
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_request(&mut stream);
            assert!(
                req.head
                    .starts_with("GET /storage/v1/object/clipboard-blobs/user-1/blob.zst HTTP/1.1")
            );
            assert!(
                req.head
                    .to_ascii_lowercase()
                    .contains("authorization: bearer expired-access")
            );
            write_http_response(
                &mut stream,
                "401 Unauthorized",
                "application/json",
                br#"{"error":"expired"}"#,
            );

            // 3. Token refresh
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_request(&mut stream);
            assert!(
                req.head
                    .starts_with("POST /auth/v1/token?grant_type=refresh_token HTTP/1.1")
            );
            let refresh_body = String::from_utf8_lossy(&req.body);
            assert!(refresh_body.contains("\"refresh_token\":\"refresh-old\""));
            let token_json = br#"{"access_token":"fresh-access","refresh_token":"refresh-new","expires_in":3600,"user":{"id":"user-1"}}"#;
            write_http_response(&mut stream, "200 OK", "application/json", token_json);

            // 4. Download retry -> 200 OK with fresh bearer token
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_request(&mut stream);
            assert!(
                req.head
                    .starts_with("GET /storage/v1/object/clipboard-blobs/user-1/blob.zst HTTP/1.1")
            );
            assert!(
                req.head
                    .to_ascii_lowercase()
                    .contains("authorization: bearer fresh-access")
            );
            write_http_response(&mut stream, "200 OK", "application/zstd", &download_body);

            // 5. Delete
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_request(&mut stream);
            assert!(
                req.head.starts_with(
                    "DELETE /storage/v1/object/clipboard-blobs/user-1/blob.zst HTTP/1.1"
                )
            );
            assert!(
                req.head
                    .to_ascii_lowercase()
                    .contains("authorization: bearer fresh-access")
            );
            write_http_response(
                &mut stream,
                "200 OK",
                "application/json",
                br#"{"message":"Successfully deleted"}"#,
            );
        });

        let client = CloudClient::new(CloudConfig {
            supabase_url: format!("http://127.0.0.1:{port}"),
            anon_key: "test-anon-key".to_string(),
        });
        let mut tokens = AuthTokens {
            access_token: "expired-access".to_string(),
            refresh_token: "refresh-old".to_string(),
            user_id: "user-1".to_string(),
            expires_at: Some(1_700_000_000),
        };

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let upload_resp = client
                .storage_upload_object(
                    "clipboard-blobs",
                    "user-1/blob.zst",
                    &payload_bytes,
                    "application/zstd",
                    &mut tokens,
                )
                .await
                .unwrap();
            assert_eq!(upload_resp.status(), reqwest::StatusCode::OK);

            let download_resp = client
                .storage_download_object("clipboard-blobs", "user-1/blob.zst", &mut tokens)
                .await
                .unwrap();
            assert_eq!(download_resp.status(), reqwest::StatusCode::OK);
            let downloaded = download_resp.bytes().await.unwrap();
            assert_eq!(downloaded.as_ref(), payload_bytes.as_slice());
            assert_eq!(tokens.access_token, "fresh-access");
            assert_eq!(tokens.refresh_token, "refresh-new");

            let delete_resp = client
                .storage_delete_object("clipboard-blobs", "user-1/blob.zst", &mut tokens)
                .await
                .unwrap();
            assert_eq!(delete_resp.status(), reqwest::StatusCode::OK);
        });

        server_handle.join().unwrap();
        let _ = crate::cloud::clear_cloud_tokens();
    }
}
