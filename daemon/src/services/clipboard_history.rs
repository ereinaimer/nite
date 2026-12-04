use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use nite_core::db::crud::clipboard::{
    ClipboardEntrySummary, ClipboardEntryType as CoreEntryType, MAX_IMAGE_PAYLOAD_BYTES,
    MAX_TEXT_PAYLOAD_BYTES, NewClipboardEntry, canonical_content_hash, record_clipboard_entry,
};
use nite_core::engine::variables::system::clipboard::clip_manager;
use nite_core::rpc::{
    ClipboardEntrySummary as ProtoSummary, ClipboardEntryType as ProtoEntryType, ClipboardEvent,
    ClipboardEventType,
};

use crate::platform::CapturedClipboardPayload;

#[path = "clipboard_listener.rs"]
mod listener;

pub static CLIPBOARD_SHOULD_SHUTDOWN: AtomicBool = AtomicBool::new(false);

pub(super) static CLIPBOARD_SUSPENDED: Mutex<bool> = Mutex::new(false);
pub(super) static CLIPBOARD_CONDVAR: Condvar = Condvar::new();

#[allow(dead_code)] // Used by suppress_clipboard_hash (wired into ClipboardService RPCs in Task 6).
const SUPPRESS_TTL: Duration = Duration::from_secs(2);
static SUPPRESSED_HASHES: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
static CLIPBOARD_EVENTS: OnceLock<tokio::sync::broadcast::Sender<ClipboardEvent>> = OnceLock::new();
static LISTENER_SYNC_NOTIFY: Mutex<Option<Arc<tokio::sync::Notify>>> = Mutex::new(None);

fn suppressed_hashes_map() -> &'static Mutex<HashMap<String, Instant>> {
    SUPPRESSED_HASHES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn prune_expired_suppressions(map: &mut HashMap<String, Instant>, now: Instant) {
    map.retain(|_, expires_at| *expires_at > now);
}

pub fn clipboard_event_sender() -> &'static tokio::sync::broadcast::Sender<ClipboardEvent> {
    CLIPBOARD_EVENTS.get_or_init(|| {
        let (tx, _) = tokio::sync::broadcast::channel(128);
        tx
    })
}

pub fn emit_clipboard_event(event: ClipboardEvent) {
    let _ = clipboard_event_sender().send(event);
}

pub fn summary_to_proto(summary: &ClipboardEntrySummary) -> ProtoSummary {
    let entry_type = match summary.entry_type {
        CoreEntryType::Text => ProtoEntryType::Text as i32,
        CoreEntryType::Html => ProtoEntryType::Html as i32,
        CoreEntryType::Image => ProtoEntryType::Image as i32,
    };
    ProtoSummary {
        id: summary.id.clone(),
        entry_type,
        preview_text: summary.preview_text.clone(),
        byte_size: summary.byte_size,
        image_width: summary.image_width.unwrap_or(0),
        image_height: summary.image_height.unwrap_or(0),
        source_app: summary.source_app.clone().unwrap_or_default(),
        source_window_title: summary.source_window_title.clone().unwrap_or_default(),
        is_pinned: summary.is_pinned,
        copy_count: summary.copy_count,
        last_copied_at_ms: summary.last_copied_at,
        created_at_ms: summary.created_at,
    }
}

#[allow(dead_code)] // Called by ClipboardService CopyEntry/PasteEntry RPCs (Task 6) and unit tests.
pub fn suppress_clipboard_hash(content_hash: &str) {
    if content_hash.is_empty() {
        return;
    }
    let now = Instant::now();
    if let Ok(mut map) = suppressed_hashes_map().lock() {
        prune_expired_suppressions(&mut map, now);
        map.insert(content_hash.to_string(), now + SUPPRESS_TTL);
    }
}

pub fn is_clipboard_hash_suppressed(content_hash: &str) -> bool {
    if content_hash.is_empty() {
        return false;
    }
    let now = Instant::now();
    let Ok(mut map) = suppressed_hashes_map().lock() else {
        return false;
    };
    prune_expired_suppressions(&mut map, now);
    map.get(content_hash)
        .is_some_and(|expires_at| *expires_at > now)
}

pub fn payload_content_hash(payload: &CapturedClipboardPayload) -> String {
    match payload {
        CapturedClipboardPayload::Text(text) => {
            canonical_content_hash(CoreEntryType::Text, text.as_bytes())
        }
        CapturedClipboardPayload::Html { html, .. } => {
            canonical_content_hash(CoreEntryType::Html, html.as_bytes())
        }
        CapturedClipboardPayload::Image { png_bytes, .. } => {
            canonical_content_hash(CoreEntryType::Image, png_bytes)
        }
    }
}

pub fn record_captured_payload(
    conn: &rusqlite::Connection,
    payload: CapturedClipboardPayload,
    source_app: Option<String>,
    source_title: Option<String>,
    sync_notify: Option<&tokio::sync::Notify>,
) -> Option<ClipboardEntrySummary> {
    let hash = payload_content_hash(&payload);
    if is_clipboard_hash_suppressed(&hash) {
        return None;
    }

    let device_id = nite_core::cloud::cached_device_hardware_id().to_string();
    let entry = match payload {
        CapturedClipboardPayload::Text(text) => {
            if text.trim().is_empty() || text.len() > MAX_TEXT_PAYLOAD_BYTES {
                return None;
            }
            NewClipboardEntry::text(text, source_app, source_title, device_id)
        }
        CapturedClipboardPayload::Html { html, plain_text } => {
            if html.trim().is_empty() || html.len() > MAX_TEXT_PAYLOAD_BYTES {
                return None;
            }
            NewClipboardEntry::html(html, plain_text, source_app, source_title, device_id)
        }
        CapturedClipboardPayload::Image {
            png_bytes,
            width,
            height,
        } => {
            if png_bytes.is_empty() || png_bytes.len() > MAX_IMAGE_PAYLOAD_BYTES {
                return None;
            }
            NewClipboardEntry::image(
                png_bytes,
                width,
                height,
                source_app,
                source_title,
                device_id,
            )
        }
    };

    let recorded = match record_clipboard_entry(conn, entry) {
        Ok(res) => res,
        Err(err) => {
            tracing::warn!(%err, "Failed to persist captured clipboard entry");
            return None;
        }
    };

    if let Err(err) = clip_manager().hydrate_from_db(conn) {
        tracing::warn!(%err, "Failed to hydrate clip_manager after clipboard capture");
    }

    let event_type = if recorded.deduplicated {
        ClipboardEventType::Updated
    } else {
        ClipboardEventType::Added
    };

    emit_clipboard_event(ClipboardEvent {
        event_type: event_type as i32,
        entry: Some(summary_to_proto(&recorded.summary)),
        deleted_id: String::new(),
        cleared_include_pinned: false,
    });

    if let Some(notify) = sync_notify {
        notify.notify_one();
    }

    Some(recorded.summary)
}

fn capture_source_context() -> (Option<String>, Option<String>) {
    match crate::platform::get_active_window_info() {
        Some(info) => (
            info.exec_name.filter(|s| !s.trim().is_empty()),
            info.title.filter(|s| !s.trim().is_empty()),
        ),
        None => (None, None),
    }
}

pub(super) fn persist_captured_payload(payload: CapturedClipboardPayload) {
    let Ok(conn) = nite_core::db::get_conn() else {
        tracing::warn!("Failed to open DB connection for clipboard capture");
        return;
    };
    let (source_app, source_title) = capture_source_context();
    let notify = LISTENER_SYNC_NOTIFY
        .lock()
        .ok()
        .and_then(|guard| guard.clone());
    let _ = record_captured_payload(&conn, payload, source_app, source_title, notify.as_deref());
}

pub fn suspend_listener() {
    {
        let Ok(mut suspended) = CLIPBOARD_SUSPENDED.lock() else {
            tracing::warn!("Clipboard suspend lock poisoned; ignoring suspend request");
            return;
        };
        *suspended = true;
    }
    listener::on_suspend();
}

pub fn resume_listener() {
    if let Ok(mut suspended) = CLIPBOARD_SUSPENDED.lock() {
        *suspended = false;
    } else {
        tracing::warn!("Clipboard suspend lock poisoned; skipping resume flag");
    }
    CLIPBOARD_CONDVAR.notify_all();
    listener::on_resume();
}

pub fn start_listener(sync_notify: Option<Arc<tokio::sync::Notify>>) {
    if let Ok(mut guard) = LISTENER_SYNC_NOTIFY.lock() {
        *guard = sync_notify;
    }
    CLIPBOARD_SHOULD_SHUTDOWN.store(false, Ordering::Relaxed);
    let mut backoff = crate::platform::circuit_breaker::ExponentialBackoff::default();
    while !CLIPBOARD_SHOULD_SHUTDOWN.load(Ordering::Relaxed) {
        let started = Instant::now();
        let res = crate::platform::panic::catch_worker_panic("nite-clip", listener::run_once);
        if CLIPBOARD_SHOULD_SHUTDOWN.load(Ordering::Relaxed) {
            break;
        }
        if started.elapsed() > Duration::from_secs(30) {
            backoff.record_success();
        }
        if let Err(err) = res {
            tracing::error!(error = %err, "Clipboard listener crashed; restarting");
        } else {
            tracing::warn!("Clipboard listener exited unexpectedly; restarting");
        }
        backoff.wait();
    }
}

pub fn stop_listener() {
    CLIPBOARD_SHOULD_SHUTDOWN.store(true, Ordering::Relaxed);
    if let Ok(mut suspended) = CLIPBOARD_SUSPENDED.lock() {
        *suspended = false;
    } else {
        tracing::warn!("Clipboard suspend lock poisoned; proceeding with shutdown");
    }
    CLIPBOARD_CONDVAR.notify_all();
    listener::on_stop();
}

#[cfg(test)]
mod tests {
    use super::*;
    use nite_core::db::crud::clipboard::{ClipboardListQuery, list_clipboard_entries};

    struct TestEnvGuard {
        prev_data_dir: Option<String>,
        _temp_dir: tempfile::TempDir,
    }

    impl TestEnvGuard {
        fn new() -> (Self, rusqlite::Connection) {
            crate::hook::tests::mock_keystore::use_mock_keystore();
            let temp_dir = tempfile::tempdir().expect("temp dir");
            let prev_data_dir = std::env::var("NITE_DATA_DIR").ok();
            // SAFETY: Test holds TEST_LOCK while mutating NITE_DATA_DIR for DB isolation.
            unsafe {
                std::env::set_var("NITE_DATA_DIR", temp_dir.path());
            }
            let conn = nite_core::db::init::setup().expect("setup test db");
            (
                Self {
                    prev_data_dir,
                    _temp_dir: temp_dir,
                },
                conn,
            )
        }
    }

    impl Drop for TestEnvGuard {
        fn drop(&mut self) {
            // SAFETY: Test holds TEST_LOCK while restoring NITE_DATA_DIR.
            unsafe {
                match &self.prev_data_dir {
                    Some(v) => std::env::set_var("NITE_DATA_DIR", v),
                    None => std::env::remove_var("NITE_DATA_DIR"),
                }
            }
        }
    }

    #[test]
    fn test_suppress_clipboard_hash_blocks_capture() {
        let _lock = crate::hook::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_env, conn) = TestEnvGuard::new();

        suppress_clipboard_hash("secret-1");
        assert!(is_clipboard_hash_suppressed("secret-1"));
        assert!(!is_clipboard_hash_suppressed("unseen-hash"));

        let payload = CapturedClipboardPayload::Text("suppressed secret".to_string());
        let hash = canonical_content_hash(CoreEntryType::Text, b"suppressed secret");
        suppress_clipboard_hash(&hash);

        let recorded = record_captured_payload(&conn, payload, None, None, None);
        assert!(recorded.is_none());

        let page = list_clipboard_entries(&conn, &ClipboardListQuery::default()).unwrap();
        assert_eq!(page.total_count, 0);
    }

    #[test]
    fn test_record_captured_payload_writes_db_updates_clip_manager_and_broadcasts() {
        let _lock = crate::hook::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_env, conn) = TestEnvGuard::new();
        clip_manager().clear();

        let mut rx = clipboard_event_sender().subscribe();
        let notify = tokio::sync::Notify::new();

        let summary = record_captured_payload(
            &conn,
            CapturedClipboardPayload::Html {
                html: "<b>bold</b>".to_string(),
                plain_text: None,
            },
            Some("code.exe".to_string()),
            Some("main.rs".to_string()),
            Some(&notify),
        )
        .expect("should record HTML payload");

        assert_eq!(summary.entry_type, CoreEntryType::Html);
        assert_eq!(summary.preview_text, "bold");
        assert_eq!(clip_manager().get(0), Some("bold".to_string()));

        let page = list_clipboard_entries(&conn, &ClipboardListQuery::default()).unwrap();
        assert_eq!(page.total_count, 1);

        let added_event = rx.try_recv().expect("should broadcast Added event");
        assert_eq!(added_event.event_type, ClipboardEventType::Added as i32);
        let proto_entry = added_event.entry.expect("event should carry summary");
        assert_eq!(proto_entry.id, summary.id);
        assert_eq!(proto_entry.entry_type, ProtoEntryType::Html as i32);
        assert_eq!(proto_entry.preview_text, "bold");
        assert_eq!(proto_entry.source_app, "code.exe");
        assert_eq!(proto_entry.source_window_title, "main.rs");

        // Re-capturing identical HTML deduplicates and emits Updated
        let updated = record_captured_payload(
            &conn,
            CapturedClipboardPayload::Html {
                html: "<b>bold</b>".to_string(),
                plain_text: None,
            },
            Some("code.exe".to_string()),
            Some("main.rs".to_string()),
            None,
        )
        .expect("should deduplicate HTML payload");
        assert_eq!(updated.id, summary.id);
        assert_eq!(updated.copy_count, 2);
        let updated_event = rx.try_recv().expect("should broadcast Updated event");
        assert_eq!(updated_event.event_type, ClipboardEventType::Updated as i32);

        // Also verify image payload persistence & proto dimensions
        let png_bytes = crate::platform::encode_rgba_to_png(1, 1, &[255, 0, 0, 255]).unwrap();
        let img_summary = record_captured_payload(
            &conn,
            CapturedClipboardPayload::Image {
                png_bytes,
                width: 1,
                height: 1,
            },
            Some("mspaint.exe".to_string()),
            None,
            None,
        )
        .expect("should record image payload");
        assert_eq!(img_summary.entry_type, CoreEntryType::Image);
        assert_eq!(img_summary.image_width, Some(1));
        assert_eq!(img_summary.image_height, Some(1));
        let img_event = rx.try_recv().expect("should broadcast Image Added event");
        let img_proto = img_event.entry.expect("image event entry");
        assert_eq!(img_proto.entry_type, ProtoEntryType::Image as i32);
        assert_eq!(img_proto.image_width, 1);
        assert_eq!(img_proto.image_height, 1);

        clip_manager().clear();
    }

    #[test]
    #[ignore]
    #[cfg(target_os = "linux")]
    fn linux_bounded_reader_handles_init_failure() {
        if !crate::platform::host_tests_allowed() {
            return;
        }
        let _ = crate::platform::linux::with_clipboard(
            crate::platform::linux::try_read_clipboard_payload_bounded,
        );
    }
}
