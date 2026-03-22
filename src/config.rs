use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Config {
    pub device_token: Option<String>,
    pub fetch: Option<FetchConfig>,
    pub extract: Option<ExtractConfig>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FetchConfig {
    pub output_dir: Option<PathBuf>,
    #[serde(default)]
    pub notebooks: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ExtractConfig {
    pub input_dir: Option<PathBuf>,
    pub output_dir: Option<PathBuf>,
}

pub fn resolve_path(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_owned();
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("/etc"))
        .join("arcana")
        .join("config.toml")
}

pub fn load(path: &Path) -> Result<Config> {
    let content = std::fs::read_to_string(path)?;
    Ok(toml::from_str(&content)?)
}

pub fn save(path: &Path, config: &Config) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let content = toml::to_string_pretty(config)?;
    std::fs::write(path, content)?;
    Ok(())
}
