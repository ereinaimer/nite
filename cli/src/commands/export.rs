use std::io::{BufRead, Write};
use std::path::PathBuf;

use nite_core::db::init;
use nite_core::exchange::{
    default_export_path, encode_exchange_blob, export_triggers, resolve_export_path,
    validate_export_password,
};
use zeroize::Zeroize;

pub fn execute(
    path: Option<PathBuf>,
    password: Option<String>,
    yes: bool,
) -> nite_core::error::Result<()> {
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let mut stdout = std::io::stdout();
    execute_with_io(path, password, yes, &mut reader, &mut stdout)
}

fn execute_with_io<R: BufRead, W: Write>(
    path: Option<PathBuf>,
    mut password: Option<String>,
    yes: bool,
    reader: &mut R,
    writer: &mut W,
) -> nite_core::error::Result<()> {
    let resolved_path = if let Some(p) = path {
        resolve_export_path(Some(p))?
    } else if yes {
        resolve_export_path(None)?
    } else {
        prompt_export_path(reader, writer)?
    };

    match password.as_deref() {
        Some(pw) if !pw.is_empty() => {
            if let Err(err) = validate_export_password(pw) {
                password.iter_mut().for_each(|p| p.zeroize());
                return Err(err);
            }
        }
        Some(_) => {}
        None if !yes => {
            password = prompt_export_password(reader, writer)?;
        }
        None => {}
    }

    let mut normalized_password = password.take().filter(|pw| !pw.is_empty());

    let conn = init::setup()?;
    let payload = export_triggers(&conn)?;
    let encoded = encode_exchange_blob(&payload, normalized_password.as_deref());
    if let Some(ref mut pw) = normalized_password {
        pw.zeroize();
    }
    let encoded = encoded.map_err(|err| {
        let diag = nite_core::diagnostic::Diagnostic::problem(format!(
            "Cannot prepare export data: {err}"
        ))
        .help("Try exporting again:")
        .example("nite export ./backup.nx -y");
        nite_core::error::Error::Config(diag.render())
    })?;

    nite_core::exchange::write_export_file(&resolved_path, &encoded).map_err(|err| {
        let diag = nite_core::diagnostic::Diagnostic::problem(format!(
            "Cannot write export file to {}: {err}",
            resolved_path.display()
        ))
        .help("Check the directory exists and is writable, then try again:")
        .example("nite export ./backup.nx -y");
        nite_core::error::Error::Config(diag.render())
    })?;

    let trigger_word = if payload.triggers.len() == 1 {
        "trigger"
    } else {
        "triggers"
    };

    writeln!(
        writer,
        "Exported {} {} to {}",
        payload.triggers.len(),
        trigger_word,
        resolved_path.display()
    )?;

    Ok(())
}

fn prompt_export_path<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
) -> nite_core::error::Result<PathBuf> {
    let default_path = default_export_path()?;
    write!(writer, "Export path [{}]: ", default_path.display())?;
    writer.flush()?;

    let mut line = String::new();
    let bytes = reader.read_line(&mut line)?;
    if bytes == 0 || line.trim().is_empty() {
        return Ok(default_path);
    }

    resolve_export_path(Some(PathBuf::from(line.trim())))
}

fn prompt_export_password<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
) -> nite_core::error::Result<Option<String>> {
    loop {
        write!(writer, "Encryption password (leave blank for none): ")?;
        writer.flush()?;

        let mut line = String::new();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            line.zeroize();
            return Ok(None);
        }

        let trimmed = line.trim().to_string();
        line.zeroize();
        if trimmed.is_empty() {
            return Ok(None);
        }

        match validate_export_password(&trimmed) {
            Ok(()) => return Ok(Some(trimmed)),
            Err(err) => {
                let mut bad = trimmed;
                bad.zeroize();
                writeln!(writer, "{err}")?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nite_core::exchange::{ExchangePayload, NITE_MAGIC};

    fn sample_payload() -> ExchangePayload {
        ExchangePayload::new(vec![])
    }

    #[test]
    fn encode_exchange_blob_is_always_encrypted() {
        for password in [None, Some("hunter222")] {
            let blob = encode_exchange_blob(&sample_payload(), password).unwrap();
            assert_eq!(&blob[..4], &NITE_MAGIC);
            assert!(
                !blob
                    .windows(b"schema_version".len())
                    .any(|window| window == b"schema_version"),
                "Export should be an opaque binary blob"
            );
        }
    }

    #[test]
    fn test_export_non_interactive_passwordless_succeeds() {
        let _guard = crate::commands::TEST_LOCK.lock().unwrap();
        crate::commands::test_keyring::use_shared_test_keyring();
        let dir = tempfile::tempdir().expect("temp dir");
        // SAFETY: Test runs under TEST_LOCK and temporary dir is cleaned up.
        unsafe { std::env::set_var("NITE_DATA_DIR", dir.path()) };
        let target = dir.path().join("backup.nx");

        let result = execute(Some(target.clone()), None, true);

        // SAFETY: Test runs under TEST_LOCK to restore process environment safely.
        unsafe { std::env::remove_var("NITE_DATA_DIR") };

        result.unwrap();
        let bytes = std::fs::read(&target).unwrap();
        assert_eq!(&bytes[..4], &NITE_MAGIC);
    }

    #[test]
    fn test_export_write_failure_diagnostic() {
        let _guard = crate::commands::TEST_LOCK.lock().unwrap();
        crate::commands::test_keyring::use_shared_test_keyring();
        let dir = tempfile::tempdir().expect("temp dir");
        // SAFETY: Test runs under TEST_LOCK and temporary dir is cleaned up.
        unsafe { std::env::set_var("NITE_DATA_DIR", dir.path()) };
        let target = dir.path().join("no-such-dir").join("backup.nx");

        let result = execute(Some(target), None, true);

        // SAFETY: Test runs under TEST_LOCK to restore process environment safely.
        unsafe { std::env::remove_var("NITE_DATA_DIR") };

        let err = result.unwrap_err().to_string();
        assert!(err.contains("Cannot write export file"), "Error was: {err}");
        assert!(
            err.contains("nite export ./backup.nx -y"),
            "Error was: {err}"
        );
        assert!(!err.contains('`'), "Must not contain backticks: {err}");
        assert!(!err.contains('\''), "Must not contain single quotes: {err}");
    }

    #[test]
    fn test_export_interactive_prompts_for_path_and_optional_password() {
        let _guard = crate::commands::TEST_LOCK.lock().unwrap();
        crate::commands::test_keyring::use_shared_test_keyring();
        let dir = tempfile::tempdir().expect("temp dir");
        // SAFETY: Test runs under TEST_LOCK and temporary dir is cleaned up.
        unsafe { std::env::set_var("NITE_DATA_DIR", dir.path()) };
        let target = dir.path().join("interactive_backup");

        let input = format!("{}\nhunter222\n", target.display());
        let mut reader = std::io::Cursor::new(input.into_bytes());
        let mut out = Vec::new();
        let result = execute_with_io(None, None, false, &mut reader, &mut out);

        // SAFETY: Test runs under TEST_LOCK to restore process environment safely.
        unsafe { std::env::remove_var("NITE_DATA_DIR") };

        result.unwrap();
        let expected_path = dir.path().join("interactive_backup.nx");
        let bytes = std::fs::read(&expected_path).unwrap();
        assert_eq!(&bytes[..4], &NITE_MAGIC);
        let decoded = nite_core::exchange::decode_exchange_blob(&bytes, Some("hunter222")).unwrap();
        assert!(decoded.triggers.is_empty());
    }

    #[test]
    fn test_export_non_interactive_rejects_short_password() {
        let _guard = crate::commands::TEST_LOCK.lock().unwrap();
        crate::commands::test_keyring::use_shared_test_keyring();
        let dir = tempfile::tempdir().expect("temp dir");
        // SAFETY: Test runs under TEST_LOCK and temporary dir is cleaned up.
        unsafe { std::env::set_var("NITE_DATA_DIR", dir.path()) };
        let target = dir.path().join("bad_pw.nx");

        let result = execute(Some(target), Some("short".to_string()), true);

        // SAFETY: Test runs under TEST_LOCK to restore process environment safely.
        unsafe { std::env::remove_var("NITE_DATA_DIR") };

        assert!(result.is_err());
    }
}
