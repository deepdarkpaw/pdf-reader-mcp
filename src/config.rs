//! Runtime configuration.
//!
//! Values are resolved in this order, later wins:
//!
//! 1. built-in defaults (below),
//! 2. an optional `pdf-reader.toml` (explicit `--config`, `PDF_READER_CONFIG`,
//!    the executable's directory, then the current directory),
//! 3. `PDF_READER_*` environment variables.
//!
//! Unknown keys in the configuration file are rejected so that a typo cannot
//! silently fall back to a default.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// File name searched next to the executable and in the current directory.
pub const CONFIG_FILE_NAME: &str = "pdf-reader.toml";

/// Environment variable holding an explicit configuration path.
pub const CONFIG_PATH_ENV: &str = "PDF_READER_CONFIG";

/// Environment variable overriding the log filter (tracing syntax).
pub const LOG_FILTER_ENV: &str = "PDF_READER_LOG";

/// Environment variable holding an explicit PDFium shared-library location.
pub const PDFIUM_ENV: &str = "PDFIUM_DLL_PATH";

/// Tunable limits for the PDF tool server.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Largest PDF accepted, in MB. The file is loaded into memory by PDFium,
    /// so this bounds peak resident memory.
    pub max_file_size_mb: u64,
    /// Upper bound on cached extracted page text, in MB.
    pub cache_size_mb: u64,
    /// Output budget used by `read_pdf` when the caller omits `max_chars`.
    pub default_max_chars: usize,
    /// Hard cap for any single `read_pdf` response, in characters.
    pub max_output_chars: usize,
    /// Default number of outline entries printed by `get_pdf_info`.
    pub max_outline_entries: usize,
    /// `auto` to search for the PDFium library, or an explicit path to it.
    pub pdfium_library: String,
    /// Log level used when `PDF_READER_LOG` is not set.
    pub log_level: String,
    /// Write a rolling log file next to the executable.
    pub log_to_file: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_file_size_mb: 512,
            cache_size_mb: 128,
            default_max_chars: 20_000,
            max_output_chars: 400_000,
            max_outline_entries: 200,
            pdfium_library: "auto".to_string(),
            log_level: "info".to_string(),
            log_to_file: true,
        }
    }
}

impl Config {
    /// Character budget for one `read_pdf` response.
    pub fn output_budget(&self, requested: Option<usize>) -> usize {
        let wanted = requested.unwrap_or(self.default_max_chars);
        wanted.clamp(1, self.max_output_chars)
    }

    /// Cache capacity expressed in characters.
    pub fn cache_capacity_chars(&self) -> usize {
        // 1 MB of UTF-8 text is at least ~1M characters for ASCII and ~350K for
        // CJK; budget characters so CJK documents do not blow the memory cap.
        (self.cache_size_mb as usize)
            .saturating_mul(512 * 1024)
            .max(64 * 1024)
    }

    /// Largest accepted file size in bytes.
    pub fn max_file_size_bytes(&self) -> u64 {
        self.max_file_size_mb.saturating_mul(1024 * 1024)
    }
}

/// Result of loading configuration, including where it came from.
#[derive(Debug)]
pub struct LoadedConfig {
    /// Effective configuration.
    pub config: Config,
    /// Configuration file that was found, if any.
    pub source: Option<PathBuf>,
    /// Non-fatal problems worth printing on start-up.
    pub warnings: Vec<String>,
}

/// Resolves the configuration file and applies environment overrides.
pub fn load(explicit: Option<&Path>, exe_dir: &Path) -> Result<LoadedConfig, String> {
    let mut warnings = Vec::new();
    let path = resolve_config_path(explicit, exe_dir, &mut warnings);

    let mut config = match &path {
        Some(path) => parse_file(path)?,
        None => Config::default(),
    };

    apply_env(&mut config, &mut warnings);
    normalise(&mut config, &mut warnings);

    Ok(LoadedConfig {
        config,
        source: path,
        warnings,
    })
}

fn resolve_config_path(
    explicit: Option<&Path>,
    exe_dir: &Path,
    warnings: &mut Vec<String>,
) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    if let Some(value) = env::var_os(CONFIG_PATH_ENV) {
        let path = PathBuf::from(value);
        if path.is_file() {
            return Some(path);
        }
        warnings.push(format!(
            "{CONFIG_PATH_ENV} points at '{}', which is not a file; falling back to defaults",
            path.display()
        ));
    }
    let candidates = [
        exe_dir.join(CONFIG_FILE_NAME),
        PathBuf::from(CONFIG_FILE_NAME),
    ];
    candidates.into_iter().find(|path| path.is_file())
}

fn parse_file(path: &Path) -> Result<Config, String> {
    let text = fs::read_to_string(path)
        .map_err(|err| format!("cannot read config file '{}': {err}", path.display()))?;
    toml::from_str(&text).map_err(|err| format!("invalid config file '{}': {err}", path.display()))
}

fn apply_env(config: &mut Config, warnings: &mut Vec<String>) {
    apply_env_number(
        "PDF_READER_MAX_FILE_MB",
        "max_file_size_mb",
        |v| config.max_file_size_mb = v,
        warnings,
    );
    apply_env_number(
        "PDF_READER_CACHE_MB",
        "cache_size_mb",
        |v| config.cache_size_mb = v,
        warnings,
    );
    apply_env_number(
        "PDF_READER_DEFAULT_MAX_CHARS",
        "default_max_chars",
        |v| config.default_max_chars = v as usize,
        warnings,
    );
    apply_env_number(
        "PDF_READER_MAX_OUTPUT_CHARS",
        "max_output_chars",
        |v| config.max_output_chars = v as usize,
        warnings,
    );
    apply_env_number(
        "PDF_READER_MAX_OUTLINE_ENTRIES",
        "max_outline_entries",
        |v| config.max_outline_entries = v as usize,
        warnings,
    );

    if let Ok(value) = env::var("PDF_READER_LOG_LEVEL") {
        config.log_level = value;
    }
    if let Ok(value) = env::var("PDF_READER_LOG_TO_FILE") {
        match parse_bool(&value) {
            Some(flag) => config.log_to_file = flag,
            None => warnings.push(format!(
                "PDF_READER_LOG_TO_FILE='{value}' is not a boolean; keeping {}",
                config.log_to_file
            )),
        }
    }
    if let Ok(value) = env::var(PDFIUM_ENV)
        && !value.trim().is_empty()
    {
        config.pdfium_library = value;
    }
}

fn apply_env_number(
    env_name: &str,
    field: &str,
    set: impl FnOnce(u64),
    warnings: &mut Vec<String>,
) {
    let Ok(raw) = env::var(env_name) else { return };
    match raw.trim().parse::<u64>() {
        Ok(value) => set(value),
        Err(_) => warnings.push(format!(
            "{env_name}='{raw}' is not a positive integer; keeping the configured `{field}`"
        )),
    }
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Clamps values into ranges that keep the server responsive.
fn normalise(config: &mut Config, warnings: &mut Vec<String>) {
    clamp_u64(
        &mut config.max_file_size_mb,
        1,
        8192,
        "max_file_size_mb",
        warnings,
    );
    clamp_u64(
        &mut config.cache_size_mb,
        0,
        4096,
        "cache_size_mb",
        warnings,
    );
    clamp_usize(
        &mut config.default_max_chars,
        200,
        4_000_000,
        "default_max_chars",
        warnings,
    );
    clamp_usize(
        &mut config.max_output_chars,
        200,
        4_000_000,
        "max_output_chars",
        warnings,
    );
    clamp_usize(
        &mut config.max_outline_entries,
        1,
        10_000,
        "max_outline_entries",
        warnings,
    );

    if config.default_max_chars > config.max_output_chars {
        warnings.push(format!(
            "default_max_chars ({}) exceeded max_output_chars ({}); lowering it to the cap",
            config.default_max_chars, config.max_output_chars
        ));
        config.default_max_chars = config.max_output_chars;
    }

    config.log_level = config.log_level.trim().to_ascii_lowercase();
    if !matches!(
        config.log_level.as_str(),
        "error" | "warn" | "info" | "debug" | "trace"
    ) {
        warnings.push(format!(
            "log_level='{}' is not one of error/warn/info/debug/trace; using info",
            config.log_level
        ));
        config.log_level = "info".to_string();
    }

    config.pdfium_library = config.pdfium_library.trim().to_string();
    if config.pdfium_library.is_empty() {
        config.pdfium_library = "auto".to_string();
    }
}

fn clamp_u64(value: &mut u64, min: u64, max: u64, field: &str, warnings: &mut Vec<String>) {
    let original = *value;
    *value = (*value).clamp(min, max);
    if *value != original {
        warnings.push(format!("{field}={original} is out of range; using {value}"));
    }
}

fn clamp_usize(value: &mut usize, min: usize, max: usize, field: &str, warnings: &mut Vec<String>) {
    let original = *value;
    *value = (*value).clamp(min, max);
    if *value != original {
        warnings.push(format!("{field}={original} is out of range; using {value}"));
    }
}

/// Template written by `--init-config`.
pub fn template() -> String {
    let defaults = Config::default();
    format!(
        "# pdf-reader configuration. Every key is optional; delete a key to keep its default.\n\
         \n\
         # Largest PDF accepted, in MB. The document is held in memory by PDFium.\n\
         max_file_size_mb = {}\n\
         \n\
         # Upper bound on cached extracted page text, in MB (0 disables the cache).\n\
         cache_size_mb = {}\n\
         \n\
         # Output budget for read_pdf when the caller omits max_chars.\n\
         default_max_chars = {}\n\
         \n\
         # Hard cap for any single read_pdf response, in characters.\n\
         max_output_chars = {}\n\
         \n\
         # Default number of outline entries printed by get_pdf_info.\n\
         max_outline_entries = {}\n\
         \n\
         # \"auto\" searches for the PDFium library, or give an explicit path.\n\
         pdfium_library = \"auto\"\n\
         \n\
         # error | warn | info | debug | trace\n\
         log_level = \"info\"\n\
         \n\
         # Rolling log file in the executable's directory.\n\
         log_to_file = true\n",
        defaults.max_file_size_mb,
        defaults.cache_size_mb,
        defaults.default_max_chars,
        defaults.max_output_chars,
        defaults.max_outline_entries
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_budget_is_clamped_to_the_cap() {
        let config = Config::default();
        assert_eq!(config.output_budget(None), 20_000);
        assert_eq!(config.output_budget(Some(10)), 10);
        assert_eq!(
            config.output_budget(Some(usize::MAX)),
            config.max_output_chars
        );
    }

    #[test]
    fn template_round_trips_through_the_parser() {
        let parsed: Config = toml::from_str(&template()).expect("template must parse");
        let defaults = Config::default();
        assert_eq!(parsed.max_file_size_mb, defaults.max_file_size_mb);
        assert_eq!(parsed.default_max_chars, defaults.default_max_chars);
        assert_eq!(parsed.log_to_file, defaults.log_to_file);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let err = toml::from_str::<Config>("max_file_size_mbb = 10").unwrap_err();
        assert!(err.to_string().contains("max_file_size_mbb"));
    }
}
