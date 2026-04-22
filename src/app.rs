use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use eframe::egui;
use egui::{Align, Color32, Layout, RichText, ScrollArea};

use crate::extractor::{self, ConflictChoice, ExtractionJob, Outcome, UiMsg, WorkerMsg};
use crate::state::AppConfig;
use crate::utils::{is_zip_file, open_in_explorer};

/// One entry shown in the ZIPs list.
struct ZipEntry {
    path: PathBuf,
    selected: bool,
}

/// Running tally while a batch is in progress.
#[derive(Default, Debug, Clone, Copy)]
struct RunStats {
    total: usize,
    succeeded: usize,
    skipped: usize,
    failed: usize,
}

/// UI-level state for a pending conflict prompt.
struct PendingConflict {
    zip_path: PathBuf,
    destination: PathBuf,
    apply_to_all: bool,
}

pub struct BulkZipApp {
    config: AppConfig,

    zips: Vec<ZipEntry>,
    output_folder: Option<PathBuf>,

    // Worker thread plumbing.
    worker_rx: Option<Receiver<WorkerMsg>>,
    worker_tx: Option<Sender<UiMsg>>,
    is_running: bool,

    // Live status.
    current_file: Option<PathBuf>,
    current_index: usize,
    total_files: usize,
    per_file_progress: f32,
    stats: RunStats,
    last_summary: Option<RunStats>,

    // Log buffer.
    log_lines: Vec<String>,

    // Conflict prompt state.
    pending_conflict: Option<PendingConflict>,
}

impl BulkZipApp {
    pub fn new(_cc: &eframe::CreationContext<'_>, config: AppConfig) -> Self {
        Self {
            config,
            zips: Vec::new(),
            output_folder: None,
            worker_rx: None,
            worker_tx: None,
            is_running: false,
            current_file: None,
            current_index: 0,
            total_files: 0,
            per_file_progress: 0.0,
            stats: RunStats::default(),
            last_summary: None,
            log_lines: Vec::new(),
            pending_conflict: None,
        }
        .with_initial_output_folder()
    }

    fn with_initial_output_folder(mut self) -> Self {
        if let Some(p) = self.config.last_output_folder.clone() {
            if p.is_dir() {
                self.output_folder = Some(p);
            }
        }
        self
    }

    fn log(&mut self, line: impl Into<String>) {
        let line = line.into();
        // Cap the log so long runs don't balloon memory.
        if self.log_lines.len() > 5_000 {
            self.log_lines.drain(0..1_000);
        }
        self.log_lines.push(line);
    }

    fn add_zip(&mut self, path: PathBuf) {
        if self.zips.iter().any(|e| e.path == path) {
            return;
        }
        if !is_zip_file(&path) {
            self.log(format!(
                "Ignored '{}': not a valid ZIP file.",
                path.display()
            ));
            return;
        }
        self.zips.push(ZipEntry {
            path,
            selected: false,
        });
    }

    fn pick_zips(&mut self) {
        if let Some(files) = rfd::FileDialog::new()
            .add_filter("ZIP archives", &["zip"])
            .set_title("Select ZIP files")
            .pick_files()
        {
            for f in files {
                self.add_zip(f);
            }
        }
    }

    fn pick_output_folder(&mut self) {
        let mut dlg = rfd::FileDialog::new().set_title("Choose output folder");
        if let Some(p) = &self.output_folder {
            dlg = dlg.set_directory(p);
        } else if let Some(p) = &self.config.last_output_folder {
            dlg = dlg.set_directory(p);
        }
        if let Some(folder) = dlg.pick_folder() {
            self.output_folder = Some(folder.clone());
            self.config.set_output_folder(Some(&folder));
            self.config.save();
        }
    }

    fn clear_list(&mut self) {
        self.zips.clear();
    }

    fn remove_selected(&mut self) {
        self.zips.retain(|e| !e.selected);
    }

    fn can_extract(&self) -> bool {
        !self.is_running && !self.zips.is_empty() && self.output_folder.is_some()
    }

    fn start_extraction(&mut self) {
        if !self.can_extract() {
            return;
        }
        let output_folder = match &self.output_folder {
            Some(p) => p.clone(),
            None => return,
        };

        // Validate output folder early.
        if let Err(e) = std::fs::create_dir_all(&output_folder) {
            self.log(format!(
                "Output folder '{}' is invalid: {e}",
                output_folder.display()
            ));
            return;
        }

        let zips: Vec<PathBuf> = self.zips.iter().map(|e| e.path.clone()).collect();
        let total = zips.len();

        // mpsc in both directions.
        let (w_tx, ui_rx) = mpsc::channel::<WorkerMsg>();
        let (ui_tx, w_rx) = mpsc::channel::<UiMsg>();

        self.worker_rx = Some(ui_rx);
        self.worker_tx = Some(ui_tx);
        self.is_running = true;
        self.current_file = None;
        self.current_index = 0;
        self.total_files = total;
        self.per_file_progress = 0.0;
        self.stats = RunStats::default();
        self.last_summary = None;
        self.pending_conflict = None;
        self.log(format!(
            "Starting extraction of {total} archive(s) into '{}'.",
            output_folder.display()
        ));

        let job = ExtractionJob {
            zips,
            output_folder,
            preset_choice: None,
        };
        thread::spawn(move || {
            extractor::run_job(job, w_tx, w_rx);
        });
    }

    fn pump_worker_messages(&mut self, ctx: &egui::Context) {
        // Drain messages into a local buffer first so we can borrow
        // `self` mutably while handling them.
        let mut pending: Vec<WorkerMsg> = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.worker_rx {
            loop {
                match rx.try_recv() {
                    Ok(msg) => pending.push(msg),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        for msg in pending {
            self.handle_worker_msg(msg);
        }
        if disconnected {
            self.worker_rx = None;
            self.worker_tx = None;
            self.is_running = false;
        }
        if self.is_running || self.pending_conflict.is_some() {
            // Keep the UI repainting while work is in flight.
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
    }

    fn handle_worker_msg(&mut self, msg: WorkerMsg) {
        match msg {
            WorkerMsg::Starting { index, total, zip_path } => {
                self.current_file = Some(zip_path);
                self.current_index = index;
                self.total_files = total;
                self.per_file_progress = 0.0;
            }
            WorkerMsg::Progress(p) => {
                self.per_file_progress = p.clamp(0.0, 1.0);
            }
            WorkerMsg::Log(line) => self.log(line),
            WorkerMsg::NeedsConflictDecision { zip_path, destination } => {
                self.pending_conflict = Some(PendingConflict {
                    zip_path,
                    destination,
                    apply_to_all: false,
                });
            }
            WorkerMsg::Finished { outcome } => {
                match outcome {
                    Outcome::Succeeded => self.stats.succeeded += 1,
                    Outcome::Skipped => self.stats.skipped += 1,
                    Outcome::Failed => self.stats.failed += 1,
                }
            }
            WorkerMsg::AllDone { total, succeeded, skipped, failed } => {
                self.stats = RunStats { total, succeeded, skipped, failed };
                self.last_summary = Some(self.stats);
                self.is_running = false;
                self.current_file = None;
                self.per_file_progress = 0.0;
                self.log(format!(
                    "Done. total={total}, succeeded={succeeded}, skipped={skipped}, failed={failed}"
                ));
            }
        }
    }

    fn send_ui(&self, msg: UiMsg) {
        if let Some(tx) = &self.worker_tx {
            let _ = tx.send(msg);
        }
    }

    fn overall_progress(&self) -> f32 {
        if self.total_files == 0 {
            return 0.0;
        }
        let done_fraction = (self.current_index.saturating_sub(1)) as f32;
        let frac = (done_fraction + self.per_file_progress) / self.total_files as f32;
        frac.clamp(0.0, 1.0)
    }
}

impl eframe::App for BulkZipApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Handle files dropped onto the window.
        let dropped: Vec<_> = ctx
            .input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() {
            for f in dropped {
                if let Some(path) = f.path {
                    self.add_zip(path);
                }
            }
        }

        // Track window size so it can be restored on next launch.
        if let Some(rect) = ctx.input(|i| i.viewport().inner_rect) {
            let size = rect.size();
            self.config.set_window_size([size.x, size.y]);
        }

        // Poll worker.
        self.pump_worker_messages(ctx);

        // Modal-ish conflict prompt.
        if self.pending_conflict.is_some() {
            self.draw_conflict_window(ctx);
        }

        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Select ZIPs").clicked() {
                    self.pick_zips();
                }
                if ui.button("Choose Output Folder").clicked() {
                    self.pick_output_folder();
                }

                let extract_btn = egui::Button::new(
                    RichText::new("Extract").strong(),
                );
                let can = self.can_extract();
                if ui.add_enabled(can, extract_btn).clicked() {
                    self.start_extraction();
                }

                if self.is_running {
                    if ui.button("Cancel").clicked() {
                        self.send_ui(UiMsg::Cancel);
                        self.log("Cancellation requested...");
                    }
                }

                ui.separator();

                if ui
                    .add_enabled(!self.zips.is_empty(), egui::Button::new("Clear List"))
                    .clicked()
                {
                    self.clear_list();
                }
                if ui
                    .add_enabled(
                        self.zips.iter().any(|e| e.selected),
                        egui::Button::new("Remove Selected"),
                    )
                    .clicked()
                {
                    self.remove_selected();
                }
                if ui
                    .add_enabled(
                        self.output_folder.is_some(),
                        egui::Button::new("Open Output Folder"),
                    )
                    .clicked()
                {
                    if let Some(p) = &self.output_folder {
                        open_in_explorer(p);
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Output folder:");
                match &self.output_folder {
                    Some(p) => ui.monospace(p.display().to_string()),
                    None => ui.colored_label(Color32::YELLOW, "(none selected)"),
                };
            });
            ui.add_space(6.0);
        });

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Current:");
                let label = match &self.current_file {
                    Some(p) => p.display().to_string(),
                    None => "(idle)".to_string(),
                };
                ui.monospace(label);
            });

            let overall = self.overall_progress();
            let bar = egui::ProgressBar::new(overall)
                .show_percentage()
                .desired_width(f32::INFINITY);
            ui.add(bar);

            if self.total_files > 0 {
                ui.label(format!(
                    "File {}/{}",
                    self.current_index.min(self.total_files),
                    self.total_files
                ));
            }

            if let Some(s) = &self.last_summary {
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("Total: {}", s.total));
                    ui.label(RichText::new(format!("Succeeded: {}", s.succeeded)).color(Color32::LIGHT_GREEN));
                    ui.label(RichText::new(format!("Skipped: {}", s.skipped)).color(Color32::LIGHT_YELLOW));
                    ui.label(RichText::new(format!("Failed: {}", s.failed)).color(Color32::LIGHT_RED));
                });
            } else if self.is_running {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("Running total: {}", self.stats.total));
                    ui.label(format!("Succeeded: {}", self.stats.succeeded));
                    ui.label(format!("Skipped: {}", self.stats.skipped));
                    ui.label(format!("Failed: {}", self.stats.failed));
                });
            }
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            // Two-column layout: ZIP list on the left, log on the right.
            let avail = ui.available_rect_before_wrap();
            let list_width = (avail.width() * 0.45).max(220.0);

            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(list_width);
                    ui.heading(format!("Selected ZIPs ({})", self.zips.len()));
                    ui.separator();

                    // Bulk select/clear.
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!self.zips.is_empty(), egui::Button::new("Select All"))
                            .clicked()
                        {
                            for e in &mut self.zips {
                                e.selected = true;
                            }
                        }
                        if ui
                            .add_enabled(
                                self.zips.iter().any(|e| e.selected),
                                egui::Button::new("Deselect All"),
                            )
                            .clicked()
                        {
                            for e in &mut self.zips {
                                e.selected = false;
                            }
                        }
                    });

                    ScrollArea::vertical()
                        .id_source("zip_list")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if self.zips.is_empty() {
                                ui.add_space(20.0);
                                ui.label(
                                    RichText::new(
                                        "Drag ZIP files here, or click 'Select ZIPs'.",
                                    )
                                    .italics()
                                    .color(Color32::GRAY),
                                );
                            } else {
                                // Track indices to remove after the loop to
                                // avoid borrowing issues.
                                let mut to_remove: HashSet<usize> = HashSet::new();
                                for (idx, entry) in self.zips.iter_mut().enumerate() {
                                    ui.horizontal(|ui| {
                                        ui.checkbox(&mut entry.selected, "");
                                        let label = entry
                                            .path
                                            .file_name()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("<?>")
                                            .to_string();
                                        ui.label(label)
                                            .on_hover_text(entry.path.display().to_string());
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if ui.small_button("X").on_hover_text("Remove").clicked() {
                                                    to_remove.insert(idx);
                                                }
                                            },
                                        );
                                    });
                                }
                                if !to_remove.is_empty() {
                                    let mut i = 0;
                                    self.zips.retain(|_| {
                                        let keep = !to_remove.contains(&i);
                                        i += 1;
                                        keep
                                    });
                                }
                            }
                        });
                });

                ui.separator();

                ui.vertical(|ui| {
                    ui.heading("Log");
                    ui.separator();
                    ScrollArea::vertical()
                        .id_source("log")
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for line in &self.log_lines {
                                ui.monospace(line);
                            }
                        });
                });
            });
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Best-effort window state persistence.
        self.config.save();
    }
}

impl BulkZipApp {
    fn draw_conflict_window(&mut self, ctx: &egui::Context) {
        let mut decision: Option<(ConflictChoice, bool)> = None;

        // Borrow the pending conflict immutably for rendering; we read
        // `apply_to_all` via a local because egui's closure needs &mut.
        let mut apply_to_all = self
            .pending_conflict
            .as_ref()
            .map(|c| c.apply_to_all)
            .unwrap_or(false);

        let zip_path = self
            .pending_conflict
            .as_ref()
            .map(|c| c.zip_path.clone())
            .unwrap_or_default();
        let destination = self
            .pending_conflict
            .as_ref()
            .map(|c| c.destination.clone())
            .unwrap_or_default();

        egui::Window::new("Destination already exists")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(format!(
                    "While extracting:\n  {}",
                    zip_path.display()
                ));
                ui.label(format!(
                    "The destination folder already exists:\n  {}",
                    destination.display()
                ));
                ui.add_space(4.0);
                ui.checkbox(&mut apply_to_all, "Apply to all remaining conflicts");
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("Skip").clicked() {
                        decision = Some((ConflictChoice::Skip, apply_to_all));
                    }
                    if ui.button("Overwrite").clicked() {
                        decision = Some((ConflictChoice::Overwrite, apply_to_all));
                    }
                    if ui.button("Auto-rename").clicked() {
                        decision = Some((ConflictChoice::AutoRename, apply_to_all));
                    }
                });
            });

        // Persist the checkbox state back into the pending conflict so it
        // survives repaints until the user picks a button.
        if let Some(c) = self.pending_conflict.as_mut() {
            c.apply_to_all = apply_to_all;
        }

        if let Some((choice, apply_all)) = decision {
            self.send_ui(UiMsg::ConflictDecision {
                choice,
                apply_to_all: apply_all,
            });
            self.pending_conflict = None;
        }
    }
}
