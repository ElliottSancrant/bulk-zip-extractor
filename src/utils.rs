use std::path::{Component, Path, PathBuf};

/// Quick check that a file is plausibly a ZIP archive. We verify both the
/// extension and the local file header magic bytes (`PK\x03\x04`, `PK\x05\x06`
/// empty archive, or `PK\x07\x08` spanned marker). This isn't a full
/// validation, but it weeds out obviously wrong files before we commit to
/// extraction.
pub fn is_zip_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let ext_ok = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("zip"))
        .unwrap_or(false);
    if !ext_ok {
        return false;
    }
    match std::fs::File::open(path) {
        Ok(mut f) => {
            use std::io::Read;
            let mut buf = [0u8; 4];
            match f.read(&mut buf) {
                Ok(4) => {
                    buf == [b'P', b'K', 0x03, 0x04]
                        || buf == [b'P', b'K', 0x05, 0x06]
                        || buf == [b'P', b'K', 0x07, 0x08]
                }
                _ => false,
            }
        }
        Err(_) => false,
    }
}

/// Return the archive's base name (filename without `.zip`) to use as a
/// destination subfolder.
pub fn archive_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "archive".to_string())
}

/// Join `base` with `entry_name` in a way that rejects zip-slip style
/// traversal. Entry names in ZIP files use `/` separators; we reject absolute
/// paths, drive letters, and any component that escapes the base.
///
/// Returns `None` if the entry cannot be safely placed under `base`.
pub fn safe_join(base: &Path, entry_name: &str) -> Option<PathBuf> {
    // Normalize separators: ZIP uses `/`, but some archives contain `\`.
    let normalized = entry_name.replace('\\', "/");

    // Reject absolute-style entries.
    if normalized.starts_with('/') {
        return None;
    }
    // Reject Windows-style drive letters (e.g. "C:foo" or "C:/foo").
    if normalized.len() >= 2 {
        let bytes = normalized.as_bytes();
        if bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
            return None;
        }
    }

    let mut out = PathBuf::from(base);
    for raw in normalized.split('/') {
        if raw.is_empty() || raw == "." {
            continue;
        }
        if raw == ".." {
            return None;
        }
        // Reject components containing path separators after splitting (defense
        // in depth against unusual inputs).
        let candidate = Path::new(raw);
        for comp in candidate.components() {
            match comp {
                Component::Normal(os) => out.push(os),
                _ => return None,
            }
        }
    }

    // Final guard: ensure the resolved path still starts with `base`.
    let base_abs = normalize_prefix(base);
    let out_abs = normalize_prefix(&out);
    if !out_abs.starts_with(&base_abs) {
        return None;
    }
    Some(out)
}

/// Lightweight path normalization that collapses `.` components without
/// touching the filesystem. We avoid `canonicalize` because the destination
/// typically doesn't exist yet.
fn normalize_prefix(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Pick a non-conflicting folder name by appending " (1)", " (2)", ... to the
/// original name until a free path is found. Returns the first available path.
pub fn auto_rename_dir(desired: &Path) -> PathBuf {
    if !desired.exists() {
        return desired.to_path_buf();
    }
    let parent = desired.parent().unwrap_or_else(|| Path::new("."));
    let stem = desired
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("extracted")
        .to_string();
    for n in 1..10_000 {
        let candidate = parent.join(format!("{stem} ({n})"));
        if !candidate.exists() {
            return candidate;
        }
    }
    // Extreme fallback: append a timestamp-like counter.
    parent.join(format!("{stem} (conflict)"))
}

/// Open `path` in the OS file explorer. Errors are ignored because this is a
/// UI convenience.
pub fn open_in_explorer(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}
