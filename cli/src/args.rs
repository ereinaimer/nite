// Licensed under the Aimer Software License (ASL).
// See LICENSE for details.

use clap::{Parser, Subcommand, ValueEnum};

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Nite Command Line Interface
#[derive(Parser, Debug)]
#[command(name = "nite", version = env!("CARGO_PKG_VERSION"), disable_version_flag = true)]
#[command(about = "Nite service and backup CLI")]
pub struct Cli {
    /// Increase console verbosity
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub(crate) verbose: u8,

    /// Suppress console output
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    pub(crate) quiet: bool,

    /// Disable log file
    #[arg(long, global = true)]
    pub(crate) no_log_file: bool,

    /// Disable colored output
    #[arg(long, global = true)]
    pub(crate) no_color: bool,

    /// Show log prefixes
    #[arg(long, global = true)]
    pub(crate) show_log_prefixes: bool,

    /// Print version
    #[arg(long, global = true)]
    pub(crate) version: bool,

    /// Internal flag used by the OS service manager (DO NOT RUN MANUALLY)
    #[arg(long, hide = true)]
    pub(crate) daemon: bool,

    /// Internal flag used to spawn the auto-updater process (DO NOT RUN MANUALLY)
    #[arg(long, hide = true)]
    pub(crate) auto_update: bool,

    /// Output in JSON format
    #[arg(long, global = true)]
    pub(crate) json: bool,

    #[command(subcommand)]
    pub(crate) command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Commands {
    /// Start Nite
    #[command(alias = "start")]
    Up,
    /// Stop Nite
    #[command(alias = "stop")]
    Down,
    /// Restart Nite
    #[command(alias = "reboot")]
    Restart,
    /// Update Nite
    Update,
    /// Check Nite status
    Status,
    /// Log in to Nite
    #[command(alias = "signin")]
    Login {
        /// Do not open the browser automatically; print URL and prompt for code
        #[arg(long)]
        no_browser: bool,

        /// OAuth provider to authenticate with (defaults to google)
        #[arg(long)]
        provider: Option<String>,

        /// Email address for password-based login
        #[arg(long)]
        email: Option<String>,
    },
    /// Log out from Nite
    #[command(alias = "signout")]
    Logout {
        /// Force logout even if there are unsynced changes that will be lost
        #[arg(long, short = 'f')]
        force: bool,
    },
    /// Synchronize triggers, settings, and telemetry
    #[command(aliases = ["push", "pull"])]
    Sync,
    #[cfg(target_os = "linux")]
    /// Configure system permissions for hardware access
    #[command(hide = true)]
    Setup,
    /// Export triggers to a file
    Export {
        /// Destination file path
        path: Option<std::path::PathBuf>,
        /// Optional encryption password
        #[arg(short = 'p', long)]
        password: Option<String>,
        /// Skip interactive prompts
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Import triggers from a file
    Import {
        /// Source file path
        path: Option<std::path::PathBuf>,
        /// Collision resolution
        #[arg(short = 'c', long, value_enum)]
        conflict: Option<ImportConflictCli>,
        /// Optional decryption password
        #[arg(short = 'p', long)]
        password: Option<String>,
        /// Skip interactive prompts
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Generate or install shell completions
    Completions {
        #[command(subcommand)]
        action: Option<ShellCompletionAction>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ShellCompletionAction {
    Bash,
    Elvish,
    Fish,
    Powershell,
    Zsh,
    Install,
    Uninstall,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportConflictCli {
    Prompt,
    Skip,
    Overwrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchTarget {
    Daemon,
    AutoUpdate,
    Command,
}
