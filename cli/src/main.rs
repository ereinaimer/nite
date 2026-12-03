// Licensed under the Aimer Software License (ASL).
// See LICENSE for details.
pub mod args;
pub mod commands;
pub mod platform;

use args::{Cli, Commands, LaunchTarget, VERSION};
use clap::Parser;
use tracing::{error, info};

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();

    if cli.version {
        println!("nite {}", VERSION);
        return std::process::ExitCode::SUCCESS;
    }

    let launch_target = launch_target(&cli);

    // Suppress console tracing for interactive import/export commands
    // to prevent tracing output from interleaving with terminal prompts.
    let is_interactive_command = matches!(
        &cli.command,
        Some(Commands::Import { yes: false, .. }) | Some(Commands::Export { yes: false, .. })
    );
    let quiet = cli.quiet || (is_interactive_command && cli.verbose == 0);

    let component = if cli.daemon {
        nite_core::logs::LogComponent::Daemon
    } else {
        nite_core::logs::LogComponent::Cli
    };

    let _guard = nite_core::logs::init_tracing_for_app(
        cli.verbose,
        quiet,
        cli.no_log_file,
        cli.no_color,
        cli.show_log_prefixes,
        component,
        launch_target == LaunchTarget::Daemon || cli.json,
    );

    // Install a panic hook that:
    // 1) writes structured diagnostics into tracing + daily log file
    // 2) prints the human-friendly color-eyre report.
    // Broken-pipe panics (closed stdout, e.g. `| head`) exit quietly: no
    // log noise, no error report, success exit code.
    let (panic_hook, _eyre_hook) = color_eyre::config::HookBuilder::new().into_hooks();
    let color_eyre_panic = panic_hook.into_panic_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let broken_pipe = panic_info
            .payload()
            .downcast_ref::<&str>()
            .is_some_and(|s| nite_core::logs::panic_payload_is_broken_pipe(s))
            || panic_info
                .payload()
                .downcast_ref::<String>()
                .is_some_and(|s| nite_core::logs::panic_payload_is_broken_pipe(s));
        if broken_pipe {
            std::process::exit(0);
        }
        nite_core::logs::handle_panic_info(panic_info);
        color_eyre_panic(panic_info);
    }));

    if let Err(e) = run(cli, launch_target) {
        if is_broken_pipe(&e) {
            return std::process::ExitCode::SUCCESS;
        }
        error!("{}", e);
        return std::process::ExitCode::from(1);
    }

    std::process::ExitCode::SUCCESS
}

fn is_broken_pipe(e: &nite_core::error::Error) -> bool {
    match e {
        nite_core::error::Error::Io(io) => nite_core::logs::io_error_is_broken_pipe(io),
        _ => false,
    }
}

fn run(cli: Cli, launch_target: LaunchTarget) -> nite_core::error::Result<()> {
    let json = cli.json;
    match launch_target {
        LaunchTarget::Daemon => {
            info!("Initializing Nite v{VERSION}");
            commands::auth::ensure_authenticated()?;
            // Execute the startup sequence (database init, seed, etc.)
            nite_daemon::start()?;
            info!("Nite service has been stopped cleanly.");
            return Ok(());
        }
        LaunchTarget::AutoUpdate => {
            let _ = commands::update::run_auto_update();
            return Ok(());
        }
        LaunchTarget::Command => {}
    }

    match cli.command {
        #[cfg(target_os = "linux")]
        Some(Commands::Setup) => {
            nite_core::service::linux_setup()?;
        }
        Some(Commands::Login {
            no_browser,
            provider,
            email,
        }) => {
            commands::auth::execute_login(no_browser, provider.as_deref(), email.as_deref(), json)?
        }
        Some(Commands::Logout { force }) => commands::auth::execute_logout(force, json)?,
        Some(Commands::Sync) => commands::sync::execute_sync(json)?,
        Some(Commands::Up) => {
            commands::auth::ensure_authenticated()?;
            commands::service::execute_up(json)?;
        }
        Some(Commands::Restart) => {
            commands::auth::ensure_authenticated()?;
            commands::service::execute_restart(json)?;
        }
        Some(Commands::Down) => commands::service::execute_down(json)?,
        Some(Commands::Status) => commands::status::execute_status(json)?,
        Some(Commands::Update) => commands::update::execute(json)?,
        Some(Commands::Export {
            path,
            password,
            yes,
        }) => {
            commands::auth::ensure_authenticated()?;
            commands::export::execute(path, password, yes)?;
        }
        Some(Commands::Import {
            path,
            conflict,
            password,
            yes,
        }) => {
            commands::auth::ensure_authenticated()?;
            commands::import::execute(path, conflict, password, yes)?;
        }
        Some(Commands::Completions { action }) => {
            commands::completions::handle_completion(action.as_ref())?;
        }
        None => {
            use clap::CommandFactory;
            let mut cmd = Cli::command();
            cmd.print_help()?;
        }
    }

    Ok(())
}

fn launch_target(cli: &Cli) -> LaunchTarget {
    if cli.daemon {
        LaunchTarget::Daemon
    } else if cli.auto_update {
        LaunchTarget::AutoUpdate
    } else {
        LaunchTarget::Command
    }
}

#[cfg(test)]
mod tests;
