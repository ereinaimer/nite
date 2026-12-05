use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Arc, OnceLock, RwLock};

pub(crate) const HISTORY_CAPACITY: usize = 3;
pub const MAX_HOT_CACHE_BYTES: usize = 1_048_576; // 1MB inline hot cache cap per entry
pub const MAX_PAYLOAD_BYTES: usize = crate::db::crud::clipboard::MAX_TEXT_PAYLOAD_BYTES;

thread_local! {
    static MOCK_CLIP: RefCell<Option<VecDeque<String>>> = const { RefCell::new(None) };
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ClipSlot {
    Inline(String),
    DbId(String),
}

#[derive(Clone, Debug)]
pub struct ClipManager {
    history: Arc<RwLock<VecDeque<ClipSlot>>>,
}

impl Default for ClipManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipManager {
    pub fn new() -> Self {
        Self {
            // The daemon listener takes short write locks while the parser clones a single slot
            // under a read lock, so clip history stays in-memory and contention stays low.
            history: Arc::new(RwLock::new(VecDeque::with_capacity(HISTORY_CAPACITY))),
        }
    }

    pub fn record_text(&self, text: String) -> bool {
        if text.is_empty() || text.len() > MAX_HOT_CACHE_BYTES {
            return false;
        }

        let Ok(mut history) = self.history.write() else {
            tracing::warn!("clip history write lock poisoned");
            return false;
        };

        if let Some(ClipSlot::Inline(current)) = history.front()
            && current == &text
        {
            return false;
        }

        history.push_front(ClipSlot::Inline(text));
        while history.len() > HISTORY_CAPACITY {
            history.pop_back();
        }
        true
    }

    /// Hydrates the 3-slot hot cache from persistent clipboard history.
    pub fn hydrate_from_db(&self, conn: &rusqlite::Connection) -> crate::Result<()> {
        let rows = crate::db::crud::clipboard::list_recent_clip_texts(conn, HISTORY_CAPACITY)?;
        let slots: VecDeque<ClipSlot> = rows
            .into_iter()
            .map(|(id, text)| {
                if text.len() <= MAX_HOT_CACHE_BYTES {
                    ClipSlot::Inline(text)
                } else {
                    ClipSlot::DbId(id)
                }
            })
            .collect();

        if let Ok(mut history) = self.history.write() {
            *history = slots;
        } else {
            tracing::warn!("clip history write lock poisoned");
        }
        Ok(())
    }

    pub fn get(&self, index: usize) -> Option<String> {
        let slot = {
            let Ok(history) = self.history.read() else {
                tracing::warn!("clip history read lock poisoned");
                return None;
            };
            history.get(index).cloned()
        }?;

        match slot {
            ClipSlot::Inline(text) => Some(text),
            ClipSlot::DbId(id) => {
                let conn = match crate::db::get_conn() {
                    Ok(conn) => conn,
                    Err(err) => {
                        tracing::warn!(%err, "failed to open db connection for clip slot");
                        return None;
                    }
                };
                match crate::db::crud::clipboard::get_clipboard_entry(&conn, &id) {
                    Ok(Some(detail)) => Some(detail.plain_text),
                    Ok(None) => None,
                    Err(err) => {
                        tracing::warn!(%err, clip_id = %id, "failed to load clip slot from db");
                        None
                    }
                }
            }
        }
    }

    pub fn clear(&self) {
        if let Ok(mut history) = self.history.write() {
            history.clear();
        }
    }
}

static CLIP_MANAGER: OnceLock<ClipManager> = OnceLock::new();

pub fn clip_manager() -> &'static ClipManager {
    CLIP_MANAGER.get_or_init(ClipManager::new)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipKey {
    Valid(usize),
    OutOfBounds,
    Malformed,
}

fn parse_clip_key(key: &str) -> Option<ClipKey> {
    if key == "clip" {
        return Some(ClipKey::Valid(0));
    }

    let inner = key
        .strip_prefix("clip(")
        .and_then(|s| s.strip_suffix(')'))?;

    let inner = crate::engine::variables::system::strip_argument_quotes(inner);

    // Malformed arguments stay literal at the interpolation layer instead of panicking or
    // accidentally flowing into transformer fallback paths.
    match inner.parse::<usize>() {
        Ok(index) if index < HISTORY_CAPACITY => Some(ClipKey::Valid(index)),
        Ok(_) => Some(ClipKey::OutOfBounds),
        Err(_) => Some(ClipKey::Malformed),
    }
}

/// Parses a bare `clip` index argument (`""`, `"0"`, `"1"`, ...).
/// Full keys stay with `parse_clip_key` so positional `[0]` tags never
/// misroute into the clipboard family.
fn parse_clip_index_arg(arg: &str) -> Option<ClipKey> {
    let arg = crate::engine::variables::system::strip_argument_quotes(arg);
    if arg.is_empty() {
        return Some(ClipKey::Valid(0));
    }
    if !arg.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match arg.parse::<usize>() {
        Ok(index) if index < HISTORY_CAPACITY => Some(ClipKey::Valid(index)),
        Ok(_) => Some(ClipKey::OutOfBounds),
        Err(_) => None,
    }
}

/// Resolves the `[clip]` system variable family from the in-memory history buffer.
///
/// Accepts the full `clip` / `clip(N)` key or a bare index argument (`""`, `"0"`, ...).
pub fn resolve(key: &str) -> Option<String> {
    let index = match parse_clip_key(key).or_else(|| parse_clip_index_arg(key))? {
        ClipKey::Valid(index) => index,
        ClipKey::OutOfBounds => return Some(String::new()),
        ClipKey::Malformed => return None,
    };

    if let Some(mocked) = MOCK_CLIP.with(|m| m.borrow().clone()) {
        return Some(mocked.get(index).cloned().unwrap_or_default());
    }

    if let Some(val) = clip_manager().get(index) {
        Some(val)
    } else if index == 0 {
        // Hermetic tests never touch the host clipboard: without a mock or
        // recorded history, resolve to empty. Prod keeps the arboard fallback.
        #[cfg(test)]
        {
            Some(String::new())
        }
        #[cfg(not(test))]
        {
            let text_opt = arboard::Clipboard::new()
                .ok()
                .and_then(|mut clip| clip.get_text().ok())
                .filter(|text| text.len() <= MAX_PAYLOAD_BYTES);
            Some(text_opt.unwrap_or_default())
        }
    } else {
        Some(String::new())
    }
}

/// Sets the mock clip content for the current thread.
/// Used only for testing.
#[cfg(test)]
pub fn set_mock_clip(text: Option<String>) {
    set_mock_clip_history(text.into_iter().collect::<Vec<_>>());
}

/// Store text on the system clipboard. Tests land in the mock when
/// one is set; prod goes through arboard like the daemon listener.
pub fn store(text: &str) {
    let _mocked = MOCK_CLIP.with(|m| {
        if m.borrow().is_some() {
            *m.borrow_mut() = Some(VecDeque::from([text.to_string()]));
            true
        } else {
            false
        }
    });
    // Test builds have no real clipboard path; production never mocks.
    #[cfg(not(test))]
    if _mocked {
        return;
    }
    #[cfg(not(test))]
    {
        if let Ok(mut clip) = arboard::Clipboard::new() {
            let _ = clip.set_text(text.to_string());
        }
    }
}

/// Sets a mock clip history for the current thread.
/// Used only for testing.
#[cfg(test)]
pub fn set_mock_clip_history(history: Vec<String>) {
    let queue = if history.is_empty() {
        None
    } else {
        Some(history.into_iter().collect())
    };
    MOCK_CLIP.with(|m| *m.borrow_mut() = queue);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_indexes() {
        set_mock_clip_history(vec!["a".into(), "b".into(), "c".into()]);
        assert_eq!(resolve(""), Some("a".to_string()));
        assert_eq!(resolve("0"), Some("a".to_string()));
        assert_eq!(resolve("1"), Some("b".to_string()));
        assert_eq!(resolve("abc"), None);
        set_mock_clip(None);
    }

    #[test]
    fn store_lands_in_mock() {
        set_mock_clip(Some("old".to_string()));
        store("new");
        assert_eq!(resolve(""), Some("new".to_string()));
        set_mock_clip(None);
    }

    #[test]
    fn test_resolve_clip_mocked() {
        set_mock_clip(Some("mocked content".to_string()));
        assert_eq!(resolve("clip"), Some("mocked content".to_string()));
        assert_eq!(resolve(""), Some("mocked content".to_string()));
        assert_eq!(resolve("clipboard"), None);
        set_mock_clip(None);
    }

    #[test]
    fn test_resolve_not_clip_key() {
        assert_eq!(resolve("not_clip"), None);
    }

    #[test]
    fn test_resolve_clip_history_indices_from_mock() {
        set_mock_clip_history(vec![
            "current".to_string(),
            "previous".to_string(),
            "oldest".to_string(),
        ]);

        assert_eq!(resolve("clip"), Some("current".to_string()));
        assert_eq!(resolve(""), Some("current".to_string()));
        assert_eq!(resolve("clip(0)"), Some("current".to_string()));
        assert_eq!(resolve("clip(1)"), Some("previous".to_string()));
        assert_eq!(resolve("clip(2)"), Some("oldest".to_string()));
        assert_eq!(resolve("clipboard"), None);
        assert_eq!(resolve("clipboard(1)"), None);
        assert_eq!(resolve("clip(9)"), Some(String::new()));
        assert_eq!(resolve("clip(abc)"), None);
        assert_eq!(resolve("clip(-1)"), None);

        set_mock_clip(None);
    }

    #[test]
    fn test_resolve_clip_history_missing_slot_is_empty_string() {
        set_mock_clip_history(vec!["current".to_string()]);
        assert_eq!(resolve("clip(2)"), Some(String::new()));
        set_mock_clip(None);
    }

    #[test]
    fn test_clip_manager_ignores_empty_large_and_duplicate_payloads() {
        let manager = ClipManager::new();

        assert!(manager.record_text("alpha".to_string()));
        assert!(!manager.record_text(String::new()));
        assert!(!manager.record_text("alpha".to_string()));
        assert!(!manager.record_text("x".repeat(MAX_HOT_CACHE_BYTES + 1)));

        assert_eq!(manager.get(0), Some("alpha".to_string()));
        assert_eq!(manager.get(1), None);
    }

    #[test]
    fn test_clip_manager_keeps_three_items_in_ring_order() {
        let manager = ClipManager::new();

        assert!(manager.record_text("one".to_string()));
        assert!(manager.record_text("two".to_string()));
        assert!(manager.record_text("three".to_string()));
        assert!(manager.record_text("four".to_string()));

        assert_eq!(manager.get(0), Some("four".to_string()));
        assert_eq!(manager.get(1), Some("three".to_string()));
        assert_eq!(manager.get(2), Some("two".to_string()));
        assert_eq!(manager.get(3), None);
    }

    #[test]
    fn test_clip_manager_unconditional_recording_and_retrieval() {
        let manager = ClipManager::new();
        assert!(manager.record_text("unconditional".to_string()));
        assert_eq!(manager.get(0), Some("unconditional".to_string()));
    }

    #[test]
    fn test_clip_manager_clears_history() {
        let manager = ClipManager::new();
        manager.record_text("one".to_string());
        manager.record_text("two".to_string());

        manager.clear();
        assert_eq!(manager.get(0), None);
    }

    #[test]
    fn test_clip_manager_retains_entries_without_ttl_expiry() {
        let manager = ClipManager::new();
        assert!(manager.record_text("persistent".to_string()));
        assert_eq!(manager.get(0), Some("persistent".to_string()));
    }

    #[test]
    fn test_clip_manager_hydrate_from_db_loads_three_recent_text_and_html_skipping_images() {
        let (_dir, conn) = crate::testing::open_test_db();
        use crate::db::crud::clipboard::{NewClipboardEntry, record_clipboard_entry};

        record_clipboard_entry(
            &conn,
            NewClipboardEntry::text("first".into(), None, None, "d".into()),
        )
        .unwrap();
        record_clipboard_entry(
            &conn,
            NewClipboardEntry::html(
                "<b>second</b>".into(),
                Some("second".into()),
                None,
                None,
                "d".into(),
            ),
        )
        .unwrap();
        record_clipboard_entry(
            &conn,
            NewClipboardEntry::image(vec![1, 2, 3, 4], 2, 2, None, None, "d".into()),
        )
        .unwrap();
        record_clipboard_entry(
            &conn,
            NewClipboardEntry::text("third".into(), None, None, "d".into()),
        )
        .unwrap();

        let manager = ClipManager::new();
        manager.hydrate_from_db(&conn).unwrap();

        assert_eq!(manager.get(0), Some("third".to_string()));
        assert_eq!(manager.get(1), Some("second".to_string()));
        assert_eq!(manager.get(2), Some("first".to_string()));
    }

    #[test]
    fn test_clip_manager_hydrates_oversized_text_via_id_fallback() {
        let _guard = crate::testing::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::testing::use_shared_test_keyring();
        let dir = tempfile::tempdir().unwrap();
        struct EnvGuard;
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                // SAFETY: Restoring test environment under TEST_LOCK.
                unsafe { std::env::remove_var("NITE_DATA_DIR") };
            }
        }
        // SAFETY: Test runs under TEST_LOCK with isolated temp NITE_DATA_DIR.
        unsafe { std::env::set_var("NITE_DATA_DIR", dir.path()) };
        let _env = EnvGuard;

        let conn = crate::db::init::setup().unwrap();
        let big = "a".repeat(MAX_HOT_CACHE_BYTES + 64);
        crate::db::crud::clipboard::record_clipboard_entry(
            &conn,
            crate::db::crud::clipboard::NewClipboardEntry::text(
                big.clone(),
                None,
                None,
                "d".into(),
            ),
        )
        .unwrap();

        let manager = ClipManager::new();
        manager.hydrate_from_db(&conn).unwrap();
        let resolved = manager.get(0);

        assert_eq!(resolved, Some(big));
    }
}
