use clap::{Parser, Subcommand};
use ddc_agent::ddc::create_backend;
use ddc_agent::error::Result;
use ddc_agent::http::{parse_vcp_code, run_server};
use ddc_agent::input::InputSource;
use ddc_agent::service::{DdcService, InputReadSource};
use ddc_agent::state::StateStore;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(
    name = "ddc-agent",
    version,
    about = "Native macOS DDC/CI display input switcher with CLI, HTTP API, and internal state fallback"
)]
struct Cli {
    /// Path to the JSON state file used when the display cannot report its current input.
    #[arg(long, env = "DDC_AGENT_STATE_FILE", global = true)]
    state_file: Option<PathBuf>,

    /// Output results as JSON.
    #[arg(long, global = true)]
    json: bool,

    /// Use an in-memory mock DDC backend (for testing without external monitors).
    #[arg(long, env = "DDC_AGENT_MOCK", global = true)]
    mock: bool,

    /// Enable verbose debug logging.
    #[arg(short, long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// List detected external DDC-capable displays.
    List,

    /// Show known standard MCCS input source names and hex codes.
    Inputs,

    /// Get, set, or cycle monitor input sources (VCP 0x60).
    Input {
        #[command(subcommand)]
        action: InputAction,
    },

    /// Read or write arbitrary VCP feature codes.
    Vcp {
        #[command(subcommand)]
        action: VcpAction,
    },

    /// Inspect the internal persisted state file.
    State,

    /// Run the HTTP API server.
    Serve {
        /// Host address to bind to.
        #[arg(long, env = "DDC_AGENT_HOST", default_value = "127.0.0.1")]
        host: String,

        /// TCP port to listen on.
        #[arg(short, long, env = "DDC_AGENT_PORT", default_value_t = 8765)]
        port: u16,

        /// Optional Bearer token required for /api/v1/* requests.
        #[arg(long, env = "DDC_AGENT_TOKEN")]
        token: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum InputAction {
    /// Get the current input source (falls back to internal state if DDC read fails).
    Get {
        /// Target display ID, 1-based index, name, or serial (defaults to first external display).
        #[arg(short, long)]
        display: Option<String>,
    },

    /// Switch the display to a specific input source (e.g. hdmi1, dp1, usbc1, 0x11).
    Set {
        /// Input source name (hdmi1, hdmi2, dp1, dp2, usbc1, ...) or hex/decimal code (0x11, 17).
        input: String,

        /// Target display ID, 1-based index, name, or serial (defaults to first external display).
        #[arg(short, long)]
        display: Option<String>,
    },

    /// Cycle to the next input source in the provided (or previously saved) list.
    Cycle {
        /// Ordered list of input sources to cycle through (e.g. hdmi1 dp1 usbc1).
        /// If omitted, reuses the last saved cycle list for the display.
        inputs: Vec<String>,

        /// Target display ID, 1-based index, name, or serial (defaults to first external display).
        #[arg(short, long)]
        display: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum VcpAction {
    /// Read a raw VCP feature code (e.g. 0x10 for brightness, 0x60 for input source).
    Get {
        /// VCP code in hex (0x10) or decimal (16).
        code: String,

        /// Target display ID, 1-based index, name, or serial.
        #[arg(short, long)]
        display: Option<String>,
    },

    /// Write a raw VCP feature code.
    Set {
        /// VCP code in hex (0x10) or decimal (16).
        code: String,

        /// Value to write (0..65535).
        value: u16,

        /// Target display ID, 1-based index, name, or serial.
        #[arg(short, long)]
        display: Option<String>,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    let default_filter = if cli.verbose { "debug" } else { "info" };
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter));

    // Only emit tracing logs to stderr by default so stdout stays clean for CLI / --json output.
    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(std::io::stderr)
        .init();

    if let Err(err) = run(cli).await {
        eprintln!("Error: {}", err);
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    let state_path = cli.state_file.unwrap_or_else(StateStore::default_path);
    let state_store = Arc::new(StateStore::new(state_path));
    let backend = create_backend(cli.mock)?;
    let service = Arc::new(DdcService::new(backend, state_store));

    match cli.command {
        Commands::List => {
            let displays = service.list_displays()?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&displays).unwrap());
            } else if displays.is_empty() {
                println!("No external DDC-capable displays detected.");
            } else {
                for item in displays {
                    let cached = item
                        .cached_state
                        .as_ref()
                        .map(|s| {
                            format!(
                                " [cached: {} (0x{:02X}) @ {}]",
                                s.input_name,
                                s.input_code,
                                s.updated_at.format("%Y-%m-%d %H:%M:%S UTC")
                            )
                        })
                        .unwrap_or_default();
                    println!(
                        "#{idx}  id={id}  name=\"{name}\"  backend=\"{backend}\"{cached}",
                        idx = item.display.index,
                        id = item.display.id,
                        name = item.display.name,
                        backend = item.display.backend,
                        cached = cached,
                    );
                }
            }
        }

        Commands::Inputs => {
            let known = InputSource::known_inputs();
            if cli.json {
                let items: Vec<_> = known
                    .iter()
                    .map(|(name, code)| {
                        serde_json::json!({
                            "name": name,
                            "code": code,
                            "hex": format!("0x{:02X}", code),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&items).unwrap());
            } else {
                println!("{:<12} {:<8} {:<6}", "NAME", "HEX", "DEC");
                for (name, code) in known {
                    println!("{:<12} 0x{:02X}     {}", name, code, code);
                }
            }
        }

        Commands::Input { action } => match action {
            InputAction::Get { display } => {
                let status = service.get_input(display.as_deref())?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&status).unwrap());
                } else {
                    let src = match status.source {
                        InputReadSource::Ddc => "ddc",
                        InputReadSource::Cached => "cached (DDC read unavailable)",
                    };
                    println!(
                        "Display #{} ({}): {} ({}) [source: {}]",
                        status.display.index,
                        status.display.name,
                        status.input_name,
                        status.input_hex,
                        src
                    );
                }
            }

            InputAction::Set { input, display } => {
                let parsed = InputSource::from_str(&input)?;
                let status = service.set_input(display.as_deref(), parsed)?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&status).unwrap());
                } else {
                    println!(
                        "Switched display #{} ({}) to {} ({})",
                        status.display.index,
                        status.display.name,
                        status.input_name,
                        status.input_hex
                    );
                }
            }

            InputAction::Cycle { inputs, display } => {
                let parsed: Option<Vec<InputSource>> = if inputs.is_empty() {
                    None
                } else {
                    let list: Result<Vec<_>> =
                        inputs.iter().map(|s| InputSource::from_str(s)).collect();
                    Some(list?)
                };

                let res = service.cycle_input(display.as_deref(), parsed)?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&res).unwrap());
                } else {
                    let prev = res.previous_input_name.as_deref().unwrap_or("unknown");
                    println!(
                        "Cycled display #{} ({}): {} -> {} ({})",
                        res.status.display.index,
                        res.status.display.name,
                        prev,
                        res.status.input_name,
                        res.status.input_hex
                    );
                }
            }
        },

        Commands::Vcp { action } => match action {
            VcpAction::Get { code, display } => {
                let vcp_code = parse_vcp_code(&code)?;
                let (disp, val) = service.get_vcp(display.as_deref(), vcp_code)?;
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "display": disp,
                            "vcp_code": val.code,
                            "vcp_hex": format!("0x{:02X}", val.code),
                            "current": val.current,
                            "max": val.max,
                        }))
                        .unwrap()
                    );
                } else {
                    println!(
                        "Display #{} ({}) VCP 0x{:02X}: current={} (0x{:04X}), max={} (0x{:04X})",
                        disp.index, disp.name, val.code, val.current, val.current, val.max, val.max
                    );
                }
            }

            VcpAction::Set {
                code,
                value,
                display,
            } => {
                let vcp_code = parse_vcp_code(&code)?;
                let disp = service.set_vcp(display.as_deref(), vcp_code, value)?;
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "display": disp,
                            "vcp_code": vcp_code,
                            "vcp_hex": format!("0x{:02X}", vcp_code),
                            "value": value,
                        }))
                        .unwrap()
                    );
                } else {
                    println!(
                        "Set display #{} ({}) VCP 0x{:02X} = {} (0x{:04X})",
                        disp.index, disp.name, vcp_code, value, value
                    );
                }
            }
        },

        Commands::State => {
            let snapshot = service.state_snapshot()?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&snapshot).unwrap());
            } else {
                println!("State file: {}", service.state_store().path().display());
                println!("{}", serde_json::to_string_pretty(&snapshot).unwrap());
            }
        }

        Commands::Serve { host, port, token } => {
            let addr: SocketAddr = format!("{}:{}", host, port).parse().map_err(|e| {
                ddc_agent::error::DdcAgentError::InvalidInputSource(format!(
                    "Invalid bind address '{}:{}': {}",
                    host, port, e
                ))
            })?;
            run_server(service, addr, token).await?;
        }
    }

    Ok(())
}
