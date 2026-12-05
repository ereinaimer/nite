use std::sync::Arc;
use std::time::Duration;

use nite_core::db::crud::clipboard::{
    ClipboardEntryDetail, ClipboardEntryType as CoreEntryType, ClipboardListQuery, ClipboardPage,
    canonical_content_hash, clear_clipboard_history, delete_clipboard_entry, get_clipboard_entry,
    list_clipboard_entries, promote_clipboard_entry, search_clipboard_entries,
    set_clipboard_entry_pinned,
};
use nite_core::engine::variables::system::clipboard::clip_manager;
use nite_core::rpc::clipboard_service_server::ClipboardService;
use nite_core::rpc::{
    ClearClipboardHistoryRequest, ClearClipboardHistoryResponse,
    ClipboardEntryDetail as ProtoDetail, ClipboardEntrySummary as ProtoSummary,
    ClipboardEntryType as ProtoEntryType, ClipboardEvent, ClipboardEventType,
    CopyClipboardEntryRequest, CopyClipboardEntryResponse, DeleteClipboardEntryRequest,
    DeleteClipboardEntryResponse, GetClipboardEntryRequest, ListClipboardEntriesRequest,
    ListClipboardEntriesResponse, PasteClipboardEntryRequest, PasteClipboardEntryResponse,
    SearchClipboardEntriesRequest, SetClipboardPinnedRequest, WatchClipboardRequest,
};
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use crate::injector::InjectionFlagGuard;
use crate::platform::{ClipboardManager, get_clipboard_manager, get_injector};
use crate::services::clipboard_history::{
    clipboard_event_sender, emit_clipboard_event, summary_to_proto, suppress_clipboard_hash,
};

const DEFAULT_PAGE_LIMIT: usize = 50;
const MAX_PAGE_LIMIT: usize = 200;
const MAX_PASTE_DELAY_MS: u32 = 1000;
const WATCH_STREAM_BUFFER: usize = 64;

#[derive(Clone, Default)]
pub struct ClipboardServiceImpl {
    sync_notify: Option<Arc<Notify>>,
}

impl ClipboardServiceImpl {
    pub fn new(sync_notify: Option<Arc<Notify>>) -> Self {
        Self { sync_notify }
    }

    fn notify_sync(&self) {
        if let Some(notify) = &self.sync_notify {
            notify.notify_one();
        }
    }
}

fn validate_entry_id(id: &str) -> Result<String, Status> {
    if id.trim().is_empty() {
        return Err(Status::invalid_argument("Entry id must not be empty"));
    }
    Ok(id.to_string())
}

fn parse_proto_entry_type(raw: i32) -> Result<Option<CoreEntryType>, Status> {
    match ProtoEntryType::try_from(raw) {
        Ok(ProtoEntryType::Unspecified) => Ok(None),
        Ok(ProtoEntryType::Text) => Ok(Some(CoreEntryType::Text)),
        Ok(ProtoEntryType::Html) => Ok(Some(CoreEntryType::Html)),
        Ok(ProtoEntryType::Image) => Ok(Some(CoreEntryType::Image)),
        Err(_) => Err(Status::invalid_argument(format!(
            "Unsupported clipboard entry_type: {raw}"
        ))),
    }
}

fn build_list_query(
    limit: u32,
    offset: u32,
    entry_type: i32,
    pinned_only: bool,
) -> Result<ClipboardListQuery, Status> {
    let parsed_type = parse_proto_entry_type(entry_type)?;
    let normalized_limit = if limit == 0 {
        DEFAULT_PAGE_LIMIT
    } else {
        (limit as usize).clamp(1, MAX_PAGE_LIMIT)
    };
    Ok(ClipboardListQuery {
        limit: normalized_limit,
        offset: offset as usize,
        entry_type: parsed_type,
        pinned_only,
    })
}

fn page_to_proto(page: ClipboardPage) -> ListClipboardEntriesResponse {
    ListClipboardEntriesResponse {
        entries: page.entries.iter().map(summary_to_proto).collect(),
        total_count: page.total_count as u64,
        has_more: page.has_more,
    }
}

fn detail_to_proto(detail: &ClipboardEntryDetail) -> ProtoDetail {
    ProtoDetail {
        summary: Some(summary_to_proto(&detail.summary)),
        plain_text: detail.plain_text.clone(),
        html_content: detail.html_content.clone().unwrap_or_default(),
        image_png_bytes: detail.image_png_bytes.clone().unwrap_or_default(),
    }
}

fn map_db_err(err: nite_core::Error) -> Status {
    Status::internal(format!("Clipboard database error: {err}"))
}

async fn run_db<T, F>(f: F) -> Result<T, Status>
where
    T: Send + 'static,
    F: FnOnce(&rusqlite::Connection) -> Result<T, Status> + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let conn = nite_core::db::get_conn()
            .map_err(|e| Status::internal(format!("Failed to open database: {e}")))?;
        f(&conn)
    })
    .await
    .map_err(|e| Status::internal(format!("Clipboard worker task failed: {e}")))?
}

fn refresh_clip_cache(conn: &rusqlite::Connection, context: &str) {
    if let Err(err) = clip_manager().hydrate_from_db(conn) {
        tracing::warn!(%err, context, "Failed to hydrate clip_manager");
    }
}

/// Writes an entry back to the OS clipboard and registers self-copy suppression
/// hashes so the clipboard listener does not re-record the write as a new capture.
fn write_detail_to_clipboard(
    detail: &ClipboardEntryDetail,
    as_plain_text: bool,
) -> Result<(), String> {
    suppress_clipboard_hash(&detail.summary.content_hash);
    let mut clip = get_clipboard_manager()?;
    match detail.summary.entry_type {
        CoreEntryType::Text => clip.set_text(&detail.plain_text),
        CoreEntryType::Html => {
            if as_plain_text {
                suppress_clipboard_hash(&canonical_content_hash(
                    CoreEntryType::Text,
                    detail.plain_text.as_bytes(),
                ));
                clip.set_text(&detail.plain_text)
            } else if let Some(html) = detail.html_content.as_deref() {
                clip.set_html(html, &detail.plain_text)
            } else {
                suppress_clipboard_hash(&canonical_content_hash(
                    CoreEntryType::Text,
                    detail.plain_text.as_bytes(),
                ));
                clip.set_text(&detail.plain_text)
            }
        }
        CoreEntryType::Image => {
            let png = detail
                .image_png_bytes
                .as_deref()
                .ok_or_else(|| "Clipboard image payload is missing".to_string())?;
            #[cfg(target_os = "linux")]
            if let Ok(img) = image::load_from_memory(png) {
                let rgba = img.to_rgba8();
                let (width, height) = rgba.dimensions();
                if let Ok(reencoded) = crate::platform::encode_rgba_to_png(width, height, &rgba) {
                    suppress_clipboard_hash(&canonical_content_hash(
                        CoreEntryType::Image,
                        &reencoded,
                    ));
                }
            }
            clip.set_image_bytes(png)
        }
    }
}

fn write_and_promote_entry(
    conn: &rusqlite::Connection,
    id: &str,
    as_plain_text: bool,
) -> Result<nite_core::db::crud::clipboard::ClipboardEntrySummary, Status> {
    let detail = get_clipboard_entry(conn, id)
        .map_err(map_db_err)?
        .ok_or_else(|| Status::not_found(format!("Clipboard entry not found: {id}")))?;
    write_detail_to_clipboard(&detail, as_plain_text)
        .map_err(|e| Status::internal(format!("Failed to write clipboard entry: {e}")))?;
    let promoted = promote_clipboard_entry(conn, id)
        .map_err(map_db_err)?
        .ok_or_else(|| Status::not_found(format!("Clipboard entry not found: {id}")))?;
    refresh_clip_cache(conn, "copy_or_paste");
    Ok(promoted)
}

#[tonic::async_trait]
impl ClipboardService for ClipboardServiceImpl {
    type WatchClipboardStream = ReceiverStream<Result<ClipboardEvent, Status>>;

    async fn list_entries(
        &self,
        request: Request<ListClipboardEntriesRequest>,
    ) -> Result<Response<ListClipboardEntriesResponse>, Status> {
        let req = request.into_inner();
        let query = build_list_query(req.limit, req.offset, req.entry_type, req.pinned_only)?;
        let page =
            run_db(move |conn| list_clipboard_entries(conn, &query).map_err(map_db_err)).await?;
        Ok(Response::new(page_to_proto(page)))
    }

    async fn search_entries(
        &self,
        request: Request<SearchClipboardEntriesRequest>,
    ) -> Result<Response<ListClipboardEntriesResponse>, Status> {
        let req = request.into_inner();
        let query = build_list_query(req.limit, req.offset, req.entry_type, req.pinned_only)?;
        let query_text = req.query;
        let page = run_db(move |conn| {
            search_clipboard_entries(conn, &query_text, &query).map_err(map_db_err)
        })
        .await?;
        Ok(Response::new(page_to_proto(page)))
    }

    async fn get_entry(
        &self,
        request: Request<GetClipboardEntryRequest>,
    ) -> Result<Response<ProtoDetail>, Status> {
        let id = validate_entry_id(&request.into_inner().id)?;
        let detail = run_db(move |conn| {
            get_clipboard_entry(conn, &id)
                .map_err(map_db_err)?
                .ok_or_else(|| Status::not_found(format!("Clipboard entry not found: {id}")))
        })
        .await?;
        Ok(Response::new(detail_to_proto(&detail)))
    }

    async fn set_pinned(
        &self,
        request: Request<SetClipboardPinnedRequest>,
    ) -> Result<Response<ProtoSummary>, Status> {
        let req = request.into_inner();
        let id = validate_entry_id(&req.id)?;
        let pinned = req.pinned;
        let summary = run_db(move |conn| {
            let summary = set_clipboard_entry_pinned(conn, &id, pinned)
                .map_err(map_db_err)?
                .ok_or_else(|| Status::not_found(format!("Clipboard entry not found: {id}")))?;
            refresh_clip_cache(conn, "set_pinned");
            Ok(summary)
        })
        .await?;

        let proto = summary_to_proto(&summary);
        emit_clipboard_event(ClipboardEvent {
            event_type: ClipboardEventType::Updated as i32,
            entry: Some(proto.clone()),
            deleted_id: String::new(),
            cleared_include_pinned: false,
        });
        self.notify_sync();
        Ok(Response::new(proto))
    }

    async fn delete_entry(
        &self,
        request: Request<DeleteClipboardEntryRequest>,
    ) -> Result<Response<DeleteClipboardEntryResponse>, Status> {
        let id = validate_entry_id(&request.into_inner().id)?;
        let id_for_db = id.clone();
        run_db(move |conn| {
            let deleted = delete_clipboard_entry(conn, &id_for_db).map_err(map_db_err)?;
            if !deleted {
                return Err(Status::not_found(format!(
                    "Clipboard entry not found: {id_for_db}"
                )));
            }
            refresh_clip_cache(conn, "delete_entry");
            Ok(())
        })
        .await?;

        emit_clipboard_event(ClipboardEvent {
            event_type: ClipboardEventType::Deleted as i32,
            entry: None,
            deleted_id: id,
            cleared_include_pinned: false,
        });
        self.notify_sync();
        Ok(Response::new(DeleteClipboardEntryResponse {
            deleted: true,
        }))
    }

    async fn clear_history(
        &self,
        request: Request<ClearClipboardHistoryRequest>,
    ) -> Result<Response<ClearClipboardHistoryResponse>, Status> {
        let include_pinned = request.into_inner().include_pinned;
        let deleted_count = run_db(move |conn| {
            let count = clear_clipboard_history(conn, include_pinned).map_err(map_db_err)?;
            if count > 0 {
                refresh_clip_cache(conn, "clear_history");
            }
            Ok(count as u64)
        })
        .await?;

        if deleted_count > 0 {
            emit_clipboard_event(ClipboardEvent {
                event_type: ClipboardEventType::Cleared as i32,
                entry: None,
                deleted_id: String::new(),
                cleared_include_pinned: include_pinned,
            });
            self.notify_sync();
        }
        Ok(Response::new(ClearClipboardHistoryResponse {
            deleted_count,
        }))
    }

    async fn copy_entry(
        &self,
        request: Request<CopyClipboardEntryRequest>,
    ) -> Result<Response<CopyClipboardEntryResponse>, Status> {
        let req = request.into_inner();
        let id = validate_entry_id(&req.id)?;
        let as_plain_text = req.as_plain_text;
        let promoted =
            run_db(move |conn| write_and_promote_entry(conn, &id, as_plain_text)).await?;

        let proto = summary_to_proto(&promoted);
        emit_clipboard_event(ClipboardEvent {
            event_type: ClipboardEventType::Updated as i32,
            entry: Some(proto.clone()),
            deleted_id: String::new(),
            cleared_include_pinned: false,
        });
        self.notify_sync();
        Ok(Response::new(CopyClipboardEntryResponse {
            success: true,
            entry: Some(proto),
        }))
    }

    async fn paste_entry(
        &self,
        request: Request<PasteClipboardEntryRequest>,
    ) -> Result<Response<PasteClipboardEntryResponse>, Status> {
        let req = request.into_inner();
        let id = validate_entry_id(&req.id)?;
        let as_plain_text = req.as_plain_text;
        let paste_delay_ms = req.paste_delay_ms.min(MAX_PASTE_DELAY_MS);

        let promoted =
            run_db(move |conn| write_and_promote_entry(conn, &id, as_plain_text)).await?;

        tokio::task::spawn_blocking(move || {
            let _inject_guard = match crate::injector::inject_mutex().lock() {
                Ok(guard) => guard,
                Err(poisoned) => {
                    tracing::warn!("inject mutex poisoned; recovering");
                    poisoned.into_inner()
                }
            };
            let _flag_guard = InjectionFlagGuard::begin();
            if paste_delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(u64::from(paste_delay_ms)));
            }
            let injector = get_injector();
            injector.pre_release_modifiers();
            injector.simulate_paste();
        })
        .await
        .map_err(|e| Status::internal(format!("Clipboard paste task failed: {e}")))?;

        let proto = summary_to_proto(&promoted);
        emit_clipboard_event(ClipboardEvent {
            event_type: ClipboardEventType::Updated as i32,
            entry: Some(proto.clone()),
            deleted_id: String::new(),
            cleared_include_pinned: false,
        });
        self.notify_sync();
        Ok(Response::new(PasteClipboardEntryResponse {
            success: true,
            entry: Some(proto),
        }))
    }

    async fn watch_clipboard(
        &self,
        _request: Request<WatchClipboardRequest>,
    ) -> Result<Response<Self::WatchClipboardStream>, Status> {
        let mut rx = clipboard_event_sender().subscribe();
        let (tx, stream_rx) = tokio::sync::mpsc::channel(WATCH_STREAM_BUFFER);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = tx.closed() => break,
                    recv = rx.recv() => match recv {
                        Ok(event) => {
                            if tx.send(Ok(event)).await.is_err() {
                                break;
                            }
                        }
                        Err(RecvError::Lagged(_)) => continue,
                        Err(RecvError::Closed) => break,
                    }
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(stream_rx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use nite_core::db::crud::clipboard::{NewClipboardEntry, record_clipboard_entry};
    use tonic::Code;

    use crate::platform::{FakeClipboard, test_injector};
    use crate::services::clipboard_history::is_clipboard_hash_suppressed;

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
            clip_manager().clear();
            FakeClipboard::clear_shared();
            test_injector().clear();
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
            clip_manager().clear();
            FakeClipboard::clear_shared();
            test_injector().clear();
            // SAFETY: Test holds TEST_LOCK while restoring NITE_DATA_DIR.
            unsafe {
                match &self.prev_data_dir {
                    Some(v) => std::env::set_var("NITE_DATA_DIR", v),
                    None => std::env::remove_var("NITE_DATA_DIR"),
                }
            }
        }
    }

    fn run_async<F: std::future::Future<Output = ()>>(fut: F) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime")
            .block_on(fut);
    }

    #[test]
    fn test_list_search_and_get_entry_rpc() {
        let _lock = crate::hook::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_env, conn) = TestEnvGuard::new();

        let text_rec = record_clipboard_entry(
            &conn,
            NewClipboardEntry::text(
                "alpha beta gamma".to_string(),
                Some("notepad.exe".to_string()),
                Some("notes.txt".to_string()),
                "dev-1".to_string(),
            ),
        )
        .unwrap();
        let html_rec = record_clipboard_entry(
            &conn,
            NewClipboardEntry::html(
                "<p>Hello <b>World</b></p>".to_string(),
                Some("Hello World".to_string()),
                Some("chrome.exe".to_string()),
                Some("Browser".to_string()),
                "dev-1".to_string(),
            ),
        )
        .unwrap();
        let png = crate::platform::encode_rgba_to_png(1, 1, &[1, 2, 3, 255]).unwrap();
        let img_rec = record_clipboard_entry(
            &conn,
            NewClipboardEntry::image(
                png.clone(),
                1,
                1,
                Some("mspaint.exe".to_string()),
                None,
                "dev-1".to_string(),
            ),
        )
        .unwrap();

        let service = ClipboardServiceImpl::new(None);
        run_async(async {
            let list_resp = service
                .list_entries(Request::new(ListClipboardEntriesRequest {
                    limit: 0,
                    offset: 0,
                    entry_type: ProtoEntryType::Unspecified as i32,
                    pinned_only: false,
                }))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(list_resp.total_count, 3);
            assert_eq!(list_resp.entries.len(), 3);
            assert!(!list_resp.has_more);

            let html_only = service
                .list_entries(Request::new(ListClipboardEntriesRequest {
                    limit: 10,
                    offset: 0,
                    entry_type: ProtoEntryType::Html as i32,
                    pinned_only: false,
                }))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(html_only.total_count, 1);
            assert_eq!(html_only.entries[0].id, html_rec.summary.id);

            let search_resp = service
                .search_entries(Request::new(SearchClipboardEntriesRequest {
                    query: "chrome".to_string(),
                    limit: 10,
                    offset: 0,
                    entry_type: ProtoEntryType::Unspecified as i32,
                    pinned_only: false,
                }))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(search_resp.total_count, 1);
            assert_eq!(search_resp.entries[0].id, html_rec.summary.id);

            let text_detail = service
                .get_entry(Request::new(GetClipboardEntryRequest {
                    id: text_rec.summary.id.clone(),
                }))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(text_detail.plain_text, "alpha beta gamma");

            let html_detail = service
                .get_entry(Request::new(GetClipboardEntryRequest {
                    id: html_rec.summary.id.clone(),
                }))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(html_detail.html_content, "<p>Hello <b>World</b></p>");
            assert_eq!(html_detail.plain_text, "Hello World");

            let img_detail = service
                .get_entry(Request::new(GetClipboardEntryRequest {
                    id: img_rec.summary.id.clone(),
                }))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(img_detail.image_png_bytes, png);

            let empty_err = service
                .get_entry(Request::new(GetClipboardEntryRequest { id: String::new() }))
                .await
                .unwrap_err();
            assert_eq!(empty_err.code(), Code::InvalidArgument);

            let missing_err = service
                .get_entry(Request::new(GetClipboardEntryRequest {
                    id: "nonexistent-id".to_string(),
                }))
                .await
                .unwrap_err();
            assert_eq!(missing_err.code(), Code::NotFound);

            let invalid_type_err = service
                .list_entries(Request::new(ListClipboardEntriesRequest {
                    limit: 10,
                    offset: 0,
                    entry_type: 99,
                    pinned_only: false,
                }))
                .await
                .unwrap_err();
            assert_eq!(invalid_type_err.code(), Code::InvalidArgument);
        });
    }

    #[test]
    fn test_pin_delete_clear_and_watch_stream_rpc() {
        let _lock = crate::hook::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_env, conn) = TestEnvGuard::new();

        let rec1 = record_clipboard_entry(
            &conn,
            NewClipboardEntry::text("first".to_string(), None, None, "dev-1".to_string()),
        )
        .unwrap();
        let rec2 = record_clipboard_entry(
            &conn,
            NewClipboardEntry::text("second".to_string(), None, None, "dev-1".to_string()),
        )
        .unwrap();
        let _rec3 = record_clipboard_entry(
            &conn,
            NewClipboardEntry::text("third".to_string(), None, None, "dev-1".to_string()),
        )
        .unwrap();

        let sync_notify = Arc::new(Notify::new());
        let service = ClipboardServiceImpl::new(Some(sync_notify.clone()));

        run_async(async {
            let mut stream = service
                .watch_clipboard(Request::new(WatchClipboardRequest {}))
                .await
                .unwrap()
                .into_inner();

            let notified = sync_notify.notified();
            let pinned = service
                .set_pinned(Request::new(SetClipboardPinnedRequest {
                    id: rec1.summary.id.clone(),
                    pinned: true,
                }))
                .await
                .unwrap()
                .into_inner();
            assert!(pinned.is_pinned);
            tokio::time::timeout(Duration::from_secs(1), notified)
                .await
                .expect("set_pinned should wake sync_notify");

            let ev_pin = tokio::time::timeout(Duration::from_secs(1), stream.next())
                .await
                .expect("pin event timeout")
                .expect("pin event")
                .unwrap();
            assert_eq!(ev_pin.event_type, ClipboardEventType::Updated as i32);
            assert_eq!(ev_pin.entry.as_ref().unwrap().id, rec1.summary.id);
            assert!(ev_pin.entry.as_ref().unwrap().is_pinned);

            let del_resp = service
                .delete_entry(Request::new(DeleteClipboardEntryRequest {
                    id: rec2.summary.id.clone(),
                }))
                .await
                .unwrap()
                .into_inner();
            assert!(del_resp.deleted);

            let ev_del = tokio::time::timeout(Duration::from_secs(1), stream.next())
                .await
                .expect("delete event timeout")
                .expect("delete event")
                .unwrap();
            assert_eq!(ev_del.event_type, ClipboardEventType::Deleted as i32);
            assert_eq!(ev_del.deleted_id, rec2.summary.id);

            let del_missing = service
                .delete_entry(Request::new(DeleteClipboardEntryRequest {
                    id: rec2.summary.id.clone(),
                }))
                .await
                .unwrap_err();
            assert_eq!(del_missing.code(), Code::NotFound);

            let cleared = service
                .clear_history(Request::new(ClearClipboardHistoryRequest {
                    include_pinned: false,
                }))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(cleared.deleted_count, 1);
            assert_eq!(clip_manager().get(0), Some("first".to_string()));
            assert_eq!(clip_manager().get(1), None);

            let ev_clr = tokio::time::timeout(Duration::from_secs(1), stream.next())
                .await
                .expect("clear event timeout")
                .expect("clear event")
                .unwrap();
            assert_eq!(ev_clr.event_type, ClipboardEventType::Cleared as i32);
            assert!(!ev_clr.cleared_include_pinned);

            let cleared_all = service
                .clear_history(Request::new(ClearClipboardHistoryRequest {
                    include_pinned: true,
                }))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(cleared_all.deleted_count, 1);
            assert_eq!(clip_manager().get(0), None);
        });
    }

    #[test]
    fn test_copy_entry_rpc_plain_and_rich_html() {
        let _lock = crate::hook::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_env, conn) = TestEnvGuard::new();

        let html = "<b>Rich Text</b>".to_string();
        let plain = "Rich Text".to_string();
        let rec = record_clipboard_entry(
            &conn,
            NewClipboardEntry::html(html, Some(plain.clone()), None, None, "dev-1".to_string()),
        )
        .unwrap();
        let html_hash = rec.summary.content_hash.clone();
        let plain_hash = canonical_content_hash(CoreEntryType::Text, plain.as_bytes());

        let png = crate::platform::encode_rgba_to_png(1, 1, &[10, 20, 30, 255]).unwrap();
        let img_rec = record_clipboard_entry(
            &conn,
            NewClipboardEntry::image(png, 1, 1, None, None, "dev-1".to_string()),
        )
        .unwrap();

        let service = ClipboardServiceImpl::new(None);
        run_async(async {
            let mut stream = service
                .watch_clipboard(Request::new(WatchClipboardRequest {}))
                .await
                .unwrap()
                .into_inner();

            let copy_rich = service
                .copy_entry(Request::new(CopyClipboardEntryRequest {
                    id: rec.summary.id.clone(),
                    as_plain_text: false,
                }))
                .await
                .unwrap()
                .into_inner();
            assert!(copy_rich.success);
            assert_eq!(copy_rich.entry.as_ref().unwrap().copy_count, 2);
            assert_eq!(get_clipboard_manager().unwrap().get_text().unwrap(), plain);
            assert!(is_clipboard_hash_suppressed(&html_hash));
            assert!(!is_clipboard_hash_suppressed(&plain_hash));

            let ev1 = tokio::time::timeout(Duration::from_secs(1), stream.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(ev1.event_type, ClipboardEventType::Updated as i32);

            FakeClipboard::clear_shared();
            let copy_plain = service
                .copy_entry(Request::new(CopyClipboardEntryRequest {
                    id: rec.summary.id.clone(),
                    as_plain_text: true,
                }))
                .await
                .unwrap()
                .into_inner();
            assert!(copy_plain.success);
            assert_eq!(copy_plain.entry.as_ref().unwrap().copy_count, 3);
            assert_eq!(get_clipboard_manager().unwrap().get_text().unwrap(), plain);
            assert!(is_clipboard_hash_suppressed(&html_hash));
            assert!(is_clipboard_hash_suppressed(&plain_hash));

            let copy_img = service
                .copy_entry(Request::new(CopyClipboardEntryRequest {
                    id: img_rec.summary.id.clone(),
                    as_plain_text: false,
                }))
                .await
                .unwrap()
                .into_inner();
            assert!(copy_img.success);
            assert_eq!(copy_img.entry.as_ref().unwrap().copy_count, 2);
            assert!(is_clipboard_hash_suppressed(&img_rec.summary.content_hash));
        });
    }

    #[test]
    fn test_paste_entry_rpc_simulates_paste_and_promotes() {
        let _lock = crate::hook::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_env, conn) = TestEnvGuard::new();

        let first = record_clipboard_entry(
            &conn,
            NewClipboardEntry::text("older clip".to_string(), None, None, "dev-1".to_string()),
        )
        .unwrap();
        let _second = record_clipboard_entry(
            &conn,
            NewClipboardEntry::text("newer clip".to_string(), None, None, "dev-1".to_string()),
        )
        .unwrap();

        let service = ClipboardServiceImpl::new(None);
        run_async(async {
            let resp = service
                .paste_entry(Request::new(PasteClipboardEntryRequest {
                    id: first.summary.id.clone(),
                    as_plain_text: false,
                    paste_delay_ms: 5,
                }))
                .await
                .unwrap()
                .into_inner();
            assert!(resp.success);
            let entry = resp.entry.expect("promoted entry");
            assert_eq!(entry.id, first.summary.id);
            assert_eq!(entry.copy_count, 2);

            assert_eq!(
                get_clipboard_manager().unwrap().get_text().unwrap(),
                "older clip"
            );
            assert_eq!(clip_manager().get(0), Some("older clip".to_string()));
            assert_eq!(
                test_injector().recorded(),
                vec!["pre_release_modifiers".to_string(), "paste".to_string()]
            );
            assert!(!crate::injector::IS_INJECTING.load(std::sync::atomic::Ordering::SeqCst));
        });
    }

    #[test]
    fn test_get_entry_tonic_transfers_over_5mib_payload() {
        let _lock = crate::hook::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_env, conn) = TestEnvGuard::new();

        let large_text = "x".repeat(5 * 1024 * 1024 + 4096);
        let rec = record_clipboard_entry(
            &conn,
            NewClipboardEntry::text(large_text.clone(), None, None, "dev-1".to_string()),
        )
        .unwrap();

        run_async(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind loopback");
            let addr = listener.local_addr().expect("local addr");
            let incoming = tokio_stream::wrappers::TcpListenerStream::new(listener);
            let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

            let server_task = tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(crate::build_clipboard_rpc_service(
                        ClipboardServiceImpl::new(None),
                    ))
                    .serve_with_incoming_shutdown(incoming, async move {
                        let _ = shutdown_rx.await;
                    })
                    .await
                    .expect("tonic test server");
            });

            let channel = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))
                .expect("endpoint")
                .timeout(nite_core::rpc::CLIPBOARD_RPC_TIMEOUT)
                .connect()
                .await
                .expect("connect");
            let mut client =
                nite_core::rpc::clipboard_service_client::ClipboardServiceClient::new(channel)
                    .max_decoding_message_size(nite_core::rpc::MAX_CLIPBOARD_RPC_MESSAGE_BYTES)
                    .max_encoding_message_size(nite_core::rpc::MAX_CLIPBOARD_RPC_MESSAGE_BYTES);

            let resp = client
                .get_entry(Request::new(GetClipboardEntryRequest {
                    id: rec.summary.id.clone(),
                }))
                .await
                .expect("GetEntry >5 MiB must not fail with OutOfRange")
                .into_inner();
            assert_eq!(resp.plain_text.len(), large_text.len());
            assert_eq!(resp.plain_text, large_text);

            let _ = shutdown_tx.send(());
            let _ = server_task.await;
        });
    }

    #[test]
    fn test_clear_empty_history_does_not_emit_event_or_wake_sync() {
        let _lock = crate::hook::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_env, conn) = TestEnvGuard::new();

        let pinned = record_clipboard_entry(
            &conn,
            NewClipboardEntry::text("keep me".to_string(), None, None, "dev-1".to_string()),
        )
        .unwrap();
        set_clipboard_entry_pinned(&conn, &pinned.summary.id, true).unwrap();

        let sync_notify = Arc::new(Notify::new());
        let service = ClipboardServiceImpl::new(Some(sync_notify.clone()));

        run_async(async {
            let mut stream = service
                .watch_clipboard(Request::new(WatchClipboardRequest {}))
                .await
                .unwrap()
                .into_inner();

            let resp = service
                .clear_history(Request::new(ClearClipboardHistoryRequest {
                    include_pinned: false,
                }))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(resp.deleted_count, 0);

            assert!(
                tokio::time::timeout(Duration::from_millis(50), stream.next())
                    .await
                    .is_err(),
                "clear_history with deleted_count == 0 must not emit Cleared event"
            );
            assert!(
                tokio::time::timeout(Duration::from_millis(50), sync_notify.notified())
                    .await
                    .is_err(),
                "clear_history with deleted_count == 0 must not wake sync"
            );

            // Clear the pinned entry, then verify clearing a completely empty table also does nothing.
            let cleared_pinned = service
                .clear_history(Request::new(ClearClipboardHistoryRequest {
                    include_pinned: true,
                }))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(cleared_pinned.deleted_count, 1);
            let _ = tokio::time::timeout(Duration::from_millis(200), stream.next())
                .await
                .expect("expected Cleared event")
                .expect("stream item")
                .unwrap();
            tokio::time::timeout(Duration::from_millis(200), sync_notify.notified())
                .await
                .expect("expected sync wake when entry was deleted");

            let resp_empty = service
                .clear_history(Request::new(ClearClipboardHistoryRequest {
                    include_pinned: true,
                }))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(resp_empty.deleted_count, 0);
            assert!(
                tokio::time::timeout(Duration::from_millis(50), stream.next())
                    .await
                    .is_err(),
                "clear_history on empty history must not emit Cleared event"
            );
            assert!(
                tokio::time::timeout(Duration::from_millis(50), sync_notify.notified())
                    .await
                    .is_err(),
                "clear_history on empty history must not wake sync"
            );
        });
    }

    #[test]
    fn test_watch_clipboard_drops_receiver_promptly_on_stream_close() {
        let _lock = crate::hook::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_env, _conn) = TestEnvGuard::new();
        let service = ClipboardServiceImpl::new(None);

        run_async(async {
            let baseline = clipboard_event_sender().receiver_count();
            let stream = service
                .watch_clipboard(Request::new(WatchClipboardRequest {}))
                .await
                .unwrap()
                .into_inner();
            assert_eq!(clipboard_event_sender().receiver_count(), baseline + 1);

            drop(stream);
            let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
            while clipboard_event_sender().receiver_count() > baseline
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                clipboard_event_sender().receiver_count(),
                baseline,
                "watch_clipboard forwarder must exit immediately when client stream closes"
            );
        });
    }

    #[test]
    fn test_paste_entry_serializes_with_inject_mutex() {
        let _lock = crate::hook::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_env, conn) = TestEnvGuard::new();

        let rec = record_clipboard_entry(
            &conn,
            NewClipboardEntry::text("paste target".to_string(), None, None, "dev-1".to_string()),
        )
        .unwrap();
        let entry_id = rec.summary.id.clone();

        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let lock_holder = std::thread::spawn(move || {
            let _guard = crate::injector::inject_mutex()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let _ = locked_tx.send(());
            let _ = release_rx.recv();
        });
        locked_rx.recv().expect("inject mutex acquired");

        run_async(async move {
            let service = ClipboardServiceImpl::new(None);
            let paste_handle = tokio::spawn(async move {
                service
                    .paste_entry(Request::new(PasteClipboardEntryRequest {
                        id: entry_id,
                        as_plain_text: false,
                        paste_delay_ms: 5,
                    }))
                    .await
            });

            // Clipboard write + DB promotion must complete before acquiring inject_mutex.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if get_clipboard_manager()
                    .ok()
                    .and_then(|mut c| c.get_text().ok())
                    .as_deref()
                    == Some("paste target")
                {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "write_and_promote_entry should complete while inject_mutex is held"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }

            // Paste simulation must still be blocked on inject_mutex.
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(
                test_injector().recorded().is_empty(),
                "simulate_paste must wait for inject_mutex"
            );
            assert!(!crate::injector::IS_INJECTING.load(std::sync::atomic::Ordering::SeqCst));

            let _ = release_tx.send(());
            let resp = paste_handle
                .await
                .expect("paste task join")
                .expect("paste rpc")
                .into_inner();
            assert!(resp.success);
            assert_eq!(
                test_injector().recorded(),
                vec!["pre_release_modifiers".to_string(), "paste".to_string()]
            );
            assert!(!crate::injector::IS_INJECTING.load(std::sync::atomic::Ordering::SeqCst));
        });

        lock_holder.join().expect("lock holder thread");
    }
}
