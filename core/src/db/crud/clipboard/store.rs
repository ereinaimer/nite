use super::{
    ClipboardEntryDetail, ClipboardEntrySummary, ClipboardEntryType, ClipboardListQuery,
    ClipboardPage, MAX_IMAGE_PAYLOAD_BYTES, MAX_TEXT_PAYLOAD_BYTES, NewClipboardEntry,
    RecordedClipboardResult, blob_sha256_hex, build_preview_text, canonical_content_hash,
    now_unix_ms,
};
use crate::db::crud::enqueue_outbox;
use crate::db::crud::triggers::with_transaction;
use crate::db::now_unix_secs;
use crate::{Error, Result};
use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

const SUMMARY_COLS: &str = "id, content_hash, entry_type, preview_text, blob_hash, image_width, image_height, byte_size, source_app, source_window_title, device_id, is_pinned, copy_count, last_copied_at, created_at, updated_at, version";

fn map_summary_row(row: &Row<'_>) -> rusqlite::Result<ClipboardEntrySummary> {
    let type_str: String = row.get(2)?;
    let entry_type = ClipboardEntryType::parse(&type_str).unwrap_or(ClipboardEntryType::Text);
    let width: Option<i64> = row.get(5)?;
    let height: Option<i64> = row.get(6)?;
    let byte_size: i64 = row.get(7)?;
    Ok(ClipboardEntrySummary {
        id: row.get(0)?,
        content_hash: row.get(1)?,
        entry_type,
        preview_text: row.get(3)?,
        blob_hash: row.get(4)?,
        image_width: width.and_then(|v| u32::try_from(v).ok()),
        image_height: height.and_then(|v| u32::try_from(v).ok()),
        byte_size: byte_size.max(0) as u64,
        source_app: row.get(8)?,
        source_window_title: row.get(9)?,
        device_id: row.get(10)?,
        is_pinned: row.get(11)?,
        copy_count: row.get(12)?,
        last_copied_at: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
        version: row.get(16)?,
    })
}

pub(crate) fn store_blob_if_missing(
    conn: &Connection,
    mime_type: &str,
    raw_bytes: &[u8],
    created_at_ms: i64,
) -> Result<String> {
    let hash = blob_sha256_hex(raw_bytes);
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM clipboard_blobs WHERE hash = ?1)",
        [&hash],
        |r| r.get(0),
    )?;
    if !exists {
        let compressed = zstd::bulk::compress(raw_bytes, 3)
            .map_err(|e| Error::Service(format!("Failed to compress clipboard blob: {e}")))?;
        conn.execute(
            "INSERT OR IGNORE INTO clipboard_blobs (hash, mime_type, byte_size, compressed_content, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![&hash, mime_type, raw_bytes.len() as i64, &compressed, created_at_ms],
        )?;
    }
    Ok(hash)
}

pub(crate) fn load_blob_decompressed(conn: &Connection, hash: &str) -> Result<Option<Vec<u8>>> {
    let row: Option<(i64, Vec<u8>)> = conn
        .query_row(
            "SELECT byte_size, compressed_content FROM clipboard_blobs WHERE hash = ?1",
            [hash],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((byte_size, compressed)) = row else {
        return Ok(None);
    };
    let cap = usize::try_from(byte_size.max(0))
        .unwrap_or(MAX_IMAGE_PAYLOAD_BYTES)
        .clamp(1, MAX_IMAGE_PAYLOAD_BYTES);
    let raw = zstd::bulk::decompress(&compressed, cap)
        .map_err(|e| Error::Service(format!("Failed to decompress clipboard blob: {e}")))?;
    Ok(Some(raw))
}

pub(crate) fn enqueue_clipboard_outbox(conn: &Connection, id: &str, operation: &str) -> Result<()> {
    enqueue_outbox(
        conn,
        "clipboard_entry",
        id,
        operation,
        serde_json::json!({ "id": id }),
    )?;
    Ok(())
}

pub fn record_clipboard_entry(
    conn: &Connection,
    entry: NewClipboardEntry,
) -> Result<RecordedClipboardResult> {
    let now_ms = now_unix_ms();
    let now_sec = now_unix_secs();

    let (content_hash, byte_size, blob_spec): (String, usize, Option<(&str, &[u8])>) =
        match entry.entry_type {
            ClipboardEntryType::Text => {
                if entry.plain_text.is_empty() || entry.plain_text.trim().is_empty() {
                    return Err(Error::Config("Clipboard text entry cannot be empty".into()));
                }
                if entry.plain_text.len() > MAX_TEXT_PAYLOAD_BYTES {
                    return Err(Error::Config("Clipboard text exceeds 10 MiB limit".into()));
                }
                let hash =
                    canonical_content_hash(ClipboardEntryType::Text, entry.plain_text.as_bytes());
                (hash, entry.plain_text.len(), None)
            }
            ClipboardEntryType::Html => {
                let html = entry
                    .html_content
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| Error::Config("Clipboard HTML entry cannot be empty".into()))?;
                if html.len() > MAX_TEXT_PAYLOAD_BYTES
                    || entry.plain_text.len() > MAX_TEXT_PAYLOAD_BYTES
                {
                    return Err(Error::Config("Clipboard HTML exceeds 10 MiB limit".into()));
                }
                let hash = canonical_content_hash(ClipboardEntryType::Html, html.as_bytes());
                (hash, html.len(), Some(("text/html", html.as_bytes())))
            }
            ClipboardEntryType::Image => {
                let png = entry
                    .image_png_bytes
                    .as_deref()
                    .filter(|b| !b.is_empty())
                    .ok_or_else(|| Error::Config("Clipboard image entry cannot be empty".into()))?;
                if png.len() > MAX_IMAGE_PAYLOAD_BYTES {
                    return Err(Error::Config("Clipboard image exceeds 25 MiB limit".into()));
                }
                let hash = canonical_content_hash(ClipboardEntryType::Image, png);
                (hash, png.len(), Some(("image/png", png)))
            }
        };

    let preview_text = build_preview_text(&entry.plain_text);

    with_transaction(conn, || {
        let existing_id: Option<String> = conn
            .query_row(
                "SELECT id FROM clipboard_entries WHERE content_hash = ?1 AND is_deleted = 0 LIMIT 1",
                [&content_hash],
                |r| r.get(0),
            )
            .optional()?;

        if let Some(id) = existing_id {
            conn.execute(
                "UPDATE clipboard_entries
                 SET copy_count = copy_count + 1,
                     last_copied_at = ?2,
                     updated_at = ?3,
                     source_app = COALESCE(?4, source_app),
                     source_window_title = COALESCE(?5, source_window_title),
                     device_id = ?6,
                     version = version + 1
                 WHERE id = ?1",
                params![
                    &id,
                    now_ms,
                    now_sec,
                    &entry.source_app,
                    &entry.source_window_title,
                    &entry.device_id,
                ],
            )?;
            enqueue_clipboard_outbox(conn, &id, "upsert")?;
            let summary = query_summary_by_id(conn, &id)?
                .ok_or_else(|| Error::NotFound(format!("Clipboard entry vanished: {id}")))?;
            return Ok(RecordedClipboardResult {
                summary,
                deduplicated: true,
            });
        }

        let blob_hash = if let Some((mime, raw)) = blob_spec {
            Some(store_blob_if_missing(conn, mime, raw, now_ms)?)
        } else {
            None
        };

        let id = Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO clipboard_entries (
                id, content_hash, entry_type, plain_text, preview_text, blob_hash,
                image_width, image_height, byte_size, source_app, source_window_title,
                device_id, is_pinned, copy_count, last_copied_at, created_at, updated_at,
                version, is_deleted
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0, 1, ?13, ?13, ?14, 1, 0)",
            params![
                &id,
                &content_hash,
                entry.entry_type.as_str(),
                &entry.plain_text,
                &preview_text,
                &blob_hash,
                entry.image_width.map(i64::from),
                entry.image_height.map(i64::from),
                byte_size as i64,
                &entry.source_app,
                &entry.source_window_title,
                &entry.device_id,
                now_ms,
                now_sec,
            ],
        )?;
        enqueue_clipboard_outbox(conn, &id, "upsert")?;
        let summary = query_summary_by_id(conn, &id)?.ok_or_else(|| {
            Error::NotFound(format!("Clipboard entry missing after insert: {id}"))
        })?;
        Ok(RecordedClipboardResult {
            summary,
            deduplicated: false,
        })
    })
}

fn query_summary_by_id(conn: &Connection, id: &str) -> Result<Option<ClipboardEntrySummary>> {
    let sql =
        format!("SELECT {SUMMARY_COLS} FROM clipboard_entries WHERE id = ?1 AND is_deleted = 0");
    Ok(conn.query_row(&sql, [id], map_summary_row).optional()?)
}

fn escape_like_pattern(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('%');
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('%');
    out
}

fn query_page_internal(
    conn: &Connection,
    search: Option<&str>,
    query: &ClipboardListQuery,
) -> Result<ClipboardPage> {
    let limit = query.limit.clamp(1, 200);
    let offset = query.offset;

    let mut clauses = vec!["is_deleted = 0".to_string()];
    let mut bind_vals: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(et) = query.entry_type {
        clauses.push("entry_type = ?".to_string());
        bind_vals.push(et.as_str().to_string().into());
    }
    if query.pinned_only {
        clauses.push("is_pinned = 1".to_string());
    }
    if let Some(q) = search.map(str::trim).filter(|s| !s.is_empty()) {
        let pattern = escape_like_pattern(q);
        clauses.push(
            "(plain_text LIKE ? ESCAPE '\\' OR COALESCE(source_app, '') LIKE ? ESCAPE '\\' OR COALESCE(source_window_title, '') LIKE ? ESCAPE '\\')"
                .to_string(),
        );
        bind_vals.push(pattern.clone().into());
        bind_vals.push(pattern.clone().into());
        bind_vals.push(pattern.into());
    }

    let where_sql = clauses.join(" AND ");
    let count_sql = format!("SELECT COUNT(*) FROM clipboard_entries WHERE {where_sql}");
    let total_i64: i64 = conn.query_row(
        &count_sql,
        rusqlite::params_from_iter(bind_vals.iter()),
        |r| r.get(0),
    )?;
    let total_count = total_i64.max(0) as usize;

    let mut page_vals = bind_vals;
    page_vals.push(i64::try_from(limit).unwrap_or(i64::MAX).into());
    page_vals.push(i64::try_from(offset).unwrap_or(i64::MAX).into());
    let list_sql = format!(
        "SELECT {SUMMARY_COLS} FROM clipboard_entries WHERE {where_sql}
         ORDER BY is_pinned DESC, last_copied_at DESC, created_at DESC
         LIMIT ? OFFSET ?"
    );
    let mut stmt = conn.prepare(&list_sql)?;
    let rows = stmt.query_map(
        rusqlite::params_from_iter(page_vals.iter()),
        map_summary_row,
    )?;
    let mut entries = Vec::new();
    for r in rows {
        entries.push(r?);
    }
    let has_more = offset.saturating_add(entries.len()) < total_count;
    Ok(ClipboardPage {
        entries,
        total_count,
        has_more,
    })
}

pub fn list_clipboard_entries(
    conn: &Connection,
    query: &ClipboardListQuery,
) -> Result<ClipboardPage> {
    query_page_internal(conn, None, query)
}

pub fn search_clipboard_entries(
    conn: &Connection,
    query_text: &str,
    query: &ClipboardListQuery,
) -> Result<ClipboardPage> {
    query_page_internal(conn, Some(query_text), query)
}

pub fn get_clipboard_entry(conn: &Connection, id: &str) -> Result<Option<ClipboardEntryDetail>> {
    let sql = format!(
        "SELECT {SUMMARY_COLS}, plain_text FROM clipboard_entries WHERE id = ?1 AND is_deleted = 0"
    );
    let row: Option<(ClipboardEntrySummary, String)> = conn
        .query_row(&sql, [id], |r| Ok((map_summary_row(r)?, r.get(17)?)))
        .optional()?;
    let Some((summary, plain_text)) = row else {
        return Ok(None);
    };

    let (html_content, image_png_bytes) = match (summary.entry_type, summary.blob_hash.as_deref()) {
        (ClipboardEntryType::Html, Some(hash)) => {
            let html = load_blob_decompressed(conn, hash)?
                .map(|b| String::from_utf8_lossy(&b).into_owned());
            (html, None)
        }
        (ClipboardEntryType::Image, Some(hash)) => (None, load_blob_decompressed(conn, hash)?),
        _ => (None, None),
    };

    Ok(Some(ClipboardEntryDetail {
        summary,
        plain_text,
        html_content,
        image_png_bytes,
    }))
}

pub fn set_clipboard_entry_pinned(
    conn: &Connection,
    id: &str,
    pinned: bool,
) -> Result<Option<ClipboardEntrySummary>> {
    let now_sec = now_unix_secs();
    with_transaction(conn, || {
        let changed = conn.execute(
            "UPDATE clipboard_entries
             SET is_pinned = ?2, updated_at = ?3, version = version + 1
             WHERE id = ?1 AND is_deleted = 0",
            params![id, pinned, now_sec],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        enqueue_clipboard_outbox(conn, id, "upsert")?;
        query_summary_by_id(conn, id)
    })
}

pub fn promote_clipboard_entry(
    conn: &Connection,
    id: &str,
) -> Result<Option<ClipboardEntrySummary>> {
    let now_ms = now_unix_ms();
    let now_sec = now_unix_secs();
    with_transaction(conn, || {
        let changed = conn.execute(
            "UPDATE clipboard_entries
             SET copy_count = copy_count + 1,
                 last_copied_at = ?2,
                 updated_at = ?3,
                 version = version + 1
             WHERE id = ?1 AND is_deleted = 0",
            params![id, now_ms, now_sec],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        enqueue_clipboard_outbox(conn, id, "upsert")?;
        query_summary_by_id(conn, id)
    })
}

pub fn delete_clipboard_entry(conn: &Connection, id: &str) -> Result<bool> {
    let now_sec = now_unix_secs();
    with_transaction(conn, || {
        let changed = conn.execute(
            "UPDATE clipboard_entries
             SET is_deleted = 1, updated_at = ?2, version = version + 1
             WHERE id = ?1 AND is_deleted = 0",
            params![id, now_sec],
        )?;
        if changed > 0 {
            enqueue_clipboard_outbox(conn, id, "delete")?;
        }
        Ok(changed > 0)
    })
}

pub fn clear_clipboard_history(conn: &Connection, include_pinned: bool) -> Result<usize> {
    let now_sec = now_unix_secs();
    with_transaction(conn, || {
        let select_sql = if include_pinned {
            "SELECT id FROM clipboard_entries WHERE is_deleted = 0"
        } else {
            "SELECT id FROM clipboard_entries WHERE is_deleted = 0 AND is_pinned = 0"
        };
        let mut stmt = conn.prepare(select_sql)?;
        let ids: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if ids.is_empty() {
            return Ok(0);
        }

        let update_sql = if include_pinned {
            "UPDATE clipboard_entries SET is_deleted = 1, updated_at = ?1, version = version + 1 WHERE is_deleted = 0"
        } else {
            "UPDATE clipboard_entries SET is_deleted = 1, updated_at = ?1, version = version + 1 WHERE is_deleted = 0 AND is_pinned = 0"
        };
        let count = conn.execute(update_sql, [now_sec])?;
        for id in &ids {
            enqueue_clipboard_outbox(conn, id, "delete")?;
        }
        Ok(count)
    })
}

pub fn purge_deleted_clipboard_tombstones(conn: &Connection, max_age_secs: i64) -> Result<usize> {
    let cutoff = now_unix_secs().saturating_sub(max_age_secs);
    with_transaction(conn, || {
        let deleted = conn.execute(
            "DELETE FROM clipboard_entries WHERE is_deleted = 1 AND updated_at <= ?1",
            [cutoff],
        )?;
        conn.execute(
            "DELETE FROM clipboard_blobs
             WHERE hash NOT IN (
                 SELECT DISTINCT blob_hash FROM clipboard_entries WHERE blob_hash IS NOT NULL
             )",
            [],
        )?;
        Ok(deleted)
    })
}

pub fn list_recent_clip_texts(conn: &Connection, limit: usize) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, plain_text FROM clipboard_entries
         WHERE is_deleted = 0 AND entry_type IN ('text', 'html') AND plain_text != ''
         ORDER BY last_copied_at DESC, created_at DESC
         LIMIT ?1",
    )?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt.query_map([limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut items = Vec::new();
    for r in rows {
        items.push(r?);
    }
    Ok(items)
}
