use std::{
    fs::{self, File},
    io::{self, ErrorKind, Read},
    os::unix::fs::MetadataExt,
    path::Path,
};

pub enum RegularFileStatus {
    File(File, u64),
    Missing,
    NotRegular,
}

pub fn validate_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

pub fn open_regular_file_no_symlink(root: &Path, relative: &str) -> io::Result<RegularFileStatus> {
    if !validate_relative_path(relative) {
        return Ok(RegularFileStatus::NotRegular);
    }
    let segments: Vec<&str> = relative.split('/').collect();
    let mut current = root.to_path_buf();
    for (index, segment) in segments.iter().enumerate() {
        current.push(segment);
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(RegularFileStatus::Missing);
            }
            Err(error) => return Err(error),
        };
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            return Ok(RegularFileStatus::NotRegular);
        }
        let is_last = index + 1 == segments.len();
        if !is_last {
            if !file_type.is_dir() {
                return Ok(RegularFileStatus::NotRegular);
            }
        } else {
            if !file_type.is_file() {
                return Ok(RegularFileStatus::NotRegular);
            }
            return verify_opened_file(&current, &metadata);
        }
    }
    Ok(RegularFileStatus::NotRegular)
}

pub fn open_single_file_no_symlink(path: &Path) -> io::Result<RegularFileStatus> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(RegularFileStatus::Missing);
        }
        Err(error) => return Err(error),
    };
    let file_type = metadata.file_type();
    if file_type.is_symlink() || !file_type.is_file() {
        return Ok(RegularFileStatus::NotRegular);
    }
    verify_opened_file(path, &metadata)
}

fn verify_opened_file(path: &Path, lstat: &fs::Metadata) -> io::Result<RegularFileStatus> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(RegularFileStatus::Missing);
        }
        Err(error) => return Err(error),
    };
    let opened = file.metadata()?;
    if !opened.is_file() || opened.dev() != lstat.dev() || opened.ino() != lstat.ino() {
        return Ok(RegularFileStatus::NotRegular);
    }
    Ok(RegularFileStatus::File(file, opened.len()))
}

pub fn files_identical(left: &mut File, right: &mut File) -> io::Result<bool> {
    let mut left_buf = [0u8; 8192];
    let mut right_buf = [0u8; 8192];
    loop {
        let left_len = read_chunk(left, &mut left_buf)?;
        let right_len = read_chunk(right, &mut right_buf)?;
        if left_len != right_len {
            return Ok(false);
        }
        if left_len == 0 {
            return Ok(true);
        }
        if left_buf[..left_len] != right_buf[..right_len] {
            return Ok(false);
        }
    }
}

fn read_chunk(reader: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

pub fn read_bounded(file: &mut File, max_bytes: u64, label: &str) -> Result<String, String> {
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot read {label}: {error}"))?;
    if metadata.len() > max_bytes {
        return Err(format!("{label} exceeds maximum size of {max_bytes} bytes"));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read {label}: {error}"))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!("{label} exceeds maximum size of {max_bytes} bytes"));
    }
    String::from_utf8(bytes).map_err(|_| format!("{label} must be valid UTF-8"))
}
