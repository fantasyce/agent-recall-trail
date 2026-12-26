use std::{collections::BTreeSet, fs, path::PathBuf};

use anyhow::{Context, Result, bail};
use art_core::{AnchorKind, ArtPaths, ClientKind, SourceAnchor, SpaceId, ensure_private_dir};
use art_mcp::{ArtLegacyMcpServer, ArtV2McpServer, serve_stdio};
use art_store::{
    ConsolidateRequest, MigrateOptions, PrefetchRequest, RollbackOptions, SpaceStore,
    check_git_objects, migrate_v2, prefetch, probe_anchors_in_cwd, rollback_v2,
};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::json;

#[derive(Debug, Parser)]
#[command(
    name = "art",
    version,
    about = "ART v2.0 — Space-First local brain for coding agents"
)]
struct Cli {
    /// Explicit ART home directory (defaults to `ART_HOME` env or ~/.across).
    #[arg(long, global = true)]
    home: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PrefetchFormat {
    CodexHook,
    Markdown,
    Json,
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
    /// Zero-Jieba, read-only `SessionStart` context prefetch.
    Prefetch {
        #[arg(long, default_value = "personal")]
        space: String,
        #[arg(long)]
        cwd: PathBuf,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, default_value_t = 600)]
        budget: usize,
        #[arg(long, value_enum, default_value_t = PrefetchFormat::CodexHook)]
        format: PrefetchFormat,
    },
    /// Manage incremental vector embeddings for a Space.
    Vector {
        #[command(subcommand)]
        action: VectorCommands,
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
        #[arg(long)]
        check_anchors: bool,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        reindex_vectors: bool,
    },
    /// Manage Spaces under `<ART_HOME>/spaces`.
    Space {
        #[command(subcommand)]
        action: SpaceCommands,
    },
    /// Lossless v0.4.0 → v2.0 migration and byte-exact rollback.
    MigrateV2 {
        #[arg(long)]
        from: Option<PathBuf>,
        #[arg(long)]
        to: Option<PathBuf>,
        /// Active binary path to back up/restore (defaults to ~/.local/bin/art).
        #[arg(long)]
        binary: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        confirm: bool,
        /// Roll back to a verified v0.4.0 backup directory.
        #[arg(long)]
        rollback: Option<PathBuf>,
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
enum VectorCommands {
    Reindex {
        #[arg(long, default_value = "personal")]
        space: String,
        #[arg(long)]
        project: Option<String>,
    },
    Status {
        #[arg(long, default_value = "personal")]
        space: String,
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

fn default_binary_path() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".local/bin/art"))
}

/// Synchronous `main()` so `art prefetch` cold start avoids Tokio runtime & tracing setup.
fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = resolve_home(cli.home)?;

    match cli.command {
        Commands::Prefetch {
            space,
            cwd,
            project,
            budget,
            format,
        } => {
            let sid = SpaceId::parse(&space)?;
            let res = prefetch(&PrefetchRequest {
                paths: &paths,
                space_id: sid,
                cwd: &cwd,
                explicit_project: project.as_deref(),
                budget_tokens: budget,
            })?;
            match format {
                PrefetchFormat::CodexHook => {
                    println!("{}", serde_json::to_string(&res.codex_hook_json)?);
                }
                PrefetchFormat::Markdown => {
                    if !res.markdown.is_empty() {
                        println!("{}", res.markdown);
                    }
                }
                PrefetchFormat::Json => println!("{}", serde_json::to_string_pretty(&res)?),
            }
        }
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
            action:
                McpCommands::Serve {
                    space,
                    client,
                    agent,
                },
        } => {
            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
                )
                .init();
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            rt.block_on(async move {
                match (space, client, agent) {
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
                }
                Ok::<(), anyhow::Error>(())
            })?;
        }
        Commands::Vector { action } => match action {
            VectorCommands::Reindex { space, project } => {
                let sid = SpaceId::parse(&space)?;
                let store = SpaceStore::open(&paths, sid)?;
                let res = store.reindex_vectors(project.as_deref())?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
            VectorCommands::Status { space } => {
                let sid = SpaceId::parse(&space)?;
                let store = SpaceStore::open(&paths, sid)?;
                let health = store.health()?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "space_id": health.space_id,
                        "vector_status": health.vector_status,
                        "embedding_configured": store.has_embedding_provider(),
                    }))?
                );
            }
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
            check_anchors,
            cwd,
            reindex_vectors,
        } => {
            let sid = SpaceId::parse(&space)?;
            let store = SpaceStore::open(&paths, sid)?;
            let res = store.consolidate(ConsolidateRequest {
                project: project.clone(),
                apply,
                add_relations: Vec::new(),
            })?;
            let mut out = serde_json::to_value(&res)?;
            if check_anchors {
                let anchor_report = run_anchor_audit(&store, cwd.as_deref())?;
                out["anchor_audit"] = anchor_report;
            }
            if reindex_vectors && store.has_embedding_provider() {
                let vec_res = store.reindex_vectors(project.as_deref())?;
                out["vector_reindex"] = serde_json::to_value(vec_res)?;
            }
            println!("{}", serde_json::to_string_pretty(&out)?);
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
        Commands::MigrateV2 {
            from,
            to,
            binary,
            dry_run,
            confirm,
            rollback,
        } => {
            let bin = binary.or_else(default_binary_path);
            if let Some(backup_dir) = rollback {
                let target_home = to.or(from).unwrap_or_else(|| paths.root().to_path_buf());
                let rep = rollback_v2(&RollbackOptions {
                    backup_dir,
                    target_home,
                    binary_path: bin,
                    confirm,
                })?;
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                let from_home = from.unwrap_or_else(|| paths.root().to_path_buf());
                let to_home = to.unwrap_or_else(|| from_home.clone());
                let rep = migrate_v2(&MigrateOptions {
                    from_home,
                    to_home,
                    binary_path: bin,
                    dry_run,
                    confirm,
                })?;
                println!("{}", serde_json::to_string_pretty(&rep)?);
            }
        }
    }
    Ok(())
}

fn run_anchor_audit(
    store: &SpaceStore,
    cwd: Option<&std::path::Path>,
) -> Result<serde_json::Value> {
    let raw = store.raw_conn();
    let guard = raw
        .lock()
        .map_err(|_| anyhow::anyhow!("connection mutex poisoned"))?;
    let mut anchors = Vec::new();
    for sql in [
        "SELECT anchors_json FROM memories WHERE status='active'",
        "SELECT anchors_json FROM playbook_bullets WHERE status='active'",
    ] {
        let mut stmt = guard.prepare(sql)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for r in rows {
            let parsed: Vec<SourceAnchor> = serde_json::from_str(&r?).unwrap_or_default();
            anchors.extend(parsed);
        }
    }
    drop(guard);

    let file_checks = cwd.map_or_else(Vec::new, |c| probe_anchors_in_cwd(&anchors, c));
    let git_objs: Vec<String> = anchors
        .iter()
        .filter(|a| a.kind == AnchorKind::GitObject)
        .map(|a| a.locator.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let git_checks = cwd.map_or_else(Default::default, |c| check_git_objects(c, &git_objs));
    Ok(json!({
        "file_checks": file_checks,
        "git_checks": git_checks,
    }))
}
