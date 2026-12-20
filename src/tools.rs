//! Tools from the `tools` folder next to the IDE, as Open Server does it:
//! every sub-folder is a tool (`PHP-8.3`, `composer`, `node`, `git`, …).
//! Processes the IDE starts — the terminal, Artisan, formatters — get a
//! PATH with the chosen PHP, a `composer` that runs it, and the other
//! tools first; the system PATH itself is not changed.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::RwLock;

/// One PHP found in `tools`.
#[derive(Clone, Debug, PartialEq)]
pub struct Php {
    /// The folder's name, as the setting keeps it: `PHP-8.3`.
    pub name: String,
    pub dir: PathBuf,
    /// `8.3.6`, from the folder's name or from `php` itself.
    pub version: String,
    /// The binary: `php.exe`, or `php` / `bin/php` elsewhere.
    pub binary: PathBuf,
}

impl Php {
    /// No `php.ini` beside it: PHP runs without its extensions (openssl,
    /// mbstring, pdo_mysql…), and Composer cannot download.
    pub fn needs_ini(&self) -> bool {
        cfg!(windows) && !self.dir.join("php.ini").is_file()
    }
}

/// What `tools` holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tools {
    /// The `tools` folder, when there is one.
    pub dir: Option<PathBuf>,
    /// Newest first.
    pub php: Vec<Php>,
    pub composer: Option<PathBuf>,
    /// Other tools: their name and the folder that goes into PATH.
    pub others: Vec<(String, PathBuf)>,
}

/// The PATH children get; `None` until [`Tools::apply`] — then the IDE's own.
static PATH: RwLock<Option<OsString>> = RwLock::new(None);
/// The PATH the IDE started with, before any tool was put in front.
static SYSTEM_PATH: RwLock<Option<OsString>> = RwLock::new(None);

/// The PHP picked in the terminal's menu, kept between runs.
pub fn load_choice() -> Option<String> {
    let file = crate::settings::config_dir()?.join("php.txt");
    std::fs::read_to_string(file)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|name| !name.is_empty())
}

pub fn save_choice(name: &str) {
    if let Some(dir) = crate::settings::config_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("php.txt"), name);
    }
}

/// Where the PHP of the open project comes from, in this order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhpSource {
    /// Picked in the menu for this project.
    Project,
    /// The newest PHP that `require.php` of `composer.json` accepts.
    Composer(String),
    /// The IDE-wide choice.
    Default,
    /// Nothing chosen: the newest in `tools`.
    Newest,
}

/// The PHP the terminal, Artisan and the formatters get, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhpPick {
    /// A folder name in `tools`; `None` when there is no PHP there.
    pub name: Option<String>,
    pub source: PhpSource,
}

/// The PHP picked for one project. Kept with the IDE's settings, not in
/// the project, so it never reaches git.
pub fn load_project_choice(root: &Path) -> Option<String> {
    let file = crate::session::project_file(root, "php")?;
    std::fs::read_to_string(file)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|name| !name.is_empty())
}

/// `None` forgets the project's own choice.
pub fn save_project_choice(root: &Path, name: Option<&str>) {
    let Some(file) = crate::session::project_file(root, "php") else {
        return;
    };
    match name {
        Some(name) => {
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(file, name);
        }
        None => {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// `require.php` of the project's `composer.json`: `^8.2`, `>=8.1 <8.4`.
pub fn composer_php(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join("composer.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let constraint = json["require"]["php"].as_str()?.trim();
    (!constraint.is_empty()).then(|| constraint.to_string())
}

/// Whether `version` (`8.3.6`) meets a Composer constraint: `||` between
/// alternatives, spaces or commas between parts that must all hold;
/// parts like `^8.2`, `~8.1`, `>=8.1`, `<8.4`, `8.2.*`, `8.2`, `*`.
/// A part it cannot read counts as met.
pub fn satisfies(version: &str, constraint: &str) -> bool {
    let have = version_key(version);
    constraint.split("||").any(|alternative| {
        alternative
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|part| !part.is_empty())
            .all(|part| part_holds(&have, part))
    })
}

fn part_holds(have: &[u32], part: &str) -> bool {
    let part = part.trim_start_matches('v');
    let (operator, rest) = match part {
        _ if part.starts_with(">=") || part.starts_with("<=") => part.split_at(2),
        _ if part.starts_with(['^', '~', '>', '<', '=']) => part.split_at(1),
        _ => ("", part),
    };
    let rest = rest.trim().trim_start_matches('v');
    if rest.is_empty() || rest == "*" {
        return true;
    }
    let wanted: Vec<&str> = rest.split('.').collect();
    let numbers: Vec<u32> = wanted
        .iter()
        .take_while(|piece| piece.chars().all(|c| c.is_ascii_digit()) && !piece.is_empty())
        .filter_map(|piece| piece.parse().ok())
        .collect();
    if numbers.is_empty() {
        return true;
    }
    let cmp = compare(have, &numbers);
    // The first `numbers.len()` parts of `have` equal `numbers`.
    let prefix = |count: usize| have.iter().take(count).eq(numbers.iter().take(count));
    match operator {
        ">=" => cmp.is_ge(),
        "<=" => cmp.is_le() || prefix(numbers.len()),
        ">" => cmp.is_gt() && !prefix(numbers.len()),
        "<" => cmp.is_lt(),
        "^" => cmp.is_ge() && prefix(1),
        // ~8.2 is >=8.2 <9; ~8.2.1 is >=8.2.1 <8.3.
        "~" => cmp.is_ge() && prefix(numbers.len().saturating_sub(1).max(1)),
        // `8.2`, `8.2.*`, `=8.2`: the same leading parts.
        _ => prefix(numbers.len()),
    }
}

/// Compares only as many parts as `wanted` has; missing parts are 0.
fn compare(have: &[u32], wanted: &[u32]) -> std::cmp::Ordering {
    let have: Vec<u32> = (0..wanted.len())
        .map(|index| have.get(index).copied().unwrap_or(0))
        .collect();
    have.as_slice().cmp(wanted)
}

/// Where the latest stable Composer is published.
const COMPOSER_URL: &str = "https://getcomposer.org/download/latest-stable/composer.phar";

/// Downloads `composer.phar` into `tools/composer` with `curl` (built into
/// Windows 10 and later; PowerShell when it is missing), then asks it for
/// its version with `php`. Slow: call it off the UI thread.
pub fn download_composer(tools: &Path, php: Option<&Path>) -> Result<String, String> {
    download_composer_from(COMPOSER_URL, tools, php)
}

fn download_composer_from(url: &str, tools: &Path, php: Option<&Path>) -> Result<String, String> {
    let dir = tools.join("composer");
    std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    let part = dir.join("composer.phar.part");
    let _ = std::fs::remove_file(&part);
    let mut curl = Command::new("curl");
    curl.args(["-fsSL", "--retry", "2", "-o"])
        .arg(&part)
        .arg(url);
    crate::git::hide_console(&mut curl);
    let downloaded = match curl.output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        Err(err) if cfg!(windows) => {
            let script = format!(
                "$ProgressPreference='SilentlyContinue'; \
                 Invoke-WebRequest -UseBasicParsing -Uri '{url}' -OutFile '{}'",
                part.display()
            );
            let mut shell = Command::new("powershell");
            shell.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
            crate::git::hide_console(&mut shell);
            match shell.output() {
                Ok(out) if out.status.success() => Ok(()),
                Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
                Err(_) => Err(format!("нет ни curl, ни PowerShell: {err}")),
            }
        }
        Err(err) => Err(format!("curl не найден: {err}")),
    };
    if let Err(err) = downloaded {
        let _ = std::fs::remove_file(&part);
        return Err(format!("Composer не скачался: {err}"));
    }
    // A proxy's error page is not a phar: the real one starts with a
    // shebang and weighs a few megabytes.
    let head = std::fs::read(&part).unwrap_or_default();
    if head.len() < 100_000 || !head.starts_with(b"#!/usr/bin/env php") {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "Скачалось не то, что ждали ({} байт): {url}",
            head.len()
        ));
    }
    let phar = dir.join("composer.phar");
    std::fs::rename(&part, &phar).map_err(|err| format!("{}: {err}", phar.display()))?;
    let version = php.and_then(|php| {
        let mut command = Command::new(php);
        command.arg(&phar).args(["--version", "--no-ansi"]);
        crate::git::hide_console(&mut command);
        let out = command.output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text.lines().find(|line| line.starts_with("Composer"))?;
        Some(line.trim().to_string())
    });
    Ok(match version {
        Some(version) => format!("Скачан {version}."),
        None => format!("Composer скачан в {}.", phar.display()),
    })
}

/// Opens `dir` itself in the file manager (not its parent, as «Показать
/// в проводнике» does for a file).
pub fn open_folder(dir: &Path) -> Result<(), String> {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(program)
        .arg(dir)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("Не удалось открыть папку: {err}"))
}

/// ConEmu in `tools` (`tools/ConEmu/ConEmu64.exe`), if it is there.
pub fn conemu(tools: &Tools) -> Option<PathBuf> {
    let dir = tools.dir.as_ref()?;
    sub_dirs(dir).into_iter().find_map(|folder| {
        ["ConEmu64.exe", "ConEmu.exe"]
            .iter()
            .map(|name| folder.join(name))
            .find(|path| path.is_file())
    })
}

/// A console window of its own in `root`, with the tools' PATH: ConEmu
/// from `tools` when it is there, else a plain `cmd` window. In UTF-8,
/// as the built-in terminal.
pub fn open_console(tools: &Tools, root: &Path) -> Result<String, String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        let (mut command, what) = match conemu(tools) {
            Some(exe) => {
                let mut command = Command::new(exe);
                command.arg("-NoSingle").arg("-Dir").arg(root).args([
                    "-run",
                    "cmd.exe",
                    "/k",
                    "chcp 65001>nul",
                ]);
                (command, "ConEmu")
            }
            None => {
                let mut command = Command::new("cmd.exe");
                command
                    .args(["/k", "chcp 65001>nul"])
                    .creation_flags(CREATE_NEW_CONSOLE);
                (command, "cmd")
            }
        };
        command.current_dir(root);
        if let Some(path) = path() {
            command.env("PATH", path);
        }
        command
            .spawn()
            .map(|_| format!("Открыта внешняя консоль ({what})."))
            .map_err(|err| format!("Не открыть консоль ({what}): {err}"))
    }
    #[cfg(not(windows))]
    {
        let _ = tools;
        let mut command = Command::new("x-terminal-emulator");
        command.current_dir(root);
        if let Some(path) = path() {
            command.env("PATH", path);
        }
        command
            .spawn()
            .map(|_| "Открыта внешняя консоль.".to_string())
            .map_err(|err| format!("Не открыть консоль: {err}"))
    }
}

/// A `Command` that finds programs in the tools' PATH first.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    if let Some(path) = path() {
        command.env("PATH", path);
    }
    command
}

/// The PATH for a child process, when tools were found.
pub fn path() -> Option<OsString> {
    PATH.read().ok().and_then(|path| path.clone())
}

/// `tools` next to the program, or in a folder above it (so a build in
/// `target/release` finds the project's); one outside `target` wins.
pub fn tools_dir() -> Option<PathBuf> {
    let starts = [
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf)),
        std::env::current_dir().ok(),
    ];
    let mut under_target = None;
    for start in starts.into_iter().flatten() {
        for dir in start.ancestors() {
            let candidate = dir.join("tools");
            if !candidate.is_dir() {
                continue;
            }
            if !candidate
                .components()
                .any(|part| part.as_os_str() == "target")
            {
                return Some(candidate);
            }
            under_target.get_or_insert(candidate);
        }
    }
    under_target
}

/// Where a new `tools` folder goes: beside the program, or above
/// `target` for a build run from the project.
pub fn new_tools_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent()?.to_path_buf();
    while dir.components().any(|part| part.as_os_str() == "target") {
        dir = dir.parent()?.to_path_buf();
    }
    Some(dir.join("tools"))
}

impl Tools {
    /// Looks through `tools` (when there is one).
    pub fn scan() -> Self {
        match tools_dir() {
            Some(dir) => Self::scan_dir(&dir),
            None => Self::default(),
        }
    }

    pub fn scan_dir(dir: &Path) -> Self {
        let mut tools = Tools {
            dir: Some(dir.to_path_buf()),
            ..Self::default()
        };
        for folder in sub_dirs(dir) {
            let name = file_name(&folder);
            if name.starts_with('.') {
                continue;
            }
            if let Some(php) = php_in(&folder) {
                tools.php.push(php);
                continue;
            }
            // A folder of PHP versions: `tools/php/PHP-8.3`.
            let inner: Vec<Php> = sub_dirs(&folder)
                .iter()
                .filter_map(|inner| php_in(inner))
                .collect();
            if !inner.is_empty() {
                tools.php.extend(inner);
                continue;
            }
            let phar = folder.join("composer.phar");
            if phar.is_file() {
                tools.composer = Some(phar);
                continue;
            }
            let bin = folder.join("bin");
            if has_programs(&bin) {
                tools.others.push((name, bin));
            } else if has_programs(&folder) {
                tools.others.push((name, folder));
            }
        }
        if tools.composer.is_none() && dir.join("composer.phar").is_file() {
            tools.composer = Some(dir.join("composer.phar"));
        }
        tools
            .php
            .sort_by_key(|php| std::cmp::Reverse(version_key(&php.version)));
        tools.others.sort();
        tools
    }

    /// The PHP to use: the one named, or the newest.
    pub fn chosen_php(&self, name: Option<&str>) -> Option<&Php> {
        name.and_then(|name| self.php.iter().find(|php| php.name == name))
            .or_else(|| self.php.first())
    }

    /// The PHP for a project folder (`None`: loose files): its own choice,
    /// else what `composer.json` asks for, else the IDE-wide `default`.
    pub fn pick_for(&self, root: Option<&Path>, default: Option<&str>) -> PhpPick {
        let own = root.and_then(load_project_choice);
        self.pick(root, own, default)
    }

    /// [`Self::pick_for`] with the project's own choice given.
    fn pick(&self, root: Option<&Path>, own: Option<String>, default: Option<&str>) -> PhpPick {
        let known = |name: &str| self.php.iter().any(|php| php.name == name);
        if let Some(root) = root {
            if let Some(name) = own.filter(|name| known(name)) {
                return PhpPick {
                    name: Some(name),
                    source: PhpSource::Project,
                };
            }
            if let Some(constraint) = composer_php(root) {
                // Newest first, so the first match is the newest that fits.
                if let Some(php) = self
                    .php
                    .iter()
                    .find(|php| satisfies(&php.version, &constraint))
                {
                    return PhpPick {
                        name: Some(php.name.clone()),
                        source: PhpSource::Composer(constraint),
                    };
                }
            }
        }
        match default.filter(|name| known(name)) {
            Some(name) => PhpPick {
                name: Some(name.to_string()),
                source: PhpSource::Default,
            },
            None => PhpPick {
                name: self.php.first().map(|php| php.name.clone()),
                source: PhpSource::Newest,
            },
        }
    }

    /// Builds the PATH children get, and the `composer` wrapper for the
    /// chosen PHP. Without tools the IDE's own PATH stays.
    pub fn apply(&self, php: Option<&str>) {
        let system = {
            let mut saved = SYSTEM_PATH.write().unwrap_or_else(|err| err.into_inner());
            saved
                .get_or_insert_with(|| std::env::var_os("PATH").unwrap_or_default())
                .clone()
        };
        let mut front: Vec<PathBuf> = Vec::new();
        if let (Some(dir), Some(phar)) = (&self.dir, &self.composer) {
            if let Some(shims) = write_composer_shim(dir, phar) {
                front.push(shims);
            }
        }
        if let Some(php) = self.chosen_php(php) {
            front.push(php.binary.parent().unwrap_or(&php.dir).to_path_buf());
        }
        front.extend(self.others.iter().map(|(_, dir)| dir.clone()));
        let value = if front.is_empty() {
            None
        } else {
            let mut all: Vec<PathBuf> = front;
            all.extend(std::env::split_paths(&system));
            std::env::join_paths(all).ok()
        };
        *PATH.write().unwrap_or_else(|err| err.into_inner()) = value;
    }
}

/// `tools/.bin/composer(.bat)`: Composer by whatever `php` PATH finds
/// first — the chosen one. Returns the folder for PATH.
fn write_composer_shim(tools: &Path, phar: &Path) -> Option<PathBuf> {
    let shims = tools.join(".bin");
    std::fs::create_dir_all(&shims).ok()?;
    let (file, text) = if cfg!(windows) {
        (
            shims.join("composer.bat"),
            format!("@php \"{}\" %*\r\n", phar.display()),
        )
    } else {
        (
            shims.join("composer"),
            format!("#!/bin/sh\nexec php \"{}\" \"$@\"\n", phar.display()),
        )
    };
    if std::fs::read_to_string(&file).ok().as_deref() != Some(text.as_str()) {
        std::fs::write(&file, text).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).ok()?;
        }
    }
    Some(shims)
}

/// The extensions a Laravel project needs, as `php.ini` writes them.
const EXTENSIONS: &[&str] = &[
    "curl",
    "fileinfo",
    "gd",
    "intl",
    "mbstring",
    "openssl",
    "pdo_mysql",
    "pdo_pgsql",
    "pdo_sqlite",
    "sqlite3",
    "zip",
];

/// `php.ini` from the `php.ini-development` beside it, with `extension_dir`
/// and the extensions a Laravel project needs switched on (those whose
/// DLL is there).
pub fn make_php_ini(php: &Php) -> Result<String, String> {
    let target = php.dir.join("php.ini");
    if target.exists() {
        return Err("php.ini уже есть.".to_string());
    }
    let source = ["php.ini-development", "php.ini-production"]
        .iter()
        .map(|name| php.dir.join(name))
        .find(|path| path.is_file())
        .ok_or("Рядом с php.exe нет php.ini-development: это не официальная сборка PHP?")?;
    let text =
        std::fs::read_to_string(&source).map_err(|err| format!("{}: {err}", source.display()))?;
    let ext = php.dir.join("ext");
    let has = |name: &str| ext.join(format!("php_{name}.dll")).is_file() || !cfg!(windows);
    let mut enabled = Vec::new();
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            let trimmed = line.trim();
            if trimmed == ";extension_dir = \"ext\"" {
                return "extension_dir = \"ext\"".to_string();
            }
            if let Some(name) = trimmed.strip_prefix(";extension=") {
                let name = name.trim();
                if EXTENSIONS.contains(&name) && has(name) {
                    enabled.push(name.to_string());
                    return format!("extension={name}");
                }
            }
            line.to_string()
        })
        .collect();
    std::fs::write(&target, lines.join("\r\n") + "\r\n")
        .map_err(|err| format!("{}: {err}", target.display()))?;
    Ok(format!(
        "php.ini создан для {}: включены {}.",
        php.name,
        if enabled.is_empty() {
            "только extension_dir".to_string()
        } else {
            enabled.join(", ")
        }
    ))
}

fn sub_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect()
        })
        .unwrap_or_default();
    dirs.sort();
    dirs
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The PHP in `dir`, if it holds one.
fn php_in(dir: &Path) -> Option<Php> {
    let binary = if cfg!(windows) {
        Some(dir.join("php.exe")).filter(|path| path.is_file())
    } else {
        [dir.join("bin/php"), dir.join("php")]
            .into_iter()
            .find(|path| path.is_file())
    }?;
    let name = file_name(dir);
    let version = version_in(&name).unwrap_or_else(|| ask_version(&binary));
    Some(Php {
        name,
        dir: dir.to_path_buf(),
        version,
        binary,
    })
}

/// `8.3.6` out of `php-8.3.6-Win32-vs16-x64` or `PHP-8.3`.
fn version_in(name: &str) -> Option<String> {
    let start = name.find(|ch: char| ch.is_ascii_digit())?;
    let version: String = name[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
        .collect();
    let version = version.trim_end_matches('.');
    version.contains('.').then(|| version.to_string())
}

/// The version PHP itself reports; `?` if it does not run.
fn ask_version(binary: &Path) -> String {
    let mut command = Command::new(binary);
    command.args(["-r", "echo PHP_VERSION;"]);
    crate::git::hide_console(&mut command);
    command
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|version| !version.is_empty())
        .unwrap_or_else(|| "?".to_string())
}

/// `8.10` after `8.9`: the numbers compared one by one.
fn version_key(version: &str) -> Vec<u32> {
    version
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

/// A folder with programs in it: `.exe`, `.bat`, `.cmd` on Windows,
/// executable files elsewhere.
fn has_programs(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if !path.is_file() {
            return false;
        }
        if cfg!(windows) {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ["exe", "bat", "cmd"].contains(&ext.to_lowercase().as_str()))
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                entry
                    .metadata()
                    .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
            }
            #[cfg(not(unix))]
            {
                false
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_from_folder_names() {
        assert_eq!(version_in("PHP-8.3").as_deref(), Some("8.3"));
        assert_eq!(
            version_in("php-8.3.6-Win32-vs16-x64").as_deref(),
            Some("8.3.6")
        );
        assert_eq!(version_in("PHP_7.4.33").as_deref(), Some("7.4.33"));
        assert_eq!(version_in("php"), None);
        assert!(version_key("8.10") > version_key("8.9"));
    }

    #[test]
    fn composer_constraints_pick_versions() {
        assert!(satisfies("8.3.6", "^8.2"));
        assert!(!satisfies("8.1.0", "^8.2"));
        assert!(!satisfies("9.0.0", "^8.2"));
        assert!(satisfies("8.4.1", "~8.2"));
        assert!(!satisfies("8.3.0", "~8.2.1"));
        assert!(satisfies("8.2.9", "~8.2.1"));
        assert!(satisfies("8.3.0", ">=8.1 <8.4"));
        assert!(!satisfies("8.4.0", ">=8.1 <8.4"));
        assert!(satisfies("8.4.0", ">=8.1,<=8.4"));
        assert!(satisfies("7.4.33", "^7.4|| ^8.0"));
        assert!(satisfies("8.2.0", "8.2.*"));
        assert!(!satisfies("8.3.0", "8.2.*"));
        assert!(satisfies("8.0", "*"));
        assert!(!satisfies("8.2.0", ">8.2"));
        assert!(satisfies("8.3.0", ">8.2"));
    }

    #[test]
    fn a_project_choice_wins_then_composer_then_the_default() {
        let php = |name: &str, version: &str| Php {
            name: name.into(),
            dir: PathBuf::from(name),
            version: version.into(),
            binary: PathBuf::from(name),
        };
        let tools = Tools {
            php: vec![
                php("PHP-8.3", "8.3"),
                php("PHP-8.1", "8.1"),
                php("PHP-7.4", "7.4"),
            ],
            ..Tools::default()
        };
        let project = std::env::temp_dir().join(format!("ide-php-pick-{}", std::process::id()));
        std::fs::create_dir_all(&project).unwrap();
        let pick = tools.pick(Some(&project), None, Some("PHP-7.4"));
        assert_eq!(pick.name.as_deref(), Some("PHP-7.4"));
        assert_eq!(pick.source, PhpSource::Default);
        std::fs::write(
            project.join("composer.json"),
            r#"{"require":{"php":"^8.0"}}"#,
        )
        .unwrap();
        let pick = tools.pick(Some(&project), None, Some("PHP-7.4"));
        assert_eq!(pick.name.as_deref(), Some("PHP-8.3"));
        assert_eq!(pick.source, PhpSource::Composer("^8.0".into()));
        let pick = tools.pick(Some(&project), Some("PHP-8.1".into()), None);
        assert_eq!(pick.name.as_deref(), Some("PHP-8.1"));
        assert_eq!(pick.source, PhpSource::Project);
        // A choice whose folder is gone falls through.
        let pick = tools.pick(Some(&project), Some("PHP-5.6".into()), None);
        assert_eq!(pick.source, PhpSource::Composer("^8.0".into()));
        // Nothing fits the constraint: the default.
        std::fs::write(project.join("composer.json"), r#"{"require":{"php":"^9"}}"#).unwrap();
        assert_eq!(
            tools.pick(Some(&project), None, None).source,
            PhpSource::Newest
        );
        // Loose files have no project.
        let pick = tools.pick(None, Some("PHP-8.1".into()), None);
        assert_eq!(pick.name.as_deref(), Some("PHP-8.3"));
        let _ = std::fs::remove_dir_all(&project);
    }

    /// `file://` stands in for getcomposer.org: curl reads it the same way.
    #[cfg(unix)]
    #[test]
    fn composer_is_downloaded_checked_and_asked_for_its_version() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("ide-composer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let mut phar = b"#!/usr/bin/env php\n".to_vec();
        phar.resize(200_000, b'x');
        std::fs::write(base.join("good.phar"), &phar).unwrap();
        std::fs::write(base.join("page.html"), "<html>blocked</html>").unwrap();
        let php = base.join("php");
        std::fs::write(
            &php,
            "#!/bin/sh\necho 'Composer version 2.8.4 2024-12-11'\n",
        )
        .unwrap();
        std::fs::set_permissions(&php, std::fs::Permissions::from_mode(0o755)).unwrap();
        let tools = base.join("tools");
        let url = |name: &str| format!("file://{}", base.join(name).display());

        let err = download_composer_from(&url("page.html"), &tools, Some(&php)).unwrap_err();
        assert!(err.contains("не то"), "{err}");
        assert!(!tools.join("composer/composer.phar").exists());
        let err = download_composer_from(&url("missing"), &tools, None).unwrap_err();
        assert!(err.contains("не скачался"), "{err}");

        let done = download_composer_from(&url("good.phar"), &tools, Some(&php)).unwrap();
        assert_eq!(done, "Скачан Composer version 2.8.4 2024-12-11.");
        assert!(!tools.join("composer/composer.phar.part").exists());
        assert_eq!(
            Tools::scan_dir(&tools).composer,
            Some(tools.join("composer/composer.phar"))
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn php_ini_switches_on_what_laravel_needs() {
        let dir = std::env::temp_dir().join(format!("ide-ini-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ext")).unwrap();
        for name in ["openssl", "mbstring", "pdo_mysql"] {
            std::fs::write(dir.join(format!("ext/php_{name}.dll")), "").unwrap();
        }
        std::fs::write(
            dir.join("php.ini-development"),
            "[PHP]\n;extension_dir = \"ext\"\n;extension=openssl\n;extension=mbstring\n;extension=pdo_mysql\n;extension=oci8_19\n;extension=pdo_pgsql\n",
        )
        .unwrap();
        let php = Php {
            name: "PHP-8.3".into(),
            dir: dir.clone(),
            version: "8.3".into(),
            binary: dir.join("php.exe"),
        };
        let done = make_php_ini(&php).unwrap();
        let ini = std::fs::read_to_string(dir.join("php.ini")).unwrap();
        assert!(ini.contains("\nextension_dir = \"ext\""), "{ini}");
        assert!(ini.contains("\nextension=openssl") && ini.contains("\nextension=pdo_mysql"));
        assert!(ini.contains(";extension=oci8_19"), "not wanted: stays off");
        if cfg!(windows) {
            assert!(ini.contains(";extension=pdo_pgsql"), "no DLL: stays off");
        }
        assert!(done.contains("openssl"), "{done}");
        assert!(make_php_ini(&php).is_err(), "an existing php.ini is kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn tools_become_the_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ide-tools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let program = |path: PathBuf, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        program(dir.join("PHP-7.4/bin/php"), "#!/bin/sh\necho 7.4.33\n");
        program(
            dir.join("php/PHP-8.3/bin/php"),
            "#!/bin/sh\necho php83 \"$@\"\n",
        );
        program(dir.join("node-v20/bin/node"), "#!/bin/sh\n");
        program(dir.join("ripgrep/rg"), "#!/bin/sh\n");
        std::fs::create_dir_all(dir.join("composer")).unwrap();
        std::fs::write(dir.join("composer/composer.phar"), "").unwrap();
        std::fs::create_dir_all(dir.join("notes")).unwrap();
        std::fs::write(dir.join("notes/readme.txt"), "").unwrap();
        std::fs::write(dir.join("db.so"), "").unwrap();

        let tools = Tools::scan_dir(&dir);
        let names: Vec<&str> = tools.php.iter().map(|php| php.name.as_str()).collect();
        assert_eq!(
            names,
            ["PHP-8.3", "PHP-7.4"],
            "newest first, nested folders too"
        );
        assert_eq!(tools.composer, Some(dir.join("composer/composer.phar")));
        assert_eq!(
            tools.others,
            vec![
                ("node-v20".to_string(), dir.join("node-v20/bin")),
                ("ripgrep".to_string(), dir.join("ripgrep")),
            ]
        );
        assert_eq!(tools.chosen_php(Some("PHP-7.4")).unwrap().version, "7.4");
        assert_eq!(tools.chosen_php(Some("gone")).unwrap().name, "PHP-8.3");

        tools.apply(Some("PHP-8.3"));
        let path = path().unwrap();
        let parts: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert_eq!(parts[0], dir.join(".bin"));
        assert_eq!(parts[1], dir.join("php/PHP-8.3/bin"));
        assert!(!parts.contains(&dir.join("PHP-7.4/bin")), "one PHP only");
        // `composer` runs Composer by the chosen PHP.
        let out = command("composer").arg("--version").output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            said.contains("php83") && said.contains("composer.phar"),
            "{said}"
        );
        let _ = std::fs::remove_dir_all(&dir);
        *PATH.write().unwrap() = None;
    }
}
