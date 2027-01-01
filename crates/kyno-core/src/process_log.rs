//! The process log's daily roll (issue #424).
//!
//! `log.file` in `front.yml` is the gateway's own log file: the
//! stderr tee `env_logger` writes to. Until now `init_logger` opened
//! the file and handed the `File` to `env_logger::Target::Pipe`,
//! which owns the handle for the lifetime of the process — so
//! nothing could roll the file and it grew without bound. It was the
//! only log file the product keeps locally that the operator could
//! not bound from the admin UI.
//!
//! The gateway takes the handle itself: this module's writer owns
//! the file, compares the current UTC date with the date of the open
//! file on every write, and rolls the file at UTC midnight. The
//! rolled file is named `<path>.<YYYY-MM-DD>` and the active file
//! keeps its name — so anything tailing the file keeps working, and
//! the base path stays the operator's.
//!
//! Three rules shape the writer:
//!
//! * **the roll happens on the next write after midnight** — a
//!   process that logs nothing rolls the file when it next writes;
//! * **a failure to roll never stops the logging**: the writer
//!   falls back to stderr and the gateway keeps serving (AGENTS.md
//!   invariant #6);
//! * **the writer never calls the `log` crate**: the logger's
//!   target *is* this writer, so a `log::warn!` from inside it
//!   would call back into itself. The warnings go to stderr.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{NaiveDate, Utc};

/// A writer that rolls the process log file at UTC midnight.
///
/// The writer owns the file handle. `env_logger` writes into it
/// through the `Write` implementation below, and the file is rolled
/// under the lock — so two threads writing at once cannot roll the
/// file twice.
pub struct ProcessLogWriter {
    /// The active log file's path — the operator's `log.file`.
    path: PathBuf,
    /// The open file and the UTC day it covers.
    open: Mutex<OpenFile>,
}

/// The open file and the UTC day it covers.
struct OpenFile {
    /// The UTC day the open file holds. The file is rolled when the
    /// current date no longer matches it.
    date: NaiveDate,
    /// The open file. `None` when it could not be opened — the
    /// writer then sends the lines to stderr instead.
    file: Option<std::fs::File>,
}

impl ProcessLogWriter {
    /// Open the process log file and answer the writer that owns it.
    ///
    /// The file is opened in append mode, so a gateway that restarts
    /// mid-day writes into the file it left behind. The directory has
    /// to exist: a missing one is an error the caller turns into the
    /// "fall back to stderr" answer.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let file = open_append(&path)?;
        Ok(ProcessLogWriter {
            path,
            open: Mutex::new(OpenFile {
                date: Utc::now().date_naive(),
                file: Some(file),
            }),
        })
    }

    /// The active log file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Roll the file when the UTC day changed, then write the bytes.
    fn write_inner(&self, buf: &[u8]) -> io::Result<usize> {
        // A poisoned lock is not a reason to stop logging: the file
        // state behind it is still usable.
        let mut open = self
            .open
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let today = Utc::now().date_naive();
        if today != open.date {
            self.roll(&mut open, today);
        }
        match open.file.as_mut() {
            Some(file) => file.write(buf),
            // The file could not be opened: stderr is better than a
            // silent log.
            None => io::stderr().write(buf),
        }
    }

    /// Roll the file: the open file becomes `<path>.<date>` and a
    /// fresh `<path>` takes its place.
    ///
    /// A failure never stops the logging. A rename that fails leaves
    /// the file under its own name and the writer keeps appending to
    /// it; a file that cannot be reopened sends the lines to stderr.
    /// The day is advanced either way, so a broken directory does not
    /// turn every single write into a failing rename.
    fn roll(&self, open: &mut OpenFile, today: NaiveDate) {
        // The handle is closed first: the rename has to see a closed
        // file, and an open handle keeps the file alive on Windows.
        open.file = None;
        let rolled = rolled_path(&self.path, open.date);
        if let Err(e) = std::fs::rename(&self.path, &rolled) {
            eprintln!(
                "warning: rolling the process log {} to {} failed: {e} — the file keeps its name",
                self.path.display(),
                rolled.display()
            );
        }
        open.file = open_append(&self.path).ok();
        if open.file.is_none() {
            eprintln!(
                "warning: the process log {} could not be reopened — the log goes to stderr",
                self.path.display()
            );
        }
        open.date = today;
    }
}

impl Write for ProcessLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_inner(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut open = self
            .open
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match open.file.as_mut() {
            Some(file) => file.flush(),
            None => io::stderr().flush(),
        }
    }
}

/// Open a file in append mode, creating it when it is not there.
///
/// A file created here is born `0600`; one that already exists keeps its
/// mode (issue #482). The roll renames the old file, so the rolled file
/// keeps its mode and the new active file is born `0600`.
fn open_append(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// The name the rolled file carries: the active file's name plus the
/// UTC day it covered.
///
/// `/var/log/kynofront.log` and the 27th of December 2026 give
/// `/var/log/kynofront.log.2026-12-27`. The cleanup worker looks for
/// exactly this name (issue #424).
pub fn rolled_path(path: &Path, date: NaiveDate) -> PathBuf {
    let Some(name) = path.file_name() else {
        // A path without a file name has no rolled file to name.
        return path.to_path_buf();
    };
    let mut rolled = name.to_string_lossy().into_owned();
    rolled.push('.');
    rolled.push_str(&date.format("%Y-%m-%d").to_string());
    path.with_file_name(rolled)
}

#[cfg(test)]
mod tests;
