//! Checks PHP with `php -l` and Blade with the Blade grammar.
//! Highlighting is the other plugin's job, so `ide_highlight` opts out.

use std::cell::RefCell;
use std::ffi::c_char;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use highlight::{blade_issues, LanguageId};
use plugin_api::{
    caps, guard, not_handled, path_arg, text_arg, to_u32, CLineComment, CSpanList, Outgoing,
    SpanBuf,
};

plugin_api::export_plugin_info!(caps::SYNTAX | caps::LINE_COMMENT);

// Each thread keeps its own buffer. `CSpan` holds raw pointers, which are
// not `Send`, so this cannot live in a `Mutex` shared by every thread.
thread_local! {
    static OUT: RefCell<SpanBuf> = const { RefCell::new(SpanBuf::new_empty()) };
}

/// Syntax entry. PHP files go through `php -l` when `php` is on `PATH`.
/// Blade files use the Blade grammar for parse errors and directive pairs.
///
/// Returned pointers die on the next call on the same thread.
// The host is the only caller; its pointer contract is documented in `plugin-api`.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn ide_check_syntax(text: *const u8, len: usize, path: *const c_char) -> CSpanList {
    guard(not_handled(), || {
        // SAFETY: the host passes a live buffer and C string for this call.
        let (source, path) = unsafe { (text_arg(text, len), path_arg(path)) };
        check_inner(source, &path)
    })
}

/// Highlight entry. This plugin does not color text.
#[no_mangle]
pub extern "C" fn ide_highlight(_text: *const u8, _len: usize, _path: *const c_char) -> CSpanList {
    not_handled()
}

// The bytes include a trailing NUL. `as_ptr` then stays a valid C string for
// the whole process, so the host can copy it during the call.
const SLASH: &[u8] = b"//\0";
const BLADE_OPEN: &[u8] = b"{{--\0";
const BLADE_CLOSE: &[u8] = b"--}}\0";
const CSS_OPEN: &[u8] = b"/*\0";
const CSS_CLOSE: &[u8] = b"*/\0";
const HTML_OPEN: &[u8] = b"<!--\0";
const HTML_CLOSE: &[u8] = b"-->\0";
const EMPTY: &[u8] = b"\0";

/// Line-comment entry. The marker comes from the file extension.
///
/// PHP stays `//` and Blade stays `{{--` / `--}}`. JSON returns
/// [`CLineComment::no_comment`] so the host does not insert `//`.
/// A panic returns "not handled" so the host can fall back. C cannot unwind.
// The host is the only caller; its pointer contract is documented in `plugin-api`.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn ide_line_comment(path: *const c_char) -> CLineComment {
    guard(CLineComment::not_handled(), || {
        // SAFETY: the host passes a valid C string for this call.
        let path = unsafe { path_arg(path) };
        match comment_for_path(&path) {
            None => CLineComment::no_comment(),
            Some((prefix, suffix)) => pair(prefix, suffix),
        }
    })
}

/// `(prefix, suffix)` for this file name. `None` means "no comment".
///
/// `Option` is the JSON case, not a missing path. An unknown extension is
/// `Some(("//", ""))`, the same default the editor used before this table.
/// `.blade.php` is checked before `.php` because the name ends with both.
fn comment_for_path(path: &str) -> Option<(&'static [u8], &'static [u8])> {
    let name = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".blade.php") || lower.ends_with(".blade") {
        return Some((BLADE_OPEN, BLADE_CLOSE));
    }
    let ext = match lower.rsplit_once('.') {
        Some((_, ext)) => ext,
        None => return Some((SLASH, EMPTY)),
    };
    match ext {
        "php" | "phtml" | "js" | "mjs" | "cjs" | "ts" | "tsx" => Some((SLASH, EMPTY)),
        "css" | "scss" => Some((CSS_OPEN, CSS_CLOSE)),
        "xml" | "html" | "svg" | "vue" | "md" => Some((HTML_OPEN, HTML_CLOSE)),
        "json" => None,
        _ => Some((SLASH, EMPTY)),
    }
}

fn pair(prefix: &'static [u8], suffix: &'static [u8]) -> CLineComment {
    CLineComment {
        prefix: prefix.as_ptr() as *const c_char,
        suffix: suffix.as_ptr() as *const c_char,
    }
}

fn check_inner(source: &str, path: &str) -> CSpanList {
    let issues = match LanguageId::from_path(Path::new(path)) {
        LanguageId::Php => php_lint(source),
        LanguageId::Blade => blade_issues(source).unwrap_or_default(),
        LanguageId::Plain => Vec::new(),
    };
    let rows: Vec<Outgoing> = issues
        .into_iter()
        .map(|issue| Outgoing {
            start: to_u32(issue.start),
            end: to_u32(issue.end),
            kind: 0,
            message: Some(issue.message),
        })
        .collect();
    OUT.with(|buf| buf.borrow_mut().store(&rows))
}

/// Runs `php -l` on `source` through stdin. No `php` on `PATH` means no issues.
///
/// Stdin avoids a temp file per keystroke. `php -l` reads all input before
/// it prints, so writing first and then waiting cannot deadlock.
fn php_lint(source: &str) -> Vec<highlight::Issue> {
    let mut command = Command::new("php");
    command
        .arg("-l")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut command);
    let Ok(mut child) = command.spawn() else {
        return Vec::new();
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(source.as_bytes());
    }
    let Ok(output) = child.wait_with_output() else {
        return Vec::new();
    };
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    spans_from_php_lint(source, &text)
}

/// The release exe is a GUI app. Without `CREATE_NO_WINDOW`, every `php.exe`
/// it starts flashes a console window on screen.
#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_command: &mut Command) {}

fn spans_from_php_lint(source: &str, output: &str) -> Vec<highlight::Issue> {
    let mut issues = Vec::new();
    for line in output.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("no syntax errors") || lower.starts_with("errors parsing") {
            continue;
        }
        if !lower.contains("error") && !lower.contains("warning") {
            continue;
        }
        let line_no = line_number(line).unwrap_or(1);
        let (start, end) = line_range(source, line_no);
        issues.push(highlight::Issue {
            start,
            end,
            message: line.trim().to_string(),
        });
    }
    issues
}

fn line_number(line: &str) -> Option<usize> {
    let marker = " on line ";
    let index = line.rfind(marker)?;
    let digits: String = line[index + marker.len()..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

fn line_range(source: &str, line_no: usize) -> (usize, usize) {
    let mut start = 0;
    for (index, piece) in source.split_inclusive('\n').enumerate() {
        if index + 1 == line_no {
            let trimmed = piece.trim_end_matches(['\n', '\r']);
            let end = start + trimmed.len();
            if end > start {
                return (start, end);
            }
            return (start, (start + 1).min(source.len()));
        }
        start += piece.len();
    }
    if source.is_empty() {
        (0, 0)
    } else {
        let start = source.rfind('\n').map(|i| i + 1).unwrap_or(0);
        (start, source.len())
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::{CStr, CString};

    use super::{ide_line_comment, spans_from_php_lint};

    #[test]
    fn reads_the_php_line() {
        let source = "<?php\n$\n";
        let output = "PHP Parse error:  syntax error, unexpected token in C:\\a.php on line 2\nErrors parsing C:\\a.php\n";
        let issues = spans_from_php_lint(source, output);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].start, source.find('$').unwrap());
        assert!(issues[0].message.contains("syntax error"));
    }

    #[test]
    fn clean_php_has_no_issues() {
        let issues = spans_from_php_lint("<?php\n", "No syntax errors detected in a.php\n");
        assert!(issues.is_empty());
    }

    fn token(path: &str) -> Option<(String, String)> {
        let c_path = CString::new(path).unwrap();
        let spec = ide_line_comment(c_path.as_ptr());
        assert!(!spec.prefix.is_null(), "{path} should be handled");
        let prefix = unsafe { CStr::from_ptr(spec.prefix) }
            .to_str()
            .unwrap()
            .to_string();
        if prefix.is_empty() {
            return None;
        }
        let suffix = if spec.suffix.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(spec.suffix) }
                .to_str()
                .unwrap()
                .to_string()
        };
        Some((prefix, suffix))
    }

    #[test]
    fn line_comment_table_follows_the_extension() {
        let slash = Some(("//".to_string(), String::new()));
        let blade = Some(("{{--".to_string(), "--}}".to_string()));
        let css = Some(("/*".to_string(), "*/".to_string()));
        let html = Some(("<!--".to_string(), "-->".to_string()));
        for path in [
            "a.php",
            "a.phtml",
            "a.js",
            "a.mjs",
            "a.cjs",
            "a.ts",
            "a.tsx",
            "notes.txt",
        ] {
            assert_eq!(token(path), slash, "{path}");
        }
        assert_eq!(token("home.blade.php"), blade);
        assert_eq!(token("layout.blade"), blade);
        assert_eq!(token("app.css"), css);
        assert_eq!(token("app.scss"), css);
        for path in ["a.xml", "a.html", "a.svg", "App.vue", "readme.md"] {
            assert_eq!(token(path), html, "{path}");
        }
        assert_eq!(token("package.json"), None);
        assert_eq!(token("PACKAGE.JSON"), None);
    }
}
