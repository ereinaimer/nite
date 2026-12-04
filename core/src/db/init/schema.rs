use rusqlite::{Connection, Result};
use tracing::error;

/// Creates the full database schema against an open connection.
///
/// There is no versioning and no upgrade path: every `CREATE` is
/// `IF NOT EXISTS`, so calling this on an existing database is a
/// cheap no-op. Schema changes during alpha mean deleting the local
/// database file and letting it recreate from scratch.
pub fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS settings (
            key        TEXT    PRIMARY KEY,
            value      JSON    NOT NULL,
            version    INTEGER DEFAULT 1,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS workspaces (
            id           TEXT    PRIMARY KEY,
            name         TEXT    NOT NULL,
            is_default   BOOLEAN NOT NULL DEFAULT 0,
            created_at   INTEGER NOT NULL,
            updated_at   INTEGER NOT NULL,
            version      INTEGER NOT NULL DEFAULT 1,
            is_deleted   BOOLEAN NOT NULL DEFAULT 0
        );

        INSERT OR IGNORE INTO workspaces (id, name, is_default, created_at, updated_at, version, is_deleted)
        VALUES ('default', 'Personal', 1, unixepoch(), unixepoch(), 1, 0);

        CREATE TABLE IF NOT EXISTS quota_ledger (
            week_start_epoch     INTEGER PRIMARY KEY,
            remaining_percentage REAL    NOT NULL DEFAULT 100.0,
            last_expansion_at    INTEGER,
            hmac_signature       TEXT    NOT NULL DEFAULT '',
            updated_at           INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS triggers (
            id           TEXT    PRIMARY KEY,
            description  TEXT,
            output       TEXT    NOT NULL,
            action_type  TEXT    DEFAULT 'text',
            is_enabled   BOOLEAN DEFAULT 1,
            auto_case    BOOLEAN DEFAULT 0,
            target_os    TEXT    DEFAULT 'all',
            only_apps    TEXT,
            except_apps  TEXT,
            tags         JSON    DEFAULT '[]',
            usage_count  INTEGER DEFAULT 0,
            last_used_at INTEGER,
            created_at   INTEGER NOT NULL,
            updated_at   INTEGER NOT NULL,
            version      INTEGER DEFAULT 1,
            is_deleted   BOOLEAN DEFAULT 0,
            workspace_id TEXT    NOT NULL DEFAULT 'default' REFERENCES workspaces(id)
        );

        CREATE TABLE IF NOT EXISTS stats (
            device_id        TEXT    NOT NULL DEFAULT '',
            date             TEXT    NOT NULL,
            executions       INTEGER DEFAULT 0,
            ai_executions    INTEGER DEFAULT 0,
            voice_executions INTEGER DEFAULT 0,
            words_spoken     INTEGER DEFAULT 0,
            words_expanded   INTEGER DEFAULT 0,
            time_saved_ms    INTEGER DEFAULT 0,
            version          INTEGER DEFAULT 1,
            updated_at       INTEGER NOT NULL,
            PRIMARY KEY (device_id, date)
        );

        CREATE TABLE IF NOT EXISTS scripts (
            trigger_id         TEXT    PRIMARY KEY,
            interpreter        TEXT    NOT NULL,
            behavior           TEXT    NOT NULL,
            compressed_content BLOB    NOT NULL,
            version            INTEGER DEFAULT 1,
            updated_at         INTEGER NOT NULL,
            FOREIGN KEY(trigger_id) REFERENCES triggers(id) ON DELETE CASCADE
        );

        CREATE TABLE IF NOT EXISTS assets (
            id                 TEXT    PRIMARY KEY,
            trigger_id         TEXT    NOT NULL,
            mime_type          TEXT    NOT NULL,
            compressed_content BLOB    NOT NULL,
            updated_at         INTEGER NOT NULL,
            FOREIGN KEY(trigger_id) REFERENCES triggers(id) ON DELETE CASCADE
        );

        CREATE TABLE IF NOT EXISTS trigger_aliases (
            id                   TEXT PRIMARY KEY,
            trigger_id           TEXT NOT NULL REFERENCES triggers(id) ON DELETE CASCADE,
            invocation           TEXT NOT NULL,
            invocation_type      TEXT NOT NULL DEFAULT 'word',
            require_confirmation INTEGER NOT NULL DEFAULT 0,
            strict_threshold     REAL,
            created_at           INTEGER NOT NULL DEFAULT (unixepoch())
        );

        DROP INDEX IF EXISTS idx_alias_uniqueness;

        CREATE INDEX IF NOT EXISTS idx_alias_lookup
            ON trigger_aliases(invocation_type, invocation);

        CREATE INDEX IF NOT EXISTS idx_alias_by_trigger
            ON trigger_aliases(trigger_id);

        -- Sync index: version is the LWW arbiter; updated_at breaks clock-drift ties.
        CREATE INDEX IF NOT EXISTS idx_sync_queue
            ON triggers(version, updated_at);

        -- UI index: fuzzy-finder sorts by most-used first.
        CREATE INDEX IF NOT EXISTS idx_triggers_usage_count
            ON triggers(usage_count DESC);

        CREATE INDEX IF NOT EXISTS idx_triggers_workspace
            ON triggers(workspace_id);

        -- Stats sync: same LWW ordering as triggers.
        CREATE INDEX IF NOT EXISTS idx_stats_sync
            ON stats(version, updated_at);

        CREATE TABLE IF NOT EXISTS ai_presets (
            name   TEXT PRIMARY KEY,
            prompt TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS app_stats (
            device_id        TEXT    NOT NULL DEFAULT '',
            app_key          TEXT    NOT NULL,
            date             TEXT    NOT NULL,
            executions       INTEGER NOT NULL DEFAULT 0,
            words_spoken     INTEGER NOT NULL DEFAULT 0,
            words_expanded   INTEGER NOT NULL DEFAULT 0,
            time_saved_ms    INTEGER NOT NULL DEFAULT 0,
            version          INTEGER NOT NULL DEFAULT 1,
            updated_at       INTEGER NOT NULL DEFAULT (unixepoch()),
            PRIMARY KEY (device_id, app_key, date)
        );

        CREATE TABLE IF NOT EXISTS trigger_daily_stats (
            device_id        TEXT    NOT NULL DEFAULT '',
            trigger_id       TEXT    NOT NULL,
            date             TEXT    NOT NULL,
            app_key          TEXT    NOT NULL DEFAULT '',
            executions       INTEGER NOT NULL DEFAULT 0,
            words_spoken     INTEGER NOT NULL DEFAULT 0,
            words_expanded   INTEGER NOT NULL DEFAULT 0,
            time_saved_ms    INTEGER NOT NULL DEFAULT 0,
            version          INTEGER NOT NULL DEFAULT 1,
            updated_at       INTEGER NOT NULL DEFAULT (unixepoch()),
            PRIMARY KEY (device_id, trigger_id, date, app_key)
        );

        CREATE INDEX IF NOT EXISTS idx_trigger_daily_stats_sync
            ON trigger_daily_stats(version, updated_at);

        CREATE TABLE IF NOT EXISTS activity_events (
            id            TEXT    PRIMARY KEY,
            trigger_id    TEXT,
            timestamp     INTEGER NOT NULL,
            date          TEXT    NOT NULL,
            category      TEXT    NOT NULL,
            app_key       TEXT    NOT NULL DEFAULT '',
            word_count    INTEGER NOT NULL DEFAULT 0,
            time_saved_ms INTEGER NOT NULL DEFAULT 0,
            content       TEXT,
            version       INTEGER NOT NULL DEFAULT 1,
            created_at    INTEGER NOT NULL DEFAULT (unixepoch())
        );

        CREATE INDEX IF NOT EXISTS idx_activity_events_date
            ON activity_events(date);

        CREATE INDEX IF NOT EXISTS idx_activity_events_timestamp
            ON activity_events(timestamp DESC);

        CREATE INDEX IF NOT EXISTS idx_activity_events_sync
            ON activity_events(version);

        CREATE INDEX IF NOT EXISTS idx_activity_events_trigger
            ON activity_events(trigger_id);

        CREATE TABLE IF NOT EXISTS sync_outbox (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            entity_type TEXT    NOT NULL,
            entity_id   TEXT    NOT NULL,
            operation   TEXT    NOT NULL,
            payload     JSON    NOT NULL,
            created_at  INTEGER NOT NULL DEFAULT (unixepoch()),
            retry_count INTEGER NOT NULL DEFAULT 0,
            last_error  TEXT
        );

        CREATE INDEX IF NOT EXISTS idx_sync_outbox_order
            ON sync_outbox(retry_count ASC, id ASC);

        CREATE INDEX IF NOT EXISTS idx_sync_outbox_entity
            ON sync_outbox(entity_type, entity_id);

        CREATE TABLE IF NOT EXISTS sync_checkpoints (
            entity_type    TEXT PRIMARY KEY,
            last_synced_at INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS clipboard_blobs (
            hash               TEXT    PRIMARY KEY,
            mime_type          TEXT    NOT NULL,
            byte_size          INTEGER NOT NULL,
            compressed_content BLOB    NOT NULL,
            created_at         INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS clipboard_entries (
            id                  TEXT    PRIMARY KEY,
            content_hash        TEXT    NOT NULL,
            entry_type          TEXT    NOT NULL,
            plain_text          TEXT    NOT NULL DEFAULT '',
            preview_text        TEXT    NOT NULL DEFAULT '',
            blob_hash           TEXT    REFERENCES clipboard_blobs(hash),
            image_width         INTEGER,
            image_height        INTEGER,
            byte_size           INTEGER NOT NULL DEFAULT 0,
            source_app          TEXT,
            source_window_title TEXT,
            device_id           TEXT    NOT NULL DEFAULT '',
            is_pinned           BOOLEAN NOT NULL DEFAULT 0,
            copy_count          INTEGER NOT NULL DEFAULT 1,
            last_copied_at      INTEGER NOT NULL,
            created_at          INTEGER NOT NULL,
            updated_at          INTEGER NOT NULL,
            version             INTEGER NOT NULL DEFAULT 1,
            is_deleted          BOOLEAN NOT NULL DEFAULT 0
        );

        CREATE INDEX IF NOT EXISTS idx_clipboard_entries_order
            ON clipboard_entries(is_deleted, is_pinned DESC, last_copied_at DESC);

        CREATE INDEX IF NOT EXISTS idx_clipboard_entries_hash
            ON clipboard_entries(content_hash, is_deleted);

        CREATE INDEX IF NOT EXISTS idx_clipboard_entries_sync
            ON clipboard_entries(version, updated_at);

        CREATE INDEX IF NOT EXISTS idx_clipboard_entries_blob
            ON clipboard_entries(blob_hash);",
    )
    .map_err(|e| {
        if super::is_rusqlite_corrupt(&e) {
            error!(error=%e, "Corrupted SQLite database detected during schema setup");
        } else {
            error!(error=%e, "Schema setup failed");
        }
        e
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_stats_table_created() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();

        let table_exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='app_stats')",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert!(
            table_exists,
            "app_stats table should be created by ensure_schema"
        );
    }

    #[test]
    fn test_activity_events_table_created() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();

        let table_exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='activity_events')",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert!(
            table_exists,
            "activity_events table should be created by ensure_schema"
        );

        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('activity_events') WHERE name IN ('id', 'trigger_id', 'timestamp', 'date', 'category', 'app_key', 'word_count', 'time_saved_ms', 'content', 'version', 'created_at')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 11, "activity_events must contain all 11 columns");
    }

    #[test]
    fn test_alias_schema_shape() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        let has: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='trigger_aliases')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(has, "trigger_aliases table should exist");
        let gone: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='voice_triggers')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!gone, "voice_triggers table should be gone");
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(triggers)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert!(!cols.contains(&"trigger".to_string()));
        assert!(!cols.contains(&"trigger_type".to_string()));
        assert!(!cols.contains(&"name".to_string()));
    }

    #[test]
    fn test_sync_outbox_and_pruned_schema() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();

        let trigger_daily_stats_exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='trigger_daily_stats')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            trigger_daily_stats_exists,
            "trigger_daily_stats table must be created"
        );

        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('trigger_daily_stats') WHERE name IN ('device_id', 'trigger_id', 'date', 'app_key', 'executions', 'words_spoken', 'words_expanded', 'time_saved_ms', 'version', 'updated_at')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            count, 10,
            "trigger_daily_stats must contain all 10 expected columns"
        );

        let outbox_exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='sync_outbox')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(outbox_exists, "sync_outbox table must exist");

        let checkpoints_exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='sync_checkpoints')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(checkpoints_exists, "sync_checkpoints table must exist");

        for table in &[
            "settings",
            "workspaces",
            "quota_ledger",
            "triggers",
            "stats",
            "app_stats",
            "trigger_daily_stats",
            "activity_events",
            "clipboard_entries",
        ] {
            let has_is_synced: bool = conn
                .query_row(
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name='is_synced')"
                    ),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(
                !has_is_synced,
                "table {table} must NOT have is_synced column"
            );
        }
    }

    #[test]
    fn test_clipboard_tables_created() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();

        for table in &["clipboard_blobs", "clipboard_entries"] {
            let exists: bool = conn
                .query_row(
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='{table}')"
                    ),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists, "{table} table should be created by ensure_schema");
        }

        let blob_cols: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('clipboard_blobs') WHERE name IN ('hash', 'mime_type', 'byte_size', 'compressed_content', 'created_at')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(blob_cols, 5, "clipboard_blobs must contain all 5 columns");

        let entry_cols: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('clipboard_entries') WHERE name IN ('id', 'content_hash', 'entry_type', 'plain_text', 'preview_text', 'blob_hash', 'image_width', 'image_height', 'byte_size', 'source_app', 'source_window_title', 'device_id', 'is_pinned', 'copy_count', 'last_copied_at', 'created_at', 'updated_at', 'version', 'is_deleted')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            entry_cols, 19,
            "clipboard_entries must contain all 19 columns"
        );

        for index in &[
            "idx_clipboard_entries_order",
            "idx_clipboard_entries_hash",
            "idx_clipboard_entries_sync",
            "idx_clipboard_entries_blob",
        ] {
            let exists: bool = conn
                .query_row(
                    &format!(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='{index}')"
                    ),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists, "{index} index should be created by ensure_schema");
        }
    }

    #[test]
    fn test_schema_setup_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        ensure_schema(&conn).unwrap();
    }
}
