use super::store::{enqueue_clipboard_outbox, store_blob_if_missing};
use super::{
    ClipboardEntryType, MAX_IMAGE_PAYLOAD_BYTES, MAX_TEXT_PAYLOAD_BYTES, blob_sha256_hex,
    build_preview_text,
};
use crate::db::crud::triggers::with_transaction;
use crate::db::now_unix_secs;
use crate::{Error, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::io::Read;

const SYNC_COLS: &str = "id, content_hash, entry_type, plain_text, preview_text, blob_hash, image_width, image_height, byte_size, source_app, source_window_title, device_id, is_pinned, copy_count, last_copied_at, created_at, updated_at, version, is_deleted";

fn serialize_updated_at<S>(ts: &i64, serializer: S) -> std::result::Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    let s = chrono::DateTime::<chrono::Utc>::from_timestamp(*ts, 0)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string());
    serializer.serialize_str(&s)
}

fn deserialize_updated_at<'de, D>(deserializer: D) -> std::result::Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::Number(n) => Ok(n.as_i64().unwrap_or(0)),
        serde_json::Value::String(s) => {
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&s) {
                Ok(dt.timestamp())
            } else if let Ok(n) = s.parse::<i64>() {
                Ok(n)
            } else {
                Ok(now_unix_secs())
            }
        }
        _ => Ok(0),
    }
}

const fn default_one() -> i64 {
    1
}

/// Cloud-sync representation of a clipboard history entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudClipboardEntryPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    pub id: String,
    #[serde(default)]
    pub device_id: String,
    pub content_hash: String,
    pub entry_type: String,
    #[serde(default)]
    pub plain_text: String,
    #[serde(default)]
    pub preview_text: String,
    #[serde(default)]
    pub blob_hash: Option<String>,
    #[serde(default)]
    pub html_compressed_b64: Option<String>,
    #[serde(default)]
    pub image_width: Option<u32>,
    #[serde(default)]
    pub image_height: Option<u32>,
    #[serde(default)]
    pub byte_size: i64,
    #[serde(default)]
    pub source_app: Option<String>,
    #[serde(default)]
    pub source_window_title: Option<String>,
    #[serde(default)]
    pub is_pinned: bool,
    #[serde(default = "default_one")]
    pub copy_count: i64,
    #[serde(default)]
    pub last_copied_at: i64,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default = "default_one")]
    pub version: i64,
    #[serde(default)]
    pub is_deleted: bool,
    #[serde(
        serialize_with = "serialize_updated_at",
        deserialize_with = "deserialize_updated_at"
    )]
    pub updated_at: i64,
}

/// Outcome of reconciling a remote clipboard payload with local SQLite state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardReconcileOutcome {
    InsertedRemote,
    UpdatedFromRemote,
    MergedDuplicate,
    LocalNewer,
    InSync,
}

#[derive(Debug, Clone)]
struct LocalClipboardRow {
    id: String,
    content_hash: String,
    entry_type: String,
    plain_text: String,
    preview_text: String,
    blob_hash: Option<String>,
    image_width: Option<u32>,
    image_height: Option<u32>,
    byte_size: i64,
    source_app: Option<String>,
    source_window_title: Option<String>,
    device_id: String,
    is_pinned: bool,
    copy_count: i64,
    last_copied_at: i64,
    created_at: i64,
    updated_at: i64,
    version: i64,
}

fn map_sync_row(row: &Row<'_>) -> rusqlite::Result<LocalClipboardRow> {
    let width: Option<i64> = row.get(6)?;
    let height: Option<i64> = row.get(7)?;
    Ok(LocalClipboardRow {
        id: row.get(0)?,
        content_hash: row.get(1)?,
        entry_type: row.get(2)?,
        plain_text: row.get(3)?,
        preview_text: row.get(4)?,
        blob_hash: row.get(5)?,
        image_width: width.and_then(|v| u32::try_from(v).ok()),
        image_height: height.and_then(|v| u32::try_from(v).ok()),
        byte_size: row.get(8)?,
        source_app: row.get(9)?,
        source_window_title: row.get(10)?,
        device_id: row.get(11)?,
        is_pinned: row.get(12)?,
        copy_count: row.get(13)?,
        last_copied_at: row.get(14)?,
        created_at: row.get(15)?,
        updated_at: row.get(16)?,
        version: row.get(17)?,
    })
}

/// Loads `(mime_type, byte_size, compressed_content)` for a blob hash from `clipboard_blobs`.
pub fn load_clipboard_blob_zstd(
    conn: &Connection,
    blob_hash: &str,
) -> Result<Option<(String, usize, Vec<u8>)>> {
    let row: Option<(String, i64, Vec<u8>)> = conn
        .query_row(
            "SELECT mime_type, byte_size, compressed_content FROM clipboard_blobs WHERE hash = ?1",
            [blob_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(row.map(|(mime_type, byte_size, compressed)| {
        (
            mime_type,
            usize::try_from(byte_size.max(0)).unwrap_or(0),
            compressed,
        )
    }))
}

/// Serializes a local clipboard entry (active or tombstoned) into a cloud payload.
pub fn serialize_clipboard_entry_to_cloud(
    conn: &Connection,
    id: &str,
) -> Result<Option<CloudClipboardEntryPayload>> {
    let sql = format!("SELECT {SYNC_COLS} FROM clipboard_entries WHERE id = ?1");
    let row: Option<(LocalClipboardRow, bool)> = conn
        .query_row(&sql, [id], |r| Ok((map_sync_row(r)?, r.get(18)?)))
        .optional()?;

    let Some((local, is_deleted)) = row else {
        return Ok(None);
    };

    let html_compressed_b64 = if !is_deleted
        && local.entry_type.eq_ignore_ascii_case("html")
        && let Some(ref hash) = local.blob_hash
    {
        load_clipboard_blob_zstd(conn, hash)?.map(|(_, _, compressed)| STANDARD.encode(&compressed))
    } else {
        None
    };

    Ok(Some(CloudClipboardEntryPayload {
        user_id: None,
        id: local.id,
        device_id: local.device_id,
        content_hash: local.content_hash,
        entry_type: local.entry_type,
        plain_text: local.plain_text,
        preview_text: local.preview_text,
        blob_hash: local.blob_hash,
        html_compressed_b64,
        image_width: local.image_width,
        image_height: local.image_height,
        byte_size: local.byte_size,
        source_app: local.source_app,
        source_window_title: local.source_window_title,
        is_pinned: local.is_pinned,
        copy_count: local.copy_count,
        last_copied_at: local.last_copied_at,
        created_at: local.created_at,
        version: local.version,
        is_deleted,
        updated_at: local.updated_at,
    }))
}

fn blob_exists(conn: &Connection, hash: &str) -> Result<bool> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM clipboard_blobs WHERE hash = ?1)",
        [hash],
        |r| r.get(0),
    )?;
    Ok(exists)
}

fn decompress_bounded(compressed: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let decoder = zstd::stream::read::Decoder::new(compressed)
        .map_err(|e| Error::Service(format!("Failed to initialize zstd decoder: {e}")))?;
    let mut out = Vec::new();
    let mut limited = decoder.take((max_bytes as u64).saturating_add(1));
    limited
        .read_to_end(&mut out)
        .map_err(|e| Error::Service(format!("Failed to decompress clipboard blob: {e}")))?;
    if out.len() > max_bytes {
        return Err(Error::Service(format!(
            "Clipboard blob exceeds maximum decompressed size ({max_bytes} bytes)"
        )));
    }
    Ok(out)
}

fn ensure_remote_blob(
    conn: &Connection,
    entry_type: ClipboardEntryType,
    payload: &CloudClipboardEntryPayload,
    image_zstd_bytes: Option<&[u8]>,
) -> Result<Option<String>> {
    if payload.is_deleted {
        return Ok(None);
    }

    if matches!(
        entry_type,
        ClipboardEntryType::Text | ClipboardEntryType::Html
    ) && payload.plain_text.len() > MAX_TEXT_PAYLOAD_BYTES
    {
        return Err(Error::Service(format!(
            "Clipboard {} exceeds {MAX_TEXT_PAYLOAD_BYTES} byte limit",
            entry_type.as_str()
        )));
    }

    match entry_type {
        ClipboardEntryType::Text => Ok(None),
        ClipboardEntryType::Html => {
            let expected_hash = payload
                .blob_hash
                .as_deref()
                .filter(|s| !s.trim().is_empty());
            if let Some(hash) = expected_hash
                && blob_exists(conn, hash)?
            {
                return Ok(Some(hash.to_string()));
            }
            let b64 = payload
                .html_compressed_b64
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    Error::Service(format!(
                        "Missing compressed HTML payload for clipboard entry {}",
                        payload.id
                    ))
                })?;
            let compressed = STANDARD.decode(b64).map_err(|e| {
                Error::Service(format!(
                    "Invalid base64 HTML blob for clipboard entry {}: {e}",
                    payload.id
                ))
            })?;
            let decompressed = decompress_bounded(&compressed, MAX_TEXT_PAYLOAD_BYTES)?;
            if let Some(expected) = expected_hash {
                let actual = blob_sha256_hex(&decompressed);
                if actual != expected {
                    return Err(Error::Service(format!(
                        "Clipboard HTML blob hash mismatch: expected {expected}, got {actual}"
                    )));
                }
            }
            let stored =
                store_blob_if_missing(conn, "text/html", &decompressed, payload.created_at)?;
            Ok(Some(stored))
        }
        ClipboardEntryType::Image => {
            let expected = payload
                .blob_hash
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    Error::Service(format!(
                        "Clipboard image entry {} missing blob_hash",
                        payload.id
                    ))
                })?;
            if blob_exists(conn, expected)? {
                return Ok(Some(expected.to_string()));
            }
            let zstd_bytes = image_zstd_bytes.ok_or_else(|| {
                Error::Service(format!(
                    "Missing image blob bytes for clipboard entry {}",
                    payload.id
                ))
            })?;
            let decompressed = decompress_bounded(zstd_bytes, MAX_IMAGE_PAYLOAD_BYTES)?;
            let actual = blob_sha256_hex(&decompressed);
            if actual != expected {
                return Err(Error::Service(format!(
                    "Clipboard image blob hash mismatch: expected {expected}, got {actual}"
                )));
            }
            store_blob_if_missing(conn, "image/png", &decompressed, payload.created_at)?;
            Ok(Some(expected.to_string()))
        }
    }
}

fn resolved_preview(payload: &CloudClipboardEntryPayload) -> String {
    if payload.preview_text.is_empty() && !payload.plain_text.is_empty() {
        build_preview_text(&payload.plain_text)
    } else {
        payload.preview_text.clone()
    }
}

fn clear_clipboard_outbox(conn: &Connection, id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM sync_outbox WHERE entity_type = 'clipboard_entry' AND entity_id = ?1",
        [id],
    )?;
    Ok(())
}

fn replace_clipboard_outbox(conn: &Connection, id: &str, operation: &str) -> Result<()> {
    clear_clipboard_outbox(conn, id)?;
    enqueue_clipboard_outbox(conn, id, operation)
}

fn is_remote_lww_newer(
    remote_version: i64,
    remote_updated_at: i64,
    local_version: i64,
    local_updated_at: i64,
) -> bool {
    remote_version > local_version
        || (remote_version == local_version && remote_updated_at > local_updated_at)
}

struct ClipboardWriteParams<'a> {
    id: &'a str,
    content_hash: &'a str,
    entry_type: &'a str,
    plain_text: &'a str,
    preview_text: &'a str,
    blob_hash: Option<&'a str>,
    image_width: Option<u32>,
    image_height: Option<u32>,
    byte_size: i64,
    source_app: Option<&'a str>,
    source_window_title: Option<&'a str>,
    device_id: &'a str,
    is_pinned: bool,
    copy_count: i64,
    last_copied_at: i64,
    created_at: i64,
    updated_at: i64,
    version: i64,
    is_deleted: bool,
}

impl<'a> ClipboardWriteParams<'a> {
    fn from_payload(
        payload: &'a CloudClipboardEntryPayload,
        entry_type: ClipboardEntryType,
        preview_text: &'a str,
        blob_hash: Option<&'a str>,
        created_at: i64,
    ) -> Self {
        Self {
            id: &payload.id,
            content_hash: &payload.content_hash,
            entry_type: entry_type.as_str(),
            plain_text: &payload.plain_text,
            preview_text,
            blob_hash,
            image_width: payload.image_width,
            image_height: payload.image_height,
            byte_size: payload.byte_size.max(0),
            source_app: payload.source_app.as_deref(),
            source_window_title: payload.source_window_title.as_deref(),
            device_id: &payload.device_id,
            is_pinned: payload.is_pinned,
            copy_count: payload.copy_count,
            last_copied_at: payload.last_copied_at,
            created_at,
            updated_at: payload.updated_at,
            version: payload.version,
            is_deleted: payload.is_deleted,
        }
    }

    fn tombstone_for_local(local: &'a LocalClipboardRow, updated_at: i64) -> Self {
        Self {
            id: &local.id,
            content_hash: &local.content_hash,
            entry_type: &local.entry_type,
            plain_text: "",
            preview_text: "",
            blob_hash: None,
            image_width: None,
            image_height: None,
            byte_size: 0,
            source_app: None,
            source_window_title: None,
            device_id: &local.device_id,
            is_pinned: false,
            copy_count: 1,
            last_copied_at: local.last_copied_at,
            created_at: local.created_at,
            updated_at,
            version: local.version.saturating_add(1),
            is_deleted: true,
        }
    }

    fn tombstone_for_payload(
        payload: &'a CloudClipboardEntryPayload,
        entry_type: ClipboardEntryType,
        updated_at: i64,
    ) -> Self {
        Self {
            id: &payload.id,
            content_hash: &payload.content_hash,
            entry_type: entry_type.as_str(),
            plain_text: "",
            preview_text: "",
            blob_hash: None,
            image_width: None,
            image_height: None,
            byte_size: 0,
            source_app: None,
            source_window_title: None,
            device_id: &payload.device_id,
            is_pinned: false,
            copy_count: 1,
            last_copied_at: payload.last_copied_at,
            created_at: payload.created_at,
            updated_at,
            version: payload.version.saturating_add(1),
            is_deleted: true,
        }
    }
}

fn upsert_clipboard_row(conn: &Connection, row: &ClipboardWriteParams<'_>) -> Result<()> {
    conn.execute(
        "INSERT INTO clipboard_entries (
            id, content_hash, entry_type, plain_text, preview_text, blob_hash,
            image_width, image_height, byte_size, source_app, source_window_title,
            device_id, is_pinned, copy_count, last_copied_at, created_at, updated_at,
            version, is_deleted
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
        ON CONFLICT(id) DO UPDATE SET
            content_hash = excluded.content_hash,
            entry_type = excluded.entry_type,
            plain_text = excluded.plain_text,
            preview_text = excluded.preview_text,
            blob_hash = excluded.blob_hash,
            image_width = excluded.image_width,
            image_height = excluded.image_height,
            byte_size = excluded.byte_size,
            source_app = excluded.source_app,
            source_window_title = excluded.source_window_title,
            device_id = excluded.device_id,
            is_pinned = excluded.is_pinned,
            copy_count = excluded.copy_count,
            last_copied_at = excluded.last_copied_at,
            created_at = excluded.created_at,
            updated_at = excluded.updated_at,
            version = excluded.version,
            is_deleted = excluded.is_deleted",
        params![
            row.id,
            row.content_hash,
            row.entry_type,
            row.plain_text,
            row.preview_text,
            row.blob_hash,
            row.image_width.map(i64::from),
            row.image_height.map(i64::from),
            row.byte_size,
            row.source_app,
            row.source_window_title,
            row.device_id,
            row.is_pinned,
            row.copy_count,
            row.last_copied_at,
            row.created_at,
            row.updated_at,
            row.version,
            row.is_deleted,
        ],
    )?;
    Ok(())
}

fn find_active_by_content_hash(
    conn: &Connection,
    content_hash: &str,
    exclude_id: Option<&str>,
) -> Result<Option<LocalClipboardRow>> {
    if let Some(excluded) = exclude_id {
        let sql = format!(
            "SELECT {SYNC_COLS} FROM clipboard_entries
             WHERE content_hash = ?1 AND is_deleted = 0 AND id != ?2
             LIMIT 1"
        );
        Ok(conn
            .query_row(&sql, params![content_hash, excluded], map_sync_row)
            .optional()?)
    } else {
        let sql = format!(
            "SELECT {SYNC_COLS} FROM clipboard_entries
             WHERE content_hash = ?1 AND is_deleted = 0
             LIMIT 1"
        );
        Ok(conn
            .query_row(&sql, [content_hash], map_sync_row)
            .optional()?)
    }
}

fn merge_duplicate_row(
    conn: &Connection,
    local: &LocalClipboardRow,
    payload: &CloudClipboardEntryPayload,
    entry_type: ClipboardEntryType,
    image_zstd_bytes: Option<&[u8]>,
) -> Result<()> {
    if local.id == payload.id {
        return Err(Error::Config(format!(
            "Cannot merge clipboard entry {} with itself",
            local.id
        )));
    }

    let remote_newer = is_remote_lww_newer(
        payload.version,
        payload.updated_at,
        local.version,
        local.updated_at,
    );
    // Break exact (version, updated_at) ties deterministically by lexicographically smaller ID
    // so both devices choose identical source metadata regardless of sync order.
    let remote_wins_metadata = remote_newer
        || (payload.version == local.version
            && payload.updated_at == local.updated_at
            && payload.id < local.id);

    let merged_is_pinned = local.is_pinned || payload.is_pinned;
    let merged_copy_count = local.copy_count.max(payload.copy_count);
    let merged_last_copied_at = local.last_copied_at.max(payload.last_copied_at);
    let merged_created_at = if payload.created_at > 0
        && (local.created_at <= 0 || payload.created_at < local.created_at)
    {
        payload.created_at
    } else {
        local.created_at
    };
    let merged_version = local.version.max(payload.version).saturating_add(1);
    let merged_updated_at = local
        .updated_at
        .max(payload.updated_at)
        .max(now_unix_secs());

    let (
        merged_type,
        merged_plain,
        merged_preview,
        merged_width,
        merged_height,
        merged_byte_size,
        merged_source_app,
        merged_source_title,
        merged_device_id,
    ) = if remote_wins_metadata {
        (
            entry_type.as_str(),
            if payload.plain_text.is_empty() {
                local.plain_text.as_str()
            } else {
                payload.plain_text.as_str()
            },
            if payload.preview_text.is_empty() && payload.plain_text.is_empty() {
                local.preview_text.clone()
            } else {
                resolved_preview(payload)
            },
            payload.image_width.or(local.image_width),
            payload.image_height.or(local.image_height),
            if payload.byte_size > 0 {
                payload.byte_size
            } else {
                local.byte_size.max(0)
            },
            payload
                .source_app
                .as_deref()
                .or(local.source_app.as_deref()),
            payload
                .source_window_title
                .as_deref()
                .or(local.source_window_title.as_deref()),
            if payload.device_id.is_empty() {
                local.device_id.as_str()
            } else {
                payload.device_id.as_str()
            },
        )
    } else {
        (
            local.entry_type.as_str(),
            if local.plain_text.is_empty() {
                payload.plain_text.as_str()
            } else {
                local.plain_text.as_str()
            },
            if local.preview_text.is_empty() && local.plain_text.is_empty() {
                resolved_preview(payload)
            } else {
                local.preview_text.clone()
            },
            local.image_width.or(payload.image_width),
            local.image_height.or(payload.image_height),
            if local.byte_size > 0 {
                local.byte_size
            } else {
                payload.byte_size.max(0)
            },
            local
                .source_app
                .as_deref()
                .or(payload.source_app.as_deref()),
            local
                .source_window_title
                .as_deref()
                .or(payload.source_window_title.as_deref()),
            if local.device_id.is_empty() {
                payload.device_id.as_str()
            } else {
                local.device_id.as_str()
            },
        )
    };

    let resolved_blob_hash = ensure_remote_blob(conn, entry_type, payload, image_zstd_bytes)?;
    let merged_blob_hash = if remote_wins_metadata {
        resolved_blob_hash.or_else(|| local.blob_hash.clone())
    } else {
        local.blob_hash.clone().or(resolved_blob_hash)
    };

    // Immutable lexicographical survivor rule (`min(local.id, payload.id)`) ensures all
    // devices converge to the exact same active ID and tombstoned duplicate ID.
    let (survivor_id, tombstone_params, outbox_upsert_id, outbox_delete_id) =
        if local.id <= payload.id {
            (
                local.id.as_str(),
                ClipboardWriteParams::tombstone_for_payload(payload, entry_type, merged_updated_at),
                local.id.as_str(),
                payload.id.as_str(),
            )
        } else {
            (
                payload.id.as_str(),
                ClipboardWriteParams::tombstone_for_local(local, merged_updated_at),
                payload.id.as_str(),
                local.id.as_str(),
            )
        };

    // Apply tombstone before upserting survivor so only one active row per content_hash exists at any step.
    upsert_clipboard_row(conn, &tombstone_params)?;
    upsert_clipboard_row(
        conn,
        &ClipboardWriteParams {
            id: survivor_id,
            content_hash: &local.content_hash,
            entry_type: merged_type,
            plain_text: merged_plain,
            preview_text: &merged_preview,
            blob_hash: merged_blob_hash.as_deref(),
            image_width: merged_width,
            image_height: merged_height,
            byte_size: merged_byte_size,
            source_app: merged_source_app,
            source_window_title: merged_source_title,
            device_id: merged_device_id,
            is_pinned: merged_is_pinned,
            copy_count: merged_copy_count,
            last_copied_at: merged_last_copied_at,
            created_at: merged_created_at,
            updated_at: merged_updated_at,
            version: merged_version,
            is_deleted: false,
        },
    )?;

    replace_clipboard_outbox(conn, outbox_upsert_id, "upsert")?;
    replace_clipboard_outbox(conn, outbox_delete_id, "delete")?;
    Ok(())
}

/// Reconciles an incoming cloud clipboard entry against local SQLite state.
pub fn reconcile_cloud_clipboard_entry(
    conn: &Connection,
    payload: &CloudClipboardEntryPayload,
    image_zstd_bytes: Option<&[u8]>,
) -> Result<ClipboardReconcileOutcome> {
    let entry_type = ClipboardEntryType::parse(&payload.entry_type).ok_or_else(|| {
        Error::Config(format!(
            "Invalid clipboard entry type '{}'",
            payload.entry_type
        ))
    })?;

    with_transaction(conn, || {
        let by_id_sql = format!("SELECT {SYNC_COLS} FROM clipboard_entries WHERE id = ?1");
        let local_by_id: Option<(LocalClipboardRow, bool)> = conn
            .query_row(&by_id_sql, [&payload.id], |r| {
                Ok((map_sync_row(r)?, r.get(18)?))
            })
            .optional()?;

        if let Some((local, local_was_deleted)) = local_by_id {
            if is_remote_lww_newer(
                payload.version,
                payload.updated_at,
                local.version,
                local.updated_at,
            ) {
                if local_was_deleted
                    && !payload.is_deleted
                    && let Some(existing_active) =
                        find_active_by_content_hash(conn, &payload.content_hash, Some(&payload.id))?
                {
                    merge_duplicate_row(
                        conn,
                        &existing_active,
                        payload,
                        entry_type,
                        image_zstd_bytes,
                    )?;
                    return Ok(ClipboardReconcileOutcome::MergedDuplicate);
                }

                let resolved_blob_hash =
                    ensure_remote_blob(conn, entry_type, payload, image_zstd_bytes)?;
                let preview = resolved_preview(payload);
                let created_at = if local.created_at <= 0 && payload.created_at > 0 {
                    payload.created_at
                } else {
                    local.created_at
                };
                upsert_clipboard_row(
                    conn,
                    &ClipboardWriteParams::from_payload(
                        payload,
                        entry_type,
                        &preview,
                        resolved_blob_hash.as_deref(),
                        created_at,
                    ),
                )?;
                clear_clipboard_outbox(conn, &payload.id)?;
                return Ok(ClipboardReconcileOutcome::UpdatedFromRemote);
            } else if is_remote_lww_newer(
                local.version,
                local.updated_at,
                payload.version,
                payload.updated_at,
            ) {
                return Ok(ClipboardReconcileOutcome::LocalNewer);
            } else {
                clear_clipboard_outbox(conn, &payload.id)?;
                return Ok(ClipboardReconcileOutcome::InSync);
            }
        }

        if !payload.is_deleted
            && let Some(local) = find_active_by_content_hash(conn, &payload.content_hash, None)?
        {
            merge_duplicate_row(conn, &local, payload, entry_type, image_zstd_bytes)?;
            return Ok(ClipboardReconcileOutcome::MergedDuplicate);
        }

        let resolved_blob_hash = ensure_remote_blob(conn, entry_type, payload, image_zstd_bytes)?;
        let preview = resolved_preview(payload);
        upsert_clipboard_row(
            conn,
            &ClipboardWriteParams::from_payload(
                payload,
                entry_type,
                &preview,
                resolved_blob_hash.as_deref(),
                payload.created_at,
            ),
        )?;
        Ok(ClipboardReconcileOutcome::InsertedRemote)
    })
}

/// Scans `clipboard_entries` for active or deleted rows missing from `sync_outbox`
/// and enqueues them for cloud synchronization.
pub fn backfill_untracked_clipboard_entries_to_outbox(conn: &Connection) -> Result<usize> {
    with_transaction(conn, || {
        let mut stmt = conn.prepare_cached(
            "SELECT id, is_deleted
             FROM clipboard_entries
             WHERE id NOT IN (SELECT entity_id FROM sync_outbox WHERE entity_type = 'clipboard_entry')
             ORDER BY version, updated_at",
        )?;
        let rows: Vec<(String, bool)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);

        let mut backfilled = 0;
        for (id, is_deleted) in rows {
            let operation = if is_deleted { "delete" } else { "upsert" };
            enqueue_clipboard_outbox(conn, &id, operation)?;
            backfilled += 1;
        }
        Ok(backfilled)
    })
}
