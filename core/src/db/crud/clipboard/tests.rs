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

    let _ = record_clipboard_entry(&conn, sample_text("beta")).unwrap();
    let r2 = record_clipboard_entry(&conn, sample_text("alpha")).unwrap();
    assert!(r2.deduplicated);
    assert_eq!(r2.summary.id, r1.summary.id);
    assert_eq!(r2.summary.copy_count, 2);
    assert_eq!(r2.summary.version, 2);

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
