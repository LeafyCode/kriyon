//! The [Remote audit log]'s IO half: one owner-only file in the app data
//! folder that every [Remote access] record is appended to, and stderr beside
//! it. What a record may say is `kriyon_remote::audit`'s; this only writes
//! the line it makes.
//!
//! The file is capped: past [`MAX_BYTES`] it becomes `remote-audit.log.1`
//! (in place of the one before) and a new file starts, so the log never
//! holds more than twice the cap.

use std::path::{Path, PathBuf};

use kriyon_remote::audit::AuditEvent;
use parking_lot::Mutex;

/// The log's file in the app data folder.
pub const FILE_NAME: &str = "remote-audit.log";

/// The size past which the file is set aside and a new one starts: about
/// ten thousand records.
const MAX_BYTES: u64 = 1024 * 1024;

/// The host's [Remote audit log], one per app.
pub struct RemoteAudit {
    path: PathBuf,
    /// One writer at a time, so a record is never set aside half-written.
    writing: Mutex<()>,
}

impl RemoteAudit {
    /// The log kept in `data_dir`.
    #[must_use]
    pub fn in_dir(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(FILE_NAME),
            writing: Mutex::new(()),
        }
    }

    /// Where the log is kept.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Record `event` now. Never fails its caller: a log that can't be
    /// written says so on stderr, where the record goes too.
    pub fn record(&self, event: &AuditEvent) {
        let at_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let line = event.line(at_secs);
        eprintln!("kriyon: remote audit: {line}");
        let _writing = self.writing.lock();
        if let Err(why) = append_capped(&self.path, &line, MAX_BYTES) {
            eprintln!("kriyon: the remote audit log couldn't be written: {why}");
        }
    }
}

/// Record `event` in the app's [Remote audit log].
pub fn record(app: &tauri::AppHandle, event: &AuditEvent) {
    use tauri::Manager as _;
    if let Some(audit) = app.try_state::<RemoteAudit>() {
        audit.record(event);
    }
}

/// Append `line` and a line break to the file at `path`, first setting the
/// file aside as `<path>.1` if it has reached `max_bytes`. A file that can't
/// be set aside (the one before is open in another program, say) takes the
/// record all the same, and is set aside when it can be: a record matters
/// more than the cap.
fn append_capped(path: &Path, line: &str, max_bytes: u64) -> std::io::Result<()> {
    let full = std::fs::metadata(path).is_ok_and(|meta| meta.len() >= max_bytes);
    if full {
        if let Err(why) = std::fs::rename(path, set_aside(path)) {
            eprintln!("kriyon: the remote audit log couldn't be set aside: {why}");
        }
    }
    kriyon_core::private_fs::append_private(path, format!("{line}\n").as_bytes())
}

/// Where a full log is set aside.
fn set_aside(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).expect("reads")
    }

    #[test]
    fn a_record_is_appended_as_one_line() {
        let dir = tempfile::tempdir().expect("a folder");
        let audit = RemoteAudit::in_dir(dir.path());
        audit.record(&AuditEvent::RemoteAccess { on: true });
        audit.record(&AuditEvent::PairingStopped);
        let text = read(audit.path());
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].contains(r#""event":"remote_access_on""#), "{text}");
        assert!(lines[1].contains(r#""event":"pairing_stopped""#), "{text}");
        assert!(text.ends_with('\n'));
    }

    #[cfg(unix)]
    #[test]
    fn the_log_is_the_owners_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("a folder");
        let audit = RemoteAudit::in_dir(dir.path());
        audit.record(&AuditEvent::RemoteAccess { on: true });
        let mode = std::fs::metadata(audit.path())
            .expect("the log")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_full_log_that_cant_be_set_aside_still_takes_the_record() {
        let dir = tempfile::tempdir().expect("a folder");
        let path = dir.path().join(FILE_NAME);
        append_capped(&path, "first", 4).expect("writes");
        // Something is in the way of the set-aside file (on Windows: it is
        // open in another program).
        let in_the_way = set_aside(&path);
        std::fs::create_dir(&in_the_way).expect("a folder in the way");
        std::fs::write(in_the_way.join("held"), b"x").expect("not empty");
        append_capped(&path, "second", 4).expect("still writes");
        assert_eq!(read(&path), "first\nsecond\n");
    }

    #[test]
    fn a_full_log_is_set_aside_and_a_new_one_starts() {
        let dir = tempfile::tempdir().expect("a folder");
        let path = dir.path().join(FILE_NAME);
        append_capped(&path, "first", 12).expect("writes");
        append_capped(&path, "second", 12).expect("writes");
        assert_eq!(read(&path), "first\nsecond\n", "under the cap: one file");
        append_capped(&path, "third", 12).expect("writes");
        assert_eq!(read(&path), "third\n");
        assert_eq!(read(&set_aside(&path)), "first\nsecond\n");
        // The one set aside before is replaced, never a third file.
        append_capped(&path, "fourth-fills-it", 12).expect("writes");
        append_capped(&path, "fifth", 12).expect("writes");
        assert_eq!(read(&path), "fifth\n");
        assert_eq!(read(&set_aside(&path)), "third\nfourth-fills-it\n");
        assert_eq!(std::fs::read_dir(dir.path()).expect("lists").count(), 2);
    }

    #[test]
    fn a_log_that_cant_be_written_never_fails_its_caller() {
        let dir = tempfile::tempdir().expect("a folder");
        // A folder where the file should be: every write fails.
        std::fs::create_dir(dir.path().join(FILE_NAME)).expect("a folder in the way");
        RemoteAudit::in_dir(dir.path()).record(&AuditEvent::RemoteAccess { on: false });
    }
}
