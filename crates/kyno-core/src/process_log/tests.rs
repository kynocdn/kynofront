//! The process log's daily roll (issue #424).
//!
//! The rules the writer follows are pinned here: the file is rolled
//! when the UTC day changes, the rolled file carries the day it
//! covered, and a file that cannot be opened is an error the caller
//! turns into the "fall back to stderr" answer.

use std::io::Write;

use chrono::{Duration, Utc};

use super::*;

/// The path of the process log inside a temp directory.
fn log_path(dir: &Path) -> PathBuf {
    dir.join("kynofront.log")
}

/// The writer writes into the file it opened.
#[test]
fn the_writer_writes_into_the_file() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = log_path(dir.path());
    let mut writer = ProcessLogWriter::open(&path).expect("the log file opens");

    writer.write_all(b"a line\n").expect("the line is written");

    assert_eq!(
        std::fs::read_to_string(&path).expect("read the log file"),
        "a line\n",
        "the line is in the file"
    );
}

/// A write after the UTC day changed rolls the file: the open file
/// becomes `<path>.<date>` and a fresh file takes its place.
///
/// The writer's clock is the wall clock, so the day the open file
/// covers is moved back by hand — that is the only way to cross
/// midnight in a test.
#[test]
fn a_write_after_the_day_changed_rolls_the_file() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = log_path(dir.path());
    let mut writer = ProcessLogWriter::open(&path).expect("the log file opens");
    writer
        .write_all(b"before midnight\n")
        .expect("the line is written");

    let yesterday = Utc::now().date_naive() - Duration::days(1);
    {
        let mut open = writer.open.lock().expect("the lock is free");
        open.date = yesterday;
    }

    writer
        .write_all(b"after midnight\n")
        .expect("the line is written");

    let rolled = rolled_path(&path, yesterday);
    assert!(rolled.exists(), "the rolled file carries the old day");
    assert_eq!(
        std::fs::read_to_string(&rolled).expect("read the rolled file"),
        "before midnight\n",
        "the rolled file holds the lines of the day it covered"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("read the active file"),
        "after midnight\n",
        "the active file holds the new day"
    );
}

/// The rolled file is named after the active file plus the day it
/// covered — the name the cleanup worker looks for.
#[test]
fn the_rolled_file_is_named_after_the_day_it_covered() {
    let path = Path::new("/var/log/kynofront/kynofront.log");
    let date = chrono::NaiveDate::from_ymd_opt(2026, 12, 27).expect("a valid date");

    assert_eq!(
        rolled_path(path, date),
        PathBuf::from("/var/log/kynofront/kynofront.log.2026-12-27"),
        "the rolled file sits beside the active file"
    );
}

/// A gateway that restarts mid-day appends to the file it left
/// behind: the file is opened in append mode.
#[test]
fn the_writer_appends_to_an_existing_file() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = log_path(dir.path());
    std::fs::write(&path, "from the previous run\n").expect("write the file");

    let mut writer = ProcessLogWriter::open(&path).expect("the log file opens");
    writer
        .write_all(b"from this run\n")
        .expect("the line is written");

    assert_eq!(
        std::fs::read_to_string(&path).expect("read the log file"),
        "from the previous run\nfrom this run\n",
        "the previous run's lines are kept"
    );
}

/// A directory that does not exist is an error: the caller falls back
/// to stderr instead of silently logging nowhere.
#[test]
fn a_missing_directory_is_an_error() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("never-created").join("kynofront.log");

    assert!(
        ProcessLogWriter::open(&path).is_err(),
        "a log file in a directory that does not exist cannot be opened"
    );
}

/// The permission bits of `path` on unix.
#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .expect("stat the file")
        .permissions()
        .mode()
        & 0o777
}

/// A newly created process log is born 0600 (issue #482, R1).
#[cfg(unix)]
#[test]
fn a_newly_created_process_log_is_0600() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = log_path(dir.path());
    let _writer = ProcessLogWriter::open(&path).expect("the log file opens");
    assert_eq!(mode_of(&path), 0o600, "a new process log is born 0600");
}

/// An existing process log keeps its mode; the roll renames it (keeping its
/// mode) and the new active file is born 0600 (issue #482, R1/R3).
#[cfg(unix)]
#[test]
fn an_existing_process_log_and_the_rolled_file_keep_their_modes() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = log_path(dir.path());
    std::fs::write(&path, "from the previous run\n").expect("write the file");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("chmod the log file");
    }
    let mut writer = ProcessLogWriter::open(&path).expect("the log file opens");
    writer
        .write_all(b"before midnight\n")
        .expect("the line is written");
    assert_eq!(mode_of(&path), 0o644, "the existing log keeps its mode");

    let yesterday = Utc::now().date_naive() - Duration::days(1);
    {
        let mut open = writer.open.lock().expect("the lock is free");
        open.date = yesterday;
    }
    writer
        .write_all(b"after midnight\n")
        .expect("the line is written");
    assert_eq!(
        mode_of(&rolled_path(&path, yesterday)),
        0o644,
        "the rolled file keeps its mode"
    );
    assert_eq!(mode_of(&path), 0o600, "the new active log is born 0600");
}
