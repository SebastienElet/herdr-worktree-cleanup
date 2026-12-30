use crate::{
    config::Policy,
    diagnostics::{invalid_type, issues},
    generated, git,
    json::{self, Document, Value},
    safe_fs::{
        RegularFileStatus, files_identical, open_regular_file_no_symlink, validate_relative_path,
    },
    sha256,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    path::Path,
};

pub const OPTION: &str = "--disposable-ignored-directories";
pub const EXTRA_DIRECTORIES_OPTION: &str = "--extra-disposable-directories";
pub const DISPOSABLE_FILES_OPTION: &str = "--disposable-ignored-files";

const MAX_DISPLAYED_GROUPS: usize = 20;

const DEFAULTS: [&str; 21] = [
    "node_modules",
    "target",
    ".moon/cache",
    ".bun-install-cache",
    ".turbo",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".astro",
    ".vite",
    ".cache",
    ".parcel-cache",
    ".nx/cache",
    ".angular/cache",
    "coverage",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
];

pub fn disposable_directories(option: Option<&str>) -> Result<Option<Vec<String>>, String> {
    let Some(option) = option else {
        return Ok(None);
    };
    parse_relative_path_list(
        option,
        "expected a relative directory without empty, dot or parent segments",
    )
    .map(Some)
}

pub fn extra_disposable_directories(option: Option<&str>) -> Result<Vec<String>, String> {
    let Some(option) = option else {
        return Ok(Vec::new());
    };
    parse_relative_path_list(
        option,
        "expected a relative directory without empty, dot or parent segments",
    )
}

pub fn disposable_files(option: Option<&str>) -> Result<Vec<String>, String> {
    let Some(option) = option else {
        return Ok(Vec::new());
    };
    parse_relative_path_list(
        option,
        "expected a relative file path without empty, dot or parent segments",
    )
}

fn parse_relative_path_list(option: &str, custom_message: &str) -> Result<Vec<String>, String> {
    let document = Document::parse(option)?;
    let root = document.root();
    let Some(entries) = document.elements(root) else {
        return Err(issues(vec![invalid_type("array", Some(root), json!([]))]));
    };
    let mut paths = Vec::new();
    let mut errors = Vec::new();
    for (index, entry) in entries.enumerate() {
        match entry {
            Value::String(path) if validate_relative_path(path) => {
                paths.push(path.clone());
            }
            Value::String(_) => errors.push(json!({
                "code": "custom",
                "path": [index],
                "message": custom_message,
            })),
            _ => errors.push(invalid_type("string", Some(entry), json!([index]))),
        }
    }
    if errors.is_empty() {
        Ok(paths)
    } else {
        Err(issues(errors))
    }
}

pub fn protect(checkout: &str, repo_root: &str, policy: &Policy) -> Result<(), String> {
    let exclusions = build_exclusions(policy);
    let raw_paths = list_ignored(checkout, &exclusions, false)?;
    if raw_paths.is_empty() {
        return Ok(());
    }

    let protected = if policy.strict_protect_all {
        raw_paths
            .into_iter()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .collect()
    } else {
        filter_protected(checkout, repo_root, policy, raw_paths)?
    };

    if protected.is_empty() {
        return Ok(());
    }
    if protected.len() == 1 {
        let path = json!(&protected[0]);
        return Err(format!(
            "protected ignored path {path}; keep the worktree or explicitly declare its directory disposable"
        ));
    }
    let ignored_dirs = list_ignored_directories(checkout, &exclusions);
    Err(format_grouped_protected(&protected, &ignored_dirs))
}

fn build_exclusions(policy: &Policy) -> Vec<String> {
    if policy.strict_protect_all {
        return Vec::new();
    }
    let mut exclusions = Vec::new();
    match &policy.replace_directories {
        Some(directories) => {
            for directory in directories {
                exclusions.push(format!(":(top,exclude,literal){directory}/"));
            }
        }
        None => {
            for directory in DEFAULTS {
                push_nested_exclusion(&mut exclusions, directory);
            }
        }
    }
    for directory in &policy.extra_directories {
        push_nested_exclusion(&mut exclusions, directory);
    }
    exclusions
}

fn push_nested_exclusion(exclusions: &mut Vec<String>, directory: &str) {
    let escaped = escape_git_glob(directory);
    exclusions.push(format!(":(exclude,glob){escaped}/**"));
    exclusions.push(format!(":(exclude,glob)**/{escaped}/**"));
}

fn escape_git_glob(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len());
    for character in path.chars() {
        if matches!(character, '*' | '?' | '[' | ']' | '\\') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn list_ignored(
    checkout: &str,
    exclusions: &[String],
    directory_only: bool,
) -> Result<Vec<Vec<u8>>, String> {
    let mut args = vec![
        "--work-tree",
        checkout,
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "-z",
    ];
    if directory_only {
        args.push("--directory");
    }
    args.push("--");
    args.push(".");
    args.extend(exclusions.iter().map(String::as_str));
    let result =
        git(checkout, &args).map_err(|error| format!("cannot inspect ignored files: {error}"))?;
    let stderr = String::from_utf8_lossy(&result.stderr);
    let warning = json::trim(&stderr);
    if !warning.is_empty() {
        return Err(format!("cannot inspect ignored files: {warning}"));
    }
    if !result.status.success() {
        return Err(format!("cannot inspect ignored files: {}", result.status));
    }
    if !result.stdout.is_empty() && !result.stdout.ends_with(&[0]) {
        return Err("cannot inspect ignored files: incomplete Git output".to_owned());
    }
    Ok(result
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

fn list_ignored_directories(checkout: &str, exclusions: &[String]) -> Vec<String> {
    let Ok(entries) = list_ignored(checkout, exclusions, true) else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter_map(|bytes| String::from_utf8(bytes).ok())
        .filter(|entry| entry.ends_with('/'))
        .collect()
}

fn filter_protected(
    checkout: &str,
    repo_root: &str,
    policy: &Policy,
    raw_paths: Vec<Vec<u8>>,
) -> Result<Vec<String>, String> {
    let checkout_path = Path::new(checkout);
    let repo_root_path = Path::new(repo_root);
    let disposable_files: BTreeSet<&str> =
        policy.disposable_files.iter().map(String::as_str).collect();
    let manifest = generated::load_manifest(checkout_path)?;
    let distinct_roots = match (
        fs::canonicalize(checkout_path),
        fs::canonicalize(repo_root_path),
    ) {
        (Ok(left), Ok(right)) => left != right,
        _ => false,
    };

    let mut protected = Vec::new();
    for raw_path in raw_paths {
        let Ok(relative) = std::str::from_utf8(&raw_path) else {
            protected.push(String::from_utf8_lossy(&raw_path).into_owned());
            continue;
        };

        if disposable_files.contains(relative) {
            match open_regular_file_no_symlink(checkout_path, relative).map_err(|error| {
                format!("cannot inspect ignored file {}: {error}", json!(relative))
            })? {
                RegularFileStatus::File(_, _) => continue,
                RegularFileStatus::Missing | RegularFileStatus::NotRegular => {
                    protected.push(relative.to_owned());
                    continue;
                }
            }
        }

        if let Some(expected_hex) = manifest.get(relative) {
            match open_regular_file_no_symlink(checkout_path, relative).map_err(|error| {
                format!("cannot inspect ignored file {}: {error}", json!(relative))
            })? {
                RegularFileStatus::File(mut file, _) => {
                    let actual_hex = sha256::hash_reader(&mut file).map_err(|error| {
                        format!("cannot inspect ignored file {}: {error}", json!(relative))
                    })?;
                    if &actual_hex == expected_hex {
                        continue;
                    }
                }
                RegularFileStatus::Missing | RegularFileStatus::NotRegular => {}
            }
        }

        if distinct_roots
            && Path::new(relative).file_name() == Some(OsStr::new(".env"))
            && env_matches_primary(checkout_path, repo_root_path, relative)?
        {
            continue;
        }

        protected.push(relative.to_owned());
    }
    Ok(protected)
}

fn env_matches_primary(
    checkout_path: &Path,
    repo_root_path: &Path,
    relative: &str,
) -> Result<bool, String> {
    let (mut worktree_file, worktree_len) =
        match open_regular_file_no_symlink(checkout_path, relative)
            .map_err(|error| format!("cannot inspect ignored file {}: {error}", json!(relative)))?
        {
            RegularFileStatus::File(file, len) => (file, len),
            RegularFileStatus::Missing | RegularFileStatus::NotRegular => return Ok(false),
        };
    let (mut primary_file, primary_len) =
        match open_regular_file_no_symlink(repo_root_path, relative).map_err(|error| {
            format!(
                "cannot inspect primary checkout {}: {error}",
                json!(relative)
            )
        })? {
            RegularFileStatus::File(file, len) => (file, len),
            RegularFileStatus::Missing | RegularFileStatus::NotRegular => return Ok(false),
        };
    if worktree_len != primary_len {
        return Ok(false);
    }
    files_identical(&mut worktree_file, &mut primary_file)
        .map_err(|error| format!("cannot compare ignored file {}: {error}", json!(relative)))
}

fn format_grouped_protected(protected: &[String], ignored_dirs: &[String]) -> String {
    let mut groups: BTreeMap<String, usize> = BTreeMap::new();
    for path in protected {
        let key = group_key(path, ignored_dirs);
        *groups.entry(key).or_insert(0) += 1;
    }
    let total_groups = groups.len();
    let mut formatted = Vec::with_capacity(total_groups.min(MAX_DISPLAYED_GROUPS) + 1);
    for (group, count) in groups.into_iter().take(MAX_DISPLAYED_GROUPS) {
        if group.ends_with('/') {
            let unit = if count == 1 { "file" } else { "files" };
            formatted.push(format!("{} ({count} {unit})", json!(group)));
        } else {
            formatted.push(json!(group).to_string());
        }
    }
    if total_groups > MAX_DISPLAYED_GROUPS {
        formatted.push(format!("(+{} more)", total_groups - MAX_DISPLAYED_GROUPS));
    }
    format!(
        "protected ignored paths: {}; keep the worktree or explicitly declare them disposable",
        formatted.join(", ")
    )
}

fn group_key(path: &str, ignored_dirs: &[String]) -> String {
    if let Some(dir) = ignored_dirs
        .iter()
        .filter(|dir| path.starts_with(dir.as_str()))
        .max_by_key(|dir| dir.len())
    {
        return dir.clone();
    }
    match path.rsplit_once('/') {
        Some((parent, _)) => format!("{parent}/"),
        None => path.to_owned(),
    }
}
