use crate::{
    git, json,
    safe_fs::{
        RegularFileStatus, open_regular_file_no_symlink, open_single_file_no_symlink, read_bounded,
        validate_relative_path,
    },
    sha256,
};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const MANIFEST_FILENAME: &str = "herdr-worktree-cleanup-generated.json";
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_ENTRIES: usize = 1024;
const SHA256_PREFIX: &str = "sha256:";

pub fn load_manifest(checkout: &Path) -> Result<BTreeMap<String, String>, String> {
    let git_dir = resolve_linked_git_dir(checkout)?;
    load_manifest_from_dir(&git_dir)
}

pub fn record(checkout: &Path, relative_paths: &[String]) -> Result<String, String> {
    if relative_paths.is_empty() {
        return Err("record-generated requires at least one relative file path".to_owned());
    }
    if !checkout.is_absolute() {
        return Err("worktree path must be absolute".to_owned());
    }
    let git_dir = resolve_linked_git_dir(checkout)?;
    let mut entries = load_manifest_from_dir(&git_dir)?;

    for relative in relative_paths {
        if !validate_relative_path(relative) {
            return Err(format!(
                "invalid generated file path {}: expected a relative path without empty, dot, parent or backslash segments",
                json!(relative)
            ));
        }
        let mut file = match open_regular_file_no_symlink(checkout, relative)
            .map_err(|error| format!("cannot read {}: {error}", json!(relative)))?
        {
            RegularFileStatus::File(file, _) => file,
            RegularFileStatus::Missing => {
                return Err(format!(
                    "cannot record generated file {}: file does not exist",
                    json!(relative)
                ));
            }
            RegularFileStatus::NotRegular => {
                return Err(format!(
                    "cannot record generated file {}: expected a regular file inside the worktree without symlinks",
                    json!(relative)
                ));
            }
        };
        let digest = sha256::hash_reader(&mut file)
            .map_err(|error| format!("cannot hash {}: {error}", json!(relative)))?;
        entries.insert(relative.clone(), digest);
    }

    if entries.len() > MAX_ENTRIES {
        return Err(format!(
            "generated file manifest exceeds maximum of {MAX_ENTRIES} entries"
        ));
    }

    write_manifest_atomic(&git_dir, &entries)?;
    Ok(format!(
        "recorded {} generated {} for {}",
        relative_paths.len(),
        if relative_paths.len() == 1 {
            "file"
        } else {
            "files"
        },
        checkout.display()
    ))
}

pub fn resolve_linked_git_dir(checkout: &Path) -> Result<PathBuf, String> {
    let dot_git = checkout.join(".git");
    let metadata = fs::symlink_metadata(&dot_git)
        .map_err(|error| format!("cannot inspect worktree Git directory: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err("path is not a linked Git worktree".to_owned());
    }
    let checkout_str = checkout
        .to_str()
        .ok_or_else(|| "worktree path must be valid UTF-8".to_owned())?;
    let output = git(
        checkout_str,
        &["rev-parse", "--git-dir", "--git-common-dir"],
    )
    .map_err(|error| format!("cannot inspect worktree Git directory: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = json::trim(&stderr);
        return Err(if detail.is_empty() {
            format!("cannot inspect worktree Git directory: {}", output.status)
        } else {
            format!("cannot inspect worktree Git directory: {detail}")
        });
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|_| "cannot inspect worktree Git directory: non-UTF-8 path".to_owned())?;
    let mut lines = stdout.lines();
    let Some(raw_git_dir) = lines.next() else {
        return Err("cannot inspect worktree Git directory: incomplete Git output".to_owned());
    };
    let Some(raw_common_dir) = lines.next() else {
        return Err("cannot inspect worktree Git directory: incomplete Git output".to_owned());
    };
    let git_dir = resolve_against(checkout, raw_git_dir);
    let common_dir = resolve_against(checkout, raw_common_dir);
    let canonical_git = fs::canonicalize(&git_dir)
        .map_err(|error| format!("cannot inspect worktree Git directory: {error}"))?;
    let canonical_common = fs::canonicalize(&common_dir)
        .map_err(|error| format!("cannot inspect worktree Git directory: {error}"))?;
    if canonical_git == canonical_common {
        return Err("path is not a linked Git worktree".to_owned());
    }
    Ok(canonical_git)
}

fn resolve_against(base: &Path, candidate: &str) -> PathBuf {
    let path = Path::new(candidate);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn load_manifest_from_dir(git_dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let manifest_path = git_dir.join(MANIFEST_FILENAME);
    let label = format!("generated file manifest {MANIFEST_FILENAME}");
    let mut file = match open_single_file_no_symlink(&manifest_path)
        .map_err(|error| format!("cannot read {label}: {error}"))?
    {
        RegularFileStatus::File(file, _) => file,
        RegularFileStatus::Missing => return Ok(BTreeMap::new()),
        RegularFileStatus::NotRegular => {
            return Err(format!("invalid {label}: expected a regular file"));
        }
    };
    let text = read_bounded(&mut file, MAX_MANIFEST_BYTES, &label)?;
    let value: Value =
        serde_json::from_str(&text).map_err(|error| format!("invalid {label}: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| format!("invalid {label}: expected a JSON object"))?;

    let mut version = None;
    let mut files_value = None;
    for (key, field_value) in object {
        match key.as_str() {
            "version" => version = Some(field_value),
            "files" => files_value = Some(field_value),
            unknown => return Err(format!("invalid {label}: unknown field {unknown:?}")),
        }
    }
    if version.and_then(Value::as_u64) != Some(1) {
        return Err(format!("invalid {label}: expected \"version\": 1"));
    }
    let files_object = files_value
        .and_then(Value::as_object)
        .ok_or_else(|| format!("invalid {label}: \"files\" must be a JSON object"))?;
    if files_object.len() > MAX_ENTRIES {
        return Err(format!(
            "invalid {label}: exceeds maximum of {MAX_ENTRIES} entries"
        ));
    }

    let mut entries = BTreeMap::new();
    for (path, digest_value) in files_object {
        if !validate_relative_path(path) {
            return Err(format!(
                "invalid {label}: invalid relative path {}",
                json!(path)
            ));
        }
        let Some(raw_digest) = digest_value.as_str() else {
            return Err(format!(
                "invalid {label}: digest for {} must be a string",
                json!(path)
            ));
        };
        let Some(hex) = raw_digest.strip_prefix(SHA256_PREFIX) else {
            return Err(format!(
                "invalid {label}: digest for {} must start with \"{SHA256_PREFIX}\"",
                json!(path)
            ));
        };
        if hex.len() != 64
            || !hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(format!(
                "invalid {label}: invalid SHA-256 hex digest for {}",
                json!(path)
            ));
        }
        entries.insert(path.clone(), hex.to_owned());
    }
    Ok(entries)
}

fn write_manifest_atomic(git_dir: &Path, entries: &BTreeMap<String, String>) -> Result<(), String> {
    let manifest_path = git_dir.join(MANIFEST_FILENAME);
    if let Ok(meta) = fs::symlink_metadata(&manifest_path)
        && (meta.file_type().is_symlink() || !meta.file_type().is_file())
    {
        return Err(format!(
            "invalid generated file manifest {MANIFEST_FILENAME}: expected a regular file"
        ));
    }
    let mut files = Map::new();
    for (path, hex) in entries {
        files.insert(path.clone(), Value::String(format!("{SHA256_PREFIX}{hex}")));
    }
    let payload = serde_json::to_string_pretty(&json!({
        "version": 1,
        "files": files,
    }))
    .map_err(|error| format!("cannot serialize generated file manifest: {error}"))?;
    if payload.len() as u64 + 1 > MAX_MANIFEST_BYTES {
        return Err(format!(
            "generated file manifest exceeds maximum size of {MAX_MANIFEST_BYTES} bytes"
        ));
    }

    let mut temp = NamedTempFile::new_in(git_dir)
        .map_err(|error| format!("cannot create temporary manifest file: {error}"))?;
    temp.write_all(payload.as_bytes())
        .and_then(|()| temp.write_all(b"\n"))
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|error| format!("cannot write generated file manifest: {error}"))?;
    temp.persist(&manifest_path)
        .map_err(|error| format!("cannot persist generated file manifest: {}", error.error))?;
    Ok(())
}
