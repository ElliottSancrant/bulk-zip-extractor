# Bulk ZIP Extractor

A small, reusable Windows desktop utility written in Rust. Pick any number of
`.zip` files, choose one output folder, and each archive is extracted into its
own same-named subfolder — preserving the archive's internal directory
structure.

Example:

```
C:\Downloads\A.zip   ->  D:\Extracted\A\...
C:\Downloads\B.zip   ->  D:\Extracted\B\...
```

## Features

- Multi-select native file picker for ZIP files
- Native folder picker for the output folder
- Drag-and-drop ZIP files onto the window
- Per-archive progress bar and overall progress
- Scrollable log panel and a completion summary (total / succeeded / skipped / failed)
- Responsive UI — extraction runs on a background thread
- Conflict handling with **Skip**, **Overwrite**, **Auto-rename** (e.g. `A (1)`),
  and an **Apply to all** option
- Safe extraction — rejects zip-slip style path traversal
- Validates files look like real ZIPs before processing
- Continues after errors so one bad archive doesn't halt the batch
- Remembers the last used output folder and window size between launches
- Cross-platform-friendly, but built Windows-first

## Requirements

- Rust 1.74+ (install from <https://rustup.rs>)
- On Windows, the MSVC toolchain is recommended:
  `rustup default stable-x86_64-pc-windows-msvc`

## Run in development

```
cargo run
```

## Build release

```
cargo build --release
```

The executable will be at:

```
target/release/bulk-zip-extractor.exe   (Windows)
target/release/bulk-zip-extractor       (macOS/Linux)
```

The release build hides the console window on Windows. Double-click the EXE,
or pin it to the Start menu / taskbar for quick reuse.

## Configuration

Settings (last output folder, window size) are stored as JSON at:

- Windows: `%APPDATA%\bulk-zip-extractor\config.json`
- macOS:   `~/Library/Application Support/bulk-zip-extractor/config.json`
- Linux:   `~/.config/bulk-zip-extractor/config.json`

Delete the file to reset to defaults.

## Project layout

```
Cargo.toml
src/
  main.rs         # Program entry point, window bootstrap
  app.rs          # egui UI and user interactions
  extractor.rs    # Worker-thread extraction, conflict handling, messages
  state.rs        # Persistent config (JSON)
  utils.rs        # Path-safety helpers, ZIP sniffing, OS helpers
README.md
```

## Notes and limitations

- Password-protected ZIPs are detected and reported as failures; decryption is
  intentionally not implemented.
- "Validate that it's a ZIP" is a cheap check (extension + local file header
  magic bytes). Corrupt archives are still detected during extraction and
  reported as errors without stopping the rest of the batch.
- The **Overwrite** conflict action deletes the existing destination subfolder
  before extracting. Use **Auto-rename** if you want to keep both copies.
