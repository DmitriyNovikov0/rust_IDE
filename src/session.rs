//! What was open when the editor closed: the project, its tabs, caret
//! positions, and expanded folders. Restored on the next start.
//!
//! Like PhpStorm's `workspace.xml`, but kept outside the project so it never
//! shows up in git: one file per project under `<config>/sessions/`, named
//! by a hash of the project path, plus `last-project.txt` for the start-up.

use std::path::{Path, PathBuf};

use crate::settings::config_dir;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    /// Open files in tab order, each with its caret as a character index.
    pub tabs: Vec<(PathBuf, usize)>,
    /// Index into `tabs` of the focused tab.
    pub active: usize,
    /// Expanded folders in the tree, parents first.
    pub open_dirs: Vec<PathBuf>,
    /// Recently active files, newest first, including closed ones (Ctrl+E).
    pub recent: Vec<PathBuf>,
    /// Breakpoints, open files or not: file and zero-based line.
    pub breakpoints: Vec<(PathBuf, usize)>,
}

impl Session {
    /// The saved session for `root`, if there is one and it is readable.
    pub fn load(root: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(session_path(root)?).ok()?;
        Self::parse(&text, root)
    }

    /// Writes this session for `root` and marks `root` as the last project.
    pub fn save(&self, root: &Path) -> Result<(), String> {
        let path = session_path(root).ok_or("no folder for settings (APPDATA/HOME not set)")?;
        let dir = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
        std::fs::write(&path, self.to_text(root))
            .map_err(|err| format!("{}: {err}", path.display()))?;
        let last = dir.join(LAST_PROJECT);
        std::fs::write(&last, root.to_string_lossy().as_bytes())
            .map_err(|err| format!("{}: {err}", last.display()))
    }

    /// `None` when the file belongs to another project (a hash collision)
    /// or has no `root` line at all.
    fn parse(text: &str, root: &Path) -> Option<Self> {
        let mut session = Self::default();
        let mut owner = None;
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "root" => owner = Some(PathBuf::from(value)),
                "active" => session.active = value.parse().unwrap_or(0),
                "dir" => session.open_dirs.push(PathBuf::from(value)),
                "recent" => session.recent.push(PathBuf::from(value)),
                // `breakpoint = <line> <path>`, the line counted from 1 as shown.
                "breakpoint" => {
                    if let Some((line, path)) = value.split_once(' ') {
                        if let Ok(line @ 1..) = line.parse::<usize>() {
                            session
                                .breakpoints
                                .push((PathBuf::from(path.trim_start()), line - 1));
                        }
                    }
                }
                // `tab = <caret> <path>`: the path may contain spaces, the number cannot.
                "tab" => {
                    if let Some((caret, path)) = value.split_once(' ') {
                        let caret = caret.parse().unwrap_or(0);
                        session.tabs.push((PathBuf::from(path.trim_start()), caret));
                    }
                }
                _ => {}
            }
        }
        (owner.as_deref() == Some(root)).then_some(session)
    }

    fn to_text(&self, root: &Path) -> String {
        let mut text = format!(
            "# Rust-IDE session\nroot = {}\nactive = {}\n",
            root.display(),
            self.active
        );
        for (path, caret) in &self.tabs {
            text.push_str(&format!("tab = {caret} {}\n", path.display()));
        }
        for dir in &self.open_dirs {
            text.push_str(&format!("dir = {}\n", dir.display()));
        }
        for file in &self.recent {
            text.push_str(&format!("recent = {}\n", file.display()));
        }
        for (file, line) in &self.breakpoints {
            text.push_str(&format!("breakpoint = {} {}\n", line + 1, file.display()));
        }
        text
    }
}

const LAST_PROJECT: &str = "last-project.txt";

/// The project that was open when the editor last saved a session, if that
/// folder still exists.
pub fn last_project() -> Option<PathBuf> {
    let file = config_dir()?.join("sessions").join(LAST_PROJECT);
    let path = PathBuf::from(std::fs::read_to_string(file).ok()?.trim());
    path.is_dir().then_some(path)
}

/// A per-project file under `<config>/<folder>/`, named like the
/// session: kept outside the project, so it never reaches git.
pub fn project_file(root: &Path, folder: &str) -> Option<PathBuf> {
    let name = format!("{:016x}.ini", fnv1a(&root.to_string_lossy()));
    Some(config_dir()?.join(folder).join(name))
}

fn session_path(root: &Path) -> Option<PathBuf> {
    let name = format!("{:016x}.ini", fnv1a(&root.to_string_lossy()));
    Some(config_dir()?.join("sessions").join(name))
}

/// FNV-1a: a fixed, tiny hash. `DefaultHasher` may change between Rust
/// releases, which would orphan every saved session after an update.
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::{fnv1a, Session};
    use std::path::{Path, PathBuf};

    #[test]
    fn round_trip_keeps_order_and_spaces() {
        let root = Path::new("/work/my site");
        let session = Session {
            tabs: vec![
                (PathBuf::from("/work/my site/app/User.php"), 42),
                (PathBuf::from("/work/my site/routes/web.php"), 0),
            ],
            active: 1,
            open_dirs: vec![PathBuf::from("/work/my site/app")],
            recent: vec![
                PathBuf::from("/work/my site/routes/web.php"),
                PathBuf::from("/work/my site/old file.php"),
            ],
            breakpoints: vec![
                (PathBuf::from("/work/my site/app/User.php"), 0),
                (PathBuf::from("/work/my site/app/User.php"), 41),
            ],
        };
        assert_eq!(Session::parse(&session.to_text(root), root), Some(session));
    }

    #[test]
    fn another_projects_file_is_rejected() {
        let text = Session::default().to_text(Path::new("/a"));
        assert_eq!(Session::parse(&text, Path::new("/b")), None);
        assert_eq!(Session::parse("tab = 1 /x\n", Path::new("/a")), None);
    }

    #[test]
    fn hash_is_stable() {
        // Pinned: a change here would lose every user's saved sessions.
        assert_eq!(fnv1a(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a("a"), 0xaf63_dc4c_8601_ec8c);
    }
}
