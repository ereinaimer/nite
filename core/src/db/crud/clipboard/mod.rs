pub mod store;
pub mod sync;
#[cfg(test)]
mod tests;

pub use store::{
    clear_clipboard_history, delete_clipboard_entry, get_clipboard_entry, list_clipboard_entries,
    list_recent_clip_texts, promote_clipboard_entry, purge_deleted_clipboard_tombstones,
    record_clipboard_entry, search_clipboard_entries, set_clipboard_entry_pinned,
};
pub use sync::{
    ClipboardReconcileOutcome, CloudClipboardEntryPayload,
    backfill_untracked_clipboard_entries_to_outbox, load_clipboard_blob_zstd,
    reconcile_cloud_clipboard_entry, serialize_clipboard_entry_to_cloud,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAX_TEXT_PAYLOAD_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_IMAGE_PAYLOAD_BYTES: usize = 25 * 1024 * 1024;
pub const PREVIEW_MAX_CHARS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardEntryType {
    Text,
    Html,
    Image,
}

impl ClipboardEntryType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Html => "html",
            Self::Image => "image",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "text" => Some(Self::Text),
            "html" => Some(Self::Html),
            "image" => Some(Self::Image),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewClipboardEntry {
    pub entry_type: ClipboardEntryType,
    pub plain_text: String,
    pub html_content: Option<String>,
    pub image_png_bytes: Option<Vec<u8>>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub source_app: Option<String>,
    pub source_window_title: Option<String>,
    pub device_id: String,
}

impl NewClipboardEntry {
    pub fn text(
        plain_text: String,
        source_app: Option<String>,
        source_window_title: Option<String>,
        device_id: String,
    ) -> Self {
        Self {
            entry_type: ClipboardEntryType::Text,
            plain_text,
            html_content: None,
            image_png_bytes: None,
            image_width: None,
            image_height: None,
            source_app,
            source_window_title,
            device_id,
        }
    }

    pub fn html(
        html_content: String,
        plain_fallback: Option<String>,
        source_app: Option<String>,
        source_window_title: Option<String>,
        device_id: String,
    ) -> Self {
        let plain_text = match plain_fallback {
            Some(p) if !p.trim().is_empty() => p,
            _ => crate::utils::html::strip_html(&html_content),
        };
        Self {
            entry_type: ClipboardEntryType::Html,
            plain_text,
            html_content: Some(html_content),
            image_png_bytes: None,
            image_width: None,
            image_height: None,
            source_app,
            source_window_title,
            device_id,
        }
    }

    pub fn image(
        image_png_bytes: Vec<u8>,
        width: u32,
        height: u32,
        source_app: Option<String>,
        source_window_title: Option<String>,
        device_id: String,
    ) -> Self {
        Self {
            entry_type: ClipboardEntryType::Image,
            plain_text: String::new(),
            html_content: None,
            image_png_bytes: Some(image_png_bytes),
            image_width: Some(width),
            image_height: Some(height),
            source_app,
            source_window_title,
            device_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardEntrySummary {
    pub id: String,
    pub content_hash: String,
    pub entry_type: ClipboardEntryType,
    pub preview_text: String,
    pub blob_hash: Option<String>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub byte_size: u64,
    pub source_app: Option<String>,
    pub source_window_title: Option<String>,
    pub device_id: String,
    pub is_pinned: bool,
    pub copy_count: i64,
    pub last_copied_at: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub version: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardEntryDetail {
    pub summary: ClipboardEntrySummary,
    pub plain_text: String,
    pub html_content: Option<String>,
    pub image_png_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardEntryRow {
    pub id: String,
    pub content_hash: String,
    pub entry_type: ClipboardEntryType,
    pub plain_text: String,
    pub preview_text: String,
    pub blob_hash: Option<String>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub byte_size: i64,
    pub source_app: Option<String>,
    pub source_window_title: Option<String>,
    pub device_id: String,
    pub is_pinned: bool,
    pub copy_count: i64,
    pub last_copied_at: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub version: i64,
    pub is_deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardListQuery {
    pub limit: usize,
    pub offset: usize,
    pub entry_type: Option<ClipboardEntryType>,
    pub pinned_only: bool,
}

impl Default for ClipboardListQuery {
    fn default() -> Self {
        Self {
            limit: 50,
            offset: 0,
            entry_type: None,
            pinned_only: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardPage {
    pub entries: Vec<ClipboardEntrySummary>,
    pub total_count: usize,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedClipboardResult {
    pub summary: ClipboardEntrySummary,
    pub deduplicated: bool,
}

pub fn blob_sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn canonical_content_hash(entry_type: ClipboardEntryType, payload: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(entry_type.as_str().as_bytes());
    hasher.update(b":");
    hasher.update(payload);
    hex::encode(hasher.finalize())
}

pub fn build_preview_text(plain_text: &str) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    let mut count = 0usize;
    for ch in plain_text.trim().chars() {
        let mapped = if ch.is_whitespace() { ' ' } else { ch };
        if mapped == ' ' && prev_space {
            continue;
        }
        prev_space = mapped == ' ';
        if count >= PREVIEW_MAX_CHARS {
            out.push('…');
            break;
        }
        out.push(mapped);
        count += 1;
    }
    out
}

pub fn now_unix_ms() -> i64 {
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static LAST_MS: AtomicI64 = AtomicI64::new(0);
    let current = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    loop {
        let prev = LAST_MS.load(Ordering::Relaxed);
        let next = current.max(prev.saturating_add(1));
        if LAST_MS
            .compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return next;
        }
    }
}
