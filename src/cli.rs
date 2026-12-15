use std::process::ExitCode;
use std::time::Duration;

use crate::sync::{self, Opts, SyncOp, info, render, report};
use crate::{doctor, hooks};
use anyhow::Result;
use clap::{Parser, Subcommand};
use serde::Serialize;

#[derive(Debug, Parser)]
#[command(
    name = "comb",
    version,
    about = "Sync coding-agent memories through a git vault"
)]
pub struct Cli {
    /// Show what would be done without writing anything
    #[arg(long, global = true)]
    pub dry_run: bool,
    /// Machine-readable JSON output
    #[arg(long, global = true)]
    pub json: bool,
    /// Project id (overrides detection from the current directory)
    #[arg(long, global = true, value_name = "ID")]
    pub project: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Initialize or clone the vault
    Init {
        #[arg(long, value_name = "URL")]
        vault: Option<String>,
    },
    /// Link the current directory to a project
    Link {
        name: Option<String>,
        #[arg(long)]
        global: bool,
    },
    /// List known projects
    Ls,
    /// Fetch the vault and render memories locally
    Pull {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        quiet: bool,
        /// Network timeout in seconds
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// Collect local memories and push them to the vault
    Push {
        #[arg(short, long)]
        message: Option<String>,
        #[arg(long)]
        if_changed: bool,
        #[arg(long)]
        background: bool,
    },
    /// Pull then push
    Sync,
    /// Show sync status
    Status,
    /// Show differences between local memory and the vault
    Diff,
    /// Render vault memories into agent files
    Render {
        agent: Option<String>,
        #[arg(long)]
        force: bool,
    },
    /// Manage Claude Code hooks
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },
    /// Run diagnostics
    Doctor,
}

#[derive(Debug, Subcommand)]
pub enum HooksAction {
    /// Install the hooks
    Install,
    /// Remove the hooks
    Uninstall,
    /// Show hook status
    Status,
}

pub fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    dispatch(cli)
}

const CONFLICT: u8 = 2;

fn emit<T: Serialize>(json: bool, value: &T, human: impl FnOnce(&T)) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(value)?);
    } else {
        human(value);
    }
    Ok(())
}

fn sync_cmd(op: SyncOp, opts: &Opts) -> Result<ExitCode> {
    let r = sync::run(op.clone(), opts)?;
    let (quiet, dry) = (opts.quiet, opts.dry_run);
    emit(opts.json, &r, |r| report::sync(&op, r, quiet, dry))?;
    Ok(if r.conflicts.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(CONFLICT)
    })
}

fn hooks_cmd(action: HooksAction, opts: &Opts) -> Result<()> {
    let home = ::dirs::home_dir().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
    let dry = if opts.dry_run { "(simulation) " } else { "" };
    match action {
        HooksAction::Install => {
            let bin = std::env::current_exe()?;
            let bin = bin.canonicalize().unwrap_or(bin);
            let changed = hooks::install(&home, &bin, opts.dry_run)?;
            println!(
                "{dry}{}",
                if changed {
                    "hooks installés"
                } else {
                    "hooks déjà installés"
                }
            );
        }
        HooksAction::Uninstall => {
            let changed = hooks::uninstall(&home, opts.dry_run)?;
            println!(
                "{dry}{}",
                if changed {
                    "hooks retirés"
                } else {
                    "aucun hook comb à retirer"
                }
            );
        }
        HooksAction::Status => emit(opts.json, &hooks::status(&home)?, hooks::print_status)?,
    }
    Ok(())
}

fn dispatch(cli: Cli) -> Result<ExitCode> {
    let mut opts = Opts {
        dry_run: cli.dry_run,
        json: cli.json,
        project: cli.project,
        ..Default::default()
    };
    let json = opts.json;
    match cli.command {
        Command::Init { vault } => {
            emit(json, &info::init(&opts, vault.as_deref())?, report::init)?;
        }
        Command::Link { name, global } => {
            emit(
                json,
                &info::link(&opts, name.as_deref(), global)?,
                report::link,
            )?;
        }
        Command::Ls => emit(json, &info::ls(&opts)?, |p| report::ls(p))?,
        Command::Pull {
            agent,
            quiet,
            timeout,
        } => {
            opts.agent = agent;
            opts.quiet = quiet;
            opts.hook = quiet;
            opts.timeout = timeout.map(Duration::from_secs);
            let r = sync_cmd(SyncOp::Pull, &opts);
            if quiet {
                // Hook mode: never fail the session (conflicts stay a stderr warning).
                return Ok(match r {
                    Ok(_) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("comb: {e:#}");
                        ExitCode::SUCCESS
                    }
                });
            }
            return r;
        }
        Command::Push {
            message,
            if_changed,
            background,
        } => {
            if background && !opts.dry_run {
                // SessionEnd hook: never fail the session.
                if let Err(e) = sync::spawn_background() {
                    eprintln!("comb: {e:#}");
                }
                return Ok(ExitCode::SUCCESS);
            }
            opts.hook = if_changed;
            return sync_cmd(
                SyncOp::Push {
                    if_changed,
                    message,
                },
                &opts,
            );
        }
        Command::Sync => return sync_cmd(SyncOp::Sync, &opts),
        Command::Status => {
            let r = info::status(&opts)?;
            emit(json, &r, report::status)?;
            if !r.conflicts.is_empty() {
                return Ok(ExitCode::from(CONFLICT));
            }
        }
        Command::Diff => emit(json, &info::diff(&opts)?, |d| report::diff(d))?,
        Command::Render { agent, force } => {
            opts.agent = agent;
            emit(json, &render::run(&opts, force)?, |r| {
                for w in &r.warnings {
                    eprintln!("comb : avertissement : {w}");
                }
                for k in &r.kept {
                    eprintln!("comb : modification locale conservée : {k} (--force pour écraser)");
                }
                println!("{} fichiers rendus", r.rendered.len());
                for p in &r.rendered {
                    println!("  {}", p.display());
                }
            })?;
        }
        Command::Hooks { action } => hooks_cmd(action, &opts)?,
        Command::Doctor => {
            let checks = doctor::run(&opts)?;
            emit(json, &checks, |c| doctor::print(c))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}
