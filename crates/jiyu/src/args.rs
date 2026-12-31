use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "jiyu",
    version,
    about = "Stable, named HTTPS URLs for every dev server you run",
    after_help = "Getting started:\n  \
        1. Run `jiyu init` once on this machine.\n  \
        2. Start your dev servers as usual; `jiyu ls` and `jiyu open` show their URLs.\n  \
        3. When something does not work, `jiyu doctor` says what and how to fix it."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// List running dev servers and their URLs
    Ls {
        /// Also show stopped URLs and processes that got no URL
        #[arg(long)]
        all: bool,
        /// Print JSON
        #[arg(long, conflicts_with = "all")]
        json: bool,
    },
    /// Open the URL of the dev server in the current worktree in the browser
    Open,
    /// Follow URLs and problems as they come and go
    Watch,
    /// Print the URL of the dev server in the current worktree
    Url {
        /// Print every running URL in the current worktree
        #[arg(long)]
        all: bool,
        #[arg(
            long,
            value_name = "SECONDS",
            num_args = 0..=1,
            default_missing_value = "10",
            help = "Wait for a running URL here, 10 seconds unless given"
        )]
        wait: Option<u64>,
    },
    /// Check what works and what does not, and how to fix it
    Doctor {
        /// Fix what can be fixed, asking before each step
        #[arg(long)]
        fix: bool,
        /// With --fix, accept every recommended fix without asking
        #[arg(long, requires = "fix")]
        yes: bool,
        /// Print JSON
        #[arg(long, conflicts_with = "fix")]
        json: bool,
    },
    /// Set up this machine once: trust the CA and start jiyu at login
    Init {
        /// Accept every recommended choice without asking
        #[arg(long)]
        yes: bool,
    },
    #[command(about = "Approve this project's jiyu.toml; not part of setting up the machine")]
    Setup,
    /// Tie a port to this directory, for a dev server jiyu cannot see by itself
    Register {
        /// The port; without it, the ties made so far are listed
        #[arg(value_parser = dev_server_port())]
        port: Option<u16>,
        /// Print the list as JSON
        #[arg(long, conflicts_with = "port")]
        json: bool,
    },
    /// Untie a port from this directory
    Unregister {
        /// The port; without it, the one tied here
        #[arg(value_parser = dev_server_port())]
        port: Option<u16>,
        /// Untie every port tied to this directory
        #[arg(long, conflicts_with = "port")]
        all: bool,
    },
    /// Show the ports held for unified origins and what uses them
    Port {
        /// Take this port from the process listening on it, after asking
        #[arg(long, value_name = "PORT", value_parser = dev_server_port())]
        take: Option<u16>,
    },
    /// Start a browser of jiyu's own, where the API domains an approved
    /// jiyu.toml declares are intercepted
    Browser {
        /// The URL to open; this worktree's by default
        url: Option<String>,
    },
    /// Show the requests jiyu thinks the browser refused by CORS, and why
    Cors,
    /// Show what the daemon wrote
    Logs {
        /// Keep showing what it writes next
        #[arg(short, long)]
        follow: bool,
        /// How many lines of the end to show first
        #[arg(short = 'n', long)]
        lines: Option<usize>,
    },
    /// Take back what `jiyu init` set up on this machine
    Uninstall {
        /// Accept every recommended choice without asking
        #[arg(long)]
        yes: bool,
    },
    #[command(about = "Update jiyu to the latest release, when the install script put it here")]
    SelfUpdate,
    #[command(
        hide = true,
        about = "Check a release archive against its Sigstore bundle as `jiyu self-update` does; run by the release workflow"
    )]
    VerifyRelease {
        tag: String,
        archive: std::path::PathBuf,
        bundle: std::path::PathBuf,
    },
    /// Trust jiyu's root CA in the OS trust store
    Trust {
        /// Make a new CA first, for one made by an older jiyu that vouches
        /// for more names than jiyu uses
        #[arg(long)]
        renew: bool,
    },
    /// Take jiyu's root CA out of the OS trust store; `jiyu trust` puts it back
    Untrust,
    /// Print jiyu's root CA certificate, to trust it on another device
    CaCert {
        /// The CA of the names shared on the local network instead, for the
        /// devices that open them
        #[arg(long)]
        lan: bool,
    },
    /// Print shell code that sets the CA variables for SSR runtimes
    CaEnv {
        /// zsh, bash, or fish; the login shell by default
        #[arg(long)]
        shell: Option<crate::ssr::Shell>,
    },
    /// Run a command with the CA variables for SSR runtimes set
    Run {
        /// The command, after `--`
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// Write jiyu's names into /etc/hosts, where nothing else resolves them
    Hosts {
        #[command(subcommand)]
        command: HostsCommand,
    },
    #[command(
        about = "Manage the resident daemon",
        after_help = "`jiyu daemon status` says whether it runs; `jiyu doctor` checks it along with everything else."
    )]
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    /// Print the permission to notify; run from jiyu.app by `jiyu init`
    #[command(hide = true)]
    NotificationPermission {
        /// Ask the user first if macOS has not yet
        #[arg(long)]
        request: bool,
    },
}

#[derive(Subcommand)]
pub enum HostsCommand {
    /// Add the names jiyu has given out that /etc/hosts does not have yet
    Add,
    /// Take every line jiyu added out of /etc/hosts
    Remove,
}

#[derive(Subcommand)]
pub enum DaemonCommand {
    /// Run the daemon in the foreground
    Run,
    /// Start the daemon set up by `jiyu init`
    Start,
    /// Stop the daemon; it still starts at the next login
    Stop,
    #[command(about = "Say whether the daemon runs, how it was started, its pid, version and log")]
    Status,
    /// Load the `LaunchAgent` again, so launchd opens ports 80 and 443 for
    /// the daemon it starts; run by launchd for the daemon itself
    #[command(hide = true)]
    Reload,
}

fn dev_server_port() -> clap::builder::RangedI64ValueParser<u16> {
    clap::value_parser!(u16).range(1..)
}
