//! Laravel helpers: what `view('…')`, `route('…')` and `config('…')`
//! point to. Ctrl+click and Ctrl+B use this before asking the language
//! server, as PhpStorm's Laravel plugin does.
//!
//! Everything here reads files on disk; nothing is cached, because the
//! lookups are small (one view file, one config file, the `routes` folder).

use std::fs;
use std::path::{Path, PathBuf};

/// Which helper a string argument belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    View,
    Route,
    Config,
}

/// The string under the caret and the helper it is passed to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub kind: Kind,
    pub name: String,
}

/// A place a reference leads to. `column` is a byte offset in the line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
}

/// A Laravel project has `artisan` in its root.
pub fn is_project(root: &Path) -> bool {
    root.join("artisan").is_file()
}

/// A file named in a log or a stack trace, on this machine: the path
/// itself when it exists, else the same file in the project, found by the
/// longest tail of the path (`/var/www/html/app/A.php` → `<root>/app/A.php`).
pub fn local_file(root: &Path, written: &str) -> Option<PathBuf> {
    let direct = PathBuf::from(written);
    if direct.is_file() {
        return Some(direct.canonicalize().unwrap_or(direct));
    }
    let parts: Vec<&str> = written
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    (0..parts.len()).find_map(|skip| {
        let candidate = parts[skip..]
            .iter()
            .fold(root.to_path_buf(), |path, part| path.join(part));
        candidate.is_file().then_some(candidate)
    })
}

/// The helper call whose first string argument holds byte `caret` of
/// `line`, e.g. `'users.index'` in `return view('users.index');`.
pub fn reference_at(line: &str, caret: usize) -> Option<Reference> {
    let (open, close) = string_at(line, caret)?;
    let name = &line[open + 1..close];
    if name.is_empty() || name.contains(['$', '{']) {
        return None;
    }
    Some(Reference {
        kind: kind_before(line, open)?,
        name: name.to_string(),
    })
}

/// For completion: the helper whose first string argument the caret is
/// typing, and the byte where the name starts. The string need not be
/// closed yet: `view('users.` counts.
pub fn typing_at(line: &str, caret: usize) -> Option<(Kind, usize)> {
    if is_comment(line) {
        return None;
    }
    let caret = caret.min(line.len());
    let open = line.as_bytes()[..caret]
        .iter()
        .rposition(|&byte| byte == b'\'' || byte == b'"')?;
    if line[open + 1..caret].contains(['$', '{', '\\']) {
        return None;
    }
    Some((kind_before(line, open)?, open + 1))
}

/// Characters a name can have: `users.index`, `admin/user-list`, `mail::x`.
pub fn is_name_char(ch: char) -> bool {
    ch.is_alphanumeric() || "_.-/:".contains(ch)
}

/// The helper called right before the quote at `open`: `view(` → View.
fn kind_before(line: &str, open: usize) -> Option<Kind> {
    let before = line[..open].trim_end();
    let before = before.strip_suffix('(')?.trim_end();
    let callee_start = before
        .rfind(|ch: char| !(ch.is_alphanumeric() || "_:@->\\".contains(ch)))
        .map_or(0, |at| at + 1);
    kind_of(&before[callee_start..])
}

fn is_comment(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("//") || trimmed.starts_with('#') || trimmed.starts_with('*')
}

/// The quotes of the string literal around `caret`, quotes included:
/// the nearest quote to the left and its pair to the right. Looking from
/// the caret, not from the line start, keeps `'…'` inside an HTML
/// attribute (`href="{{ route('home') }}"`) a string of its own.
fn string_at(line: &str, caret: usize) -> Option<(usize, usize)> {
    if is_comment(line) {
        return None;
    }
    let bytes = line.as_bytes();
    let caret = caret.min(bytes.len());
    let open = bytes[..caret]
        .iter()
        .rposition(|&byte| byte == b'\'' || byte == b'"')?;
    let quote = bytes[open];
    let mut at = open + 1;
    while at < bytes.len() && bytes[at] != quote {
        at += if bytes[at] == b'\\' { 2 } else { 1 };
    }
    (at < bytes.len() && caret <= at).then_some((open, at))
}

/// `view`, `View::make`, `@include`, `->route`, `Config::get`…
fn kind_of(callee: &str) -> Option<Kind> {
    let callee = callee.trim_start_matches('\\');
    let (class, method) = match callee.rsplit_once("::") {
        Some((class, method)) => (Some(class.rsplit('\\').next().unwrap_or(class)), method),
        None => (None, callee.rsplit("->").next().unwrap_or(callee)),
    };
    let method_call = callee.contains("->");
    match (class, method) {
        (None, "view") => Some(Kind::View),
        (Some("View"), "make" | "first" | "exists") => Some(Kind::View),
        (None, "@include" | "@includeIf" | "@extends" | "@each" | "@component") if !method_call => {
            Some(Kind::View)
        }
        (None, "route" | "to_route" | "routeIs") => Some(Kind::Route),
        (Some("Redirect" | "URL" | "Route"), "route") => Some(Kind::Route),
        (Some("Route"), "has") => Some(Kind::Route),
        (None, "config") if !method_call => Some(Kind::Config),
        (Some("Config"), _) => Some(Kind::Config),
        _ => None,
    }
}

/// Where a reference leads. `Err` says why nothing was found.
pub fn resolve(root: &Path, reference: &Reference) -> Result<Vec<Target>, String> {
    match reference.kind {
        Kind::View => view(root, &reference.name).map(|target| vec![target]),
        Kind::Config => config(root, &reference.name).map(|target| vec![target]),
        Kind::Route => route(root, &reference.name),
    }
}

/// `users.index` → `resources/views/users/index.blade.php`.
fn view(root: &Path, name: &str) -> Result<Target, String> {
    if name.contains("::") {
        return Err(format!(
            "Шаблон пакета «{name}»: переход пока не поддерживается."
        ));
    }
    let relative = name.replace('.', "/");
    let base = root.join("resources").join("views");
    for extension in ["blade.php", "php"] {
        let path = base.join(format!("{relative}.{extension}"));
        if path.is_file() {
            return Ok(Target {
                path,
                line: 0,
                column: 0,
            });
        }
    }
    Err(format!(
        "Шаблон «{name}» не найден: resources/views/{relative}.blade.php"
    ))
}

/// `app.name` → the `'name' =>` line of `config/app.php`.
fn config(root: &Path, key: &str) -> Result<Target, String> {
    let mut parts = key.split('.');
    let file = parts.next().unwrap_or_default();
    let path = root.join("config").join(format!("{file}.php"));
    let text = fs::read_to_string(&path)
        .map_err(|_| format!("Файл настроек config/{file}.php не найден."))?;
    let mut at = 0;
    for part in parts {
        match find_key(&text, at, part) {
            Some(found) => at = found,
            // The file is right; the key may be built in code.
            None => break,
        }
    }
    let (line, column) = line_column(&text, at);
    Ok(Target { path, line, column })
}

/// The next `'key' =>` (or `"key" =>`) at or after byte `from`.
fn find_key(text: &str, from: usize, key: &str) -> Option<usize> {
    let mut search = from;
    loop {
        let found = ["'", "\""]
            .iter()
            .filter_map(|quote| {
                let needle = format!("{quote}{key}{quote}");
                text[search..]
                    .find(&needle)
                    .map(|at| (search + at, needle.len()))
            })
            .min()?;
        let after = text[found.0 + found.1..].trim_start();
        if after.starts_with("=>") {
            return Some(found.0);
        }
        search = found.0 + found.1;
    }
}

/// `users.index` → `->name('users.index')` or `'as' => 'users.index'` in
/// `routes/`. Resource routes (`photos.show` from `Route::resource('photos')`)
/// and names under a group prefix (`->name('show')` in a `name('admin.')`
/// group) are found too, the last only when the suffix is unique.
fn route(root: &Path, name: &str) -> Result<Vec<Target>, String> {
    let mut files = Vec::new();
    php_files(&root.join("routes"), &mut files);
    files.sort();
    if files.is_empty() {
        return Err("Папка routes не найдена.".to_string());
    }
    let texts: Vec<(PathBuf, String)> = files
        .into_iter()
        .filter_map(|path| fs::read_to_string(&path).ok().map(|text| (path, text)))
        .collect();

    let quoted = |value: &str| [format!("'{value}'"), format!("\"{value}\"")];
    let mut exact = Vec::new();
    for (path, text) in &texts {
        for needle in quoted(name) {
            for (at, _) in text.match_indices(&needle) {
                let before = text[..at].trim_end();
                let named = before
                    .strip_suffix('(')
                    .is_some_and(|rest| rest.trim_end().ends_with("name"));
                let aliased = before.strip_suffix("=>").is_some_and(|rest| {
                    rest.trim_end().ends_with("'as'") || rest.trim_end().ends_with("\"as\"")
                });
                if named || aliased {
                    exact.push(target(path, text, at));
                }
            }
        }
    }
    if !exact.is_empty() {
        return Ok(exact);
    }

    // `Route::resource('photos', …)` names photos.index, photos.show…
    if let Some((base, action)) = name.rsplit_once('.') {
        const ACTIONS: [&str; 7] = [
            "index", "create", "store", "show", "edit", "update", "destroy",
        ];
        if ACTIONS.contains(&action) {
            let resource_name = base.rsplit('.').next().unwrap_or(base);
            for (path, text) in &texts {
                for method in ["resource(", "apiResource("] {
                    for value in quoted(base).iter().chain(quoted(resource_name).iter()) {
                        let needle = format!("{method}{value}");
                        if let Some(at) = text.find(&needle) {
                            return Ok(vec![target(path, text, at)]);
                        }
                    }
                }
            }
        }
    }

    // `->name('show')` inside `Route::name('admin.')->group(…)`.
    let mut suffixes = Vec::new();
    for (path, text) in &texts {
        for needle in ["name('", "name(\""] {
            for (at, _) in text.match_indices(needle) {
                let start = at + needle.len();
                let quote = &needle[needle.len() - 1..];
                let Some(end) = text[start..].find(quote) else {
                    continue;
                };
                let value = &text[start..start + end];
                if !value.is_empty()
                    && !value.ends_with('.')
                    && name.len() > value.len()
                    && name.ends_with(value)
                    && name[..name.len() - value.len()].ends_with('.')
                {
                    suffixes.push(target(path, text, start - 1));
                }
            }
        }
    }
    if suffixes.len() == 1 {
        return Ok(suffixes);
    }
    Err(format!("Маршрут «{name}» не найден в routes/."))
}

fn target(path: &Path, text: &str, at: usize) -> Target {
    let (line, column) = line_column(text, at);
    Target {
        path: path.to_path_buf(),
        line,
        column,
    }
}

/// A name to offer in completion, with a hint shown beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name {
    pub name: String,
    pub detail: String,
}

/// Every name of this kind the project has: templates, named routes or
/// config keys, sorted.
pub fn names(root: &Path, kind: Kind) -> Vec<Name> {
    let mut names = match kind {
        Kind::View => view_names(root),
        Kind::Route => route_names(root),
        Kind::Config => config_names(root),
    };
    names.sort_by(|a, b| a.name.cmp(&b.name));
    names.dedup_by(|a, b| a.name == b.name);
    names
}

/// `resources/views/users/index.blade.php` → `users.index`.
fn view_names(root: &Path) -> Vec<Name> {
    let base = root.join("resources").join("views");
    let mut files = Vec::new();
    php_files(&base, &mut files);
    files
        .iter()
        .filter_map(|path| {
            let relative = path
                .strip_prefix(&base)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            let stem = relative
                .strip_suffix(".blade.php")
                .or_else(|| relative.strip_suffix(".php"))?;
            Some(Name {
                name: stem.replace('/', "."),
                detail: format!("views/{relative}"),
            })
        })
        .collect()
}

/// `->name('x')`, `'as' => 'x'` and the seven names of each
/// `Route::resource('x')` in `routes/`.
fn route_names(root: &Path) -> Vec<Name> {
    let routes = root.join("routes");
    let mut files = Vec::new();
    php_files(&routes, &mut files);
    let mut names = Vec::new();
    for path in files {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let file = path.strip_prefix(root).map_or_else(
            |_| path.to_string_lossy().into_owned(),
            |p| p.to_string_lossy().replace('\\', "/"),
        );
        let mut add = |name: String| {
            names.push(Name {
                name,
                detail: file.clone(),
            })
        };
        for (value, before) in string_literals(&text) {
            let before = before.trim_end();
            if let Some(call) = before.strip_suffix('(') {
                let call = call.trim_end();
                if call.ends_with("name") && !value.ends_with('.') {
                    add(value.to_string());
                } else if call.ends_with("::resource") || call.ends_with("::apiResource") {
                    let api = call.ends_with("apiResource");
                    for action in [
                        "index", "create", "store", "show", "edit", "update", "destroy",
                    ] {
                        if !(api && (action == "create" || action == "edit")) {
                            add(format!("{value}.{action}"));
                        }
                    }
                }
            } else if let Some(key) = before.strip_suffix("=>") {
                let key = key.trim_end();
                if key.ends_with("'as'") || key.ends_with("\"as\"") {
                    add(value.to_string());
                }
            }
        }
    }
    names
}

/// `config/app.php` with `'name' => …` → `app.name`, nested arrays too
/// (`database.connections.mysql.host`). The value's start is the hint.
fn config_names(root: &Path) -> Vec<Name> {
    let base = root.join("config");
    let mut files = Vec::new();
    php_files(&base, &mut files);
    let mut names = Vec::new();
    for path in files {
        let Ok(relative) = path.strip_prefix(&base) else {
            continue;
        };
        let file = relative.to_string_lossy().replace('\\', "/");
        let Some(file) = file.strip_suffix(".php").map(|f| f.replace('/', ".")) else {
            continue;
        };
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        names.push(Name {
            name: file.clone(),
            detail: format!("config/{file}.php"),
        });
        for (key, value) in config_keys(&text) {
            names.push(Name {
                name: format!("{file}.{key}"),
                detail: value,
            });
        }
    }
    names
}

/// The keys of a config file's array, dotted, with the start of each value.
fn config_keys(text: &str) -> Vec<(String, String)> {
    let bytes = text.as_bytes();
    let mut keys = Vec::new();
    // (bracket depth, key) of the arrays the scan is inside.
    let mut path: Vec<(usize, String)> = Vec::new();
    let mut depth = 0usize;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'/' if bytes.get(at + 1) == Some(&b'/') => at = skip_line(bytes, at),
            b'#' => at = skip_line(bytes, at),
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at = text[at + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |end| at + 2 + end + 2);
            }
            b'[' | b'(' => {
                depth += 1;
                at += 1;
            }
            b']' | b')' => {
                depth = depth.saturating_sub(1);
                path.retain(|(level, _)| *level <= depth);
                at += 1;
            }
            quote @ (b'\'' | b'"') => {
                let end = string_end(bytes, at, quote);
                let after = text[end..].trim_start();
                if let Some(value) = after.strip_prefix("=>") {
                    let key = &text[at + 1..end - 1];
                    path.retain(|(level, _)| *level < depth);
                    let mut full: Vec<&str> = path.iter().map(|(_, key)| key.as_str()).collect();
                    full.push(key);
                    let value = value.trim_start();
                    let hint: String = value
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(40)
                        .collect();
                    keys.push((full.join("."), hint.trim_end_matches(',').to_string()));
                    // The key opens a nested array: its keys go under it.
                    path.push((depth, key.to_string()));
                }
                at = end;
            }
            _ => at += 1,
        }
    }
    keys
}

fn skip_line(bytes: &[u8], at: usize) -> usize {
    bytes[at..]
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(bytes.len(), |end| at + end)
}

/// The byte after the closing quote of the string opening at `open`.
fn string_end(bytes: &[u8], open: usize, quote: u8) -> usize {
    let mut at = open + 1;
    while at < bytes.len() && bytes[at] != quote {
        at += if bytes[at] == b'\\' { 2 } else { 1 };
    }
    (at + 1).min(bytes.len())
}

/// Each simple string literal of a PHP file with the text before it on
/// its line. Comments are skipped.
fn string_literals(text: &str) -> Vec<(&str, &str)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'/' if bytes.get(at + 1) == Some(&b'/') => at = skip_line(bytes, at),
            b'#' => at = skip_line(bytes, at),
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at = text[at + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |end| at + 2 + end + 2);
            }
            quote @ (b'\'' | b'"') => {
                let end = string_end(bytes, at, quote);
                let value = &text[at + 1..end.saturating_sub(1).max(at + 1)];
                let line_start = text[..at].rfind('\n').map_or(0, |newline| newline + 1);
                if !value.contains(['$', '\\', '\n']) && !value.is_empty() {
                    out.push((value, &text[line_start..at]));
                }
                at = end;
            }
            _ => at += 1,
        }
    }
    out
}

/// Line and byte column of byte `at`. Lines end at `\n`; a `\r` before it
/// belongs to the line and changes no column before it.
fn line_column(text: &str, at: usize) -> (usize, usize) {
    let before = &text[..at];
    let line = before.matches('\n').count();
    let column = at - before.rfind('\n').map_or(0, |newline| newline + 1);
    (line, column)
}

fn php_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            php_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "php") {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(line: &str) -> Option<Reference> {
        let caret = line.find('|').expect("caret mark");
        let line = line.replacen('|', "", 1);
        reference_at(&line, caret)
    }

    fn kind(line: &str) -> Option<(Kind, String)> {
        reference(line).map(|found| (found.kind, found.name))
    }

    #[test]
    fn helpers_are_recognised() {
        let view = |name: &str| Some((Kind::View, name.to_string()));
        assert_eq!(kind("return view('users.|index');"), view("users.index"));
        assert_eq!(kind("return view(\"|home\", $data);"), view("home"));
        assert_eq!(kind("return View::make('a|.b');"), view("a.b"));
        assert_eq!(kind("@extends('layouts.|app')"), view("layouts.app"));
        assert_eq!(kind("@include( 'partials.nav|' )"), view("partials.nav"));
        assert_eq!(kind("$this->view('mail|.welcome');"), view("mail.welcome"));
        assert_eq!(
            kind("<a href=\"{{ route('posts.|show', $post) }}\">"),
            Some((Kind::Route, "posts.show".into()))
        );
        assert_eq!(
            kind("return redirect()->route('|home');"),
            Some((Kind::Route, "home".into()))
        );
        assert_eq!(
            kind("return to_route('lo|gin');"),
            Some((Kind::Route, "login".into()))
        );
        assert_eq!(
            kind("$name = config('app.|name', 'x');"),
            Some((Kind::Config, "app.name".into()))
        );
        assert_eq!(
            kind("\\Config::get('database.|default')"),
            Some((Kind::Config, "database.default".into()))
        );
    }

    #[test]
    fn other_strings_are_not_references() {
        assert_eq!(kind("echo '|hello';"), None);
        assert_eq!(kind("view('a', '|b');"), None);
        assert_eq!(kind("$request->input('|name');"), None);
        assert_eq!(kind("view(\"users.{$id|}\");"), None);
        assert_eq!(kind("// view('|x')"), None);
        assert_eq!(kind("|view('x')"), None);
    }

    #[test]
    fn log_paths_map_into_the_project() {
        let root = project();
        let inside = root.join("config").join("app.php");
        assert_eq!(
            local_file(&root, &inside.to_string_lossy()),
            Some(inside.canonicalize().unwrap())
        );
        assert_eq!(
            local_file(&root, "/var/www/html/config/app.php"),
            Some(root.join("config").join("app.php"))
        );
        assert_eq!(
            local_file(&root, r"D:\Server\site\routes\web.php"),
            Some(root.join("routes").join("web.php"))
        );
        assert_eq!(local_file(&root, "/nowhere/else.php"), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn typing_inside_an_open_string() {
        let typing = |line: &str| {
            let caret = line.find('|').unwrap();
            typing_at(&line.replacen('|', "", 1), caret)
        };
        assert_eq!(typing("return view('users.|"), Some((Kind::View, 13)));
        assert_eq!(typing("return view('|')"), Some((Kind::View, 13)));
        assert_eq!(typing("route(\"ad|"), Some((Kind::Route, 7)));
        assert_eq!(typing("config('app.|name')"), Some((Kind::Config, 8)));
        assert_eq!(typing("echo '|"), None);
        assert_eq!(typing("view(\"a{$b|"), None);
        assert_eq!(typing("view('a', '|"), None);
    }

    #[test]
    fn names_of_views_routes_and_configs() {
        let root = project();
        let list = |kind| -> Vec<String> {
            names(&root, kind)
                .into_iter()
                .map(|name| name.name)
                .collect()
        };
        assert_eq!(list(Kind::View), ["plain", "users.index"]);
        let routes = list(Kind::Route);
        for name in [
            "home",
            "legacy",
            "dashboard",
            "api.x",
            "photos.index",
            "photos.destroy",
        ] {
            assert!(routes.contains(&name.to_string()), "{name} in {routes:?}");
        }
        assert!(!routes.contains(&"admin.".to_string()));
        assert!(!routes.contains(&"welcome".to_string()));
        assert_eq!(
            list(Kind::Config),
            ["app", "app.name", "app.nested", "app.nested.name"]
        );
        let detail = names(&root, Kind::Config)
            .into_iter()
            .find(|name| name.name == "app.name")
            .unwrap()
            .detail;
        assert_eq!(detail, "env('APP_NAME')");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn nested_config_keys_and_comments() {
        let text = "<?php\n// 'skip' => 1,\nreturn [\n  'a' => [\n    'b' => env('X', 'y'), /* 'c' => 2 */\n    'list' => ['one', 'two'],\n  ],\n  \"d\" => true,\n];\n";
        let keys: Vec<String> = config_keys(text).into_iter().map(|(key, _)| key).collect();
        assert_eq!(keys, ["a", "a.b", "a.list", "d"]);
    }

    fn project() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ide-laravel-{}-{next}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.as_path();
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("artisan", "");
        write("resources/views/users/index.blade.php", "<h1>Users</h1>\n");
        write("resources/views/plain.php", "plain\n");
        write(
            "config/app.php",
            "<?php\n\nreturn [\n    'name' => env('APP_NAME'),\n    'nested' => [\n        'name' => 'inner',\n    ],\n];\n",
        );
        write(
            "routes/web.php",
            "<?php\n\nRoute::get('/', fn () => view('home'))->name('home');\nRoute::resource('photos', PhotoController::class);\nRoute::name('admin.')->group(function () {\n    Route::get('/a', A::class)->name('dashboard');\n});\nRoute::get('/b', ['as' => 'legacy', 'uses' => 'X@y']);\n",
        );
        write(
            "routes/api/v1.php",
            "<?php\nRoute::get('/x', X::class)->name(\"api.x\");\n",
        );
        dir
    }

    fn find(root: &Path, kind: Kind, name: &str) -> Result<Vec<(String, usize, usize)>, String> {
        resolve(
            root,
            &Reference {
                kind,
                name: name.to_string(),
            },
        )
        .map(|targets| {
            targets
                .into_iter()
                .map(|target| {
                    let relative = target.path.strip_prefix(root).unwrap();
                    (
                        relative.to_string_lossy().replace('\\', "/"),
                        target.line,
                        target.column,
                    )
                })
                .collect()
        })
    }

    #[test]
    fn views_configs_and_routes_resolve() {
        let dir = project();
        let root = dir.as_path();
        assert!(is_project(root));
        let one = |file: &str, line, column| Ok(vec![(file.to_string(), line, column)]);
        assert_eq!(
            find(root, Kind::View, "users.index"),
            one("resources/views/users/index.blade.php", 0, 0)
        );
        assert_eq!(
            find(root, Kind::View, "plain"),
            one("resources/views/plain.php", 0, 0)
        );
        assert!(find(root, Kind::View, "missing").is_err());
        assert!(find(root, Kind::View, "pkg::x").is_err());

        assert_eq!(
            find(root, Kind::Config, "app.name"),
            one("config/app.php", 3, 4)
        );
        assert_eq!(
            find(root, Kind::Config, "app.nested.name"),
            one("config/app.php", 5, 8)
        );
        assert_eq!(find(root, Kind::Config, "app"), one("config/app.php", 0, 0));
        assert!(find(root, Kind::Config, "nope.key").is_err());

        assert_eq!(
            find(root, Kind::Route, "home"),
            one("routes/web.php", 2, 45)
        );
        assert_eq!(
            find(root, Kind::Route, "photos.show"),
            one("routes/web.php", 3, 7)
        );
        assert_eq!(
            find(root, Kind::Route, "admin.dashboard"),
            one("routes/web.php", 5, 37)
        );
        assert_eq!(
            find(root, Kind::Route, "legacy"),
            one("routes/web.php", 7, 26)
        );
        assert_eq!(
            find(root, Kind::Route, "api.x"),
            one("routes/api/v1.php", 1, 33)
        );
        assert!(find(root, Kind::Route, "nowhere").is_err());
        let _ = fs::remove_dir_all(root);
    }
}
