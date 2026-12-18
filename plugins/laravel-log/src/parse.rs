//! Laravel's log format (Monolog's line formatter):
//!
//! ```text
//! [2026-10-09 10:59:21] local.ERROR: Message {"exception":"[object] (Class(code: 0): Message at /app/File.php:12)
//! [stacktrace]
//! #0 /app/Other.php(34): Class->method()
//! #1 {main}
//! "}
//! [2026-10-09 10:59:22] local.INFO: Hello {"user":1} []
//! ```
//!
//! Each entry starts on a line with `[time] env.LEVEL: `; everything up
//! to the next such line belongs to it.

/// Monolog's levels, most severe first. The index is the level's code.
pub const LEVELS: [&str; 8] = [
    "EMERGENCY",
    "ALERT",
    "CRITICAL",
    "ERROR",
    "WARNING",
    "NOTICE",
    "INFO",
    "DEBUG",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrame {
    /// Empty for `[internal function]` and `{main}`.
    pub file: String,
    pub line: u32,
    pub call: String,
}

impl StackFrame {
    /// Framework and package code, hidden on request.
    pub fn is_vendor(&self) -> bool {
        self.file.is_empty() || self.file.contains("/vendor/") || self.file.contains("\\vendor\\")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    pub time: String,
    pub env: String,
    /// Index into [`LEVELS`].
    pub level: usize,
    pub message: String,
    /// The exception's class, with its namespace; empty when none.
    pub exception: String,
    /// Where the exception was thrown.
    pub location: Option<(String, u32)>,
    pub frames: Vec<StackFrame>,
    /// The context and extra data: pretty JSON when it parses, else as written.
    pub context: String,
    /// The entry as it is in the file.
    pub raw: String,
    /// Line of the file where the entry starts, from 1.
    pub line: u32,
}

/// `[time] env.LEVEL: ` at the start of `line`: time, env, level and
/// where the message starts.
pub fn header(line: &str) -> Option<(&str, &str, usize, usize)> {
    let rest = line.strip_prefix('[')?;
    let close = rest.find("] ")?;
    let time = &rest[..close];
    // `2026-10-09 10:59:21`, maybe with fractions and a zone.
    let bytes = time.as_bytes();
    let looks_like_time = bytes.len() >= 19
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && (bytes[10] == b' ' || bytes[10] == b'T')
        && bytes[13] == b':'
        && bytes[..4].iter().all(u8::is_ascii_digit);
    if !looks_like_time {
        return None;
    }
    let after = &rest[close + 2..];
    let colon = after.find(": ")?;
    let (env, level) = after[..colon].rsplit_once('.')?;
    let level = LEVELS
        .iter()
        .position(|name| name.eq_ignore_ascii_case(level))?;
    if env.contains(' ') {
        return None;
    }
    let message_at = 1 + close + 2 + colon + 2;
    Some((time, env, level, message_at))
}

/// Splits `text` into entries. `first_line` is the line number of its
/// first line in the file (from 1).
pub fn entries(text: &str, first_line: u32) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut start: Option<(usize, u32)> = None;
    let mut offset = 0;
    for (line_no, line) in (first_line..).zip(text.split_inclusive('\n')) {
        if header(line).is_some() {
            if let Some((from, at_line)) = start {
                out.push(entry(&text[from..offset], at_line));
            }
            start = Some((offset, line_no));
        }
        offset += line.len();
    }
    if let Some((from, at_line)) = start {
        out.push(entry(&text[from..], at_line));
    }
    out
}

/// Byte offsets where entries start, for reading on from the last one.
pub fn entry_starts(text: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if header(line).is_some() {
            starts.push(offset);
        }
        offset += line.len();
    }
    starts
}

fn entry(raw: &str, line: u32) -> Entry {
    let raw = raw.trim_end_matches(['\r', '\n']);
    let (time, env, level, message_at) = header(raw).unwrap_or(("", "", 6, 0));
    let mut entry = Entry {
        time: time.to_string(),
        env: env.to_string(),
        level,
        raw: raw.to_string(),
        line,
        ..Entry::default()
    };
    let body = &raw[message_at..];
    const MARK: &str = "\"exception\":\"[object] (";
    if let Some(mark) = body.find(MARK) {
        // The context object opens before "exception"; the message ends there.
        let context_start = body[..mark].rfind(" {").unwrap_or(mark);
        entry.message = body[..context_start].trim().to_string();
        let other_keys = body[context_start..mark]
            .trim()
            .trim_start_matches('{')
            .trim_end_matches(',');
        if !other_keys.is_empty() {
            entry.context = format!("{{{other_keys}}}");
        }
        read_exception(&unescape(&body[mark + MARK.len()..]), &mut entry);
        if entry.message.is_empty() {
            entry.message = entry.exception.clone();
        }
    } else {
        let (message, context) = split_context(body);
        entry.message = message.to_string();
        entry.context = context;
    }
    entry
}

/// The exception is written as a JSON string: `\\` for `\`, `\/`, `\"`.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// `Class(code: 0): Message at /path/File.php:12)\n[stacktrace]\n#0 …`
fn read_exception(text: &str, entry: &mut Entry) {
    let head_end = text.find("\n[stacktrace]").unwrap_or(text.len());
    let head = &text[..head_end];
    if let Some(open) = head.find("(code: ") {
        entry.exception = head[..open].to_string();
    }
    // ` at /path/File.php:12)`: the last ` at ` of the head.
    if let Some(at) = head.rfind(" at ") {
        let place = head[at + 4..].trim_end().trim_end_matches(')');
        if let Some((file, line)) = place.rsplit_once(':') {
            if let Ok(line) = line.parse() {
                entry.location = Some((file.to_string(), line));
            }
        }
    }
    if head_end < text.len() {
        entry.frames = text[head_end..].lines().filter_map(frame).collect();
    }
}

/// `#3 /app/File.php(208): Class->method()`, `#4 [internal function]: …`,
/// `#5 {main}`.
fn frame(line: &str) -> Option<StackFrame> {
    let rest = line.strip_prefix('#')?;
    let space = rest.find(' ')?;
    rest[..space].parse::<u32>().ok()?;
    let rest = rest[space + 1..].trim_end();
    if rest == "{main}" {
        return Some(StackFrame {
            file: String::new(),
            line: 0,
            call: "{main}".to_string(),
        });
    }
    let (place, call) = rest.split_once(": ").unwrap_or((rest, ""));
    let (file, line) = match place
        .strip_suffix(')')
        .and_then(|place| place.rsplit_once('('))
    {
        Some((file, line)) => (file.to_string(), line.parse().unwrap_or(0)),
        None => (String::new(), 0),
    };
    Some(StackFrame {
        file,
        line,
        call: call.to_string(),
    })
}

/// The message and the context after it: `Text {"a":1} []` gives
/// `Text` and the pretty `{"a": 1}`. Empty `[]` parts are dropped.
fn split_context(body: &str) -> (&str, String) {
    let body = body.trim_end();
    for (at, ch) in body.char_indices() {
        if (ch != '{' && ch != '[') || (at > 0 && !body[..at].ends_with(' ')) {
            continue;
        }
        let tail = &body[at..];
        let parts = json_values(tail);
        if parts.is_empty() {
            continue;
        }
        let shown: Vec<String> = parts
            .iter()
            .filter(|value| !is_empty_json(value))
            .map(|value| serde_json::to_string_pretty(value).unwrap_or_default())
            .collect();
        return (body[..at].trim_end(), shown.join("\n"));
    }
    (body, String::new())
}

/// The JSON values `text` consists of, separated by spaces; empty when
/// any part does not parse.
fn json_values(text: &str) -> Vec<serde_json::Value> {
    let mut values = Vec::new();
    let stream = serde_json::Deserializer::from_str(text).into_iter::<serde_json::Value>();
    let mut stream = stream;
    loop {
        match stream.next() {
            Some(Ok(value @ (serde_json::Value::Object(_) | serde_json::Value::Array(_)))) => {
                values.push(value)
            }
            Some(_) => return Vec::new(),
            None => break,
        }
    }
    if text[stream.byte_offset()..].trim().is_empty() {
        values
    } else {
        Vec::new()
    }
}

fn is_empty_json(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.is_empty(),
        serde_json::Value::Array(list) => list.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = r#"[2026-10-09 10:59:21] local.ERROR: SQLSTATE[HY000] [1049] Unknown database 'incom_v3' (Connection: mariadb) {"exception":"[object] (Illuminate\\Database\\QueryException(code: 1049): SQLSTATE[HY000] [1049] Unknown database 'incom_v3' at D:\\site\\vendor\\laravel\\framework\\src\\Illuminate\\Database\\Connection.php:825)
[stacktrace]
#0 D:\\site\\vendor\\laravel\\framework\\src\\Illuminate\\Database\\Connection.php(779): Illuminate\\Database\\Connection->runQueryCallback('select', Array, Object(Closure))
#1 D:\\site\\app\\Http\\Controllers\\HomeController.php(14): Illuminate\\Database\\Connection->select('select')
#2 [internal function]: App\\Http\\Controllers\\HomeController->index()
#3 {main}
"}
[2026-10-09 13:41:27] local.INFO: User logged in {"id":5,"name":"Ann"} []
[2026-10-09 13:41:28] production.WARNING: Plain text with [brackets] and {braces}
second line of it
[2026-10-09 13:41:29] local.DEBUG: Only extra [] {"memory":"12 MB"}
"#;

    #[test]
    fn headers_are_recognised() {
        assert_eq!(
            header("[2026-10-09 10:59:21] local.ERROR: x"),
            Some(("2026-10-09 10:59:21", "local", 3, 35))
        );
        assert!(header("[2026-10-09T10:59:21.123456+05:00] testing.info: x").is_some());
        assert!(header("#0 D:\\site(1): x").is_none());
        assert!(header("[stacktrace]").is_none());
        assert!(header("[2026-10-09 10:59:21] not a level here").is_none());
    }

    #[test]
    fn entries_with_exceptions_and_contexts() {
        let list = entries(LOG, 1);
        assert_eq!(list.len(), 4);
        let error = &list[0];
        assert_eq!(error.level, 3);
        assert_eq!(error.env, "local");
        assert_eq!(error.exception, "Illuminate\\Database\\QueryException");
        assert!(error.message.starts_with(
            "SQLSTATE[HY000] [1049] Unknown database 'incom_v3' (Connection: mariadb)"
        ));
        assert_eq!(
            error.location,
            Some((
                r"D:\site\vendor\laravel\framework\src\Illuminate\Database\Connection.php"
                    .to_string(),
                825
            ))
        );
        assert_eq!(error.frames.len(), 4);
        assert_eq!(error.frames[1].line, 14);
        assert!(error.frames[1].file.ends_with("HomeController.php"));
        assert!(error.frames[0].is_vendor());
        assert!(!error.frames[1].is_vendor());
        assert_eq!(
            error.frames[2].call,
            r"App\Http\Controllers\HomeController->index()"
        );
        assert_eq!(error.frames[3].call, "{main}");
        assert_eq!(error.line, 1);

        let info = &list[1];
        assert_eq!(info.message, "User logged in");
        assert!(info.context.contains("\"name\": \"Ann\""));
        assert_eq!(info.line, 8);

        let warning = &list[2];
        assert_eq!(warning.env, "production");
        assert_eq!(
            warning.message,
            "Plain text with [brackets] and {braces}\nsecond line of it"
        );
        assert!(warning.context.is_empty());

        let debug = &list[3];
        assert_eq!(debug.message, "Only extra");
        assert!(debug.context.contains("12 MB"));
    }

    #[test]
    fn starts_are_found_for_reading_on() {
        let starts = entry_starts(LOG);
        assert_eq!(starts.len(), 4);
        assert!(LOG[starts[1]..].starts_with("[2026-10-09 13:41:27]"));
    }
}
