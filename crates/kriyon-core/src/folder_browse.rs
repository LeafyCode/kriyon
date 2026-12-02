//! [Folder browsing] (ADR-0068): what a Controller's folder picker may see
//! and make under the one browse root, the home folder. The path itself is
//! checked first with `folder::check_folder`; this lists a [Checked folder]'s
//! folders and makes one new folder in it.

use std::path::Path;

use crate::folder::{check_folder, CheckedFolder, FolderRefusal};
use crate::paths::Canonical as _;

/// The longest folder name a listing gives, in bytes; a longer one is cut.
pub const MAX_FOLDER_NAME: usize = 255;

/// The most folders one listing gives.
pub const MAX_LISTED_FOLDERS: usize = 500;

/// One folder in a listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderEntry {
    /// Its name, cut to [`MAX_FOLDER_NAME`] bytes.
    pub name: String,
    /// It has a `.git` inside: a git repository's top.
    pub is_git: bool,
}

/// Whether `name` may be made as a new folder: one plain part, not empty,
/// at most [`MAX_FOLDER_NAME`] bytes, no `/` or `\`, not starting with `.`
/// (no `.` or `..`, nothing hidden), no control characters.
#[must_use]
pub fn new_folder_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_FOLDER_NAME
        && !name.starts_with('.')
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

/// The folders inside `dir`, for a picker: sorted by name, hidden ones
/// (a leading `.`, or hidden by the computer itself) and files left out, as are symlinks whose target is not
/// a folder inside `root` and names that aren't UTF-8 (no path could name
/// them). At most `limit`, and whether there were more.
///
/// # Errors
/// When `dir` can't be read.
pub fn list_folders(
    dir: &CheckedFolder,
    root: &Path,
    limit: usize,
) -> std::io::Result<(Vec<FolderEntry>, bool)> {
    let root = root.canonical()?;
    let mut found: Vec<FolderEntry> = std::fs::read_dir(dir.canonical())?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with('.') || entry.metadata().is_ok_and(|meta| hidden_by_os(&meta)) {
                return None;
            }
            let kind = entry.file_type().ok()?;
            let path = entry.path();
            let is_folder = if kind.is_symlink() {
                path.canonical()
                    .is_ok_and(|target| target.is_dir() && target.starts_with(&root))
            } else {
                kind.is_dir()
            };
            is_folder.then(|| FolderEntry {
                is_git: path.join(".git").exists(),
                name: crate::readable::cut(&name, MAX_FOLDER_NAME),
            })
        })
        .collect();
    found.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    let more = found.len() > limit;
    found.truncate(limit);
    Ok((found, more))
}

/// Whether the computer itself hides this entry: macOS's hidden flag (as
/// on `~/Library`), or Windows' hidden or system attribute (as on `AppData`
/// and the old junctions beside it). Read from the entry, not its target.
fn hidden_by_os(meta: &std::fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt as _;
        const UF_HIDDEN: u32 = 0x8000;
        meta.st_flags() & UF_HIDDEN != 0
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
        meta.file_attributes() & HIDDEN_OR_SYSTEM != 0
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = meta;
        false
    }
}

/// Make the one folder `name` inside `parent` (never its parents), and
/// check it as [`check_folder`] does against `root`. One that is there
/// already is used as it is, so asking twice makes it once.
///
/// # Errors
/// `NotNormal` for a name [`new_folder_name_ok`] refuses, `NotADirectory`
/// when it can't be made (or a file has that name), or the check's refusal.
pub fn make_folder(
    parent: &CheckedFolder,
    name: &str,
    root: &Path,
) -> Result<CheckedFolder, FolderRefusal> {
    if !new_folder_name_ok(name) {
        return Err(FolderRefusal::NotNormal);
    }
    let path = parent.canonical().join(name);
    match std::fs::create_dir(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(FolderRefusal::NotADirectory),
    }
    let text = path.to_str().ok_or(FolderRefusal::NotADirectory)?;
    check_folder(text, &[root.to_path_buf()])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked(dir: &Path) -> CheckedFolder {
        check_folder(dir.to_str().unwrap(), &[dir.to_path_buf()]).unwrap()
    }

    fn names(listed: &[FolderEntry]) -> Vec<&str> {
        listed.iter().map(|entry| entry.name.as_str()).collect()
    }

    /// A folder the computer itself hides (macOS's hidden flag, as on
    /// `~/Library`; Windows' hidden or system attribute, as on `AppData`) is
    /// left out like a dot folder.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_the_computer_hides_is_left_out() {
        let root = tempfile::tempdir().unwrap();
        for dir in ["Library", "shown"] {
            std::fs::create_dir(root.path().join(dir)).unwrap();
        }
        let hid = std::process::Command::new("chflags")
            .arg("hidden")
            .arg(root.path().join("Library"))
            .status()
            .unwrap();
        assert!(hid.success());
        let (listed, _) = list_folders(&checked(root.path()), root.path(), 10).unwrap();
        assert_eq!(names(&listed), ["shown"]);
    }

    #[test]
    fn a_listing_gives_folders_only_sorted_and_hidden_ones_left_out() {
        let root = tempfile::tempdir().unwrap();
        for dir in ["beta", "Alpha", ".hidden", "gamma"] {
            std::fs::create_dir(root.path().join(dir)).unwrap();
        }
        std::fs::write(root.path().join("file.txt"), "x").unwrap();
        let (listed, more) = list_folders(&checked(root.path()), root.path(), 10).unwrap();
        assert_eq!(names(&listed), ["Alpha", "beta", "gamma"]);
        assert!(!more);
    }

    #[test]
    fn a_listing_says_which_folders_are_git_repositories() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("repo/.git")).unwrap();
        std::fs::create_dir(root.path().join("plain")).unwrap();
        let (listed, _) = list_folders(&checked(root.path()), root.path(), 10).unwrap();
        assert_eq!(
            listed,
            [
                FolderEntry {
                    name: "plain".into(),
                    is_git: false
                },
                FolderEntry {
                    name: "repo".into(),
                    is_git: true
                },
            ]
        );
    }

    #[test]
    fn a_long_listing_stops_at_its_limit_and_says_there_is_more() {
        let root = tempfile::tempdir().unwrap();
        for i in 0..5 {
            std::fs::create_dir(root.path().join(format!("d{i}"))).unwrap();
        }
        let (listed, more) = list_folders(&checked(root.path()), root.path(), 3).unwrap();
        assert_eq!(names(&listed), ["d0", "d1", "d2"]);
        assert!(more);
        let (_, more) = list_folders(&checked(root.path()), root.path(), 5).unwrap();
        assert!(!more);
    }

    // Windows makes symlinks only with a privilege; the rule is the same.
    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_root_is_left_out_and_one_inside_is_listed() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("real")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("escape")).unwrap();
        std::os::unix::fs::symlink(root.path().join("real"), root.path().join("alias")).unwrap();
        std::fs::write(root.path().join("file"), "x").unwrap();
        std::os::unix::fs::symlink(root.path().join("file"), root.path().join("to-file")).unwrap();
        let (listed, _) = list_folders(&checked(root.path()), root.path(), 10).unwrap();
        assert_eq!(names(&listed), ["alias", "real"]);
    }

    #[test]
    fn a_new_folder_name_is_one_plain_part() {
        for good in ["app", "my app", "café", &"x".repeat(255)] {
            assert!(new_folder_name_ok(good), "{good:?}");
        }
        for bad in [
            "",
            ".",
            "..",
            ".hidden",
            "a/b",
            "a\\b",
            "a\nb",
            "a\u{0}b",
            &"x".repeat(256),
        ] {
            assert!(!new_folder_name_ok(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_new_folder_is_made_once_and_checked() {
        let root = tempfile::tempdir().unwrap();
        let parent = checked(root.path());
        let made = make_folder(&parent, "fresh", root.path()).unwrap();
        assert_eq!(
            made.canonical(),
            root.path().canonical().unwrap().join("fresh")
        );
        // Asked again: the same folder, not an error.
        assert_eq!(make_folder(&parent, "fresh", root.path()).unwrap(), made);
    }

    #[test]
    fn a_new_folder_is_never_made_recursively_or_with_a_bad_name() {
        let root = tempfile::tempdir().unwrap();
        let parent = checked(root.path());
        assert_eq!(
            make_folder(&parent, "a/b", root.path()),
            Err(FolderRefusal::NotNormal)
        );
        assert!(!root.path().join("a").exists());
        assert_eq!(
            make_folder(&parent, "..", root.path()),
            Err(FolderRefusal::NotNormal)
        );
    }

    #[test]
    fn a_new_folder_where_a_file_is_is_refused() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("taken"), "x").unwrap();
        assert_eq!(
            make_folder(&checked(root.path()), "taken", root.path()),
            Err(FolderRefusal::NotADirectory)
        );
    }

    #[test]
    fn a_new_folder_outside_the_root_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        assert_eq!(
            make_folder(&checked(elsewhere.path()), "x", root.path()),
            Err(FolderRefusal::OutsideApprovedRoots)
        );
    }
}
