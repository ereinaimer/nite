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
