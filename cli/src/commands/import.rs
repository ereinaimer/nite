use std::io::{BufRead, Write};
use std::path::PathBuf;

use nite_core::db::init;
use nite_core::exchange::{
    ExchangePayload, ExistingTriggerConflict, ImportConflictAction, TriggerExport,
    decode_exchange_blob as decode_exchange_blob_core,
    import_payload_transactionally as import_payload_transactionally_core,
};
use zeroize::Zeroizing;

use crate::args::ImportConflictCli;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RememberedConflictChoice {
    OverwriteAll,
    SkipAll,
}

pub fn execute(
    path: Option<PathBuf>,
    conflict: Option<ImportConflictCli>,
    password: Option<String>,
    yes: bool,
) -> nite_core::error::Result<()> {
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let mut stdout = std::io::stdout();
    execute_with_io(path, conflict, password, yes, &mut reader, &mut stdout)
}

fn execute_with_io<R: BufRead, W: Write>(
    path: Option<PathBuf>,
    conflict: Option<ImportConflictCli>,
    password: Option<String>,
    yes: bool,
    reader: &mut R,
    writer: &mut W,
) -> nite_core::error::Result<()> {
    let password = password
        .map(Zeroizing::new)
        .filter(|pw| !pw.trim().is_empty());

    let resolved_path = match path {
        Some(p) => p,
        None if yes => {
            let diag = nite_core::diagnostic::Diagnostic::problem(
                "Missing file path for non-interactive import",
            )
            .help("Specify the file path to import triggers from:")
            .example("nite import ./backup.nx -y")
            .example("nite import ./backup.nx --conflict overwrite -y");
            return Err(nite_core::error::Error::Config(diag.render()));
        }
        None => prompt_import_path(reader, writer)?,
    };

    let bytes = std::fs::read(&resolved_path)?;
    let payload = match decode_exchange_blob(&bytes, password.as_deref().map(String::as_str)) {
        Ok(payload) => payload,
        Err(err) if !yes && password.is_none() && err.to_string().contains("password required") => {
            let prompted = prompt_import_password(reader, writer)?;
            decode_exchange_blob(&bytes, Some(prompted.as_str()))?
        }
        Err(err) if yes && password.is_none() && err.to_string().contains("password required") => {
            let diag = nite_core::diagnostic::Diagnostic::problem(
                "Cannot import password-protected file in non-interactive mode",
            )
            .help("Run import without -y or pass --password to provide the decryption password:")
            .example("nite import ./backup.nx");
            return Err(nite_core::error::Error::Config(diag.render()));
        }
        Err(err) => return Err(err),
    };
    drop(password);

    let mut conn = init::setup()?;
    let imported =
        import_payload_transactionally(&mut conn, &payload, conflict, yes, reader, writer)?;

    if imported > 0 {
        nite_core::rpc::notify_daemon_reload();
    }

    if imported == 0 {
        writeln!(writer, "No triggers were imported.")?;
    } else {
        let trigger_word = if imported == 1 { "trigger" } else { "triggers" };
        writeln!(
            writer,
            "Imported {} {} from {}",
            imported,
            trigger_word,
            resolved_path.display()
        )?;
    }

    Ok(())
}

fn prompt_import_path<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
) -> nite_core::error::Result<PathBuf> {
    write!(writer, "Import file path: ")?;
    writer.flush()?;

    let mut line = String::new();
    let bytes = reader.read_line(&mut line)?;
    let trimmed = line.trim();
    if bytes == 0 || trimmed.is_empty() {
        return Err(nite_core::error::Error::Config(
            "Import file path is required.".to_string(),
        ));
    }
    Ok(PathBuf::from(trimmed))
}

fn prompt_import_password<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
) -> nite_core::error::Result<Zeroizing<String>> {
    write!(writer, "Decryption password: ")?;
    writer.flush()?;

    let mut line = Zeroizing::new(String::new());
    let bytes = reader.read_line(&mut line)?;
    if bytes == 0 || line.trim().is_empty() {
        return Err(nite_core::error::Error::Config(
            "Decryption password is required.".to_string(),
        ));
    }
    Ok(Zeroizing::new(line.trim().to_string()))
}

fn import_payload_transactionally<R: BufRead, W: Write>(
    conn: &mut rusqlite::Connection,
    payload: &ExchangePayload,
    conflict: Option<ImportConflictCli>,
    yes: bool,
    reader: &mut R,
    writer: &mut W,
) -> nite_core::error::Result<usize> {
    let mut remembered_choice: Option<RememberedConflictChoice> = None;
    import_payload_transactionally_core(conn, payload, |incoming, existing| {
        resolve_conflict_action(
            incoming,
            existing,
            conflict,
            yes,
            &mut remembered_choice,
            reader,
            writer,
        )
    })
}

fn decode_exchange_blob(
    bytes: &[u8],
    password: Option<&str>,
) -> nite_core::error::Result<ExchangePayload> {
    decode_exchange_blob_core(bytes, password)
}

fn resolve_conflict_action<R: BufRead, W: Write>(
    incoming: &TriggerExport,
    existing: &ExistingTriggerConflict,
    conflict: Option<ImportConflictCli>,
    yes: bool,
    remembered_choice: &mut Option<RememberedConflictChoice>,
    reader: &mut R,
    writer: &mut W,
) -> nite_core::error::Result<ImportConflictAction> {
    match conflict {
        Some(ImportConflictCli::Skip) => Ok(ImportConflictAction::Skip),
        Some(ImportConflictCli::Overwrite) => Ok(ImportConflictAction::Overwrite),
        Some(ImportConflictCli::Prompt) | None if yes => {
            let diag = nite_core::diagnostic::Diagnostic::problem(format!(
                "Trigger conflict on '{}' in non-interactive mode",
                existing.display
            ))
            .help("Pass --conflict skip or --conflict overwrite when running with -y:")
            .example("nite import ./backup.nx --conflict skip -y");
            Err(nite_core::error::Error::Config(diag.render()))
        }
        Some(ImportConflictCli::Prompt) | None => {
            prompt_conflict_action(incoming, existing, remembered_choice, reader, writer)
        }
    }
}

fn prompt_conflict_action<R: BufRead, W: Write>(
    incoming: &TriggerExport,
    existing: &ExistingTriggerConflict,
    remembered_choice: &mut Option<RememberedConflictChoice>,
    reader: &mut R,
    writer: &mut W,
) -> nite_core::error::Result<ImportConflictAction> {
    if let Some(choice) = remembered_choice {
        return Ok(match choice {
            RememberedConflictChoice::OverwriteAll => ImportConflictAction::Overwrite,
            RememberedConflictChoice::SkipAll => ImportConflictAction::Skip,
        });
    }

    writeln!(
        writer,
        "Conflict on '{}' (existing: '{}', incoming: '{}')",
        existing.display, existing.output, incoming.output
    )?;

    loop {
        write!(
            writer,
            "Action: [o]verwrite / [s]kip / [oa] overwrite all / [sa] skip all: "
        )?;
        writer.flush()?;

        let mut line = String::new();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            return Ok(ImportConflictAction::Skip);
        }

        let raw = line.trim();
        match raw {
            "O" => {
                *remembered_choice = Some(RememberedConflictChoice::OverwriteAll);
                return Ok(ImportConflictAction::Overwrite);
            }
            "S" => {
                *remembered_choice = Some(RememberedConflictChoice::SkipAll);
                return Ok(ImportConflictAction::Skip);
            }
            _ => match raw.to_ascii_lowercase().as_str() {
                "o" | "overwrite" => return Ok(ImportConflictAction::Overwrite),
                "s" | "skip" => return Ok(ImportConflictAction::Skip),
                "oa" | "overwrite-all" | "overwrite all" => {
                    *remembered_choice = Some(RememberedConflictChoice::OverwriteAll);
                    return Ok(ImportConflictAction::Overwrite);
                }
                "sa" | "skip-all" | "skip all" => {
                    *remembered_choice = Some(RememberedConflictChoice::SkipAll);
                    return Ok(ImportConflictAction::Skip);
                }
                _ => writeln!(writer, "Invalid choice '{raw}'. Enter o, s, oa, or sa.")?,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nite_core::db::crud::TriggerType;
    use nite_core::exchange::{ExchangePayload, crypto, serialize_payload};

    fn sample_payload() -> ExchangePayload {
        ExchangePayload::new(vec![])
    }

    fn sample_trigger() -> TriggerExport {
        TriggerExport {
            description: None,
            trigger_type: TriggerType::Word,
            trigger: "gm".to_string(),
            output: "Imported output".to_string(),
            action_type: "text".to_string(),
            is_enabled: true,
            target_os: "all".to_string(),
            tags: vec![],
            script: None,
            assets: Vec::new(),
            aliases: vec![nite_core::exchange::AliasExport {
                invocation_type: nite_core::db::crud::InvocationType::Word,
                invocation: "gm".to_string(),
                require_confirmation: false,
            }],
        }
    }

    fn sample_existing() -> ExistingTriggerConflict {
        ExistingTriggerConflict {
            id: "local-id".to_string(),
            description: None,
            invocations: vec![nite_core::db::crud::TriggerAliasRow {
                id: "alias-1".to_string(),
                trigger_id: "local-id".to_string(),
                invocation: "gm".to_string(),
                invocation_type: nite_core::db::crud::InvocationType::Word,
                require_confirmation: false,
                strict_threshold: None,
                created_at: 0,
            }],
            display: "gm".to_string(),
            output: "Local output".to_string(),
            action_type: "text".to_string(),
            target_os: "all".to_string(),
            is_enabled: true,
            usage_count: 0,
            last_used_at: None,
        }
    }

    #[test]
    fn decode_exchange_blob_routes_passwordless_without_password() {
        let blob = nite_core::exchange::encode_exchange_blob(&sample_payload(), None).unwrap();
        let payload = decode_exchange_blob(&blob, None).unwrap();

        assert_eq!(payload, sample_payload());
    }

    #[test]
    fn decode_exchange_blob_requires_password_when_flag_set() {
        let json = serialize_payload(&sample_payload()).unwrap();
        let blob = crypto::encrypt(&json, Some("hunter22")).unwrap();

        let err = decode_exchange_blob(&blob, None).unwrap_err();
        assert!(err.to_string().contains("password required"));
    }

    #[test]
    fn decode_exchange_blob_decrypts_when_password_is_provided() {
        let json = serialize_payload(&sample_payload()).unwrap();
        let blob = crypto::encrypt(&json, Some("hunter22")).unwrap();

        let payload = decode_exchange_blob(&blob, Some("hunter22")).unwrap();
        assert_eq!(payload, sample_payload());
    }

    #[test]
    fn resolve_conflict_action_honors_skip_policy_without_prompting() {
        let mut reader = std::io::Cursor::new(Vec::<u8>::new());
        let mut out = Vec::new();
        let action = resolve_conflict_action(
            &sample_trigger(),
            &sample_existing(),
            Some(ImportConflictCli::Skip),
            true,
            &mut None,
            &mut reader,
            &mut out,
        )
        .unwrap();

        assert_eq!(action, ImportConflictAction::Skip);
    }

    #[test]
    fn test_import_non_interactive_password_protected_diagnostic() {
        let _guard = crate::commands::TEST_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().expect("temp dir");
        // SAFETY: Test runs under TEST_LOCK and temporary dir is cleaned up.
        unsafe { std::env::set_var("NITE_DATA_DIR", dir.path()) };
        let target = dir.path().join("locked.nx");
        let blob =
            nite_core::exchange::encode_exchange_blob(&sample_payload(), Some("hunter22")).unwrap();
        std::fs::write(&target, &blob).unwrap();

        let result = execute(Some(target), None, None, true);

        // SAFETY: Test runs under TEST_LOCK to restore process environment safely.
        unsafe { std::env::remove_var("NITE_DATA_DIR") };

        let err = result.unwrap_err().to_string();
        assert!(err.contains("non-interactive mode"), "Error was: {err}");
        assert!(err.contains("nite import ./backup.nx"), "Error was: {err}");
        assert!(!err.contains('`'), "Must not contain backticks: {err}");
        assert!(!err.contains('\''), "Must not contain single quotes: {err}");
    }

    #[test]
    fn test_import_non_interactive_missing_path_diagnostic() {
        let result = execute(None, None, None, true);
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("Missing file path for non-interactive import"),
            "Error was: {err}"
        );
        assert!(
            err.contains("Specify the file path to import triggers from:"),
            "Error was: {err}"
        );
        assert!(
            err.contains("nite import ./backup.nx -y"),
            "Error was: {err}"
        );
        assert!(!err.contains('`'), "Must not contain backticks: {err}");
        assert!(!err.contains('\''), "Must not contain single quotes: {err}");
    }

    #[test]
    fn test_import_interactive_prompts_path_password_and_conflict_overwrite_all() {
        let _guard = crate::commands::TEST_LOCK.lock().unwrap();
        crate::commands::test_keyring::use_shared_test_keyring();
        let dir = tempfile::tempdir().expect("temp dir");
        // SAFETY: Test runs under TEST_LOCK and temporary dir is cleaned up.
        unsafe { std::env::set_var("NITE_DATA_DIR", dir.path()) };

        let conn = init::setup().unwrap();
        nite_core::db::crud::create_entry(
            &conn,
            nite_core::db::crud::NewEntry {
                description: None,
                content: "Local output".to_string(),
                action_type: "text".to_string(),
                target_os: "all".to_string(),
                only_apps: None,
                except_apps: None,
                tags_json: "[]".to_string(),
                auto_case: false,
                interpreter: None,
                behavior: None,
                invocations: vec![(
                    nite_core::db::crud::InvocationType::Word,
                    "gm".to_string(),
                    false,
                )],
            },
        )
        .unwrap();
        drop(conn);

        let target = dir.path().join("locked.nx");
        let payload = ExchangePayload::new(vec![sample_trigger()]);
        let blob = nite_core::exchange::encode_exchange_blob(&payload, Some("hunter22")).unwrap();
        std::fs::write(&target, &blob).unwrap();

        let input = format!("{}\nhunter22\noa\n", target.display());
        let mut reader = std::io::Cursor::new(input.into_bytes());
        let mut out = Vec::new();
        let result = execute_with_io(None, None, None, false, &mut reader, &mut out);

        let conn_after = init::setup().unwrap();
        let triggers = nite_core::db::crud::get_library_triggers(&conn_after).unwrap();

        // SAFETY: Test runs under TEST_LOCK to restore process environment safely.
        unsafe { std::env::remove_var("NITE_DATA_DIR") };

        result.unwrap();
        assert_eq!(triggers.len(), 1);
        assert_eq!(triggers[0].output, "Imported output");
    }

    #[test]
    fn test_import_non_interactive_conflict_without_policy_errors() {
        let _guard = crate::commands::TEST_LOCK.lock().unwrap();
        crate::commands::test_keyring::use_shared_test_keyring();
        let dir = tempfile::tempdir().expect("temp dir");
        // SAFETY: Test runs under TEST_LOCK and temporary dir is cleaned up.
        unsafe { std::env::set_var("NITE_DATA_DIR", dir.path()) };

        let conn = init::setup().unwrap();
        nite_core::db::crud::create_entry(
            &conn,
            nite_core::db::crud::NewEntry {
                description: None,
                content: "Local output".to_string(),
                action_type: "text".to_string(),
                target_os: "all".to_string(),
                only_apps: None,
                except_apps: None,
                tags_json: "[]".to_string(),
                auto_case: false,
                interpreter: None,
                behavior: None,
                invocations: vec![(
                    nite_core::db::crud::InvocationType::Word,
                    "gm".to_string(),
                    false,
                )],
            },
        )
        .unwrap();
        drop(conn);

        let target = dir.path().join("conflict.nx");
        let payload = ExchangePayload::new(vec![sample_trigger()]);
        let blob = nite_core::exchange::encode_exchange_blob(&payload, None).unwrap();
        std::fs::write(&target, &blob).unwrap();

        let result = execute(Some(target), None, None, true);

        // SAFETY: Test runs under TEST_LOCK to restore process environment safely.
        unsafe { std::env::remove_var("NITE_DATA_DIR") };

        let err = result.unwrap_err().to_string();
        assert!(err.contains("--conflict"), "Error was: {err}");
    }

    #[test]
    fn prompt_conflict_action_handles_skip_all_and_retries_invalid_input() {
        let mut remembered = None;
        let mut reader = std::io::Cursor::new(b"invalid\nsa\n".to_vec());
        let mut out = Vec::new();
        let first = prompt_conflict_action(
            &sample_trigger(),
            &sample_existing(),
            &mut remembered,
            &mut reader,
            &mut out,
        )
        .unwrap();
        assert_eq!(first, ImportConflictAction::Skip);
        assert_eq!(remembered, Some(RememberedConflictChoice::SkipAll));

        let mut empty_reader = std::io::Cursor::new(Vec::<u8>::new());
        let second = prompt_conflict_action(
            &sample_trigger(),
            &sample_existing(),
            &mut remembered,
            &mut empty_reader,
            &mut out,
        )
        .unwrap();
        assert_eq!(second, ImportConflictAction::Skip);
    }

    #[test]
    fn test_import_empty_password_normalizes_to_none_and_prompts_interactively() {
        let _guard = crate::commands::TEST_LOCK.lock().unwrap();
        crate::commands::test_keyring::use_shared_test_keyring();
        let dir = tempfile::tempdir().expect("temp dir");
        // SAFETY: Test runs under TEST_LOCK and temporary dir is cleaned up.
        unsafe { std::env::set_var("NITE_DATA_DIR", dir.path()) };

        let target = dir.path().join("locked_empty_pw.nx");
        let payload = ExchangePayload::new(vec![sample_trigger()]);
        let blob = nite_core::exchange::encode_exchange_blob(&payload, Some("hunter22")).unwrap();
        std::fs::write(&target, &blob).unwrap();

        let mut reader = std::io::Cursor::new(b"hunter22\n".to_vec());
        let mut out = Vec::new();
        let result = execute_with_io(
            Some(target),
            None,
            Some("   ".to_string()),
            false,
            &mut reader,
            &mut out,
        );

        let conn_after = init::setup().unwrap();
        let triggers = nite_core::db::crud::get_library_triggers(&conn_after).unwrap();

        // SAFETY: Test runs under TEST_LOCK to restore process environment safely.
        unsafe { std::env::remove_var("NITE_DATA_DIR") };

        result.unwrap();
        assert_eq!(triggers.len(), 1);
        assert_eq!(triggers[0].output, "Imported output");
    }

    #[test]
    fn test_import_empty_password_non_interactive_returns_diagnostic() {
        let _guard = crate::commands::TEST_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().expect("temp dir");
        // SAFETY: Test runs under TEST_LOCK and temporary dir is cleaned up.
        unsafe { std::env::set_var("NITE_DATA_DIR", dir.path()) };
        let target = dir.path().join("locked.nx");
        let blob =
            nite_core::exchange::encode_exchange_blob(&sample_payload(), Some("hunter22")).unwrap();
        std::fs::write(&target, &blob).unwrap();

        let result = execute(Some(target), None, Some(String::new()), true);

        // SAFETY: Test runs under TEST_LOCK to restore process environment safely.
        unsafe { std::env::remove_var("NITE_DATA_DIR") };

        let err = result.unwrap_err().to_string();
        assert!(err.contains("non-interactive mode"), "Error was: {err}");
        assert!(err.contains("nite import ./backup.nx"), "Error was: {err}");
    }

    #[test]
    fn prompt_conflict_action_handles_single_choices_uppercase_all_and_eof() {
        let mut out = Vec::new();

        let mut remembered = None;
        let mut reader_o = std::io::Cursor::new(b"o\n".to_vec());
        let action_o = prompt_conflict_action(
            &sample_trigger(),
            &sample_existing(),
            &mut remembered,
            &mut reader_o,
            &mut out,
        )
        .unwrap();
        assert_eq!(action_o, ImportConflictAction::Overwrite);
        assert_eq!(remembered, None);

        let mut reader_s = std::io::Cursor::new(b"s\n".to_vec());
        let action_s = prompt_conflict_action(
            &sample_trigger(),
            &sample_existing(),
            &mut remembered,
            &mut reader_s,
            &mut out,
        )
        .unwrap();
        assert_eq!(action_s, ImportConflictAction::Skip);
        assert_eq!(remembered, None);

        let mut reader_upper_o = std::io::Cursor::new(b"O\n".to_vec());
        let action_upper_o = prompt_conflict_action(
            &sample_trigger(),
            &sample_existing(),
            &mut remembered,
            &mut reader_upper_o,
            &mut out,
        )
        .unwrap();
        assert_eq!(action_upper_o, ImportConflictAction::Overwrite);
        assert_eq!(remembered, Some(RememberedConflictChoice::OverwriteAll));

        let mut empty_reader = std::io::Cursor::new(Vec::<u8>::new());
        let action_remembered_overwrite = prompt_conflict_action(
            &sample_trigger(),
            &sample_existing(),
            &mut remembered,
            &mut empty_reader,
            &mut out,
        )
        .unwrap();
        assert_eq!(action_remembered_overwrite, ImportConflictAction::Overwrite);

        let mut remembered_skip_all = None;
        let mut reader_upper_s = std::io::Cursor::new(b"S\n".to_vec());
        let action_upper_s = prompt_conflict_action(
            &sample_trigger(),
            &sample_existing(),
            &mut remembered_skip_all,
            &mut reader_upper_s,
            &mut out,
        )
        .unwrap();
        assert_eq!(action_upper_s, ImportConflictAction::Skip);
        assert_eq!(remembered_skip_all, Some(RememberedConflictChoice::SkipAll));

        let mut remembered_eof = None;
        let mut reader_eof = std::io::Cursor::new(Vec::<u8>::new());
        let action_eof = prompt_conflict_action(
            &sample_trigger(),
            &sample_existing(),
            &mut remembered_eof,
            &mut reader_eof,
            &mut out,
        )
        .unwrap();
        assert_eq!(action_eof, ImportConflictAction::Skip);
        assert_eq!(remembered_eof, None);
    }

    #[test]
    fn prompt_import_password_rejects_blank_and_eof() {
        for input in [b"   \n".as_slice(), b"\n".as_slice(), b"".as_slice()] {
            let mut reader = std::io::Cursor::new(input.to_vec());
            let mut out = Vec::new();
            let err = prompt_import_password(&mut reader, &mut out).unwrap_err();
            assert!(
                err.to_string().contains("Decryption password is required."),
                "Unexpected error for {:?}: {err}",
                input
            );
        }
    }
}
