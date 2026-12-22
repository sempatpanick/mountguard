#[cfg(target_os = "linux")]
mod audit;
#[cfg(target_os = "linux")]
mod breaker;
mod config;
#[cfg(any(target_os = "linux", test))]
mod diagnostics;
#[cfg(any(target_os = "linux", test))]
mod discord;
#[cfg(target_os = "linux")]
mod discovery;
#[cfg(target_os = "linux")]
mod drain;
#[cfg(any(target_os = "linux", test))]
mod events;
#[cfg(target_os = "linux")]
mod handoff;
#[cfg(target_os = "linux")]
mod inspector;
#[cfg(target_os = "linux")]
mod io_probe;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", test))]
mod mountinfo;
#[cfg(target_os = "linux")]
mod orphans;
#[cfg(target_os = "linux")]
mod overlay;
#[cfg(target_os = "linux")]
mod ownership;
#[cfg(target_os = "linux")]
mod protection;
#[cfg(target_os = "linux")]
mod recovery;
#[cfg(target_os = "linux")]
mod references;
#[cfg(target_os = "linux")]
mod stale;
#[cfg(target_os = "linux")]
mod state;
mod trial;
#[cfg(any(target_os = "linux", test))]
mod watch;
#[cfg(target_os = "linux")]
mod workloads;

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
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    ProbeIo { path: PathBuf, mount_id: u64 },
    /// Handle one reference scan on a systemd connection
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    InspectReferences,
    /// Preview or release a pinned stale Docker mount tree after controller downtime
    #[cfg(target_os = "linux")]
    ReleaseOverlays(overlay::Options),
    /// Print an example TOML configuration to stdout
    Init,
    /// Print a systemd generator for temporary masks of configured conflict units
    TrialGenerator {
        /// Check the host and any staged script without executing it (Linux)
        #[arg(long)]
        check: bool,
    },
    /// Validate a configuration without accessing storage
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Inspect migration readiness without changing mounts, services or state
    Audit {
        /// Check an existing recovery service or timer for conflicts (repeatable)
        #[arg(long = "conflict-unit")]
        conflicts: Vec<String>,
    },
    /// Show one line per configured mount
    Status,
    /// Check all mounts, printing only issues in text mode
    Check,
    /// Include expected identity and observed mount metadata
    Doctor,
    /// Discover dependencies from local Docker and systemd (both by default)
    Discover {
        /// Include running Docker containers
        #[arg(long)]
        docker: bool,
        /// Include loaded systemd services
        #[arg(long)]
        systemd: bool,
    },
    /// Report suspected Docker and containerd leftovers on the host
    Orphans,
    /// Record or review one allowlisted Docker container. Signaling requires --apply.
    #[cfg(target_os = "linux")]
    Drain(drain::Options),
    /// Verify configured disk reads and application health checks
    Health,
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
        /// Read observation-only dependency labels from discover --json
        #[arg(long, env = "MOUNTGUARD_INVENTORY")]
        inventory: Option<PathBuf>,
        /// Preview service and mount recovery actions without changing them
        #[arg(long, conflicts_with_all = ["manage_services", "recover"])]
        dry_run: bool,
        /// Recover explicitly enabled missing mounts using validated fstab entries
        #[arg(long)]
        recover: bool,
        /// Permit normal unmount only for specifically enabled stale targets
        #[arg(long, requires = "recover")]
        cleanup_stale: bool,
        /// Permit guarded Docker overlay cleanup for explicitly configured mounts
        #[arg(long, requires_all = ["recover", "manage_services", "state_dir"])]
        cleanup_overlays: bool,
        /// Authorize unattended Docker drain with the matching mount policy
        #[cfg(target_os = "linux")]
        #[arg(long, value_enum, requires_all = ["recover", "manage_services", "state_dir"])]
        auto_drain: Option<config::DrainMode>,
        /// Existing private root-owned directory for persistent controller state
        #[arg(long, conflicts_with = "dry_run")]
        state_dir: Option<PathBuf>,
        /// Allow control of explicitly managed targets
        #[arg(long)]
        manage_services: bool,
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
    #[cfg(target_os = "linux")]
    if let Command::ProbeIo { path, mount_id } = &cli.command {
        return Ok(io_probe::read_marker(path, *mount_id));
    }
    if matches!(cli.command, Command::Init) {
        if cli.json {
            return Err("init produces TOML, remove --json".into());
        }
        print!("{}", include_str!("../examples/mountguard.toml"));
        return Ok(0);
    }
    #[cfg(target_os = "linux")]
    if matches!(cli.command, Command::InspectReferences) {
        return inspector::serve().map(|()| 0);
    }
    #[cfg(target_os = "linux")]
    if matches!(cli.command, Command::Orphans) {
        return orphans::report(cli.json);
    }
    let input =
        fs::read_to_string(&cli.config).map_err(|e| format!("{}: {e}", cli.config.display()))?;
    let config = Config::parse(&input)?;
    if let Command::TrialGenerator { check } = cli.command {
        if config.conflict_units.is_empty() {
            return Err("trial-generator requires conflict_units".into());
        }
        if !check {
            if cli.json {
                return Err("trial-generator produces shell script output, remove --json".into());
            }
            print!("{}", trial::script(&config));
            return Ok(0);
        }
        #[cfg(not(target_os = "linux"))]
        return Err("trial-generator --check requires Linux".into());
        #[cfg(target_os = "linux")]
        {
            let plan = trial::check(&config)?;
            if cli.json {
                println!("{}", json!(plan));
            } else {
                println!("{}", plan.description());
            }
            return Ok(0);
        }
    }
    if matches!(cli.command, Command::Config { .. }) {
        let count = config.mounts.len();
        let services = config.services.len();
        let managed = config.services.iter().filter(|s| s.manage).count();
        let recoverable = config.mounts.iter().filter(|m| m.recovery.enabled).count();
        let probes = config
            .mounts
            .iter()
            .filter(|m| m.io_timeout_secs.is_some())
            .count();
        if cli.json {
            let mut result = json!({"valid":true, "mounts":count});
            if probes > 0 {
                result["io_probes"] = json!(probes);
            }
            if recoverable > 0 {
                result["recoverable"] = json!(recoverable);
            }
            if services > 0 {
                result["services"] = json!(services);
                result["managed"] = json!(managed);
            }
            println!("{result}");
        } else {
            println!("Configuration valid ({count} configured)");
            if probes > 0 {
                println!("{probes} direct read probes configured");
            }
            if recoverable > 0 {
                println!("{recoverable} mounts eligible for recovery");
            }
            if services > 0 {
                println!("{services} service dependencies, {managed} eligible for management");
            }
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
    let mut reports: Vec<_> = config
        .mounts
        .iter()
        .map(|m| diagnostics::inspect(m, &entries, linux::identify))
        .collect();
    io_probe::check(config, &entries, &mut reports);
    // Device links can change during a slow read without changing mountinfo.
    if config.mounts.iter().any(|m| m.io_timeout_secs.is_some()) {
        use diagnostics::State;
        for (mount, report) in config.mounts.iter().zip(&reports) {
            let current = diagnostics::inspect(mount, &entries, linux::identify);
            let before = match report.state {
                State::IoError | State::IoTimeout => State::Matched,
                state => state,
            };
            if current.state != before {
                return Err("device identity changed during inspection, retry the check".into());
            }
        }
    }
    if snapshot != linux::table()? {
        return Err("mount table changed during inspection, retry the check".into());
    }
    Ok(reports)
}

#[cfg(target_os = "linux")]
fn diagnose(cli: &Cli, config: &Config) -> Result<u8, String> {
    use std::io::{self, Write};
    if let Command::ReleaseOverlays(options) = &cli.command {
        return overlay::run(config, options, cli.json);
    }
    if let Command::Drain(options) = &cli.command {
        return drain::run(config, options, cli.json);
    }
    let resolved;
    let config = if matches!(cli.command, Command::Audit { .. } | Command::Health)
        && workloads::tracked(config).is_some()
    {
        resolved = workloads::discover(config, &snapshot(config)?)?;
        &resolved
    } else {
        config
    };
    if let Command::Audit { conflicts } = &cli.command {
        return audit::run(config, conflicts, cli.json);
    }
    if matches!(cli.command, Command::Health) {
        return protection::check(config, &snapshot(config)?, cli.json);
    }
    if let Command::Discover { docker, systemd } = cli.command {
        let inventory = discovery::discover(config, docker || !systemd, systemd || !docker)?;
        if cli.json {
            println!("{}", json!(inventory));
        } else {
            for (path, targets) in inventory.mounts {
                println!("{path}  ({} dependencies)", targets.len());
                for target in targets {
                    println!("  {target}");
                }
            }
        }
        return Ok(0);
    }
    if let Command::Watch {
        interval,
        count,
        history_dir,
        discord_webhook_file,
        inventory,
        dry_run,
        manage_services,
        recover,
        state_dir,
        cleanup_stale,
        cleanup_overlays,
        auto_drain,
    } = &cli.command
    {
        if *manage_services && !config.services.iter().any(|s| s.manage) {
            return Err(
                "--manage-services requires at least one service with manage = true".into(),
            );
        }
        if *recover && !config.mounts.iter().any(|m| m.recovery.enabled) {
            return Err("--recover requires at least one enabled mount recovery policy".into());
        }
        if (*recover || *manage_services)
            && auto_drain.is_none()
            && config.mounts.iter().any(|m| m.recovery.persist_drain)
        {
            return Err("persist_drain requires matching --auto-drain and --state-dir".into());
        }
        if (*recover || *manage_services)
            && *cleanup_overlays != config.mounts.iter().any(|m| m.recovery.cleanup_overlays)
        {
            return Err("watch --cleanup-overlays must match the cleanup_overlays policy".into());
        }
        if *cleanup_stale
            && !config
                .mounts
                .iter()
                .any(|m| m.recovery.enabled && m.recovery.cleanup_stale)
        {
            return Err("--cleanup-stale requires an enabled cleanup_stale policy".into());
        }
        if state_dir.is_some() && !(*recover || *manage_services) {
            return Err("--state-dir requires --recover or --manage-services".into());
        }
        let controls_drain_group = *manage_services
            && config
                .mounts
                .iter()
                .any(|m| !m.recovery.drain_containers.is_empty());
        let _lock = if *recover || controls_drain_group || state_dir.is_some() {
            Some(recovery::lock()?)
        } else {
            None
        };
        let store = state_dir
            .as_ref()
            .map(|dir| {
                state::Store::open(
                    dir,
                    config,
                    &serde_json::to_string(config).map_err(|e| e.to_string())?,
                )
            })
            .transpose()?;
        let mut controller =
            protection::Controller::new(store.clone().filter(|_| *manage_services))?;
        let mut recovery =
            recovery::Controller::new(config, store.filter(|_| *recover), *cleanup_stale)?;
        let mut live = config.clone();
        if let Some(mode) = auto_drain {
            recovery.enable_drain(&mut live, *mode)?;
        }
        let mut verifier = protection::Verifier::default();
        let mut ready = true;
        let mut dependencies = discovery::Inventory::default();
        let mut unavailable = false;
        let mut tracker = events::Tracker::default();
        let events = events::Monitor::new(history_dir.as_deref(), discord_webhook_file.as_deref());
        let mut changes = linux::Changes::new();
        let code = watch::poll(
            *count,
            || {
                let mut reports = snapshot(config)?;
                if let Some(path) = inventory {
                    match discovery::Inventory::load(path) {
                        Ok(data) => {
                            dependencies = data;
                            unavailable = false;
                        }
                        Err(error) => {
                            if !unavailable {
                                eprintln!("mountguard: {error}, keeping previous inventory");
                            }
                            unavailable = true;
                        }
                    }
                }
                dependencies.annotate(config, &mut reports);
                Ok(reports)
            },
            |retry| {
                let period = std::time::Duration::from_secs(interval.get().into());
                changes.wait(retry.map_or(period, |d| d.min(period)));
            },
            |event| {
                events.observe(&mut tracker, event);
                match event {
                    Ok(reports) => {
                        print_reports(cli, reports);
                    }
                    Err(error) if cli.json => println!("{}", json!({"error":error})),
                    Err(error) => eprintln!("mountguard: {error}"),
                }
                io::stdout().flush().map_err(|e| e.to_string())
            },
            |sample, phase| {
                if *manage_services || *recover {
                    ownership::check(config)?;
                }
                if let Ok(reports) = sample {
                    recovery.refresh_workloads(config, &mut live, reports, &controller)?;
                }
                let config = &live;
                if *manage_services || *dry_run {
                    match sample {
                        Ok(reports) => {
                            recovery.before_services(config, reports, &mut controller, &events)?;
                            controller.update(config, reports, *dry_run, &events, &mut recovery)?;
                        }
                        Err(_) => controller.evidence.clear(),
                    }
                }
                if (*recover || *manage_services)
                    && let Ok(reports) = sample
                {
                    ready = verifier.update(config, reports, &events);
                }
                if *recover || *dry_run {
                    recovery.update(config, sample, phase, *dry_run, &events, &controller)
                } else {
                    Ok(watch::Schedule::default())
                }
            },
        )?;
        return Ok(code.max(u8::from(!ready)));
    }
    let mut reports = snapshot(config)?;
    discovery::Inventory::default().annotate(config, &mut reports);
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
            if !r.services.is_empty() {
                println!("  dependencies  {}", r.services.join(", "));
            }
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
