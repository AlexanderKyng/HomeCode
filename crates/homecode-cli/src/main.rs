use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use homecode_core::agent::parse_model_ref;
use homecode_core::auth::{AuthEntry, AuthStore};
use homecode_core::bus::BusEvent;
use homecode_core::ir::{Part, ToolStateKind};
use homecode_core::paths::AppPaths;
use homecode_core::permission::Reply;
use homecode_mobile::{MobileController, MobileSettings, relay};
use homecode_session::SessionEngine;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "homecode",
    version,
    about = "HomeCode: fast, local-first AI coding agent in Rust"
)]
struct Cli {
    /// Workspace directory (defaults to current working directory)
    #[arg(short = 'd', long, global = true)]
    dir: Option<PathBuf>,

    /// YOLO mode: auto-approve prompts while keeping the operating-system sandbox enabled
    #[arg(
        long = "yolo",
        visible_alias = "dangerously-skip-permissions",
        global = true,
        default_value_t = false
    )]
    dangerously_skip_permissions: bool,

    /// Print structured logs to stderr
    #[arg(long, global = true, default_value_t = false)]
    print_logs: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Launch the native Iced desktop GUI
    #[cfg(feature = "gui")]
    Gui {
        /// Optional existing session ID to open
        #[arg(short, long)]
        session: Option<String>,
        /// Initial agent name (e.g. build, plan)
        #[arg(short, long)]
        agent: Option<String>,
    },
    /// Launch the lightweight interactive TUI
    Tui {
        /// Optional existing session ID to resume
        #[arg(short, long)]
        session: Option<String>,
        /// Optional initial prompt
        #[arg(short, long)]
        prompt: Option<String>,
    },
    /// Run a single headless prompt and stream output to stdout
    Run {
        /// Prompt message (or read from stdin)
        message: Vec<String>,
        /// Model in provider/model[@variant] format (e.g. llama/glimmer, mistral/mistral-5-nano@max)
        #[arg(short, long)]
        model: Option<String>,
        /// Reasoning effort/variant override (e.g. low, high, max)
        #[arg(long)]
        variant: Option<String>,
        /// Agent name (e.g. build, plan)
        #[arg(short, long)]
        agent: Option<String>,
        /// Existing session ID to continue
        #[arg(short, long)]
        session: Option<String>,
        /// Emit raw JSON BusEvents instead of formatted text
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Start the headless HTTP/SSE API server
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(short, long, default_value_t = 4096)]
        port: u16,
        /// Force-enable Android/mobile connectivity for this Core instance
        #[arg(long, default_value_t = false)]
        mobile: bool,
    },
    /// Run the blind encrypted relay server for remote Android connectivity
    Relay {
        /// Public TCP listener that forwards raw TLS by SNI (e.g. 0.0.0.0:8443)
        #[arg(long)]
        public_listen: String,
        /// Host control listener (put behind TLS/reverse proxy when internet-facing)
        #[arg(long)]
        control_listen: String,
        /// DNS suffix; Android connects to https://<nodeId>.<domain>:<port>
        #[arg(long)]
        domain: String,
        /// Shared host registration secret (>= 24 chars)
        #[arg(long, env = "HOMECODE_RELAY_TOKEN")]
        token: String,
    },
    /// Inspect or configure Android/mobile connectivity
    Mobile {
        #[command(subcommand)]
        action: MobileAction,
    },
    /// Start the native NDJSON stdio ACP (Agent Client Protocol) server
    Acp,
    /// Manage saved sessions
    Session {
        #[command(subcommand)]
        action: SessionAction,
    },
    /// List configured providers and detected companions (HomeGrep / HomeMem)
    Providers,
    /// Set or inspect API key authentication for a provider
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
}

#[derive(Subcommand)]
enum MobileAction {
    /// Enable mobile connectivity in the persisted settings
    Enable {
        #[arg(long, default_value = "0.0.0.0:8443")]
        bind: String,
    },
    /// Disable mobile connectivity in the persisted settings
    Disable,
    /// Show mobile connectivity status and paired devices
    Status,
    /// Generate a short-lived pairing URI for the Android client
    Pair,
}

#[derive(Subcommand)]
enum SessionAction {
    List {
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },
    Delete {
        id: String,
    },
}

#[derive(Subcommand)]
enum AuthAction {
    Set { provider: String, api_key: String },
    Remove { provider: String },
    Status,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    if cli.print_logs {
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(io::stderr)
            .init();
    }

    let workspace = cli
        .dir
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    #[cfg(feature = "gui")]
    if let Some(Commands::Gui { session, agent }) = cli.command {
        homecode_gui::run_gui(homecode_gui::LaunchOptions {
            workspace_dir: workspace,
            skip_permissions: cli.dangerously_skip_permissions,
            initial_session: session,
            initial_agent: agent,
        })
        .map_err(|e| anyhow::anyhow!("GUI failed: {e}"))?;
        return Ok(());
    }

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async_main(cli, workspace))
}

async fn async_main(cli: Cli, workspace: PathBuf) -> anyhow::Result<()> {
    match cli.command {
        #[cfg(feature = "gui")]
        Some(Commands::Gui { .. }) => unreachable!("handled synchronously before tokio runtime"),
        None => {
            let engine = SessionEngine::init(workspace, cli.dangerously_skip_permissions)
                .await
                .map_err(anyhow::Error::msg)?;
            homecode_tui::run_tui(engine, None, None)
                .await
                .map_err(anyhow::Error::msg)?;
        }
        Some(Commands::Tui { session, prompt }) => {
            let engine = SessionEngine::init(workspace, cli.dangerously_skip_permissions)
                .await
                .map_err(anyhow::Error::msg)?;
            homecode_tui::run_tui(engine, session, prompt)
                .await
                .map_err(anyhow::Error::msg)?;
        }
        Some(Commands::Run {
            message,
            model,
            variant,
            agent,
            session,
            json,
        }) => {
            let prompt_text = if message.is_empty() {
                use std::io::Read;
                let mut buf = String::new();
                io::stdin().read_to_string(&mut buf)?;
                buf
            } else {
                message.join(" ")
            };
            if prompt_text.trim().is_empty() {
                anyhow::bail!("Empty prompt. Provide a message or pipe stdin.");
            }

            let engine = SessionEngine::init(workspace, cli.dangerously_skip_permissions)
                .await
                .map_err(anyhow::Error::msg)?;
            run_headless(
                engine,
                &prompt_text,
                model.as_deref(),
                variant.as_deref(),
                agent.as_deref(),
                session,
                json,
            )
            .await?;
        }
        Some(Commands::Serve { host, port, mobile }) => {
            let engine = SessionEngine::init(workspace, cli.dangerously_skip_permissions)
                .await
                .map_err(anyhow::Error::msg)?;
            let paths = engine.paths.clone();
            let mobile_controller = match MobileController::load(engine.clone(), paths) {
                Ok(controller) => {
                    if mobile {
                        let _ = controller.hub.update_settings(|s| s.enabled = true);
                    }
                    if let Err(err) = controller.start_if_enabled().await {
                        eprintln!("mobile connectivity not started: {err}");
                    } else if controller.hub.settings().enabled {
                        let st = controller.status();
                        if let Some(url) = st.lan_url {
                            eprintln!("homecode mobile listening at {url}");
                        }
                    }
                    Some(controller)
                }
                Err(_) => {
                    eprintln!("mobile integration could not be initialized");
                    None
                }
            };
            let result = homecode_server::http::serve(engine, &host, port)
                .await
                .map_err(anyhow::Error::msg);
            // Keep the controller (and therefore the mobile server/relay
            // shutdown handles) alive for the lifetime of the Core server.
            drop(mobile_controller);
            result?;
        }
        Some(Commands::Relay {
            public_listen,
            control_listen,
            domain,
            token,
        }) => {
            relay::run_relay(&public_listen, &control_listen, &domain, &token)
                .await
                .map_err(anyhow::Error::msg)?;
        }
        Some(Commands::Mobile { action }) => {
            let paths = AppPaths::resolve();
            match action {
                MobileAction::Enable { bind } => {
                    let mut cfg = MobileSettings::load(&paths);
                    cfg.enabled = true;
                    cfg.bind_addr = bind;
                    cfg.save(&paths).map_err(anyhow::Error::msg)?;
                    println!("Mobile connectivity enabled for {}", cfg.bind_addr);
                    println!("Restart the desktop app or `homecode serve` to bind the listener.");
                }
                MobileAction::Disable => {
                    let mut cfg = MobileSettings::load(&paths);
                    cfg.enabled = false;
                    cfg.save(&paths).map_err(anyhow::Error::msg)?;
                    println!("Mobile connectivity disabled.");
                }
                MobileAction::Status => {
                    let engine = SessionEngine::init(workspace, true)
                        .await
                        .map_err(anyhow::Error::msg)?;
                    let controller =
                        MobileController::load(engine, paths).map_err(anyhow::Error::msg)?;
                    let st = controller.status();
                    println!("enabled: {}", st.enabled);
                    println!("listening: {}", st.listening);
                    println!("lan_url: {}", st.lan_url.unwrap_or_else(|| "-".into()));
                    println!("relay_url: {}", st.relay_url.unwrap_or_else(|| "-".into()));
                    println!("relay_connected: {}", st.relay_connected);
                    println!(
                        "cert_pin: {}",
                        st.cert_pin_sha256.unwrap_or_else(|| "-".into())
                    );
                    match controller.devices() {
                        Ok(devices) => {
                            println!("devices: {}", devices.len());
                            for d in devices {
                                println!(
                                    "  - {} ({}) status={} last_seen={} revoked={}",
                                    d.label,
                                    d.device_id,
                                    d.connection_status,
                                    d.last_seen_ms,
                                    d.revoked
                                );
                            }
                        }
                        Err(err) => println!("devices: error {}", err.envelope.error.message),
                    }
                }
                MobileAction::Pair => {
                    let engine = SessionEngine::init(workspace, true)
                        .await
                        .map_err(anyhow::Error::msg)?;
                    let controller =
                        MobileController::load(engine, paths).map_err(anyhow::Error::msg)?;
                    let bundle = controller
                        .hub
                        .create_pairing_bundle()
                        .map_err(anyhow::Error::msg)?;
                    println!("{}", bundle.uri);
                    println!("expiresAtMs={}", bundle.expires_at_ms);
                }
            }
        }
        Some(Commands::Acp) => {
            let engine = SessionEngine::init(workspace, cli.dangerously_skip_permissions)
                .await
                .map_err(anyhow::Error::msg)?;
            homecode_server::acp::run_stdio(engine)
                .await
                .map_err(anyhow::Error::msg)?;
        }
        Some(Commands::Session { action }) => {
            let engine = SessionEngine::init(workspace, true)
                .await
                .map_err(anyhow::Error::msg)?;
            match action {
                SessionAction::List { limit } => {
                    let list = engine.store.list_sessions(None, limit)?;
                    for s in list {
                        println!("{}\t{}\t{}", s.id, s.time_updated, s.title);
                    }
                }
                SessionAction::Delete { id } => {
                    let deleted = engine.store.delete_session(&id)?;
                    println!("deleted={deleted}");
                }
            }
        }
        Some(Commands::Providers) => {
            let engine = SessionEngine::init(workspace, true)
                .await
                .map_err(anyhow::Error::msg)?;
            println!("Configured providers:");
            for (id, p) in &engine.config.provider {
                println!(
                    "  - {id}: protocol={:?}, base_url={}",
                    p.protocol,
                    p.resolved_base_url().unwrap_or("(default)")
                );
            }
            println!("\nCompanions (independent binaries detected on host):");
            println!(
                "  - HomeGrep (hybrid + Tree-Sitter): {}",
                if engine.companions.homegrep.is_available() {
                    format!(
                        "ACTIVE ({})",
                        engine.companions.homegrep.socket_path().display()
                    )
                } else {
                    "not detected (built-in exact grep active)".to_string()
                }
            );
            println!(
                "  - HomeMem (persistent memory): {}",
                if engine.companions.homemem.is_available() {
                    format!(
                        "ACTIVE ({})",
                        engine.companions.homemem.socket_path().display()
                    )
                } else {
                    "not detected".to_string()
                }
            );
        }
        Some(Commands::Auth { action }) => {
            let paths = AppPaths::resolve();
            let auth_path = paths.auth_path();
            let mut store = AuthStore::load(&auth_path)?;
            match action {
                AuthAction::Set { provider, api_key } => {
                    store.set(provider.clone(), AuthEntry::Api { key: api_key });
                    store.save(&auth_path)?;
                    println!("Saved API key for '{provider}' at {}", auth_path.display());
                }
                AuthAction::Remove { provider } => {
                    store.remove(&provider);
                    store.save(&auth_path)?;
                    println!("Removed credentials for '{provider}'");
                }
                AuthAction::Status => {
                    for p in [
                        "llama",
                        "openai",
                        "openrouter",
                        "anthropic",
                        "google",
                        "mistral",
                    ] {
                        let has = store.api_key_for(p).is_some() || p == "llama";
                        println!("  - {p}: {}", if has { "configured" } else { "missing" });
                    }
                }
            }
        }
    }

    Ok(())
}

async fn run_headless(
    engine: Arc<SessionEngine>,
    prompt_text: &str,
    model_str: Option<&str>,
    variant: Option<&str>,
    agent_str: Option<&str>,
    session_id: Option<String>,
    json_mode: bool,
) -> anyhow::Result<()> {
    let mut model_ref = model_str.and_then(parse_model_ref);
    if let (Some(m), Some(v)) = (model_ref.as_mut(), variant)
        && !v.trim().is_empty()
    {
        m.variant = Some(v.trim().to_string());
    }
    let sid = match session_id {
        Some(existing) => existing,
        None => {
            engine
                .create_session(None, agent_str.map(str::to_string), model_ref.clone(), None)
                .map_err(anyhow::Error::msg)?
                .id
        }
    };

    let mut bus_rx = engine.bus.subscribe();
    let engine_printer = Arc::clone(&engine);
    let sid_watch = sid.clone();

    let printer = tokio::spawn(async move {
        let mut stdout = io::stdout();
        while let Ok(ev) = bus_rx.recv().await {
            if json_mode {
                if let Ok(line) = serde_json::to_string(&ev) {
                    let _ = writeln!(stdout, "{line}");
                }
                if matches!(ev, BusEvent::SessionIdle { ref session_id } if session_id == &sid_watch)
                {
                    break;
                }
                continue;
            }

            match ev {
                BusEvent::PartDelta {
                    session_id,
                    delta,
                    field,
                    ..
                } if session_id == sid_watch && field == "text" => {
                    let _ = write!(stdout, "{delta}");
                    let _ = stdout.flush();
                }
                BusEvent::PartUpdated { part } => {
                    if let Part::Tool {
                        session_id,
                        tool,
                        state,
                        ..
                    } = *part
                        && session_id == sid_watch
                    {
                        match state.status {
                            ToolStateKind::Completed => {
                                let _ = writeln!(
                                    io::stderr(),
                                    "[tool ✓] {}: {}",
                                    tool,
                                    state.title.unwrap_or_default()
                                );
                            }
                            ToolStateKind::Error => {
                                let _ = writeln!(
                                    io::stderr(),
                                    "[tool ✗] {}: {}",
                                    tool,
                                    state.error.unwrap_or_default()
                                );
                            }
                            _ => {}
                        }
                    }
                }
                BusEvent::PermissionAsked {
                    id,
                    session_id,
                    permission,
                    patterns,
                    ..
                } if session_id == sid_watch => {
                    let _ = writeln!(
                        io::stderr(),
                        "[permission auto-rejected in non-interactive mode: {permission} {patterns:?}]"
                    );
                    engine_printer.reply_permission(&id, Reply::Reject, None);
                }
                BusEvent::SessionIdle { session_id } if session_id == sid_watch => {
                    let _ = writeln!(stdout);
                    break;
                }
                _ => {}
            }
        }
    });

    let res = engine
        .prompt(&sid, prompt_text, agent_str, model_ref)
        .await
        .map_err(anyhow::Error::msg);

    let _ = printer.await;
    res?;
    Ok(())
}
