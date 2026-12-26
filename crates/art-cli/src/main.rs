use std::{fs, path::PathBuf};

use anyhow::{Context, Result, bail};
use art_core::{ArtPaths, ClientKind, SpaceId, ensure_private_dir};
use art_mcp::{ArtLegacyMcpServer, ArtV2McpServer, serve_stdio};
use art_store::{ConsolidateRequest, SpaceStore};
use clap::{Parser, Subcommand};
use serde_json::json;

#[derive(Debug, Parser)]
#[command(name = "art", version, about = "ART v2.0 — Space-First local brain for coding agents")]
struct Cli {
    /// Explicit ART home directory (defaults to `ART_HOME` env or ~/.across).
    #[arg(long, global = true)]
    home: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Initialize ART v2.0 home layout and default personal space.
    Init {
        #[arg(long)]
        confirm: bool,
    },
    /// Run stdio MCP server (Mode A: --space + --client; Mode B legacy: --agent).
    Mcp {
        #[command(subcommand)]
        action: McpCommands,
    },
    /// Inspect health of a Space or legacy Agent binding.
    Doctor {
        #[arg(long)]
        space: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Deterministic consolidation (shares kernel with MCP `art_consolidate`).
    Dream {
        #[arg(long, default_value = "personal")]
        space: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        apply: bool,
    },
    /// Manage Spaces under `<ART_HOME>/spaces`.
    Space {
        #[command(subcommand)]
        action: SpaceCommands,
    },
}

#[derive(Debug, Subcommand)]
enum McpCommands {
    Serve {
        /// v2 Mode A Space ID (e.g. personal).
        #[arg(long)]
        space: Option<String>,
        /// v2 Mode A writer client label (e.g. antigravity, codex, dsh).
        #[arg(long)]
        client: Option<String>,
        /// Legacy Mode B Agent ID (e.g. financial-pa).
        #[arg(long)]
        agent: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum SpaceCommands {
    List,
}

fn resolve_home(explicit: Option<PathBuf>) -> Result<ArtPaths> {
    let root = if let Some(path) = explicit {
        path
    } else if let Ok(env_home) = std::env::var("ART_HOME")
        && !env_home.trim().is_empty()
    {
        PathBuf::from(env_home)
    } else {
        let home = std::env::var("HOME").context("HOME not set and --home/ART_HOME missing")?;
        PathBuf::from(home).join(".across")
    };
    Ok(ArtPaths::new(root)?)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    let paths = resolve_home(cli.home)?;

    match cli.command {
        Commands::Init { confirm } => {
            if !confirm {
                bail!("refusing init without --confirm");
            }
            ensure_private_dir(&paths.config_dir())?;
            ensure_private_dir(&paths.spaces_dir())?;
            let cfg_file = paths.config_file();
            if !cfg_file.exists() {
                let cfg = json!({
                    "schema": "art.config.v2",
                    "home": paths.root(),
                    "default_space": "personal",
                    "project_aliases": {}
                });
                fs::write(&cfg_file, serde_json::to_vec_pretty(&cfg)?)?;
            }
            let personal = SpaceId::parse("personal")?;
            let _ = SpaceStore::open(&paths, personal)?;
            println!("Initialized ART v2.0 at {}", paths.root().display());
        }
        Commands::Mcp {
            action: McpCommands::Serve {
                space,
                client,
                agent,
            },
        } => match (space, client, agent) {
            (Some(space_raw), Some(client_raw), None) => {
                let sid = SpaceId::parse(&space_raw)?;
                let ck = ClientKind::parse(&client_raw)?;
                let server = ArtV2McpServer::open(&paths, sid, ck)?;
                let shutting_down = server.shutting_down();
                serve_stdio(server, shutting_down).await?;
            }
            (None, None, Some(agent_raw)) => {
                let server = ArtLegacyMcpServer::open(&paths, &agent_raw)?;
                let shutting_down = server.shutting_down();
                serve_stdio(server, shutting_down).await?;
            }
            _ => bail!("specify either (--space <id> --client <name>) or (--agent <id>)"),
        },
        Commands::Doctor {
            space,
            agent,
            json: as_json,
        } => {
            let sid_raw = space.or(agent).unwrap_or_else(|| "personal".into());
            let sid = SpaceId::parse(&art_core::normalize_project_slug(&sid_raw))?;
            let store = SpaceStore::open(&paths, sid)?;
            let health = store.health()?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&health)?);
            } else {
                println!(
                    "space={} integrity_ok={} memories={} bullets={} docs={} vectors={}",
                    health.space_id,
                    health.integrity_ok,
                    health.memory_count,
                    health.bullet_count,
                    health.doc_count,
                    health.vector_status
                );
            }
        }
        Commands::Dream {
            space,
            project,
            apply,
        } => {
            let sid = SpaceId::parse(&space)?;
            let store = SpaceStore::open(&paths, sid)?;
            let res = store.consolidate(ConsolidateRequest {
                project,
                apply,
                add_relations: Vec::new(),
            })?;
            println!("{}", serde_json::to_string_pretty(&res)?);
        }
        Commands::Space {
            action: SpaceCommands::List,
        } => {
            let mut names = Vec::new();
            if paths.spaces_dir().is_dir() {
                for entry in fs::read_dir(paths.spaces_dir())? {
                    let entry = entry?;
                    if entry.path().join("art.sqlite3").is_file()
                        && let Some(n) = entry.file_name().to_str()
                    {
                        names.push(n.to_owned());
                    }
                }
            }
            names.sort();
            println!("{}", serde_json::to_string_pretty(&names)?);
        }
    }
    Ok(())
}
