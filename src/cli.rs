//! Command-line entry points.
//!
//! The default action (no arguments) is to speak MCP over stdio. Everything
//! else exists so an operator can verify an installation, generate a
//! configuration file, or read the version without a JSON-RPC client.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rmcp::ServiceExt;
use rmcp::transport::stdio;

use crate::config::{self, Config, LoadedConfig};
use crate::engine::{Engine, binding};
use crate::logging;
use crate::tools::PdfReaderServer;

const USAGE: &str = "\
pdf-reader - MCP stdio server for local PDF files

USAGE:
    pdf-reader [OPTIONS]

OPTIONS:
    --config <PATH>   Use this configuration file instead of the default lookup
    --check           Verify the configuration and the PDFium library, then exit
    --init-config     Write a commented pdf-reader.toml next to the executable
    -h, --help        Print this help
    -V, --version     Print the version

Without options the server reads MCP JSON-RPC messages on stdin and writes
responses on stdout. Tools: read_pdf, get_pdf_info, search_pdf,
extract_pdf_images, save_pdf_images. Each accepts one PDF or several
(a list of paths, a directory or a glob pattern).
";

/// Runs the command line and returns the process exit code.
pub fn run() -> ExitCode {
    match parse_arguments() {
        Ok(Action::Serve { config }) => match serve(config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("pdf-reader: {err:#}");
                ExitCode::FAILURE
            }
        },
        Ok(Action::Check { config }) => self_check(config.as_deref()),
        Ok(Action::InitConfig { config }) => init_config(config.as_deref()),
        Ok(Action::Help) => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(Action::Version) => {
            println!("pdf-reader {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("pdf-reader: {message}\n");
            eprint!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

enum Action {
    Serve { config: Option<PathBuf> },
    Check { config: Option<PathBuf> },
    InitConfig { config: Option<PathBuf> },
    Help,
    Version,
}

fn parse_arguments() -> Result<Action, String> {
    let mut config: Option<PathBuf> = None;
    let mut mode = Mode::Serve;
    let mut args = std::env::args_os().skip(1);

    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy().to_string();
        match text.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "-V" | "--version" => return Ok(Action::Version),
            "--check" => mode = Mode::Check,
            "--init-config" => mode = Mode::InitConfig,
            "--config" => {
                let value = args.next().ok_or("--config requires a path")?;
                config = Some(PathBuf::from(value));
            }
            other if other.starts_with("--config=") => {
                let value = other.trim_start_matches("--config=");
                if value.is_empty() {
                    return Err("--config requires a path".to_string());
                }
                config = Some(PathBuf::from(value));
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
    }

    Ok(match mode {
        Mode::Serve => Action::Serve { config },
        Mode::Check => Action::Check { config },
        Mode::InitConfig => Action::InitConfig { config },
    })
}

enum Mode {
    Serve,
    Check,
    InitConfig,
}

fn serve(config_path: Option<PathBuf>) -> anyhow::Result<()> {
    let exe_dir = executable_directory()?;
    let loaded = load_config(config_path.as_deref(), &exe_dir)?;
    let _log_guard = logging::init(&loaded.config, &exe_dir);
    report_config(&loaded);

    let config = std::sync::Arc::new(loaded.config);
    let bound = binding::load(&config, &exe_dir)?;
    tracing::info!(library = %bound.source, "pdf engine ready");
    let engine = Engine::spawn(config.clone(), bound.pdfium)?;
    let server = PdfReaderServer::new(engine, config);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    runtime.block_on(async move {
        let service = server
            .serve(stdio())
            .await
            .map_err(|err| anyhow::anyhow!("could not start the MCP service: {err}"))?;
        tracing::info!("pdf-reader is serving MCP over stdio");
        service
            .waiting()
            .await
            .map_err(|err| anyhow::anyhow!("MCP service stopped unexpectedly: {err}"))?;
        tracing::info!("stdin closed; shutting down");
        Ok::<(), anyhow::Error>(())
    })
}

fn self_check(config_path: Option<&Path>) -> ExitCode {
    let exe_dir = match executable_directory() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("cannot locate executable: {err}");
            return ExitCode::FAILURE;
        }
    };
    let loaded = match load_config(config_path, &exe_dir) {
        Ok(loaded) => loaded,
        Err(err) => {
            eprintln!("pdf-reader: {err:#}");
            return ExitCode::FAILURE;
        }
    };
    report_config(&loaded);
    let config: Config = loaded.config.clone();

    println!("Executable:  {}", exe_dir.display());
    println!(
        "Configuration: {}",
        loaded
            .source
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "built-in defaults".to_string())
    );
    println!(
        "Limits:      max file {}, cache {}, default budget {} chars, cap {} chars",
        crate::text::human_size(config.max_file_size_bytes()),
        crate::text::human_size(config.cache_size_mb * 1024 * 1024),
        config.default_max_chars,
        config.max_output_chars
    );
    println!(
        "Multi-file:  up to {} files per call, {}",
        config.max_files_per_call,
        match config.batch_time_limit() {
            Some(limit) => format!("{} s time limit", limit.as_secs()),
            None => "no time limit".to_string(),
        }
    );
    println!(
        "Logging:     level {} to {}/logs",
        config.log_level,
        exe_dir.display()
    );

    match binding::load(&config, &exe_dir) {
        Ok(bound) => {
            println!("PDFium:      {}", bound.source);
            println!("Status:      ok");
            ExitCode::SUCCESS
        }
        Err(err) => {
            println!("PDFium:      unavailable");
            eprintln!("pdf-reader: {err}");
            ExitCode::FAILURE
        }
    }
}

fn init_config(config_path: Option<&Path>) -> ExitCode {
    let exe_dir = match executable_directory() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("cannot locate executable: {err}");
            return ExitCode::FAILURE;
        }
    };
    let target = config_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| exe_dir.join(config::CONFIG_FILE_NAME));

    if target.exists() {
        eprintln!(
            "pdf-reader: '{}' already exists; delete it first or pass --config",
            target.display()
        );
        return ExitCode::FAILURE;
    }
    if let Some(parent) = target.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        eprintln!("pdf-reader: cannot create '{}': {err}", parent.display());
        return ExitCode::FAILURE;
    }
    match std::fs::write(&target, config::template()) {
        Ok(()) => {
            println!("Wrote {}", target.display());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("pdf-reader: cannot write '{}': {err}", target.display());
            ExitCode::FAILURE
        }
    }
}

fn load_config(path: Option<&Path>, exe_dir: &Path) -> anyhow::Result<LoadedConfig> {
    config::load(path, exe_dir).map_err(anyhow::Error::msg)
}

fn report_config(loaded: &LoadedConfig) {
    match &loaded.source {
        Some(path) => eprintln!(
            "pdf-reader {} using {}",
            env!("CARGO_PKG_VERSION"),
            path.display()
        ),
        None => eprintln!(
            "pdf-reader {} using built-in defaults",
            env!("CARGO_PKG_VERSION")
        ),
    }
    for warning in &loaded.warnings {
        eprintln!("pdf-reader: {warning}");
    }
}

fn executable_directory() -> std::io::Result<PathBuf> {
    std::env::current_exe()?
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| std::io::Error::other("executable has no parent directory"))
}
