mod config;
#[cfg(any(target_os = "linux", test))]
mod diagnostics;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", test))]
mod mountinfo;

use clap::{Parser, Subcommand};
use config::Config;
use serde_json::json;
use std::{fs, path::PathBuf, process::ExitCode};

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
    /// Print a JSON document for validation or diagnostics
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
fn diagnose(cli: &Cli, config: &Config) -> Result<u8, String> {
    use diagnostics::State;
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
    let ok = reports.iter().all(|r| r.state == State::Matched);
    if cli.json {
        println!("{}", json!({"ok":ok, "mounts":reports}));
    } else {
        for r in &reports {
            if matches!(cli.command, Command::Check) && r.state == State::Matched {
                continue;
            }
            println!("{}  {}  {:?}  {}", r.name, r.path, r.state, r.detail);
            if matches!(cli.command, Command::Doctor) {
                println!(
                    "  expected  {}  UUID={}",
                    r.expected_filesystem, r.expected_uuid
                );
                let mode = match r.read_only {
                    Some(true) => "ro",
                    Some(false) => "rw",
                    None => "-",
                };
                println!(
                    "  observed  {}  device={}  mode={mode}",
                    r.filesystem.unwrap_or("-"),
                    r.device.unwrap_or("-")
                );
            }
        }
    }
    Ok(u8::from(!ok))
}
