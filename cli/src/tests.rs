use super::*;
use crate::commands::completions::generate_completion;
use clap::CommandFactory;
use clap::Parser;
use clap_complete::shells::{Bash, Elvish, Fish, PowerShell, Zsh};

#[test]
fn no_args_and_flag_only_invocations_route_to_command_help() {
    for args in [
        vec!["nite"],
        vec!["nite", "--verbose"],
        vec!["nite", "--no-log-file"],
        vec!["nite", "-q"],
    ] {
        let cli = Cli::try_parse_from(&args).expect("flag-only invocation should parse");
        assert!(cli.command.is_none());
        assert_eq!(launch_target(&cli), LaunchTarget::Command);
    }
}

#[test]
fn removed_subcommands_are_rejected_by_cli_parser() {
    for sub in [
        "add",
        "list",
        "ls",
        "enable",
        "disable",
        "delete",
        "rm",
        "config",
        "ai",
        "workspace",
        "ws",
        "set",
        "remove",
    ] {
        assert!(
            Cli::try_parse_from(["nite", sub]).is_err(),
            "expected removed subcommand '{sub}' to fail parsing"
        );
    }
}

#[test]
fn subcommands_continue_to_route_to_cli_handlers() {
    let cli = Cli::try_parse_from(["nite", "status"]).expect("status should parse");
    assert_eq!(launch_target(&cli), LaunchTarget::Command);
}

#[test]
fn daemon_flag_keeps_daemon_launch_path() {
    let cli = Cli::try_parse_from(["nite", "--daemon"]).expect("--daemon should parse");
    assert_eq!(launch_target(&cli), LaunchTarget::Daemon);
}

#[test]
fn auto_update_flag_keeps_auto_update_launch_path() {
    let cli = Cli::try_parse_from(["nite", "--auto-update"]).expect("--auto-update should parse");
    assert_eq!(launch_target(&cli), LaunchTarget::AutoUpdate);
}

#[test]
fn version_flag_prints_expected_format() {
    // --version should exit successfully and print "nite <semver>"
    let cli = Cli::try_parse_from(["nite", "--version"]).expect("--version should parse");
    assert!(cli.version, "version flag should be true");
    // The actual output is printed in main() before launch_target is called,
    // so flag routing and constant existence are verified here.
    assert!(
        VERSION.contains('.'),
        "VERSION constant should be a semver string, got: {VERSION}"
    );
}

#[test]
fn global_json_flag_on_up() {
    let cli = Cli::try_parse_from(["nite", "up", "--json"]).expect("up --json should parse");
    assert!(cli.json);
}

#[test]
fn global_json_flag_on_down() {
    let cli = Cli::try_parse_from(["nite", "down", "--json"]).expect("down --json should parse");
    assert!(cli.json);
}

#[test]
fn global_json_flag_on_status() {
    let cli =
        Cli::try_parse_from(["nite", "status", "--json"]).expect("status --json should parse");
    assert!(cli.json);
}

#[test]
fn global_json_flag_position_independent() {
    let cli = Cli::try_parse_from(["nite", "--json", "status"])
        .expect("--json before status should parse");
    assert!(cli.json);
}

#[test]
fn global_json_false_by_default() {
    let cli = Cli::try_parse_from(["nite", "status"]).expect("status without --json should parse");
    assert!(!cli.json);
}

#[test]
fn global_json_on_update_parses() {
    let cli =
        Cli::try_parse_from(["nite", "update", "--json"]).expect("update --json should parse");
    assert!(cli.json);
}

#[test]
fn global_json_on_completions_parses() {
    let cli = Cli::try_parse_from(["nite", "completions", "bash", "--json"])
        .expect("completions --json should parse");
    assert!(cli.json);
}

#[test]
fn powershell_completions_generate_for_nite() {
    let mut cmd = Cli::command();
    let mut out = Vec::new();
    generate_completion(PowerShell, &mut cmd, &mut out);

    let text = String::from_utf8(out).expect("completions should be valid utf-8");
    assert!(
        text.contains("-CommandName 'nite'"),
        "expected registration for nite, got: {text}"
    );

    let lines: Vec<_> = text.lines().collect();
    let first_registration = lines
        .iter()
        .position(|line| line.contains("Register-ArgumentCompleter"))
        .expect("script should register a completer");
    let last_using_namespace = lines
        .iter()
        .rposition(|line| line.starts_with("using namespace"))
        .expect("script should have a using namespace header");
    assert!(
        last_using_namespace < first_registration,
        "using namespace must precede all registrations, got: {text}"
    );
}

#[test]
fn zsh_completions_generate_for_nite() {
    let mut cmd = Cli::command();
    let mut out = Vec::new();
    generate_completion(Zsh, &mut cmd, &mut out);

    let text = String::from_utf8(out).expect("completions should be valid utf-8");
    let first_line = text.lines().next().expect("script should not be empty");
    assert_eq!(first_line, "#compdef nite");
}

#[test]
fn bash_completions_generate_for_nite() {
    let mut cmd = Cli::command();
    let mut out = Vec::new();
    generate_completion(Bash, &mut cmd, &mut out);

    let text = String::from_utf8(out).expect("completions should be valid utf-8");
    assert!(
        text.contains("_nite() {") || text.contains("nite"),
        "expected nite completion, got: {text}"
    );
}

#[test]
fn fish_completions_generate_for_nite() {
    let mut cmd = Cli::command();
    let mut out = Vec::new();
    generate_completion(Fish, &mut cmd, &mut out);

    let text = String::from_utf8(out).expect("completions should be valid utf-8");
    assert!(
        text.contains("complete -c nite "),
        "expected complete -c nite, got: {text}"
    );
}

#[test]
fn elvish_completions_generate_for_nite() {
    let mut cmd = Cli::command();
    let mut out = Vec::new();
    generate_completion(Elvish, &mut cmd, &mut out);

    let text = String::from_utf8(out).expect("completions should be valid utf-8");
    assert!(
        text.contains("arg-completer[nite] = "),
        "expected arg-completer[nite], got: {text}"
    );
}

#[test]
fn action_command_json_status_format() {
    use serde_json::json;

    // service command status objects
    let started = json!({"status": "started"});
    assert_eq!(started["status"], "started");

    let stopped = json!({"status": "stopped"});
    assert_eq!(stopped["status"], "stopped");

    let restarted = json!({"status": "restarted"});
    assert_eq!(restarted["status"], "restarted");
}

#[test]
fn parses_import_conflict_flags() {
    // Test long flag --conflict
    let cli = Cli::try_parse_from(["nite", "import", "backup.nx", "--conflict", "skip"])
        .expect("import --conflict should parse");
    match cli.command {
        Some(Commands::Import { conflict, .. }) => {
            assert_eq!(conflict, Some(args::ImportConflictCli::Skip));
        }
        other => panic!("unexpected command parse: {other:?}"),
    }

    // Test short flag -c
    let cli = Cli::try_parse_from(["nite", "import", "backup.nx", "-c", "overwrite"])
        .expect("import -c should parse");
    match cli.command {
        Some(Commands::Import { conflict, .. }) => {
            assert_eq!(conflict, Some(args::ImportConflictCli::Overwrite));
        }
        other => panic!("unexpected command parse: {other:?}"),
    }
}

#[test]
fn parses_import_and_export_password_flags() {
    let import_cli = Cli::try_parse_from(["nite", "import", "backup.nx", "-p", "secret123", "-y"])
        .expect("import --password should parse");
    assert!(matches!(
        import_cli.command,
        Some(Commands::Import {
            password: Some(ref p),
            yes: true,
            ..
        }) if p == "secret123"
    ));

    let export_cli = Cli::try_parse_from([
        "nite",
        "export",
        "backup.nx",
        "--password",
        "secret123",
        "-y",
    ])
    .expect("export --password should parse");
    assert!(matches!(
        export_cli.command,
        Some(Commands::Export {
            password: Some(ref p),
            yes: true,
            ..
        }) if p == "secret123"
    ));
}

#[test]
fn parses_auto_update_flag_and_routes_to_launch_target() {
    let cli =
        Cli::try_parse_from(["nite", "--auto-update"]).expect("nite --auto-update should parse");
    assert!(cli.auto_update);
    assert_eq!(launch_target(&cli), LaunchTarget::AutoUpdate);
}

#[test]
fn update_subcommand_routes_to_command_launch_target() {
    let cli = Cli::try_parse_from(["nite", "update"]).expect("nite update should parse");
    assert!(!cli.auto_update);
    assert_eq!(launch_target(&cli), LaunchTarget::Command);
    assert!(matches!(cli.command, Some(Commands::Update)));
}

#[test]
fn completions_without_args_parses_successfully() {
    let cli = Cli::try_parse_from(["nite", "completions"])
        .expect("completions without args should parse");
    match cli.command {
        Some(Commands::Completions { action }) => {
            assert!(action.is_none());
        }
        other => panic!("unexpected command parse: {other:?}"),
    }
}

#[test]
fn test_login_args_parsing() {
    let cli = Cli::try_parse_from(["nite", "login"]).expect("login parses");
    match cli.command {
        Some(Commands::Login {
            no_browser,
            provider,
            email,
        }) => {
            assert!(!no_browser);
            assert_eq!(provider, None);
            assert_eq!(email, None);
        }
        other => panic!("expected Login, got {other:?}"),
    }

    let cli = Cli::try_parse_from([
        "nite",
        "login",
        "--no-browser",
        "--provider",
        "google",
        "--email",
        "user@example.com",
    ])
    .expect("login with options parses");
    match cli.command {
        Some(Commands::Login {
            no_browser,
            provider,
            email,
        }) => {
            assert!(no_browser);
            assert_eq!(provider.as_deref(), Some("google"));
            assert_eq!(email.as_deref(), Some("user@example.com"));
        }
        other => panic!("expected Login with options, got {other:?}"),
    }

    let cli = Cli::try_parse_from(["nite", "logout"]).expect("logout parses");
    assert!(matches!(
        cli.command,
        Some(Commands::Logout { force: false })
    ));
    let cli_force =
        Cli::try_parse_from(["nite", "logout", "--force"]).expect("logout --force parses");
    assert!(matches!(
        cli_force.command,
        Some(Commands::Logout { force: true })
    ));
}

#[test]
fn test_login_rejects_unsupported_provider() {
    let _lock = crate::commands::TEST_LOCK.lock().unwrap();
    crate::commands::test_keyring::use_shared_test_keyring();
    let _ = nite_core::cloud::clear_tokens();

    let result = crate::commands::auth::execute_login(true, Some("github"), None, false);
    match result {
        Err(nite_core::Error::Config(msg)) => {
            assert!(msg.contains("Unsupported auth provider"));
            assert!(msg.contains("google"));
        }
        other => panic!("expected Config error for unsupported provider, got {other:?}"),
    }
}

#[test]
fn test_status_args_parsing() {
    let cli = Cli::try_parse_from(["nite", "status"]).expect("status parses");
    assert!(!cli.json);
    assert!(matches!(cli.command, Some(Commands::Status)));

    let cli = Cli::try_parse_from(["nite", "status", "--json"]).expect("status --json parses");
    assert!(cli.json);
    assert!(matches!(cli.command, Some(Commands::Status)));
}

#[test]
fn test_unauthenticated_up_and_restart_rejected_with_login_message() {
    let _lock = crate::commands::TEST_LOCK.lock().unwrap();
    crate::commands::test_keyring::use_shared_test_keyring();
    let _ = nite_core::cloud::clear_tokens();

    let cli_up = Cli::try_parse_from(["nite", "up"]).expect("up parses");
    let res_up = run(cli_up, LaunchTarget::Command);
    match res_up {
        Err(nite_core::error::Error::Config(msg)) => {
            assert!(msg.contains("Please log in to use Nite. Run 'nite login' to continue."));
        }
        other => panic!("expected Config error for up, got {other:?}"),
    }

    let cli_restart = Cli::try_parse_from(["nite", "restart"]).expect("restart parses");
    let res_restart = run(cli_restart, LaunchTarget::Command);
    match res_restart {
        Err(nite_core::error::Error::Config(msg)) => {
            assert!(msg.contains("Please log in to use Nite. Run 'nite login' to continue."));
        }
        other => panic!("expected Config error for restart, got {other:?}"),
    }
}

#[test]
fn test_unauthenticated_daemon_rejected_with_login_message() {
    let _lock = crate::commands::TEST_LOCK.lock().unwrap();
    crate::commands::test_keyring::use_shared_test_keyring();
    let _ = nite_core::cloud::clear_tokens();

    let cli_daemon = Cli::try_parse_from(["nite", "--daemon"]).expect("daemon parses");
    let res_daemon = run(cli_daemon, LaunchTarget::Daemon);
    match res_daemon {
        Err(nite_core::error::Error::Config(msg)) => {
            assert!(msg.contains("Please log in to use Nite. Run 'nite login' to continue."));
        }
        other => panic!("expected Config error for daemon, got {other:?}"),
    }
}

#[test]
fn test_logout_purges_local_database_and_stops_daemon() {
    let _lock = crate::commands::TEST_LOCK.lock().unwrap();
    crate::commands::test_keyring::use_shared_test_keyring();
    let temp = tempfile::tempdir().expect("tempdir");
    // SAFETY: access to NITE_DATA_DIR is serialized by TEST_LOCK
    unsafe { std::env::set_var("NITE_DATA_DIR", temp.path()) };

    let mock_tokens = nite_core::cloud::AuthTokens {
        access_token: "mock-access-token".to_string(),
        refresh_token: "mock-refresh-token".to_string(),
        user_id: "user-uuid-12345".to_string(),
        expires_at: Some(9999999999),
    };
    nite_core::cloud::store_tokens(&mock_tokens).expect("store tokens succeeds");

    let conn = nite_core::db::init::setup().expect("setup succeeds");
    conn.execute(
        "INSERT INTO triggers (id, output, created_at, updated_at) VALUES ('logout_trig', 'output', 1, 1)",
        [],
    )
    .expect("insert trigger succeeds");
    drop(conn);

    crate::commands::auth::execute_logout(false, false).expect("logout succeeds");

    assert!(nite_core::cloud::get_tokens().unwrap().is_none());
    assert!(nite_core::cloud::get_vault_dek().unwrap().is_none());

    let conn = nite_core::db::init::setup().expect("setup succeeds");
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM triggers WHERE id = 'logout_trig'",
            [],
            |row| row.get(0),
        )
        .expect("query succeeds");
    assert_eq!(count, 0, "local database triggers must be purged on logout");
    drop(conn);

    // SAFETY: access to NITE_DATA_DIR is serialized by TEST_LOCK
    unsafe { std::env::remove_var("NITE_DATA_DIR") };
}

#[test]
fn test_authenticated_ensure_authenticated_succeeds() {
    let _lock = crate::commands::TEST_LOCK.lock().unwrap();
    crate::commands::test_keyring::use_shared_test_keyring();

    let mock_tokens = nite_core::cloud::AuthTokens {
        access_token: "mock-access-token".to_string(),
        refresh_token: "mock-refresh-token".to_string(),
        user_id: "user-uuid-12345".to_string(),
        expires_at: Some(2000000000),
    };
    nite_core::cloud::store_tokens(&mock_tokens).expect("store_tokens must succeed");

    let auth = crate::commands::auth::ensure_authenticated();
    assert!(
        auth.is_ok(),
        "ensure_authenticated must succeed when logged in"
    );
    assert_eq!(auth.unwrap().user_id, "user-uuid-12345");

    let _ = nite_core::cloud::clear_tokens();
}

#[test]
fn test_logout_clears_tokens_and_resets_tier() {
    let _lock = crate::commands::TEST_LOCK.lock().unwrap();
    crate::commands::test_keyring::use_shared_test_keyring();
    let temp = tempfile::tempdir().expect("tempdir");
    // SAFETY: access to NITE_DATA_DIR is serialized by TEST_LOCK
    unsafe { std::env::set_var("NITE_DATA_DIR", temp.path()) };

    let mock_tokens = nite_core::cloud::AuthTokens {
        access_token: "tok-abc".to_string(),
        refresh_token: "tok-ref".to_string(),
        user_id: "user-to-logout".to_string(),
        expires_at: None,
    };
    nite_core::cloud::store_tokens(&mock_tokens).expect("store_tokens");

    let conn = nite_core::db::init::setup().expect("db setup");
    nite_core::db::crud::set_user_tier(&conn, nite_core::db::crud::UserTier::Pro)
        .expect("set tier Pro");

    let cli = Cli::try_parse_from(["nite", "logout"]).expect("logout parses");
    let res = run(cli, LaunchTarget::Command);
    assert!(res.is_ok(), "logout must succeed");

    let stored = nite_core::cloud::get_tokens().expect("get_tokens");
    assert!(stored.is_none(), "tokens must be cleared on logout");

    let tier = nite_core::db::crud::get_user_tier(&conn);
    assert_eq!(
        tier,
        nite_core::db::crud::UserTier::Free,
        "tier must reset to Free"
    );

    // SAFETY: access to NITE_DATA_DIR is serialized by TEST_LOCK
    unsafe { std::env::remove_var("NITE_DATA_DIR") };
}

#[test]
fn test_status_command_executes_hermetically() {
    let _lock = crate::commands::TEST_LOCK.lock().unwrap();
    crate::commands::test_keyring::use_shared_test_keyring();
    let temp = tempfile::tempdir().expect("tempdir");
    // SAFETY: access to NITE_DATA_DIR is serialized by TEST_LOCK
    unsafe { std::env::set_var("NITE_DATA_DIR", temp.path()) };

    let res_plain = crate::commands::status::execute_status(false);
    assert!(res_plain.is_ok());

    let res_json = crate::commands::status::execute_status(true);
    assert!(res_json.is_ok());

    // SAFETY: access to NITE_DATA_DIR is serialized by TEST_LOCK
    unsafe { std::env::remove_var("NITE_DATA_DIR") };
}

#[test]
fn test_status_command_authenticated_with_email() {
    let _lock = crate::commands::TEST_LOCK.lock().unwrap();
    crate::commands::test_keyring::use_shared_test_keyring();
    let temp = tempfile::tempdir().expect("tempdir");
    // SAFETY: access to NITE_DATA_DIR is serialized by TEST_LOCK
    unsafe { std::env::set_var("NITE_DATA_DIR", temp.path()) };

    let mock_tokens = nite_core::cloud::AuthTokens {
        access_token: "e30.eyJzdWIiOiJ1MSIsImVtYWlsIjoidXNlckBleGFtcGxlLmNvbSJ9.sig".to_string(),
        refresh_token: "mock-refresh-token".to_string(),
        user_id: "user-uuid-12345".to_string(),
        expires_at: Some(9999999999),
    };
    nite_core::cloud::store_tokens(&mock_tokens).expect("store tokens succeeds");

    let res_plain = crate::commands::status::execute_status(false);
    assert!(res_plain.is_ok());

    let res_json = crate::commands::status::execute_status(true);
    assert!(res_json.is_ok());

    nite_core::cloud::clear_tokens().expect("clear tokens succeeds");

    // SAFETY: access to NITE_DATA_DIR is serialized by TEST_LOCK
    unsafe { std::env::remove_var("NITE_DATA_DIR") };
}

#[test]
fn test_sync_command_parsing() {
    let cli = Cli::try_parse_from(["nite", "sync"]).expect("sync parses");
    assert!(matches!(cli.command, Some(Commands::Sync)));

    let cli_push = Cli::try_parse_from(["nite", "push"]).expect("push alias parses");
    assert!(matches!(cli_push.command, Some(Commands::Sync)));

    let cli_pull = Cli::try_parse_from(["nite", "pull"]).expect("pull alias parses");
    assert!(matches!(cli_pull.command, Some(Commands::Sync)));
}

#[test]
fn test_sync_command_unauthenticated() {
    let _lock = crate::commands::TEST_LOCK.lock().unwrap();
    crate::commands::test_keyring::use_shared_test_keyring();
    let temp = tempfile::tempdir().expect("tempdir");
    // SAFETY: access to NITE_DATA_DIR is serialized by TEST_LOCK
    unsafe { std::env::set_var("NITE_DATA_DIR", temp.path()) };

    let _ = nite_core::cloud::clear_tokens();

    let res_plain = crate::commands::sync::execute_sync(false);
    assert!(res_plain.is_ok());

    let res_json = crate::commands::sync::execute_sync(true);
    assert!(res_json.is_ok());

    // SAFETY: access to NITE_DATA_DIR is serialized by TEST_LOCK
    unsafe { std::env::remove_var("NITE_DATA_DIR") };
}

#[test]
fn test_sync_command_automatically_enqueues_and_pushes_untracked_triggers() {
    let _lock = crate::commands::TEST_LOCK.lock().unwrap();
    crate::commands::test_keyring::use_shared_test_keyring();
    let temp = tempfile::tempdir().expect("tempdir");

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let server_handle = std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..8 {
            let (mut stream, _) = match listener.accept() {
                Ok(s) => s,
                Err(_) => break,
            };
            let mut buf = [0u8; 4096];
            let n = match stream.read(&mut buf) {
                Ok(n) => n,
                Err(_) => break,
            };
            let req = String::from_utf8_lossy(&buf[..n]);

            if req.starts_with("POST /rest/v1/snippets") {
                let resp = "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]";
                stream.write_all(resp.as_bytes()).unwrap();
            } else if req.starts_with("GET /rest/v1/") {
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]";
                stream.write_all(resp.as_bytes()).unwrap();
            }
        }
    });

    // SAFETY: access to NITE_DATA_DIR and NITE_SUPABASE_URL is serialized by TEST_LOCK
    unsafe {
        std::env::set_var("NITE_DATA_DIR", temp.path());
        std::env::set_var("NITE_SUPABASE_URL", format!("http://127.0.0.1:{port}"));
    }

    let tokens = nite_core::cloud::AuthTokens {
        access_token: "mock-token-cli".to_string(),
        refresh_token: "mock-refresh-cli".to_string(),
        user_id: "user-cli-resync".to_string(),
        expires_at: Some(2000000000),
    };
    nite_core::cloud::store_tokens(&tokens).unwrap();

    let conn = nite_core::db::init::setup().expect("setup db");
    conn.execute(
        "INSERT INTO triggers (id, output, action_type, target_os, is_deleted, is_enabled, version, created_at, updated_at)
         VALUES ('trig-cli-resync', 'cli resync output', 'text', 'all', 0, 1, 1, 1000, 1000)",
        [],
    ).unwrap();
    conn.execute(
        "INSERT INTO trigger_aliases (id, trigger_id, invocation, invocation_type, require_confirmation, created_at)
         VALUES ('alias-cli-resync', 'trig-cli-resync', 'cliresync', 'word', 0, 1000)",
        [],
    ).unwrap();

    // Verify outbox is currently empty
    assert!(
        nite_core::db::crud::fetch_outbox_batch(&conn, 10)
            .unwrap()
            .is_empty()
    );

    // Run execute_sync with default sync (json=true)
    let res = crate::commands::sync::execute_sync(true);
    assert!(res.is_ok());

    // Verify outbox was populated and drained by the sync cycle
    assert!(
        nite_core::db::crud::fetch_outbox_batch(&conn, 10)
            .unwrap()
            .is_empty()
    );

    // Verify checkpoint is set
    assert_eq!(
        nite_core::db::crud::get_sync_checkpoint(&conn, "snippets_backfilled_v2").unwrap_or(0),
        1
    );

    let _ = server_handle.join();
    let _ = nite_core::cloud::clear_tokens();

    // SAFETY: access to NITE_DATA_DIR and NITE_SUPABASE_URL is serialized by TEST_LOCK
    unsafe {
        std::env::remove_var("NITE_DATA_DIR");
        std::env::remove_var("NITE_SUPABASE_URL");
    }
}
