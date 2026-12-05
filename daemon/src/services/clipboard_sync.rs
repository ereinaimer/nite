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
            if let Some(err_status) = SyncWorker::handle_outbox_failure(conn, entry, status, &text)
            {
                return Err(err_status);
            }
            Ok(false)
        }
        Err(e) => {
            if let Some(err_status) = SyncWorker::handle_outbox_network_error(conn, entry, &e) {
                return Err(err_status);
            }
            Ok(false)
        }
    }
}

/// Uploads the zstd-compressed image blob before metadata upsert when pushing an active image.
///
/// Returns `Ok(true)` to proceed with metadata upsert, `Ok(false)` if the outbox entry was
/// dropped on a fatal 4xx error, or `Err(SyncStatus::Error)` on retryable failure.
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
    let Some(ref blob_hash) = payload.blob_hash else {
        return Ok(true);
    };

    let zstd_bytes = match load_clipboard_blob_zstd(conn, blob_hash) {
        Ok(Some((_, _, bytes))) => bytes,
        Ok(None) => {
            tracing::warn!(
                entry_id = %entry.entity_id,
                blob_hash = %blob_hash,
                "Missing local clipboard image blob during outbox push"
            );
            return Ok(true);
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

/// Pulls remote `clipboard_entries` pages since the saved watermark, downloads missing image
/// blobs with per-page fail-safe checkpointing, hydrates `ClipManager`, and broadcasts events.
pub(crate) async fn sync_pull_clipboard_entries(
    conn: &rusqlite::Connection,
    client: &CloudClient,
    tokens: &mut AuthTokens,
) -> Result<usize, SyncStatus> {
    let last_cp = nite_core::db::crud::get_sync_checkpoint(conn, "clipboard_entries").unwrap_or(0);
    let rfc3339_cp = CloudClient::format_rfc3339_timestamp(last_cp);
    let mut checkpoint = last_cp;
    let mut offset: usize = 0;
    let mut pulled_clipboard: usize = 0;
    let mut pending_events: Vec<ClipboardEvent> = Vec::new();

    loop {
        let query = format!(
            "clipboard_entries?updated_at=gt.{rfc3339_cp}&order=updated_at.asc&limit={PULL_PAGE_SIZE}&offset={offset}"
        );
        let pull_res = client.postgrest_get(&query, tokens).await;

        let res = match pull_res {
            Ok(r) => r,
            Err(e) => {
                flush_clipboard_ui_updates(conn, pulled_clipboard, pending_events);
                return Err(SyncStatus::Error(format!(
                    "Network error pulling clipboard entries: {e}"
                )));
            }
        };

        if !res.status().is_success() {
            let status = res.status();
            let text = res.text().await.unwrap_or_default();
            flush_clipboard_ui_updates(conn, pulled_clipboard, pending_events);
            return Err(SyncStatus::Error(format!(
                "Failed to pull clipboard entries ({status}): {text}"
            )));
        }

        let text = match res.text().await {
            Ok(t) => t,
            Err(e) => {
                flush_clipboard_ui_updates(conn, pulled_clipboard, pending_events);
                return Err(SyncStatus::Error(format!(
                    "Failed to read clipboard entries response: {e}"
                )));
            }
        };

        let items: Vec<serde_json::Value> = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                flush_clipboard_ui_updates(conn, pulled_clipboard, pending_events);
                return Err(SyncStatus::Error(format!(
                    "Failed to parse remote clipboard entries JSON array: {e}"
                )));
            }
        };

        let count = items.len();
        let mut page_max_ts = checkpoint;

        for item in items {
            let item_updated_at = extract_raw_updated_at(&item);
            let payload: CloudClipboardEntryPayload = match serde_json::from_value(item) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("Skipping malformed remote clipboard entry: {e}");
                    page_max_ts = advance_timestamp(page_max_ts, item_updated_at);
                    continue;
                }
            };

            let downloaded_zstd =
                match fetch_missing_image_blob(conn, client, &payload, tokens).await {
                    Ok(bytes) => bytes,
                    Err(err_status) => {
                        flush_clipboard_ui_updates(conn, pulled_clipboard, pending_events);
                        return Err(err_status);
                    }
                };

            let pre_existing_dup_id = find_pre_existing_duplicate_id(conn, &payload);
            let outcome =
                match reconcile_cloud_clipboard_entry(conn, &payload, downloaded_zstd.as_deref()) {
                    Ok(o) => o,
                    Err(e) => {
                        flush_clipboard_ui_updates(conn, pulled_clipboard, pending_events);
                        return Err(SyncStatus::Error(format!(
                            "Failed to reconcile clipboard entry {}: {e}",
                            payload.id
                        )));
                    }
                };

            if collect_reconcile_events(
                conn,
                &payload,
                outcome,
                pre_existing_dup_id,
                &mut pending_events,
            ) {
                pulled_clipboard += 1;
            }

            let effective_ts = advance_timestamp(item_updated_at, payload.updated_at);
            page_max_ts = advance_timestamp(page_max_ts, effective_ts);
        }

        // Only advance watermark after every item on this page reconciled cleanly.
        if page_max_ts > checkpoint {
            if let Err(e) =
                nite_core::db::crud::set_sync_checkpoint(conn, "clipboard_entries", page_max_ts)
            {
                tracing::warn!("Failed to set clipboard_entries sync checkpoint: {e}");
            } else {
                checkpoint = page_max_ts;
            }
        }

        if count < PULL_PAGE_SIZE {
            break;
        }
        offset += count;
    }

    flush_clipboard_ui_updates(conn, pulled_clipboard, pending_events);
    Ok(pulled_clipboard)
}

async fn fetch_missing_image_blob(
    conn: &rusqlite::Connection,
    client: &CloudClient,
    payload: &CloudClipboardEntryPayload,
    tokens: &mut AuthTokens,
) -> Result<Option<Vec<u8>>, SyncStatus> {
    if payload.is_deleted || !payload.entry_type.eq_ignore_ascii_case("image") {
        return Ok(None);
    }

    let Some(blob_hash) = payload
        .blob_hash
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };

    if local_clipboard_blob_exists(conn, blob_hash) {
        return Ok(None);
    }

    let object_path = format!("{}/{}.zst", tokens.user_id, blob_hash);
    let res = client
        .storage_download_object("clipboard-blobs", &object_path, tokens)
        .await
        .map_err(|e| {
            SyncStatus::Error(format!(
                "Network error downloading clipboard image blob {blob_hash}: {e}"
            ))
        })?;

    if !res.status().is_success() {
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        return Err(SyncStatus::Error(format!(
            "Failed to download clipboard image blob {blob_hash} ({status}): {text}"
        )));
    }

    let bytes = res.bytes().await.map_err(|e| {
        SyncStatus::Error(format!(
            "Failed to read clipboard image blob {blob_hash}: {e}"
        ))
    })?;
    Ok(Some(bytes.to_vec()))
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

fn advance_timestamp(current_max: i64, candidate: i64) -> i64 {
    if candidate <= 0 {
        return current_max;
    }
    if current_max <= 0 {
        return candidate;
    }
    let current_is_micros = current_max > MICROS_THRESHOLD;
    let candidate_is_micros = candidate > MICROS_THRESHOLD;
    if current_is_micros || candidate_is_micros {
        to_micros(current_max).max(to_micros(candidate))
    } else {
        current_max.max(candidate)
    }
}
