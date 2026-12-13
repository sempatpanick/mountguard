mod config;
#[cfg(any(target_os = "linux", test))]
mod diagnostics;
#[cfg(any(target_os = "linux", test))]
mod discord;
#[cfg(any(target_os = "linux", test))]
mod events;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", test))]
mod mountinfo;
#[cfg(any(target_os = "linux", test))]
mod watch;

use clap::{Parser, Subcommand};
use config::Config;
use serde_json::json;
use std::{fs, num::NonZeroU32, path::PathBuf, process::ExitCode};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Configuration file to read
    #[arg(
        short,
        long,
        global = true,
        default_value = "/etc/mountguard/config.toml"
    )]
    config: PathBuf,
    /// Print JSON (one document per event for watch)
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print an example TOML configuration to stdout
    Init,
    /// Validate a configuration without accessing storage
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Show one line per configured mount
    Status,
    /// Check all mounts, printing only issues in text mode
    Check,
    /// Include expected identity and observed mount metadata
    Doctor,
    /// Monitor mounts in the foreground and report changes
    Watch {
        /// Maximum seconds between inspections without a mount or device event
        #[arg(long, default_value = "10")]
        interval: NonZeroU32,
        /// Stop after this many inspections, including unchanged results
        #[arg(long)]
        count: Option<NonZeroU32>,
        /// Append transitions to events.jsonl in this existing directory
        #[arg(long)]
        history_dir: Option<PathBuf>,
        /// Read the Discord webhook from a private file and send alerts
        #[arg(long, env = "MOUNTGUARD_DISCORD_WEBHOOK_FILE")]
        discord_webhook_file: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    Validate,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            if cli.json {
                println!("{}", json!({"error": error}));
            } else {
                eprintln!("mountguard: {error}");
            }
            ExitCode::from(2)
        }
    }
}

fn run(cli: &Cli) -> Result<u8, String> {
    if matches!(cli.command, Command::Init) {
        if cli.json {
            return Err("init produces TOML, remove --json".into());
        }
        print!("{}", include_str!("../examples/mountguard.toml"));
        return Ok(0);
    }
    let input =
        fs::read_to_string(&cli.config).map_err(|e| format!("{}: {e}", cli.config.display()))?;
    let config = Config::parse(&input)?;
    if matches!(cli.command, Command::Config { .. }) {
        let count = config.mounts.len();
        if cli.json {
            println!("{}", json!({"valid":true, "mounts":count}));
        } else {
            println!("Configuration valid ({count} configured)");
        }
        return Ok(0);
    }
    diagnose(cli, &config)
}

#[cfg(not(target_os = "linux"))]
fn diagnose(_: &Cli, _: &Config) -> Result<u8, String> {
    Err(
        "live diagnostics require Linux. Use 'config validate' to check the file on this platform"
            .into(),
    )
}

#[cfg(target_os = "linux")]
fn snapshot(config: &Config) -> Result<Vec<diagnostics::Report<'_>>, String> {
    let snapshot = linux::table()?;
    let entries = mountinfo::parse(&snapshot)?;
    let reports: Vec<_> = config
        .mounts
        .iter()
        .map(|m| diagnostics::inspect(m, &entries, linux::identify))
        .collect();
    if snapshot != linux::table()? {
        return Err("mount table changed during inspection, retry the check".into());
    }
    Ok(reports)
}

#[cfg(target_os = "linux")]
fn diagnose(cli: &Cli, config: &Config) -> Result<u8, String> {
    use std::io::{self, Write};
    if let Command::Watch {
        interval,
        count,
        history_dir,
        discord_webhook_file,
    } = &cli.command
    {
        let mut events =
            events::Monitor::new(history_dir.as_deref(), discord_webhook_file.as_deref());
        let mut changes = linux::Changes::new();
        return watch::poll(
            *count,
            || snapshot(config),
            || changes.wait(std::time::Duration::from_secs(interval.get().into())),
            |event| {
                events.observe(event);
                match event {
                    Ok(reports) => print_reports(cli, reports),
                    Err(error) if cli.json => println!("{}", json!({"error":error})),
                    Err(error) => eprintln!("mountguard: {error}"),
                }
                io::stdout().flush().map_err(|e| e.to_string())
            },
        );
    }
    let reports = snapshot(config)?;
    print_reports(cli, &reports);
    Ok(watch::exit_code(&reports))
}

#[cfg(target_os = "linux")]
fn print_reports(cli: &Cli, reports: &[diagnostics::Report<'_>]) {
    use diagnostics::State;
    if cli.json {
        let ok = watch::exit_code(reports) == 0;
        println!("{}", json!({"ok":ok, "mounts":reports}));
    } else {
        for r in reports {
            if matches!(cli.command, Command::Check) && r.state == State::Matched {
                continue;
            }
            println!("{}  {}  {:?}  {}", r.name, r.path, r.state, r.detail);
            if matches!(cli.command, Command::Doctor) {
                println!(
                    "  expected  {}  UUID={}",
                    r.expected_filesystem, r.expected_uuid
                );
            }
            if matches!(cli.command, Command::Doctor | Command::Watch { .. }) {
                let mode = match r.read_only {
                    Some(true) => "ro",
                    Some(false) => "rw",
                    None => "-",
                };
                println!(
                    "  observed  {}  device={}  mode={mode}",
                    r.filesystem.as_deref().unwrap_or("-"),
                    r.device.as_deref().unwrap_or("-")
                );
            }
        }
    }
}
