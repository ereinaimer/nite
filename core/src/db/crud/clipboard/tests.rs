use super::*;
use crate::testing::open_test_db;

fn sample_text(text: &str) -> NewClipboardEntry {
    NewClipboardEntry::text(
        text.to_string(),
        Some("code.exe".to_string()),
        Some("main.rs".to_string()),
        "dev-1".to_string(),
    )
}

#[test]
fn test_record_deduplicates_and_promotes() {
    let (_dir, conn) = open_test_db();
    let r1 = record_clipboard_entry(&conn, sample_text("alpha")).unwrap();
    assert!(!r1.deduplicated);
    assert_eq!(r1.summary.copy_count, 1);

    let beta = record_clipboard_entry(&conn, sample_text("beta")).unwrap();
    let r2 = record_clipboard_entry(&conn, sample_text("alpha")).unwrap();
    assert!(r2.deduplicated);
    assert_eq!(r2.summary.id, r1.summary.id);
    assert_eq!(r2.summary.copy_count, 2);
    assert_eq!(r2.summary.version, 2);
    assert!(r2.summary.last_copied_at > beta.summary.last_copied_at);

    let page = list_clipboard_entries(&conn, &ClipboardListQuery::default()).unwrap();
    assert_eq!(page.entries.len(), 2);
    assert_eq!(page.entries[0].id, r1.summary.id);
}

#[test]
fn test_record_html_and_image_blobs_and_get_detail() {
    let (_dir, conn) = open_test_db();
    let html_res = record_clipboard_entry(
        &conn,
        NewClipboardEntry::html(
            "<b>Hello</b>".to_string(),
            Some("Hello".to_string()),
            Some("chrome.exe".to_string()),
            None,
            "dev-1".to_string(),
        ),
    )
    .unwrap();
    let detail = get_clipboard_entry(&conn, &html_res.summary.id)
        .unwrap()
        .unwrap();
    assert_eq!(detail.summary.entry_type, ClipboardEntryType::Html);
    assert_eq!(detail.plain_text, "Hello");
    assert_eq!(detail.html_content.as_deref(), Some("<b>Hello</b>"));

    let png = vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4];
    let img_res = record_clipboard_entry(
        &conn,
        NewClipboardEntry::image(png.clone(), 120, 80, None, None, "dev-1".to_string()),
    )
    .unwrap();
    let img_detail = get_clipboard_entry(&conn, &img_res.summary.id)
        .unwrap()
        .unwrap();
    assert_eq!(img_detail.summary.entry_type, ClipboardEntryType::Image);
    assert_eq!(img_detail.summary.image_width, Some(120));
    assert_eq!(img_detail.summary.image_height, Some(80));
    assert_eq!(img_detail.image_png_bytes.as_deref(), Some(png.as_slice()));
}

#[test]
fn test_search_pin_delete_clear_and_blob_gc() {
    let (_dir, conn) = open_test_db();
    let e1 = record_clipboard_entry(&conn, sample_text("rust async runtime")).unwrap();
    let e2 = record_clipboard_entry(&conn, sample_text("flutter desktop launcher")).unwrap();
    let png = vec![0x89, b'P', b'N', b'G', 9, 8, 7, 6];
    let e3 = record_clipboard_entry(
        &conn,
        NewClipboardEntry::image(png, 10, 10, Some("snip.exe".into()), None, "dev-1".into()),
    )
    .unwrap();

    set_clipboard_entry_pinned(&conn, &e1.summary.id, true).unwrap();
    let page = list_clipboard_entries(&conn, &ClipboardListQuery::default()).unwrap();
    assert_eq!(page.entries[0].id, e1.summary.id);
    assert!(page.entries[0].is_pinned);

    let search =
        search_clipboard_entries(&conn, "flutter", &ClipboardListQuery::default()).unwrap();
    assert_eq!(search.entries.len(), 1);
    assert_eq!(search.entries[0].id, e2.summary.id);

    let cleared = clear_clipboard_history(&conn, false).unwrap();
    assert_eq!(cleared, 2);
    let remaining = list_clipboard_entries(&conn, &ClipboardListQuery::default()).unwrap();
    assert_eq!(remaining.entries.len(), 1);
    assert_eq!(remaining.entries[0].id, e1.summary.id);

    // Force tombstone expiration and verify unreferenced blob GC removes image blob.
    conn.execute(
        "UPDATE clipboard_entries SET updated_at = 1 WHERE id = ?1",
        [&e3.summary.id],
    )
    .unwrap();
    let purged = purge_deleted_clipboard_tombstones(&conn, 30 * 86400).unwrap();
    assert!(purged >= 1);
    let blob_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM clipboard_blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(blob_count, 0);
}

#[test]
fn test_rejects_oversized_payloads() {
    let (_dir, conn) = open_test_db();
    let big_text = "x".repeat(MAX_TEXT_PAYLOAD_BYTES + 1);
    assert!(record_clipboard_entry(&conn, sample_text(&big_text)).is_err());

    let big_img = vec![0u8; MAX_IMAGE_PAYLOAD_BYTES + 1];
    assert!(
        record_clipboard_entry(
            &conn,
            NewClipboardEntry::image(big_img, 1, 1, None, None, "dev-1".into()),
        )
        .is_err()
    );
}

#[test]
fn test_promote_delete_and_recent_clip_texts() {
    let (_dir, conn) = open_test_db();
    let e1 = record_clipboard_entry(&conn, sample_text("first")).unwrap();
    let _e2 = record_clipboard_entry(&conn, sample_text("second")).unwrap();
    let _img = record_clipboard_entry(
        &conn,
        NewClipboardEntry::image(vec![1, 2, 3], 1, 1, None, None, "dev-1".into()),
    )
    .unwrap();

    let promoted = promote_clipboard_entry(&conn, &e1.summary.id)
        .unwrap()
        .unwrap();
    assert_eq!(promoted.copy_count, 2);
    assert_eq!(promoted.version, 2);

    let recent = list_recent_clip_texts(&conn, 10).unwrap();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].0, e1.summary.id);
    assert_eq!(recent[0].1, "first");
    assert_eq!(recent[1].1, "second");

    assert!(delete_clipboard_entry(&conn, &e1.summary.id).unwrap());
    assert!(!delete_clipboard_entry(&conn, &e1.summary.id).unwrap());
    assert!(
        get_clipboard_entry(&conn, &e1.summary.id)
            .unwrap()
            .is_none()
    );

    let recent_after = list_recent_clip_texts(&conn, 10).unwrap();
    assert_eq!(recent_after.len(), 1);
    assert_eq!(recent_after[0].1, "second");
}

#[test]
fn test_preview_truncation_and_entry_type_parse() {
    assert_eq!(
        ClipboardEntryType::parse("TEXT"),
        Some(ClipboardEntryType::Text)
    );
    assert_eq!(
        ClipboardEntryType::parse(" html "),
        Some(ClipboardEntryType::Html)
    );
    assert_eq!(
        ClipboardEntryType::parse("Image"),
        Some(ClipboardEntryType::Image)
    );
    assert_eq!(ClipboardEntryType::parse("files"), None);

    assert_eq!(build_preview_text("  hello\n\t world  "), "hello world");
    let long = "a".repeat(PREVIEW_MAX_CHARS + 10);
    let preview = build_preview_text(&long);
    assert_eq!(preview.chars().count(), PREVIEW_MAX_CHARS + 1);
    assert!(preview.ends_with('…'));
}

#[test]
fn test_sub_ms_monotonic_ordering_and_promote() {
    let mut prev_raw = 0i64;
    for _ in 0..32 {
        let ts = now_unix_ms();
        assert!(
            ts > prev_raw,
            "expected now_unix_ms() to be strictly monotonic within the same ms: {ts} <= {prev_raw}"
        );
        prev_raw = ts;
    }

    let (_dir, conn) = open_test_db();
    let mut ids = Vec::new();
    let mut prev_ts = 0i64;
    for i in 0..8 {
        let res = record_clipboard_entry(&conn, sample_text(&format!("item-{i}"))).unwrap();
        assert!(
            res.summary.last_copied_at > prev_ts,
            "expected strictly increasing last_copied_at for item-{i}: {} <= {prev_ts}",
            res.summary.last_copied_at
        );
        prev_ts = res.summary.last_copied_at;
        ids.push(res.summary.id);
    }

    // Re-recording the oldest item must strictly beat the newest item's timestamp.
    let repromoted = record_clipboard_entry(&conn, sample_text("item-0")).unwrap();
    assert!(repromoted.deduplicated);
    assert!(repromoted.summary.last_copied_at > prev_ts);

    let page = list_clipboard_entries(&conn, &ClipboardListQuery::default()).unwrap();
    assert_eq!(page.entries[0].id, ids[0]);
    assert_eq!(page.entries[1].id, ids[7]);

    let recent = list_recent_clip_texts(&conn, 8).unwrap();
    assert_eq!(recent[0].0, ids[0]);
    assert_eq!(recent[1].0, ids[7]);

    // Explicitly promoting item-1 must place it ahead of item-0.
    let promoted = promote_clipboard_entry(&conn, &ids[1]).unwrap().unwrap();
    assert!(promoted.last_copied_at > repromoted.summary.last_copied_at);
    let recent_after = list_recent_clip_texts(&conn, 2).unwrap();
    assert_eq!(recent_after[0].0, ids[1]);
    assert_eq!(recent_after[1].0, ids[0]);
}

#[test]
fn test_search_like_wildcard_escaping() {
    let (_dir, conn) = open_test_db();
    let pct = record_clipboard_entry(&conn, sample_text("100% done")).unwrap();
    let _no_pct = record_clipboard_entry(&conn, sample_text("1000 done")).unwrap();
    let under = record_clipboard_entry(&conn, sample_text("foo_bar")).unwrap();
    let _no_under = record_clipboard_entry(&conn, sample_text("fooxbar")).unwrap();
    let slash = record_clipboard_entry(&conn, sample_text("path\\leaf")).unwrap();
    let _no_slash = record_clipboard_entry(&conn, sample_text("pathxleaf")).unwrap();

    let r_pct = search_clipboard_entries(&conn, "100%", &ClipboardListQuery::default()).unwrap();
    assert_eq!(r_pct.entries.len(), 1);
    assert_eq!(r_pct.entries[0].id, pct.summary.id);

    let r_under =
        search_clipboard_entries(&conn, "foo_bar", &ClipboardListQuery::default()).unwrap();
    assert_eq!(r_under.entries.len(), 1);
    assert_eq!(r_under.entries[0].id, under.summary.id);

    let r_slash =
        search_clipboard_entries(&conn, "path\\leaf", &ClipboardListQuery::default()).unwrap();
    assert_eq!(r_slash.entries.len(), 1);
    assert_eq!(r_slash.entries[0].id, slash.summary.id);
}

#[test]
fn test_clear_history_include_pinned_and_query_filters_pagination() {
    let (_dir, conn) = open_test_db();
    let t1 = record_clipboard_entry(&conn, sample_text("text-1")).unwrap();
    let t2 = record_clipboard_entry(&conn, sample_text("text-2")).unwrap();
    let h1 = record_clipboard_entry(
        &conn,
        NewClipboardEntry::html(
            "<p>html-1</p>".into(),
            Some("html-1".into()),
            None,
            None,
            "dev-1".into(),
        ),
    )
    .unwrap();
    let i1 = record_clipboard_entry(
        &conn,
        NewClipboardEntry::image(vec![1, 2, 3, 4], 4, 4, None, None, "dev-1".into()),
    )
    .unwrap();

    set_clipboard_entry_pinned(&conn, &t1.summary.id, true).unwrap();

    // Filter by entry_type
    let html_only = list_clipboard_entries(
        &conn,
        &ClipboardListQuery {
            entry_type: Some(ClipboardEntryType::Html),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(html_only.total_count, 1);
    assert_eq!(html_only.entries[0].id, h1.summary.id);

    // Filter by pinned_only
    let pinned_only = list_clipboard_entries(
        &conn,
        &ClipboardListQuery {
            pinned_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pinned_only.total_count, 1);
    assert_eq!(pinned_only.entries[0].id, t1.summary.id);

    // Pagination: 4 total, page size 2
    let page1 = list_clipboard_entries(
        &conn,
        &ClipboardListQuery {
            limit: 2,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page1.total_count, 4);
    assert_eq!(page1.entries.len(), 2);
    assert!(page1.has_more);
    assert_eq!(page1.entries[0].id, t1.summary.id);
    assert_eq!(page1.entries[1].id, i1.summary.id);

    let page2 = list_clipboard_entries(
        &conn,
        &ClipboardListQuery {
            limit: 2,
            offset: 2,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page2.total_count, 4);
    assert_eq!(page2.entries.len(), 2);
    assert!(!page2.has_more);
    assert_eq!(page2.entries[0].id, h1.summary.id);
    assert_eq!(page2.entries[1].id, t2.summary.id);

    // Extreme limit/offset values clamp safely without overflow or SQL error.
    let extreme = list_clipboard_entries(
        &conn,
        &ClipboardListQuery {
            limit: usize::MAX,
            offset: usize::MAX,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(extreme.entries.is_empty());
    assert!(!extreme.has_more);
    assert!(list_recent_clip_texts(&conn, usize::MAX).is_ok());

    // Clear including pinned removes all 4 entries.
    let cleared = clear_clipboard_history(&conn, true).unwrap();
    assert_eq!(cleared, 4);
    let after = list_clipboard_entries(&conn, &ClipboardListQuery::default()).unwrap();
    assert_eq!(after.total_count, 0);
    assert!(after.entries.is_empty());
}

#[test]
fn test_shared_blob_retained_when_one_of_two_entries_purged() {
    let (_dir, conn) = open_test_db();
    let shared_payload = b"<b>shared-bytes</b>".to_vec();
    let html_entry = record_clipboard_entry(
        &conn,
        NewClipboardEntry::html(
            String::from_utf8(shared_payload.clone()).unwrap(),
            Some("shared-bytes".into()),
            None,
            None,
            "dev-1".into(),
        ),
    )
    .unwrap();
    let img_entry = record_clipboard_entry(
        &conn,
        NewClipboardEntry::image(shared_payload, 8, 8, None, None, "dev-1".into()),
    )
    .unwrap();

    assert_eq!(html_entry.summary.blob_hash, img_entry.summary.blob_hash);
    assert_ne!(
        html_entry.summary.content_hash,
        img_entry.summary.content_hash
    );

    // Tombstone and purge only the HTML entry; the image entry still references the blob.
    assert!(delete_clipboard_entry(&conn, &html_entry.summary.id).unwrap());
    conn.execute(
        "UPDATE clipboard_entries SET updated_at = 1 WHERE id = ?1",
        [&html_entry.summary.id],
    )
    .unwrap();
    let purged = purge_deleted_clipboard_tombstones(&conn, 30 * 86400).unwrap();
    assert_eq!(purged, 1);

    let blob_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM clipboard_blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(blob_count, 1);

    let surviving = get_clipboard_entry(&conn, &img_entry.summary.id)
        .unwrap()
        .unwrap();
    assert_eq!(
        surviving.image_png_bytes.as_deref(),
        Some(b"<b>shared-bytes</b>".as_slice())
    );

    // Purging the second entry drops the last reference, so blob GC removes it.
    assert!(delete_clipboard_entry(&conn, &img_entry.summary.id).unwrap());
    conn.execute(
        "UPDATE clipboard_entries SET updated_at = 1 WHERE id = ?1",
        [&img_entry.summary.id],
    )
    .unwrap();
    let purged2 = purge_deleted_clipboard_tombstones(&conn, 30 * 86400).unwrap();
    assert_eq!(purged2, 1);
    let blob_count_after: i64 = conn
        .query_row("SELECT COUNT(*) FROM clipboard_blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(blob_count_after, 0);
}

#[test]
fn test_serialize_and_reconcile_text_and_html_roundtrip() {
    let (_d1, conn1) = open_test_db();
    let (_d2, conn2) = open_test_db();

    let text = record_clipboard_entry(
        &conn1,
        NewClipboardEntry::text(
            "plain hello".into(),
            Some("notepad.exe".into()),
            Some("notes.txt".into()),
            "dev-a".into(),
        ),
    )
    .unwrap();
    let text_payload = serialize_clipboard_entry_to_cloud(&conn1, &text.summary.id)
        .unwrap()
        .unwrap();
    assert!(text_payload.html_compressed_b64.is_none());
    assert!(text_payload.blob_hash.is_none());

    // Verify RFC3339 updated_at serialization roundtrips cleanly through JSON.
    let json_val = serde_json::to_value(&text_payload).unwrap();
    assert!(json_val["updated_at"].is_string());
    let decoded_text_payload: CloudClipboardEntryPayload =
        serde_json::from_value(json_val).unwrap();
    assert_eq!(decoded_text_payload.updated_at, text_payload.updated_at);

    assert_eq!(
        reconcile_cloud_clipboard_entry(&conn2, &decoded_text_payload, None).unwrap(),
        ClipboardReconcileOutcome::InsertedRemote
    );
    let pulled_text = get_clipboard_entry(&conn2, &text.summary.id)
        .unwrap()
        .unwrap();
    assert_eq!(pulled_text.plain_text, "plain hello");

    let html = record_clipboard_entry(
        &conn1,
        NewClipboardEntry::html(
            "<b>hi</b>".into(),
            Some("hi".into()),
            Some("edge.exe".into()),
            Some("tab".into()),
            "dev-a".into(),
        ),
    )
    .unwrap();

    let payload = serialize_clipboard_entry_to_cloud(&conn1, &html.summary.id)
        .unwrap()
        .unwrap();
    assert!(payload.html_compressed_b64.is_some());

    let outcome = reconcile_cloud_clipboard_entry(&conn2, &payload, None).unwrap();
    assert_eq!(outcome, ClipboardReconcileOutcome::InsertedRemote);

    let pulled = get_clipboard_entry(&conn2, &html.summary.id)
        .unwrap()
        .unwrap();
    assert_eq!(pulled.html_content.as_deref(), Some("<b>hi</b>"));
    assert_eq!(pulled.plain_text, "hi");
}

#[test]
fn test_reconcile_lww_and_cross_device_content_hash_merge() {
    let (_d, conn) = open_test_db();
    let local = record_clipboard_entry(
        &conn,
        NewClipboardEntry::text("shared copy".into(), None, None, "dev-a".into()),
    )
    .unwrap();

    let remote_dup = CloudClipboardEntryPayload {
        user_id: None,
        id: uuid::Uuid::new_v4().to_string(),
        device_id: "dev-b".into(),
        content_hash: local.summary.content_hash.clone(),
        entry_type: "text".into(),
        plain_text: "shared copy".into(),
        preview_text: "shared copy".into(),
        blob_hash: None,
        html_compressed_b64: None,
        image_width: None,
        image_height: None,
        byte_size: 11,
        source_app: Some("notes".into()),
        source_window_title: None,
        is_pinned: true,
        copy_count: 3,
        last_copied_at: local.summary.last_copied_at + 5000,
        created_at: local.summary.created_at,
        version: 2,
        is_deleted: false,
        updated_at: local.summary.updated_at + 5,
    };

    let outcome = reconcile_cloud_clipboard_entry(&conn, &remote_dup, None).unwrap();
    assert_eq!(outcome, ClipboardReconcileOutcome::MergedDuplicate);

    let page = list_clipboard_entries(&conn, &ClipboardListQuery::default()).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert!(page.entries[0].is_pinned);
    assert_eq!(page.entries[0].copy_count, 3);
    assert_eq!(page.entries[0].source_app.as_deref(), Some("notes"));

    // Replaying the same duplicate payload must not create duplicates or re-increment version/count.
    let replay = reconcile_cloud_clipboard_entry(&conn, &remote_dup, None).unwrap();
    assert_eq!(replay, ClipboardReconcileOutcome::LocalNewer);
    let page_after = list_clipboard_entries(&conn, &ClipboardListQuery::default()).unwrap();
    assert_eq!(page_after.entries.len(), 1);
    assert_eq!(page_after.entries[0].copy_count, 3);
}

#[test]
fn test_reconcile_image_verifies_blob_hash_and_stores_zstd() {
    let (_d, conn) = open_test_db();
    let png = vec![0x89, b'P', b'N', b'G', 7, 7, 7, 7];
    let blob_hash = blob_sha256_hex(&png);
    let content_hash = canonical_content_hash(ClipboardEntryType::Image, &png);
    let zstd_bytes = zstd::bulk::compress(&png, 3).unwrap();

    let bad_zstd = zstd::bulk::compress(b"wrong", 3).unwrap();
    let remote = CloudClipboardEntryPayload {
        user_id: None,
        id: uuid::Uuid::new_v4().to_string(),
        device_id: "dev-b".into(),
        content_hash,
        entry_type: "image".into(),
        plain_text: String::new(),
        preview_text: String::new(),
        blob_hash: Some(blob_hash.clone()),
        html_compressed_b64: None,
        image_width: Some(4),
        image_height: Some(4),
        byte_size: png.len() as i64,
        source_app: None,
        source_window_title: None,
        is_pinned: false,
        copy_count: 1,
        last_copied_at: 2_000_000,
        created_at: 2_000_000,
        version: 1,
        is_deleted: false,
        updated_at: 2_000,
    };

    let mismatch_err =
        reconcile_cloud_clipboard_entry(&conn, &remote, Some(&bad_zstd)).unwrap_err();
    assert!(matches!(mismatch_err, crate::Error::Service(_)));
    assert!(reconcile_cloud_clipboard_entry(&conn, &remote, None).is_err());

    let ok = reconcile_cloud_clipboard_entry(&conn, &remote, Some(&zstd_bytes)).unwrap();
    assert_eq!(ok, ClipboardReconcileOutcome::InsertedRemote);
    let detail = get_clipboard_entry(&conn, &remote.id).unwrap().unwrap();
    assert_eq!(detail.image_png_bytes.as_deref(), Some(png.as_slice()));

    let serialized = serialize_clipboard_entry_to_cloud(&conn, &remote.id)
        .unwrap()
        .unwrap();
    assert!(serialized.html_compressed_b64.is_none());
    assert_eq!(serialized.blob_hash.as_deref(), Some(blob_hash.as_str()));

    let (mime, raw_len, zstd_loaded) = load_clipboard_blob_zstd(&conn, &blob_hash)
        .unwrap()
        .unwrap();
    assert_eq!(mime, "image/png");
    assert_eq!(raw_len, png.len());
    assert_eq!(zstd::bulk::decompress(&zstd_loaded, 64).unwrap(), png);
}

#[test]
fn test_reconcile_lww_updates_local_newer_in_sync_and_remote_tombstones() {
    let (_d, conn) = open_test_db();
    let local = record_clipboard_entry(
        &conn,
        NewClipboardEntry::text("hello world".into(), None, None, "dev-a".into()),
    )
    .unwrap();
    let promoted = promote_clipboard_entry(&conn, &local.summary.id)
        .unwrap()
        .unwrap();
    assert_eq!(promoted.version, 2);

    // Older remote version -> LocalNewer
    let mut remote = serialize_clipboard_entry_to_cloud(&conn, &local.summary.id)
        .unwrap()
        .unwrap();
    let current_snapshot = remote.clone();
    remote.version = 1;
    assert_eq!(
        reconcile_cloud_clipboard_entry(&conn, &remote, None).unwrap(),
        ClipboardReconcileOutcome::LocalNewer
    );

    // Equal (version, updated_at) -> InSync and clears outbox
    assert_eq!(
        reconcile_cloud_clipboard_entry(&conn, &current_snapshot, None).unwrap(),
        ClipboardReconcileOutcome::InSync
    );
    let outbox_after_sync = crate::db::crud::fetch_outbox_batch(&conn, 10).unwrap();
    assert!(outbox_after_sync.is_empty());

    // Tombstone from another device with different id & same content_hash must NOT delete local active entry
    let other_deleted = CloudClipboardEntryPayload {
        id: uuid::Uuid::new_v4().to_string(),
        is_deleted: true,
        version: 5,
        ..current_snapshot.clone()
    };
    assert_eq!(
        reconcile_cloud_clipboard_entry(&conn, &other_deleted, None).unwrap(),
        ClipboardReconcileOutcome::InsertedRemote
    );
    assert!(
        get_clipboard_entry(&conn, &local.summary.id)
            .unwrap()
            .is_some()
    );

    // Newer remote tombstone with matching id deletes local entry -> UpdatedFromRemote
    let mut remote_delete = current_snapshot;
    remote_delete.version = 3;
    remote_delete.updated_at += 10;
    remote_delete.is_deleted = true;
    assert_eq!(
        reconcile_cloud_clipboard_entry(&conn, &remote_delete, None).unwrap(),
        ClipboardReconcileOutcome::UpdatedFromRemote
    );
    assert!(
        get_clipboard_entry(&conn, &local.summary.id)
            .unwrap()
            .is_none()
    );
}

#[test]
fn test_backfill_untracked_clipboard_entries_to_outbox() {
    let (_d, conn) = open_test_db();
    let active = record_clipboard_entry(&conn, sample_text("active-clip")).unwrap();
    let deleted = record_clipboard_entry(&conn, sample_text("deleted-clip")).unwrap();
    assert!(delete_clipboard_entry(&conn, &deleted.summary.id).unwrap());

    // Clear outbox so both active and deleted entries become untracked
    conn.execute("DELETE FROM sync_outbox", []).unwrap();

    let count = backfill_untracked_clipboard_entries_to_outbox(&conn).unwrap();
    assert_eq!(count, 2);

    let batch = crate::db::crud::fetch_outbox_batch(&conn, 10).unwrap();
    assert_eq!(batch.len(), 2);
    let active_outbox = batch
        .iter()
        .find(|e| e.entity_id == active.summary.id)
        .unwrap();
    assert_eq!(active_outbox.entity_type, "clipboard_entry");
    assert_eq!(active_outbox.operation, "upsert");

    let deleted_outbox = batch
        .iter()
        .find(|e| e.entity_id == deleted.summary.id)
        .unwrap();
    assert_eq!(deleted_outbox.entity_type, "clipboard_entry");
    assert_eq!(deleted_outbox.operation, "delete");

    // Second run must be a no-op
    assert_eq!(
        backfill_untracked_clipboard_entries_to_outbox(&conn).unwrap(),
        0
    );
}

fn rewrite_entry_id(conn: &rusqlite::Connection, old_id: &str, new_id: &str) {
    conn.execute(
        "UPDATE clipboard_entries SET id = ?2 WHERE id = ?1",
        rusqlite::params![old_id, new_id],
    )
    .unwrap();
    conn.execute(
        "UPDATE sync_outbox SET entity_id = ?2, payload = json_object('id', ?2) WHERE entity_type = 'clipboard_entry' AND entity_id = ?1",
        rusqlite::params![old_id, new_id],
    )
    .unwrap();
}

#[test]
fn test_two_device_concurrent_duplicate_merge_converges_deterministically() {
    let (_da, conn_a) = open_test_db();
    let (_db, conn_b) = open_test_db();

    let id_a = "00000000-0000-4000-8000-000000000001";
    let id_b = "00000000-0000-4000-8000-000000000002";

    let rec_a = record_clipboard_entry(
        &conn_a,
        NewClipboardEntry::text(
            "identical".into(),
            Some("app-a".into()),
            Some("win-a".into()),
            "dev-a".into(),
        ),
    )
    .unwrap();
    rewrite_entry_id(&conn_a, &rec_a.summary.id, id_a);

    let rec_b = record_clipboard_entry(
        &conn_b,
        NewClipboardEntry::text(
            "identical".into(),
            Some("app-b".into()),
            Some("win-b".into()),
            "dev-b".into(),
        ),
    )
    .unwrap();
    rewrite_entry_id(&conn_b, &rec_b.summary.id, id_b);
    set_clipboard_entry_pinned(&conn_b, id_b, true).unwrap();
    promote_clipboard_entry(&conn_b, id_b).unwrap();

    let payload_a = serialize_clipboard_entry_to_cloud(&conn_a, id_a)
        .unwrap()
        .unwrap();
    let payload_b = serialize_clipboard_entry_to_cloud(&conn_b, id_b)
        .unwrap()
        .unwrap();

    // Both devices concurrently pull each other's offline copy.
    assert_eq!(
        reconcile_cloud_clipboard_entry(&conn_a, &payload_b, None).unwrap(),
        ClipboardReconcileOutcome::MergedDuplicate
    );
    assert_eq!(
        reconcile_cloud_clipboard_entry(&conn_b, &payload_a, None).unwrap(),
        ClipboardReconcileOutcome::MergedDuplicate
    );

    for conn in [&conn_a, &conn_b] {
        let page = list_clipboard_entries(conn, &ClipboardListQuery::default()).unwrap();
        assert_eq!(page.entries.len(), 1);
        let survivor = &page.entries[0];
        assert_eq!(survivor.id, id_a);
        assert!(survivor.is_pinned);
        assert_eq!(survivor.copy_count, 2);
        assert_eq!(survivor.source_app.as_deref(), Some("app-b"));
        assert_eq!(survivor.version, 4);

        let (tomb_deleted, tomb_blob, tomb_version): (bool, Option<String>, i64) = conn
            .query_row(
                "SELECT is_deleted, blob_hash, version FROM clipboard_entries WHERE id = ?1",
                [id_b],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert!(tomb_deleted);
        assert!(tomb_blob.is_none());
        assert_eq!(tomb_version, 4);

        let outbox = crate::db::crud::fetch_outbox_batch(conn, 10).unwrap();
        assert!(
            outbox
                .iter()
                .any(|e| e.entity_id == id_a && e.operation == "upsert")
        );
        assert!(
            outbox
                .iter()
                .any(|e| e.entity_id == id_b && e.operation == "delete")
        );
    }

    // Round-trip the converged payloads back across devices: must stay converged on id_a.
    let converged_a_survivor = serialize_clipboard_entry_to_cloud(&conn_a, id_a)
        .unwrap()
        .unwrap();
    let converged_a_tombstone = serialize_clipboard_entry_to_cloud(&conn_a, id_b)
        .unwrap()
        .unwrap();
    let outcome_surv =
        reconcile_cloud_clipboard_entry(&conn_b, &converged_a_survivor, None).unwrap();
    assert!(matches!(
        outcome_surv,
        ClipboardReconcileOutcome::InSync
            | ClipboardReconcileOutcome::UpdatedFromRemote
            | ClipboardReconcileOutcome::LocalNewer
    ));
    let outcome_tomb =
        reconcile_cloud_clipboard_entry(&conn_b, &converged_a_tombstone, None).unwrap();
    assert!(matches!(
        outcome_tomb,
        ClipboardReconcileOutcome::InSync
            | ClipboardReconcileOutcome::UpdatedFromRemote
            | ClipboardReconcileOutcome::LocalNewer
    ));

    let page_b_after = list_clipboard_entries(&conn_b, &ClipboardListQuery::default()).unwrap();
    assert_eq!(page_b_after.entries.len(), 1);
    assert_eq!(page_b_after.entries[0].id, id_a);
}

#[test]
fn test_reconcile_rejects_oversized_html_plain_text() {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;

    let (_d, conn) = open_test_db();
    let html = b"<b>ok</b>";
    let compressed = zstd::bulk::compress(html.as_slice(), 3).unwrap();
    let b64 = STANDARD.encode(&compressed);
    let blob_hash = blob_sha256_hex(html);
    let content_hash = canonical_content_hash(ClipboardEntryType::Html, html);

    let oversized_payload = CloudClipboardEntryPayload {
        user_id: None,
        id: uuid::Uuid::new_v4().to_string(),
        device_id: "dev-remote".into(),
        content_hash,
        entry_type: "html".into(),
        plain_text: "x".repeat(MAX_TEXT_PAYLOAD_BYTES + 1),
        preview_text: "x".into(),
        blob_hash: Some(blob_hash),
        html_compressed_b64: Some(b64),
        image_width: None,
        image_height: None,
        byte_size: html.len() as i64,
        source_app: None,
        source_window_title: None,
        is_pinned: false,
        copy_count: 1,
        last_copied_at: 1_000_000,
        created_at: 1_000_000,
        version: 1,
        is_deleted: false,
        updated_at: 1_000,
    };

    let err = reconcile_cloud_clipboard_entry(&conn, &oversized_payload, None).unwrap_err();
    assert!(matches!(err, crate::Error::Service(_)));

    // Even when the HTML blob is already cached locally, oversized plain_text must still fail.
    record_clipboard_entry(
        &conn,
        NewClipboardEntry::html(
            "<b>ok</b>".into(),
            Some("ok".into()),
            None,
            None,
            "dev-a".into(),
        ),
    )
    .unwrap();
    let second_oversized = CloudClipboardEntryPayload {
        id: uuid::Uuid::new_v4().to_string(),
        html_compressed_b64: None,
        ..oversized_payload
    };
    let err2 = reconcile_cloud_clipboard_entry(&conn, &second_oversized, None).unwrap_err();
    assert!(matches!(err2, crate::Error::Service(_)));
}

#[test]
fn test_reconcile_tombstone_resurrection_merges_with_existing_active_hash() {
    // Case A: existing active ID < resurrected tombstone ID -> active ID survives, tombstone stays deleted
    {
        let (_d, conn) = open_test_db();
        let active_id = "00000000-0000-4000-8000-000000000001";
        let tomb_id = "00000000-0000-4000-8000-000000000002";

        let active = record_clipboard_entry(&conn, sample_text("dup-resurrect-a")).unwrap();
        rewrite_entry_id(&conn, &active.summary.id, active_id);

        conn.execute(
            "INSERT INTO clipboard_entries (
                id, content_hash, entry_type, plain_text, preview_text, blob_hash,
                image_width, image_height, byte_size, source_app, source_window_title,
                device_id, is_pinned, copy_count, last_copied_at, created_at, updated_at,
                version, is_deleted
            ) VALUES (?1, ?2, 'text', '', '', NULL, NULL, NULL, 0, NULL, NULL, 'dev-b', 0, 1, 1000, 1000, 100, 1, 1)",
            rusqlite::params![tomb_id, &active.summary.content_hash],
        )
        .unwrap();

        let resurrect_payload = CloudClipboardEntryPayload {
            user_id: None,
            id: tomb_id.to_string(),
            device_id: "dev-b".into(),
            content_hash: active.summary.content_hash.clone(),
            entry_type: "text".into(),
            plain_text: "dup-resurrect-a".into(),
            preview_text: "dup-resurrect-a".into(),
            blob_hash: None,
            html_compressed_b64: None,
            image_width: None,
            image_height: None,
            byte_size: 15,
            source_app: Some("notes".into()),
            source_window_title: None,
            is_pinned: true,
            copy_count: 5,
            last_copied_at: active.summary.last_copied_at + 1000,
            created_at: active.summary.created_at,
            version: 3,
            is_deleted: false,
            updated_at: active.summary.updated_at + 10,
        };

        assert_eq!(
            reconcile_cloud_clipboard_entry(&conn, &resurrect_payload, None).unwrap(),
            ClipboardReconcileOutcome::MergedDuplicate
        );
        let page = list_clipboard_entries(&conn, &ClipboardListQuery::default()).unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].id, active_id);
        assert!(page.entries[0].is_pinned);
        assert_eq!(page.entries[0].copy_count, 5);
        assert_eq!(page.entries[0].version, 4);

        let tomb_deleted: bool = conn
            .query_row(
                "SELECT is_deleted FROM clipboard_entries WHERE id = ?1",
                [tomb_id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(tomb_deleted);
    }

    // Case B: resurrected tombstone ID < existing active ID -> resurrected ID survives, old active tombstoned
    {
        let (_d, conn) = open_test_db();
        let tomb_id = "00000000-0000-4000-8000-00000000000a";
        let active_id = "00000000-0000-4000-8000-00000000000b";

        let active = record_clipboard_entry(&conn, sample_text("dup-resurrect-b")).unwrap();
        rewrite_entry_id(&conn, &active.summary.id, active_id);

        conn.execute(
            "INSERT INTO clipboard_entries (
                id, content_hash, entry_type, plain_text, preview_text, blob_hash,
                image_width, image_height, byte_size, source_app, source_window_title,
                device_id, is_pinned, copy_count, last_copied_at, created_at, updated_at,
                version, is_deleted
            ) VALUES (?1, ?2, 'text', '', '', NULL, NULL, NULL, 0, NULL, NULL, 'dev-b', 0, 1, 1000, 1000, 100, 1, 1)",
            rusqlite::params![tomb_id, &active.summary.content_hash],
        )
        .unwrap();

        let resurrect_payload = CloudClipboardEntryPayload {
            user_id: None,
            id: tomb_id.to_string(),
            device_id: "dev-b".into(),
            content_hash: active.summary.content_hash.clone(),
            entry_type: "text".into(),
            plain_text: "dup-resurrect-b".into(),
            preview_text: "dup-resurrect-b".into(),
            blob_hash: None,
            html_compressed_b64: None,
            image_width: None,
            image_height: None,
            byte_size: 15,
            source_app: Some("notes".into()),
            source_window_title: None,
            is_pinned: true,
            copy_count: 4,
            last_copied_at: active.summary.last_copied_at + 1000,
            created_at: active.summary.created_at,
            version: 3,
            is_deleted: false,
            updated_at: active.summary.updated_at + 10,
        };

        assert_eq!(
            reconcile_cloud_clipboard_entry(&conn, &resurrect_payload, None).unwrap(),
            ClipboardReconcileOutcome::MergedDuplicate
        );
        let page = list_clipboard_entries(&conn, &ClipboardListQuery::default()).unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].id, tomb_id);
        assert!(page.entries[0].is_pinned);
        assert_eq!(page.entries[0].copy_count, 4);
        assert_eq!(page.entries[0].version, 4);

        let old_active_deleted: bool = conn
            .query_row(
                "SELECT is_deleted FROM clipboard_entries WHERE id = ?1",
                [active_id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(old_active_deleted);
    }
}
