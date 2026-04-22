use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};

use crate::utils::{archive_stem, auto_rename_dir, is_zip_file, safe_join};

/// What the user wants to do when a destination subfolder already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    Skip,
    Overwrite,
    AutoRename,
}

/// A single extraction outcome reported back to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Succeeded,
    Skipped,
    Failed,
}

/// Messages sent from the worker thread back to the UI thread.
#[derive(Debug, Clone)]
pub enum WorkerMsg {
    /// About to process a ZIP. `index` is 1-based.
    Starting {
        index: usize,
        total: usize,
        zip_path: PathBuf,
    },
    /// Progress within the current ZIP in the range 0.0..=1.0.
    Progress(f32),
    /// A human-readable log line.
    Log(String),
    /// The destination subfolder already exists and the worker is waiting for
    /// a decision. Only sent when there is no pending "apply to all" choice.
    NeedsConflictDecision {
        zip_path: PathBuf,
        destination: PathBuf,
    },
    /// One ZIP has finished with the given outcome.
    Finished { outcome: Outcome },
    /// All ZIPs have been processed. Summary counts follow.
    AllDone {
        total: usize,
        succeeded: usize,
        skipped: usize,
        failed: usize,
    },
}

/// Messages sent from the UI thread into the worker thread.
#[derive(Debug, Clone)]
pub enum UiMsg {
    /// Supply a conflict decision that was requested via `NeedsConflictDecision`.
    /// If `apply_to_all` is true, subsequent conflicts reuse this choice
    /// without asking again.
    ConflictDecision {
        choice: ConflictChoice,
        apply_to_all: bool,
    },
    /// Request cancellation. The worker stops after finishing the current entry.
    Cancel,
}

/// Immutable parameters for a single batch run.
pub struct ExtractionJob {
    pub zips: Vec<PathBuf>,
    pub output_folder: PathBuf,
    /// If set, use this conflict choice for every conflict without prompting.
    pub preset_choice: Option<ConflictChoice>,
}

/// Run an extraction batch on the current thread. Designed to be invoked from
/// a worker thread so the UI stays responsive.
pub fn run_job(
    job: ExtractionJob,
    tx: Sender<WorkerMsg>,
    rx: Receiver<UiMsg>,
) {
    let total = job.zips.len();
    let mut succeeded = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    let mut sticky_choice: Option<ConflictChoice> = job.preset_choice;
    let mut cancelled = false;

    for (i, zip_path) in job.zips.iter().enumerate() {
        // Non-blocking drain: pick up cancel requests that arrived while we
        // were working on the previous archive.
        while let Ok(msg) = rx.try_recv() {
            if let UiMsg::Cancel = msg {
                cancelled = true;
            }
            if let UiMsg::ConflictDecision { choice, apply_to_all } = msg {
                if apply_to_all {
                    sticky_choice = Some(choice);
                }
            }
        }
        if cancelled {
            let _ = tx.send(WorkerMsg::Log("Cancelled by user.".into()));
            break;
        }

        let _ = tx.send(WorkerMsg::Starting {
            index: i + 1,
            total,
            zip_path: zip_path.clone(),
        });

        if !is_zip_file(zip_path) {
            let _ = tx.send(WorkerMsg::Log(format!(
                "Skipping '{}': not a valid ZIP file.",
                zip_path.display()
            )));
            let _ = tx.send(WorkerMsg::Finished {
                outcome: Outcome::Failed,
            });
            failed += 1;
            continue;
        }

        let stem = archive_stem(zip_path);
        let desired_dest = job.output_folder.join(&stem);

        // Handle destination conflicts.
        let dest = if desired_dest.exists() {
            let choice = match sticky_choice {
                Some(c) => c,
                None => {
                    // Ask the UI.
                    let _ = tx.send(WorkerMsg::NeedsConflictDecision {
                        zip_path: zip_path.clone(),
                        destination: desired_dest.clone(),
                    });
                    // Block waiting for a decision (and honour cancellation).
                    match wait_for_decision(&rx) {
                        Some((c, apply_all)) => {
                            if apply_all {
                                sticky_choice = Some(c);
                            }
                            c
                        }
                        None => {
                            cancelled = true;
                            let _ = tx.send(WorkerMsg::Log("Cancelled by user.".into()));
                            break;
                        }
                    }
                }
            };
            match choice {
                ConflictChoice::Skip => {
                    let _ = tx.send(WorkerMsg::Log(format!(
                        "Skipped '{}' (destination exists).",
                        zip_path.display()
                    )));
                    let _ = tx.send(WorkerMsg::Finished {
                        outcome: Outcome::Skipped,
                    });
                    skipped += 1;
                    continue;
                }
                ConflictChoice::Overwrite => {
                    // Remove the existing destination tree, then recreate it.
                    if let Err(e) = fs::remove_dir_all(&desired_dest) {
                        let _ = tx.send(WorkerMsg::Log(format!(
                            "Failed to clear '{}': {e}",
                            desired_dest.display()
                        )));
                        let _ = tx.send(WorkerMsg::Finished {
                            outcome: Outcome::Failed,
                        });
                        failed += 1;
                        continue;
                    }
                    desired_dest.clone()
                }
                ConflictChoice::AutoRename => {
                    let renamed = auto_rename_dir(&desired_dest);
                    let _ = tx.send(WorkerMsg::Log(format!(
                        "Destination exists, extracting to '{}'.",
                        renamed.display()
                    )));
                    renamed
                }
            }
        } else {
            desired_dest
        };

        // Perform the actual extraction.
        match extract_zip(zip_path, &dest, &tx, &rx) {
            Ok(ExtractResult::Ok) => {
                let _ = tx.send(WorkerMsg::Log(format!(
                    "Extracted '{}' -> '{}'.",
                    zip_path.display(),
                    dest.display()
                )));
                let _ = tx.send(WorkerMsg::Finished {
                    outcome: Outcome::Succeeded,
                });
                succeeded += 1;
            }
            Ok(ExtractResult::Cancelled) => {
                let _ = tx.send(WorkerMsg::Log("Cancelled by user.".into()));
                cancelled = true;
                break;
            }
            Err(e) => {
                let _ = tx.send(WorkerMsg::Log(format!(
                    "Error extracting '{}': {e}",
                    zip_path.display()
                )));
                let _ = tx.send(WorkerMsg::Finished {
                    outcome: Outcome::Failed,
                });
                failed += 1;
            }
        }
    }

    // Count everything we didn't get to as failed if cancellation happened.
    if cancelled {
        let handled = succeeded + skipped + failed;
        if handled < total {
            failed += total - handled;
        }
    }

    let _ = tx.send(WorkerMsg::AllDone {
        total,
        succeeded,
        skipped,
        failed,
    });
}

/// Block on the channel until either a conflict decision or a cancel arrives.
fn wait_for_decision(rx: &Receiver<UiMsg>) -> Option<(ConflictChoice, bool)> {
    loop {
        match rx.recv() {
            Ok(UiMsg::ConflictDecision { choice, apply_to_all }) => {
                return Some((choice, apply_to_all));
            }
            Ok(UiMsg::Cancel) => return None,
            Err(_) => return None, // channel closed
        }
    }
}

enum ExtractResult {
    Ok,
    Cancelled,
}

/// Extract a single ZIP into `dest`. Creates `dest` if needed. Preserves the
/// archive's internal folder structure and guards against zip-slip.
fn extract_zip(
    zip_path: &Path,
    dest: &Path,
    tx: &Sender<WorkerMsg>,
    rx: &Receiver<UiMsg>,
) -> io::Result<ExtractResult> {
    let file = File::open(zip_path).map_err(|e| io::Error::new(
        e.kind(),
        format!("cannot open ZIP: {e}"),
    ))?;
    let mut archive = zip::ZipArchive::new(file).map_err(map_zip_err)?;

    fs::create_dir_all(dest).map_err(|e| io::Error::new(
        e.kind(),
        format!("cannot create destination '{}': {e}", dest.display()),
    ))?;

    let total_entries = archive.len();
    if total_entries == 0 {
        let _ = tx.send(WorkerMsg::Log(format!(
            "Warning: '{}' is empty.",
            zip_path.display()
        )));
        let _ = tx.send(WorkerMsg::Progress(1.0));
        return Ok(ExtractResult::Ok);
    }

    for i in 0..total_entries {
        // Check for cancellation between entries.
        while let Ok(msg) = rx.try_recv() {
            if let UiMsg::Cancel = msg {
                return Ok(ExtractResult::Cancelled);
            }
        }

        let mut entry = archive.by_index(i).map_err(map_zip_err)?;

        // Try to figure out an entry name even if `enclosed_name` rejects it.
        // `enclosed_name` already filters many unsafe patterns, but we still
        // run our own `safe_join` for defence in depth.
        let raw_name = entry.name().to_string();
        let out_path = match safe_join(dest, &raw_name) {
            Some(p) => p,
            None => {
                let _ = tx.send(WorkerMsg::Log(format!(
                    "Refusing unsafe entry path '{}' in '{}'.",
                    raw_name,
                    zip_path.display()
                )));
                continue;
            }
        };

        if entry.is_dir() || raw_name.ends_with('/') || raw_name.ends_with('\\') {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)?;
                }
            }

            let mut out = File::create(&out_path).map_err(|e| io::Error::new(
                e.kind(),
                format!("cannot create '{}': {e}", out_path.display()),
            ))?;
            copy_entry(&mut entry, &mut out)?;
        }

        // Preserve unix permissions where applicable.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(mode) = entry.unix_mode() {
                if out_path.exists() {
                    let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(mode));
                }
            }
        }

        let progress = (i + 1) as f32 / total_entries as f32;
        let _ = tx.send(WorkerMsg::Progress(progress));
    }

    Ok(ExtractResult::Ok)
}

/// Buffered copy with a modest buffer size. `io::copy` also works but this
/// keeps the reader/writer accesses explicit.
fn copy_entry<R: Read, W: Write>(r: &mut R, w: &mut W) -> io::Result<u64> {
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        w.write_all(&buf[..n])?;
        total += n as u64;
    }
    Ok(total)
}

/// Translate `zip` errors into `io::Error` with readable messages.
fn map_zip_err(e: zip::result::ZipError) -> io::Error {
    use zip::result::ZipError::*;
    let msg = match &e {
        Io(err) => format!("I/O error: {err}"),
        InvalidArchive(s) => format!("invalid or corrupted archive: {s}"),
        UnsupportedArchive(s) => {
            if s.to_lowercase().contains("encrypt") {
                "password-protected ZIPs are not supported".to_string()
            } else {
                format!("unsupported archive feature: {s}")
            }
        }
        FileNotFound => "file not found in archive".to_string(),
    };
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
