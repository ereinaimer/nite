use nite_core::cloud::CloudClient;
use nite_core::cloud::types::AuthTokens;
use nite_core::db::crud::OutboxEntry;
use nite_core::db::crud::clipboard::{
    ClipboardReconcileOutcome, CloudClipboardEntryPayload, get_clipboard_entry,
    load_clipboard_blob_zstd, reconcile_cloud_clipboard_entry, serialize_clipboard_entry_to_cloud,
};
use nite_core::engine::variables::system::clipboard::clip_manager;
use nite_core::rpc::{ClipboardEvent, ClipboardEventType};
use rusqlite::OptionalExtension;

use crate::services::clipboard_history::{emit_clipboard_event, summary_to_proto};
use crate::services::sync_worker::{SyncStatus, SyncWorker};

const PULL_PAGE_SIZE: usize = 500;
const MICROS_THRESHOLD: i64 = 100_000_000_000_000;
const MILLIS_THRESHOLD: i64 = 100_000_000_000;

/// Pushes a single `"clipboard_entry"` outbox item to Supabase Storage (when active image)
/// and PostgREST `clipboard_entries`.
///
/// Returns `Ok(true)` if pushed, `Ok(false)` if dropped/not found, or `Err(SyncStatus::Error)`
/// on transient/network failure so the caller aborts the cycle and keeps the outbox entry.
pub(crate) async fn push_clipboard_outbox_entry(
    conn: &rusqlite::Connection,
    client: &CloudClient,
    entry: &OutboxEntry,
    tokens: &mut AuthTokens,
) -> Result<bool, SyncStatus> {
    let mut payload = match serialize_clipboard_entry_to_cloud(conn, &entry.entity_id) {
        Ok(Some(p)) => p,
        Ok(None) => {
            let _ = nite_core::db::crud::delete_outbox_entry(conn, entry.id);
            return Ok(false);
        }
        Err(e) => {
            let msg = format!("Serialization error: {e}");
            let _ = nite_core::db::crud::record_outbox_failure(conn, entry.id, &msg);
            return Err(SyncStatus::Error(format!(
                "Failed to serialize clipboard_entry {}: {e}",
                entry.entity_id
            )));
        }
    };

    if !upload_image_blob_if_needed(conn, client, entry, &payload, tokens).await? {
        return Ok(false);
    }

    payload.user_id = Some(tokens.user_id.clone());
    let post_res = client
        .postgrest_post("clipboard_entries?on_conflict=id", &payload, true, tokens)
        .await;

    if handle_clipboard_outbox_http(conn, entry, post_res).await? {
        let _ = nite_core::db::crud::delete_outbox_entry(conn, entry.id);
        return Ok(true);
    }
    Ok(false)
}

async fn handle_clipboard_outbox_http(
    conn: &rusqlite::Connection,
    entry: &OutboxEntry,
    res: std::result::Result<reqwest::Response, reqwest::Error>,
) -> Result<bool, SyncStatus> {
    match res {
        Ok(r) if r.status().is_success() => Ok(true),
        Ok(r) => {
            let status = r.status();
            let text = r.text().await.unwrap_or_default();
            SyncWorker::handle_outbox_failure(conn, entry, status, &text).map_or(Ok(false), Err)
        }
        Err(e) => SyncWorker::handle_outbox_network_error(conn, entry, &e).map_or(Ok(false), Err),
    }
}

fn drop_unrecoverable_outbox(
    conn: &rusqlite::Connection,
    entry: &OutboxEntry,
    blob_hash: Option<&str>,
    reason: &str,
) -> bool {
    tracing::warn!(entry_id = %entry.entity_id, blob_hash = ?blob_hash, "{reason}");
    let _ = nite_core::db::crud::delete_outbox_entry(conn, entry.id);
    false
}

/// Uploads the zstd-compressed image blob before metadata upsert when pushing an active image.
///
/// Returns `Ok(true)` to proceed with metadata upsert, `Ok(false)` if the outbox entry was
/// dropped (missing/invalid blob or fatal 4xx error), or `Err(SyncStatus::Error)` on retryable
/// failure.
async fn upload_image_blob_if_needed(
    conn: &rusqlite::Connection,
    client: &CloudClient,
    entry: &OutboxEntry,
    payload: &CloudClipboardEntryPayload,
    tokens: &mut AuthTokens,
) -> Result<bool, SyncStatus> {
    if payload.is_deleted || !payload.entry_type.eq_ignore_ascii_case("image") {
        return Ok(true);
    }
    let Some(blob_hash) = payload
        .blob_hash
        .as_deref()
        .filter(|h| is_valid_sha256_hex(h))
    else {
        return Ok(drop_unrecoverable_outbox(
            conn,
            entry,
            payload.blob_hash.as_deref(),
            "Missing or invalid blob_hash for active image outbox entry; dropping outbox row",
        ));
    };

    let zstd_bytes = match load_clipboard_blob_zstd(conn, blob_hash) {
        Ok(Some((_, _, bytes))) => bytes,
        Ok(None) => {
            return Ok(drop_unrecoverable_outbox(
                conn,
                entry,
                Some(blob_hash),
                "Missing local clipboard image blob during outbox push; dropping outbox row",
            ));
        }
        Err(e) => {
            let msg = format!("Blob read error: {e}");
            let _ = nite_core::db::crud::record_outbox_failure(conn, entry.id, &msg);
            return Err(SyncStatus::Error(format!(
                "Failed to read clipboard image blob {blob_hash}: {e}"
            )));
        }
    };

    let object_path = format!("{}/{}.zst", tokens.user_id, blob_hash);
    let upload_res = client
        .storage_upload_object(
            "clipboard-blobs",
            &object_path,
            &zstd_bytes,
            "application/octet-stream",
            tokens,
        )
        .await;

    handle_clipboard_outbox_http(conn, entry, upload_res).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PullWatermark {
    persisted_cp: i64,
    prev_strict_ts: i64,
    max_ts: i64,
}

impl PullWatermark {
    fn new(persisted_cp: i64) -> Self {
        Self {
            persisted_cp,
            prev_strict_ts: persisted_cp,
            max_ts: persisted_cp,
        }
    }

    fn observe(&mut self, effective_ts: i64) {
        if effective_ts > 0 && to_micros(effective_ts) > to_micros(self.max_ts) {
            self.prev_strict_ts = self.max_ts;
            self.max_ts = advance_timestamp(self.max_ts, effective_ts);
        }
    }

    fn checkpoint_to_persist(&self, has_more_pages: bool) -> Option<i64> {
        let candidate = if has_more_pages {
            self.prev_strict_ts
        } else {
            self.max_ts
        };
        (to_micros(candidate) > to_micros(self.persisted_cp)).then_some(candidate)
    }

    fn persist_if_advanced(&mut self, conn: &rusqlite::Connection, has_more_pages: bool) {
        let Some(safe_checkpoint) = self.checkpoint_to_persist(has_more_pages) else {
            return;
        };
        match nite_core::db::crud::set_sync_checkpoint(conn, "clipboard_entries", safe_checkpoint) {
            Ok(()) => self.persisted_cp = safe_checkpoint,
            Err(e) => tracing::warn!("Failed to set clipboard_entries sync checkpoint: {e}"),
        }
    }
}

enum BlobFetchOutcome {
    NotRequired,
    PresentLocally,
    Downloaded(Vec<u8>),
    PermanentlyMissing,
}

async fn fetch_clipboard_page(
    client: &CloudClient,
    query: &str,
    tokens: &mut AuthTokens,
) -> Result<Vec<serde_json::Value>, SyncStatus> {
    let res = client
        .postgrest_get(query, tokens)
        .await
        .map_err(|e| SyncStatus::Error(format!("Network error pulling clipboard entries: {e}")))?;
    if !res.status().is_success() {
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        return Err(SyncStatus::Error(format!(
            "Failed to pull clipboard entries ({status}): {text}"
        )));
    }
    let text = res.text().await.map_err(|e| {
        SyncStatus::Error(format!("Failed to read clipboard entries response: {e}"))
    })?;
    serde_json::from_str(&text).map_err(|e| {
        SyncStatus::Error(format!(
            "Failed to parse remote clipboard entries JSON: {e}"
        ))
    })
}

/// Pulls remote `clipboard_entries` pages since the saved watermark, downloads missing image
/// blobs with boundary-safe per-page checkpointing, hydrates `ClipManager`, and broadcasts events.
pub(crate) async fn sync_pull_clipboard_entries(
    conn: &rusqlite::Connection,
    client: &CloudClient,
    tokens: &mut AuthTokens,
) -> Result<usize, SyncStatus> {
    let (mut pulled, mut events) = (0usize, Vec::new());
    let res = pull_clipboard_pages(conn, client, tokens, &mut pulled, &mut events).await;
    flush_clipboard_ui_updates(conn, pulled, events);
    res?;
    Ok(pulled)
}

async fn pull_clipboard_pages(
    conn: &rusqlite::Connection,
    client: &CloudClient,
    tokens: &mut AuthTokens,
    pulled_clipboard: &mut usize,
    pending_events: &mut Vec<ClipboardEvent>,
) -> Result<(), SyncStatus> {
    let last_cp = nite_core::db::crud::get_sync_checkpoint(conn, "clipboard_entries").unwrap_or(0);
    let rfc3339_cp = CloudClient::format_rfc3339_timestamp(last_cp);
    let mut watermark = PullWatermark::new(last_cp);
    let mut offset: usize = 0;

    loop {
        let query = format!(
            "clipboard_entries?updated_at=gt.{rfc3339_cp}&order=updated_at.asc,id.asc&limit={PULL_PAGE_SIZE}&offset={offset}"
        );
        let items = fetch_clipboard_page(client, &query, tokens).await?;
        let count = items.len();
        let has_more_pages = count == PULL_PAGE_SIZE;

        for item in items {
            let item_updated_at = extract_raw_updated_at(&item);
            let payload: CloudClipboardEntryPayload = match serde_json::from_value(item) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("Skipping malformed remote clipboard entry: {e}");
                    watermark.observe(item_updated_at);
                    continue;
                }
            };
            let effective_ts = advance_timestamp(item_updated_at, payload.updated_at);

            let downloaded_zstd =
                match fetch_missing_image_blob(conn, client, &payload, tokens).await? {
                    BlobFetchOutcome::NotRequired | BlobFetchOutcome::PresentLocally => None,
                    BlobFetchOutcome::Downloaded(bytes) => Some(bytes),
                    BlobFetchOutcome::PermanentlyMissing => {
                        watermark.observe(effective_ts);
                        continue;
                    }
                };

            let pre_existing_dup_id = find_pre_existing_duplicate_id(conn, &payload);
            let outcome =
                match reconcile_cloud_clipboard_entry(conn, &payload, downloaded_zstd.as_deref()) {
                    Ok(outcome) => outcome,
                    Err(
                        e @ (nite_core::Error::Database(_)
                        | nite_core::Error::Io(_)
                        | nite_core::Error::Rpc(_)
                        | nite_core::Error::Transport(_)
                        | nite_core::Error::QuotaExceeded(_)
                        | nite_core::Error::Lease(_)
                        | nite_core::Error::ClockDrift(_)),
                    ) => {
                        return Err(SyncStatus::Error(format!(
                            "Failed to reconcile clipboard entry {}: {e}",
                            payload.id
                        )));
                    }
                    Err(
                        e @ (nite_core::Error::Config(_)
                        | nite_core::Error::Service(_)
                        | nite_core::Error::Json(_)
                        | nite_core::Error::Engine(_)
                        | nite_core::Error::NotFound(_)),
                    ) => {
                        tracing::warn!(
                            entry_id = %payload.id,
                            entry_type = %payload.entry_type,
                            error = %e,
                            "Skipping invalid or corrupt remote clipboard entry"
                        );
                        watermark.observe(effective_ts);
                        continue;
                    }
                };

            if collect_reconcile_events(
                conn,
                &payload,
                outcome,
                pre_existing_dup_id,
                pending_events,
            ) {
                *pulled_clipboard += 1;
            }
            watermark.observe(effective_ts);
        }

        // Only commit timestamps strictly finished before any boundary ties on the next page.
        watermark.persist_if_advanced(conn, has_more_pages);

        if !has_more_pages {
            return Ok(());
        }
        offset += count;
    }
}

async fn fetch_missing_image_blob(
    conn: &rusqlite::Connection,
    client: &CloudClient,
    payload: &CloudClipboardEntryPayload,
    tokens: &mut AuthTokens,
) -> Result<BlobFetchOutcome, SyncStatus> {
    if payload.is_deleted || !payload.entry_type.eq_ignore_ascii_case("image") {
        return Ok(BlobFetchOutcome::NotRequired);
    }

    let Some(blob_hash) = payload
        .blob_hash
        .as_deref()
        .filter(|s| is_valid_sha256_hex(s))
    else {
        tracing::warn!(entry_id = %payload.id, blob_hash = ?payload.blob_hash, "Skipping remote clipboard image with missing or invalid blob_hash");
        return Ok(BlobFetchOutcome::PermanentlyMissing);
    };

    if local_clipboard_blob_exists(conn, blob_hash) {
        return Ok(BlobFetchOutcome::PresentLocally);
    }

    let object_path = format!("{}/{}.zst", tokens.user_id, blob_hash);
    let res = client
        .storage_download_object("clipboard-blobs", &object_path, tokens)
        .await
        .map_err(|e| {
            SyncStatus::Error(format!("Network error downloading blob {blob_hash}: {e}"))
        })?;

    if !res.status().is_success() {
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::BAD_REQUEST {
            tracing::warn!(entry_id = %payload.id, %blob_hash, %status, body = %text, "Skipping remote clipboard image whose Storage blob is permanently missing");
            return Ok(BlobFetchOutcome::PermanentlyMissing);
        }
        return Err(SyncStatus::Error(format!(
            "Failed to download clipboard image blob {blob_hash} ({status}): {text}"
        )));
    }

    let bytes = res
        .bytes()
        .await
        .map_err(|e| SyncStatus::Error(format!("Failed to read blob {blob_hash}: {e}")))?;
    Ok(BlobFetchOutcome::Downloaded(bytes.to_vec()))
}

fn local_clipboard_blob_exists(conn: &rusqlite::Connection, hash: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM clipboard_blobs WHERE hash = ?1)",
        [hash],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

fn find_pre_existing_duplicate_id(
    conn: &rusqlite::Connection,
    payload: &CloudClipboardEntryPayload,
) -> Option<String> {
    if payload.is_deleted {
        return None;
    }
    conn.query_row(
        "SELECT id FROM clipboard_entries
         WHERE content_hash = ?1 AND is_deleted = 0 AND id != ?2
         LIMIT 1",
        rusqlite::params![&payload.content_hash, &payload.id],
        |row| row.get(0),
    )
    .optional()
    .unwrap_or(None)
}

fn push_entry_event(
    conn: &rusqlite::Connection,
    id: &str,
    event_type: ClipboardEventType,
    events: &mut Vec<ClipboardEvent>,
) {
    if let Ok(Some(detail)) = get_clipboard_entry(conn, id) {
        events.push(ClipboardEvent {
            event_type: event_type as i32,
            entry: Some(summary_to_proto(&detail.summary)),
            deleted_id: String::new(),
            cleared_include_pinned: false,
        });
    }
}

fn push_deleted_event(deleted_id: String, events: &mut Vec<ClipboardEvent>) {
    events.push(ClipboardEvent {
        event_type: ClipboardEventType::Deleted as i32,
        entry: None,
        deleted_id,
        cleared_include_pinned: false,
    });
}

fn collect_reconcile_events(
    conn: &rusqlite::Connection,
    payload: &CloudClipboardEntryPayload,
    outcome: ClipboardReconcileOutcome,
    pre_existing_dup_id: Option<String>,
    events: &mut Vec<ClipboardEvent>,
) -> bool {
    match outcome {
        ClipboardReconcileOutcome::InsertedRemote => {
            if !payload.is_deleted {
                push_entry_event(conn, &payload.id, ClipboardEventType::Added, events);
            }
            true
        }
        ClipboardReconcileOutcome::UpdatedFromRemote => {
            if payload.is_deleted {
                push_deleted_event(payload.id.clone(), events);
            } else {
                push_entry_event(conn, &payload.id, ClipboardEventType::Updated, events);
            }
            true
        }
        ClipboardReconcileOutcome::MergedDuplicate => {
            if let Some(prev_id) = pre_existing_dup_id {
                if prev_id <= payload.id {
                    push_entry_event(conn, &prev_id, ClipboardEventType::Updated, events);
                } else {
                    push_deleted_event(prev_id, events);
                    push_entry_event(conn, &payload.id, ClipboardEventType::Added, events);
                }
            } else if let Ok(Some(active_id)) = conn
                .query_row(
                    "SELECT id FROM clipboard_entries WHERE content_hash = ?1 AND is_deleted = 0 LIMIT 1",
                    [&payload.content_hash],
                    |row| row.get::<_, String>(0),
                )
                .optional()
            {
                push_entry_event(conn, &active_id, ClipboardEventType::Updated, events);
            }
            true
        }
        ClipboardReconcileOutcome::LocalNewer | ClipboardReconcileOutcome::InSync => false,
    }
}

fn flush_clipboard_ui_updates(
    conn: &rusqlite::Connection,
    pulled: usize,
    events: Vec<ClipboardEvent>,
) {
    if pulled == 0 && events.is_empty() {
        return;
    }
    if let Err(e) = clip_manager().hydrate_from_db(conn) {
        tracing::warn!("Failed to hydrate clip_manager after clipboard sync pull: {e}");
    }
    for event in events {
        emit_clipboard_event(event);
    }
}

fn extract_raw_updated_at(item: &serde_json::Value) -> i64 {
    item.get("updated_at")
        .and_then(|v| {
            if let Some(s) = v.as_str() {
                CloudClient::parse_rfc3339_timestamp(s).ok()
            } else {
                v.as_i64()
            }
        })
        .unwrap_or(0)
}

fn to_micros(ts: i64) -> i64 {
    if ts <= 0 {
        0
    } else if ts > MICROS_THRESHOLD {
        ts
    } else if ts > MILLIS_THRESHOLD {
        ts.saturating_mul(1_000)
    } else {
        ts.saturating_mul(1_000_000)
    }
}

fn is_valid_sha256_hex(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

fn advance_timestamp(current_max: i64, candidate: i64) -> i64 {
    if candidate <= 0 {
        return current_max;
    }
    if current_max <= 0 {
        return candidate;
    }
    if current_max > MILLIS_THRESHOLD || candidate > MILLIS_THRESHOLD {
        to_micros(current_max).max(to_micros(candidate))
    } else {
        current_max.max(candidate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_advance_timestamp_normalizes_millis_micros_secs_and_non_positive() {
        const S: i64 = 1_700_000_000;
        const OLD_MS: i64 = 1_600_000_000_500;
        const MS: i64 = 1_700_000_000_500;
        const US: i64 = 1_700_000_000_123_456;
        let cases = [
            (0, 0, 0),
            (S, 0, S),
            (S, -10, S),
            (-5, S, S),
            (S, S + 10, S + 10),
            (S, OLD_MS, S * 1_000_000),
            (MS, S + 1, (S + 1) * 1_000_000),
            (S, MS, MS * 1_000),
            (S, US, US),
            (US, S + 1, (S + 1) * 1_000_000),
            (MS, US + 476_544, US + 476_544),
            (MS + 200, US + 476_544, (MS + 200) * 1_000),
        ];
        for (current, candidate, expected) in cases {
            assert_eq!(advance_timestamp(current, candidate), expected);
        }
    }

    #[test]
    fn test_pull_watermark_page_boundaries_and_unit_progression() {
        let mut wm = PullWatermark::new(100);
        wm.observe(200);
        wm.observe(300);
        wm.observe(300);
        assert_eq!(wm.checkpoint_to_persist(true), Some(200));
        wm.persisted_cp = 200;
        wm.observe(300);
        assert_eq!(wm.checkpoint_to_persist(true), None);
        assert_eq!(wm.checkpoint_to_persist(false), Some(300));

        let mut tied = PullWatermark::new(100);
        tied.observe(200);
        tied.observe(200);
        assert_eq!(tied.checkpoint_to_persist(true), None);
        assert_eq!(tied.checkpoint_to_persist(false), Some(200));

        let (sec, us, next_sec) = (1_700_000_000, 1_700_000_000_123_456, 1_700_000_001);
        let mut mixed = PullWatermark::new(sec);
        mixed.observe(us);
        assert_eq!(mixed.checkpoint_to_persist(true), None);
        mixed.observe(next_sec);
        assert_eq!(mixed.checkpoint_to_persist(true), Some(us));
        mixed.persisted_cp = us;
        assert_eq!(
            mixed.checkpoint_to_persist(false),
            Some(next_sec * 1_000_000)
        );
    }

    #[test]
    fn test_is_valid_sha256_hex() {
        let a63 = "a".repeat(63);
        let mixed = "0123456789abcdefABCDEF0123456789abcdefABCDEF0123456789abcdef0123";
        assert!(is_valid_sha256_hex(&format!("{a63}a")));
        assert!(is_valid_sha256_hex(mixed));
        for bad in [
            String::new(),
            a63.clone(),
            format!("{a63}aa"),
            format!("{a63}g"),
            format!("../{}", "a".repeat(61)),
            format!("{a63} "),
        ] {
            assert!(!is_valid_sha256_hex(&bad), "should reject {bad:?}");
        }
    }
}
