use crate::safe_fs::{
    RegularFileStatus, open_regular_file_no_symlink, read_bounded, validate_relative_path,
};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub const PLUGIN_ID: &str = "dotfiles.worktree-cleanup";
pub const GLOBAL_CONFIG_FILENAME: &str = "config.json";
pub const REPO_CONFIG_FILENAME: &str = ".herdr-worktree-cleanup.json";
const MAX_CONFIG_BYTES: u64 = 256 * 1024;

#[derive(Default)]
pub struct Policy {
    pub replace_directories: Option<Vec<String>>,
    pub extra_directories: Vec<String>,
    pub disposable_files: Vec<String>,
    pub strict_protect_all: bool,
}

#[derive(Default)]
struct Section {
    extra_disposable_directories: Vec<String>,
    disposable_files: Vec<String>,
}

impl Policy {
    pub fn resolve(
        cli_replace_directories: Option<Vec<String>>,
        cli_extra_directories: Vec<String>,
        cli_disposable_files: Vec<String>,
        config_override: Option<&Path>,
        repo_root: &str,
    ) -> Result<Self, String> {
        let strict_protect_all = matches!(cli_replace_directories.as_deref(), Some([]))
            && cli_extra_directories.is_empty()
            && cli_disposable_files.is_empty();
        if strict_protect_all {
            if let Some(path) = config_override {
                let _ = load_global_config(path, true, repo_root)?;
            }
            return Ok(Self {
                replace_directories: Some(Vec::new()),
                extra_directories: Vec::new(),
                disposable_files: Vec::new(),
                strict_protect_all: true,
            });
        }

        let mut extra_directories = BTreeSet::new();
        let mut disposable_files = BTreeSet::new();

        if let Some(path) = config_override {
            let section = load_global_config(path, true, repo_root)?;
            extra_directories.extend(section.extra_disposable_directories);
            disposable_files.extend(section.disposable_files);
        } else if let Some(path) = default_global_config_path() {
            let section = load_global_config(&path, false, repo_root)?;
            extra_directories.extend(section.extra_disposable_directories);
            disposable_files.extend(section.disposable_files);
        }

        let repo_section = load_repo_config(repo_root)?;
        extra_directories.extend(repo_section.extra_disposable_directories);
        disposable_files.extend(repo_section.disposable_files);

        extra_directories.extend(cli_extra_directories);
        disposable_files.extend(cli_disposable_files);

        Ok(Self {
            replace_directories: cli_replace_directories,
            extra_directories: extra_directories.into_iter().collect(),
            disposable_files: disposable_files.into_iter().collect(),
            strict_protect_all: false,
        })
    }
}

pub fn default_global_config_path() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("HERDR_PLUGIN_CONFIG_DIR").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(dir).join(GLOBAL_CONFIG_FILENAME));
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return Some(
            PathBuf::from(xdg)
                .join("herdr")
                .join("plugins")
                .join("config")
                .join(PLUGIN_ID)
                .join(GLOBAL_CONFIG_FILENAME),
        );
    }
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("herdr")
                .join("plugins")
                .join("config")
                .join(PLUGIN_ID)
                .join(GLOBAL_CONFIG_FILENAME)
        })
}

fn load_global_config(path: &Path, required: bool, repo_root: &str) -> Result<Section, String> {
    let label = format!("config {}", path.display());
    let mut file = match File::open(path) {
        Ok(file) => {
            let metadata = file
                .metadata()
                .map_err(|error| format!("cannot read {label}: {error}"))?;
            if !metadata.is_file() {
                return Err(format!("invalid {label}: expected a regular file"));
            }
            file
        }
        Err(error) if error.kind() == ErrorKind::NotFound && !required => {
            return Ok(Section::default());
        }
        Err(error) => {
            return Err(format!("cannot read {label}: {error}"));
        }
    };
    let text = read_bounded(&mut file, MAX_CONFIG_BYTES, &label)?;
    let value: Value =
        serde_json::from_str(&text).map_err(|error| format!("invalid {label}: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| format!("invalid {label}: expected a JSON object"))?;

    let mut combined = Section::default();
    for (key, field_value) in object {
        match key.as_str() {
            "extra_disposable_directories" => {
                combined
                    .extra_disposable_directories
                    .extend(parse_path_array(field_value, &label, key)?);
            }
            "disposable_files" => {
                combined
                    .disposable_files
                    .extend(parse_path_array(field_value, &label, key)?);
            }
            "repos" => {
                let repos = field_value
                    .as_object()
                    .ok_or_else(|| format!("invalid {label}: \"repos\" must be a JSON object"))?;
                let canonical_repo = fs::canonicalize(repo_root).ok();
                for (repo_key, repo_value) in repos {
                    if !Path::new(repo_key).is_absolute() {
                        return Err(format!(
                            "invalid {label}: repo key {:?} must be an absolute path",
                            repo_key
                        ));
                    }
                    let repo_section =
                        parse_repo_section(repo_value, &format!("{label} repos[{repo_key:?}]"))?;
                    let matched = repo_key == repo_root
                        || canonical_repo.as_ref().is_some_and(|target| {
                            fs::canonicalize(repo_key)
                                .ok()
                                .is_some_and(|candidate| &candidate == target)
                        });
                    if matched {
                        combined
                            .extra_disposable_directories
                            .extend(repo_section.extra_disposable_directories);
                        combined
                            .disposable_files
                            .extend(repo_section.disposable_files);
                    }
                }
            }
            unknown => {
                return Err(format!("invalid {label}: unknown field {unknown:?}"));
            }
        }
    }
    Ok(combined)
}

fn load_repo_config(repo_root: &str) -> Result<Section, String> {
    let label = format!("repository config {REPO_CONFIG_FILENAME}");
    let mut file = match open_regular_file_no_symlink(Path::new(repo_root), REPO_CONFIG_FILENAME)
        .map_err(|error| format!("cannot read {label}: {error}"))?
    {
        RegularFileStatus::File(file, _) => file,
        RegularFileStatus::Missing => return Ok(Section::default()),
        RegularFileStatus::NotRegular => {
            return Err(format!("invalid {label}: expected a regular file"));
        }
    };
    let text = read_bounded(&mut file, MAX_CONFIG_BYTES, &label)?;
    let value: Value =
        serde_json::from_str(&text).map_err(|error| format!("invalid {label}: {error}"))?;
    parse_repo_section(&value, &label)
}

fn parse_repo_section(value: &Value, label: &str) -> Result<Section, String> {
    let object = value
        .as_object()
        .ok_or_else(|| format!("invalid {label}: expected a JSON object"))?;
    let mut section = Section::default();
    for (key, field_value) in object {
        match key.as_str() {
            "extra_disposable_directories" => {
                section
                    .extra_disposable_directories
                    .extend(parse_path_array(field_value, label, key)?);
            }
            "disposable_files" => {
                section
                    .disposable_files
                    .extend(parse_path_array(field_value, label, key)?);
            }
            unknown => {
                return Err(format!("invalid {label}: unknown field {unknown:?}"));
            }
        }
    }
    Ok(section)
}

fn parse_path_array(value: &Value, label: &str, field: &str) -> Result<Vec<String>, String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("invalid {label}: \"{field}\" must be an array of strings"))?;
    let mut paths = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Some(entry) = item.as_str() else {
            return Err(format!(
                "invalid {label}: \"{field}[{index}]\" must be a string"
            ));
        };
        if !validate_relative_path(entry) {
            return Err(format!(
                "invalid {label}: \"{field}[{index}]\" must be a relative path without empty, dot, parent or backslash segments"
            ));
        }
        paths.push(entry.to_owned());
    }
    Ok(paths)
}
