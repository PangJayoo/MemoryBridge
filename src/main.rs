use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use memorybridge::{
    config::{self, Agent, Config},
    hooks, mcp,
    service::{self, Message},
    store::Store,
};
use serde_json::json;
use std::{
    io::{self, Read},
    path::PathBuf,
};

#[derive(Parser)]
#[command(version, about = "Local agent memory exchange, without model calls")]
struct Cli {
    /// Dedicated state directory (config.json, private socket and database).
    #[arg(long, global = true, env = "MEMORYBRIDGE_HOME")]
    home: Option<PathBuf>,
    #[command(subcommand)]
    action: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Prepare one workspace. Use --dry-run to inspect without creating files.
    Init {
        /// Index registered native profiles together. Defaults to the user's home for clients.
        #[arg(long)]
        library: bool,
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long, default_value = "local")]
        project: String,
        /// Allowed readers. Without --source, discover only sources bound to this project.
        #[arg(long, value_delimiter = ',')]
        share: Vec<Agent>,
        /// Explicit source binding, repeatable. Example: --source dsh=/path/to/project-notes
        #[arg(long = "source")]
        sources: Vec<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Print a Codex hook fragment for review. Does not edit the host.
    CodexHooks,
    /// Report default paths without reading any memory body.
    Discover,
    /// Validate the configuration and report the enabled source/profile bindings.
    Doctor,
    /// Transactionally ingest all configured sources once.
    Sync,
    /// Watch selected roots and serve private local hook requests in the foreground.
    Serve,
    Ping,
    Stop,
    /// Per-source health, counters and conflicts. No user prompts or memory text.
    Status,
    /// Read a host-specific hook payload from stdin; always fail open.
    Hook {
        agent: Agent,
    },
    /// Project-gated desktop integration with bounded on-demand startup.
    DesktopHook {
        agent: Agent,
    },
    /// Send one normalized request on stdin and show budget counters.
    Recall,
    /// Preview a JSON request against a synced index, without a service or a receipt.
    Preview,
    Search {
        #[arg(long)]
        agent: Agent,
        #[arg(long, default_value = ".")]
        cwd: PathBuf,
        query: String,
    },
    Get {
        #[arg(long)]
        agent: Agent,
        #[arg(long, default_value = ".")]
        cwd: PathBuf,
        id: i64,
        #[arg(long, default_value_t = 1)]
        page: usize,
    },
    /// Read-only MCP server, bound to a fixed project and host.
    Mcp {
        #[arg(long)]
        agent: Agent,
        #[arg(long, default_value = ".")]
        cwd: PathBuf,
    },
    /// Owner only: examine suspect rewrites and same-topic conflicts.
    Review {
        #[arg(long)]
        project: String,
    },
    /// Owner only: confirm a suspect or resolve a topic in favor of this fact.
    Accept {
        #[arg(long)]
        project: String,
        id: i64,
    },
    /// Owner only: retract a public fact and tombstone its known content.
    Forget {
        #[arg(long)]
        project: String,
        id: i64,
    },
}
fn main() -> Result<()> {
    let cli = Cli::parse();
    let home = match cli.home {
        Some(path) => path,
        None => config::default_home()?,
    };
    #[cfg(target_os = "macos")]
    let home = memorybridge::desktop::packaged::legacy_home(home);
    match cli.action {
        Command::Init {
            library,
            root,
            project,
            share,
            sources,
            dry_run,
        } => {
            let root = match root {
                Some(path) => path,
                None if library => config::default_home()?
                    .parent()
                    .context("home unavailable")?
                    .to_owned(),
                None => PathBuf::from("."),
            };
            let cfg = if library {
                memorybridge::setup::library(project, &root, share, sources)?
            } else {
                memorybridge::setup::prepare(project, &root, share, sources)?
            };
            let mut expanded = cfg.clone();
            expanded.expand(&home)?;
            if dry_run {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&memorybridge::setup::preview(&expanded))?
                );
            } else {
                println!("{}", config::init(&home, &cfg)?.display());
            }
        }
        Command::CodexHooks => println!(
            "{}",
            serde_json::to_string_pretty(&memorybridge::setup::hook_config(&home)?)?
        ),
        Command::Discover => println!(
            "{}",
            serde_json::to_string_pretty(&memorybridge::setup::discover()?)?
        ),
        Command::Serve => service::serve(&home)?,
        Command::Hook { agent } => println!("{}", hooks::invoke(&home, agent, io::stdin().lock())),
        Command::DesktopHook { agent } => println!(
            "{}",
            memorybridge::desktop::invoke(&home, agent, io::stdin().lock())
        ),
        Command::Ping | Command::Stop | Command::Recall => {
            let msg = match cli.action {
                Command::Ping => Message::Ping,
                Command::Stop => Message::Stop,
                _ => Message::Recall {
                    request: serde_json::from_reader(io::stdin().lock().take(256 * 1024))?,
                },
            };
            println!("{}", serde_json::to_string(&service::call(&home, &msg)?)?);
        }
        Command::Mcp { agent, cwd } => mcp::serve(&home, agent, &cwd.canonicalize()?)?,
        cmd => {
            let cfg = Config::load(&home)?;
            if matches!(cmd, Command::Doctor) {
                let bindings = cfg
                    .projects
                    .iter()
                    .map(|p| {
                        let sources = p
                            .sources
                            .iter()
                            .map(|s| {
                                json!({"id":s.id,"agent":s.agent,"path_present":if memorybridge::native::legacy(s) {s.path.is_file()} else {s.path.is_dir()},
                        "canonical":s.path.canonicalize().ok().as_ref()==Some(&s.path)})
                            })
                            .collect::<Vec<_>>();
                        json!({"project":p.id,"targets":p.targets,"sources":sources})
                    })
                    .collect::<Vec<_>>();
                println!("{}", json!({"valid":true,"bindings":bindings}));
                return Ok(());
            }
            let mut store = Store::open(&home)?;
            let project = |id: &str| {
                cfg.projects
                    .iter()
                    .find(|p| p.id == id)
                    .context("unknown project")
            };
            match cmd {
                Command::Preview => {
                    let mut req: memorybridge::recall::Request =
                        serde_json::from_reader(io::stdin().lock().take(256 * 1024))?;
                    req.action = memorybridge::recall::Action::Preview;
                    println!("{}", serde_json::to_string(&store.recall(&cfg, &req)?)?);
                }
                Command::Sync => {
                    let report = store.sync(&cfg)?;
                    println!("{}", serde_json::to_string(&report)?);
                    ensure!(report.unavailable == 0, "some sources are unavailable");
                }
                Command::Status => {
                    println!("{}", serde_json::to_string_pretty(&store.status(&cfg)?)?)
                }
                Command::Search { agent, cwd, query } => {
                    print!("{}", store.lookup(&cfg, &cwd, agent, &query, None, 1)?)
                }
                Command::Get {
                    agent,
                    cwd,
                    id,
                    page,
                } => print!("{}", store.lookup(&cfg, &cwd, agent, "", Some(id), page)?),
                Command::Review { project: id } => {
                    store.require_synced(&cfg)?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&store.review(project(&id)?)?)?
                    );
                }
                Command::Accept { project: name, id } => {
                    store.require_synced(&cfg)?;
                    store.accept(project(&name)?, id)?;
                    println!("{}", json!({"accepted":id}));
                }
                Command::Forget { project: name, id } => {
                    store.require_synced(&cfg)?;
                    store.forget(&project(&name)?.key(), id)?;
                    println!("{}", json!({"withdrawn":id}));
                }
                _ => unreachable!(),
            }
        }
    }
    Ok(())
}
