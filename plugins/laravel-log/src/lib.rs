//! Laravel log reader for the editor's «Логи» tab: reads every `*.log` in
//! `storage/logs`, follows them while Laravel writes, and answers queries.
//! The editor loads this DLL only when the tab is opened.
//!
//! Start config: `{"dir": "<project>/storage/logs"}`.
//!
//! Requests (answered at once):
//! - `{"cmd":"query","levels":[3,4],"text":"sql","file":"laravel.log"}` →
//!   `{"ids":[…newest first…],"counts":[0,0,0,86,…],"total":89,"files":["laravel.log"]}`
//!   (`counts` per level, for the text and file filters only)
//! - `{"cmd":"rows","ids":[…]}` → `[{"id","time","env","level","exception","message","source"}]`
//! - `{"cmd":"detail","id":5}` → the whole entry, with stack frames.
//! - `{"cmd":"groups",…filters}` → repeating errors, most frequent first.
//! - `{"cmd":"stats",…filters}` → counts by level and day, top exceptions and files.
//!
//! Filters (all optional): `levels`, `text` with `regex` and `case`,
//! `file`, `from` and `to` (time text, a day covers itself), `group`.
//!
//! Commands: `{"cmd":"reload"}`. Events: `{"type":"loaded","entries":89,"ms":524}`,
//! `{"type":"updated"}` (new lines were written), `{"type":"error","message":"…"}`.

mod parse;

use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use plugin_api::module::{WakeFn, ABI_VERSION};
use serde_json::{json, Value};

use parse::{Entry, LEVELS};

/// Longest message on a row of the list; the detail has all of it.
const ROW_MESSAGE: usize = 400;

/// One log file and how far it was read.
struct LogFile {
    path: PathBuf,
    name: String,
    /// Bytes read so far.
    read: u64,
    /// Where the last entry starts: it may still be growing, so it is
    /// read again with what comes after it.
    tail: u64,
    /// The line number at `tail`, from 1.
    tail_line: u32,
    modified: Option<SystemTime>,
}

struct Item {
    id: u64,
    file: usize,
    entry: Entry,
}

#[derive(Default)]
struct State {
    files: Vec<LogFile>,
    /// Oldest first.
    items: Vec<Item>,
    /// Item index by id.
    index: std::collections::HashMap<u64, usize>,
    next_id: u64,
}

struct Shared {
    dir: PathBuf,
    state: Mutex<State>,
    events: Mutex<Vec<Value>>,
    wake: Mutex<Option<(WakeFn, usize)>>,
    stop: AtomicBool,
}

impl Shared {
    fn emit(&self, event: Value) {
        if let Ok(mut events) = self.events.lock() {
            events.push(event);
        }
        if let Ok(wake) = self.wake.lock() {
            if let Some((function, data)) = *wake {
                // SAFETY: the editor keeps `data` alive until `mod_stop`,
                // which clears this under the same lock first.
                unsafe { function(data as *mut c_void) };
            }
        }
    }
}

pub struct Reader {
    shared: Arc<Shared>,
    watcher: Option<JoinHandle<()>>,
}

impl Reader {
    pub fn start(dir: PathBuf, wake: Option<(WakeFn, usize)>) -> Self {
        let shared = Arc::new(Shared {
            dir,
            state: Mutex::new(State::default()),
            events: Mutex::new(Vec::new()),
            wake: Mutex::new(wake),
            stop: AtomicBool::new(false),
        });
        let for_thread = Arc::clone(&shared);
        let watcher = std::thread::spawn(move || watch(&for_thread));
        Self {
            shared,
            watcher: Some(watcher),
        }
    }

    pub fn command(&self, command: &Value) {
        if command["cmd"] == "reload" {
            if let Ok(mut state) = self.shared.state.lock() {
                *state = State::default();
            }
            load(&self.shared);
        }
    }

    pub fn request(&self, request: &Value) -> Value {
        let Ok(state) = self.shared.state.lock() else {
            return Value::Null;
        };
        match request["cmd"].as_str().unwrap_or_default() {
            "query" => query(&state, request),
            "rows" => {
                let wanted = ids(&request["ids"]);
                Value::Array(
                    wanted
                        .iter()
                        .filter_map(|id| find(&state, *id))
                        .map(|item| row(&state, item))
                        .collect(),
                )
            }
            "groups" => groups(&state, request),
            "stats" => stats(&state, request),
            "detail" => request["id"]
                .as_u64()
                .and_then(|id| find(&state, id))
                .map_or(Value::Null, |item| detail(&state, item)),
            _ => Value::Null,
        }
    }

    pub fn poll(&self) -> Vec<Value> {
        self.shared
            .events
            .lock()
            .map(|mut events| std::mem::take(&mut *events))
            .unwrap_or_default()
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Ok(mut wake) = self.shared.wake.lock() {
            *wake = None;
        }
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
    }
}

fn ids(value: &Value) -> Vec<u64> {
    value
        .as_array()
        .map(|list| list.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default()
}

fn find(state: &State, id: u64) -> Option<&Item> {
    state.index.get(&id).map(|&at| &state.items[at])
}

/// First load, then a look every second for new lines.
fn watch(shared: &Shared) {
    load(shared);
    let mut last = Instant::now();
    while !shared.stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(100));
        if last.elapsed() < Duration::from_secs(1) {
            continue;
        }
        last = Instant::now();
        let changed = shared
            .state
            .lock()
            .map(|mut state| read_on(shared, &mut state))
            .unwrap_or(false);
        if changed {
            shared.emit(json!({"type": "updated"}));
        }
    }
}

fn load(shared: &Shared) {
    let started = Instant::now();
    let mut paths: Vec<PathBuf> = match std::fs::read_dir(&shared.dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "log") && path.is_file())
            .collect(),
        Err(error) => {
            shared.emit(
                json!({"type": "error", "message": format!("{}: {error}", shared.dir.display())}),
            );
            return;
        }
    };
    paths.sort();
    let Ok(mut state) = shared.state.lock() else {
        return;
    };
    for path in paths {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        state.files.push(LogFile {
            path,
            name,
            read: 0,
            tail: 0,
            tail_line: 1,
            modified: None,
        });
    }
    read_on(shared, &mut state);
    let count = state.items.len();
    drop(state);
    shared.emit(json!({
        "type": "loaded",
        "entries": count,
        "ms": started.elapsed().as_millis() as u64,
    }));
}

/// Reads what was written since the last look; `true` when the entries changed.
fn read_on(shared: &Shared, state: &mut State) -> bool {
    let mut changed = false;
    // New daily files (`laravel-2026-12-17.log`) join while watching.
    if let Ok(entries) = std::fs::read_dir(&shared.dir) {
        for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
            if path.extension().is_some_and(|ext| ext == "log")
                && !state.files.iter().any(|file| file.path == path)
            {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                state.files.push(LogFile {
                    path,
                    name,
                    read: 0,
                    tail: 0,
                    tail_line: 1,
                    modified: None,
                });
            }
        }
    }
    for index in 0..state.files.len() {
        let file = &state.files[index];
        let Ok(meta) = std::fs::metadata(&file.path) else {
            continue;
        };
        let len = meta.len();
        let modified = meta.modified().ok();
        if len == file.read && modified == file.modified {
            continue;
        }
        // Shorter than read: cleared or rotated. Read it from the start.
        let (from, from_line) = if len < file.read {
            (0, 1)
        } else {
            (file.tail, file.tail_line)
        };
        let Some(text) = read_from(&file.path, from) else {
            continue;
        };
        // The entries from `from` on are read again, with new ids.
        state
            .items
            .retain(|item| item.file != index || u64::from(item.entry.line) < u64::from(from_line));
        let starts = parse::entry_starts(&text);
        let parsed = parse::entries(&text, from_line);
        let (tail, tail_line) = match (starts.last(), parsed.last()) {
            (Some(&start), Some(last)) => (from + start as u64, last.line),
            _ => (from, from_line),
        };
        for entry in parsed {
            let id = state.next_id;
            state.next_id += 1;
            state.items.push(Item {
                id,
                file: index,
                entry,
            });
        }
        let file = &mut state.files[index];
        file.read = from + text.len() as u64;
        file.tail = tail;
        file.tail_line = tail_line;
        file.modified = modified;
        changed = true;
    }
    if changed {
        // Oldest first, by time; equal times keep their order.
        state
            .items
            .sort_by(|a, b| a.entry.time.cmp(&b.entry.time).then(a.id.cmp(&b.id)));
        state.index = state
            .items
            .iter()
            .enumerate()
            .map(|(at, item)| (item.id, at))
            .collect();
    }
    changed
}

fn read_from(path: &Path, from: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// What `query`, `groups` and `stats` read from a request.
struct Filter {
    levels: Option<Vec<usize>>,
    text: Text,
    file: Option<String>,
    /// Times compared as text: `2026-10-09` covers the whole day.
    from: Option<String>,
    to: Option<String>,
    /// Only entries of this group (see [`fingerprint`]).
    group: Option<String>,
}

enum Text {
    None,
    Plain { needle: String, case: bool },
    Regex(regex::Regex),
}

impl Filter {
    fn from_request(request: &Value) -> Result<Self, String> {
        let text = request["text"].as_str().unwrap_or_default().trim();
        let case = request["case"].as_bool().unwrap_or(false);
        let text = if text.is_empty() {
            Text::None
        } else if request["regex"].as_bool().unwrap_or(false) {
            let pattern = if case {
                text.to_string()
            } else {
                format!("(?i){text}")
            };
            Text::Regex(
                regex::Regex::new(&pattern)
                    .map_err(|error| format!("Ошибка в выражении: {error}"))?,
            )
        } else {
            let needle = if case {
                text.to_string()
            } else {
                text.to_lowercase()
            };
            Text::Plain { needle, case }
        };
        let string = |key: &str| {
            request[key]
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        Ok(Self {
            levels: request["levels"].as_array().map(|list| {
                list.iter()
                    .filter_map(|level| level.as_u64().map(|level| level as usize))
                    .collect()
            }),
            text,
            file: string("file"),
            from: string("from"),
            to: string("to"),
            group: string("group"),
        })
    }

    /// Everything but the level: the level chips count what this lets through.
    fn passes(&self, state: &State, item: &Item) -> bool {
        let entry = &item.entry;
        if self
            .file
            .as_ref()
            .is_some_and(|name| state.files[item.file].name != *name)
        {
            return false;
        }
        if self
            .from
            .as_ref()
            .is_some_and(|from| entry.time.as_str() < from.as_str())
        {
            return false;
        }
        // `to` is a prefix: `2026-10-09` takes the whole day.
        if self.to.as_ref().is_some_and(|to| {
            entry.time.as_str() > to.as_str() && !entry.time.starts_with(to.as_str())
        }) {
            return false;
        }
        if self
            .group
            .as_ref()
            .is_some_and(|group| fingerprint(entry) != *group)
        {
            return false;
        }
        match &self.text {
            Text::None => true,
            Text::Plain { needle, case } => fields(entry).any(|field| {
                if *case {
                    field.contains(needle.as_str())
                } else {
                    field.to_lowercase().contains(needle.as_str())
                }
            }),
            Text::Regex(regex) => fields(entry).any(|field| regex.is_match(field)),
        }
    }

    fn level_ok(&self, level: usize) -> bool {
        self.levels
            .as_ref()
            .is_none_or(|levels| levels.contains(&level))
    }
}

/// The searched text of an entry.
fn fields(entry: &Entry) -> impl Iterator<Item = &str> {
    [
        entry.message.as_str(),
        entry.exception.as_str(),
        entry.context.as_str(),
    ]
    .into_iter()
    .chain(entry.location.iter().map(|(file, _)| file.as_str()))
    .chain(
        entry
            .frames
            .iter()
            .flat_map(|frame| [frame.file.as_str(), frame.call.as_str()]),
    )
}

/// Entries that are the same error: the class, the message with its
/// numbers blanked (ids, times, sizes differ between repeats) and where
/// it was thrown.
fn fingerprint(entry: &Entry) -> String {
    let first = entry.message.lines().next().unwrap_or_default();
    let mut message = String::with_capacity(first.len().min(300));
    let mut in_number = false;
    for ch in first.chars().take(300) {
        if ch.is_ascii_digit() {
            if !in_number {
                message.push('#');
            }
            in_number = true;
        } else {
            in_number = false;
            message.push(ch);
        }
    }
    let place = entry
        .location
        .as_ref()
        .map(|(file, line)| format!("{file}:{line}"))
        .unwrap_or_default();
    format!("{}|{}|{}", entry.exception, message, place)
}

fn query(state: &State, request: &Value) -> Value {
    let filter = match Filter::from_request(request) {
        Ok(filter) => filter,
        Err(error) => return json!({"error": error}),
    };
    let mut counts = [0u64; LEVELS.len()];
    let mut found = Vec::new();
    for item in state.items.iter().rev() {
        if !filter.passes(state, item) {
            continue;
        }
        counts[item.entry.level] += 1;
        if filter.level_ok(item.entry.level) {
            found.push(item.id);
        }
    }
    let files: Vec<&str> = state.files.iter().map(|file| file.name.as_str()).collect();
    json!({
        "ids": found,
        "counts": counts,
        "total": state.items.len(),
        "files": files,
        "first": state.items.first().map(|item| item.entry.time.as_str()),
        "last": state.items.last().map(|item| item.entry.time.as_str()),
    })
}

/// Repeating errors: one row per [`fingerprint`], most frequent first.
fn groups(state: &State, request: &Value) -> Value {
    let filter = match Filter::from_request(request) {
        Ok(filter) => filter,
        Err(error) => return json!({"error": error}),
    };
    struct Group<'a> {
        count: u64,
        level: usize,
        first: &'a str,
        last: &'a str,
        latest: &'a Item,
    }
    let mut groups: std::collections::HashMap<String, Group> = std::collections::HashMap::new();
    for item in &state.items {
        if !filter.passes(state, item) || !filter.level_ok(item.entry.level) {
            continue;
        }
        let key = fingerprint(&item.entry);
        let time = item.entry.time.as_str();
        let group = groups.entry(key).or_insert(Group {
            count: 0,
            level: item.entry.level,
            first: time,
            last: time,
            latest: item,
        });
        group.count += 1;
        group.level = group.level.min(item.entry.level);
        group.first = group.first.min(time);
        if time >= group.last {
            group.last = time;
            group.latest = item;
        }
    }
    let mut list: Vec<(String, Group)> = groups.into_iter().collect();
    list.sort_by(|a, b| b.1.count.cmp(&a.1.count).then(b.1.last.cmp(a.1.last)));
    Value::Array(
        list.iter()
            .map(|(key, group)| {
                let entry = &group.latest.entry;
                json!({
                    "key": key,
                    "count": group.count,
                    "level": group.level,
                    "exception": short_class(&entry.exception),
                    "message": entry.message.lines().next().unwrap_or_default().chars().take(ROW_MESSAGE).collect::<String>(),
                    "first": group.first,
                    "last": group.last,
                    "latest": group.latest.id,
                })
            })
            .collect(),
    )
}

/// Counts for the «Статистика» tab: by level, by day, the commonest
/// exceptions and the files that throw most.
fn stats(state: &State, request: &Value) -> Value {
    let filter = match Filter::from_request(request) {
        Ok(filter) => filter,
        Err(error) => return json!({"error": error}),
    };
    let mut levels = [0u64; LEVELS.len()];
    let mut days: std::collections::BTreeMap<&str, [u64; LEVELS.len()]> =
        std::collections::BTreeMap::new();
    let mut exceptions: std::collections::HashMap<&str, u64> = std::collections::HashMap::new();
    let mut files: std::collections::HashMap<&str, u64> = std::collections::HashMap::new();
    for item in &state.items {
        let entry = &item.entry;
        if !filter.passes(state, item) || !filter.level_ok(entry.level) {
            continue;
        }
        levels[entry.level] += 1;
        let day = entry.time.get(..10).unwrap_or(&entry.time);
        days.entry(day).or_insert([0; LEVELS.len()])[entry.level] += 1;
        if !entry.exception.is_empty() {
            *exceptions.entry(entry.exception.as_str()).or_default() += 1;
        }
        // Where the app's own code is involved: the first frame outside vendor.
        let own = entry
            .frames
            .iter()
            .find(|frame| !frame.is_vendor())
            .map(|frame| frame.file.as_str())
            .or_else(|| entry.location.as_ref().map(|(file, _)| file.as_str()));
        if let Some(file) = own {
            *files.entry(file).or_default() += 1;
        }
    }
    let top = |map: std::collections::HashMap<&str, u64>| {
        let mut list: Vec<(&str, u64)> = map.into_iter().collect();
        list.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        list.truncate(10);
        list.into_iter()
            .map(|(name, count)| json!({"name": name, "count": count}))
            .collect::<Vec<_>>()
    };
    json!({
        "levels": levels,
        "days": days.iter().map(|(day, counts)| json!({"day": day, "levels": counts})).collect::<Vec<_>>(),
        "exceptions": top(exceptions),
        "files": top(files),
    })
}

fn short_class(class: &str) -> &str {
    class.rsplit('\\').next().unwrap_or(class)
}

fn row(state: &State, item: &Item) -> Value {
    let entry = &item.entry;
    let first_line = entry.message.lines().next().unwrap_or_default();
    let message: String = first_line.chars().take(ROW_MESSAGE).collect();
    json!({
        "id": item.id,
        "time": entry.time,
        "env": entry.env,
        "level": entry.level,
        "exception": short_class(&entry.exception),
        "message": message,
        "source": format!("{}:{}", state.files[item.file].name, entry.line),
    })
}

fn detail(state: &State, item: &Item) -> Value {
    let entry = &item.entry;
    let frames: Vec<Value> = entry
        .frames
        .iter()
        .map(|frame| json!({"file": frame.file, "line": frame.line, "call": frame.call, "vendor": frame.is_vendor()}))
        .collect();
    json!({
        "id": item.id,
        "time": entry.time,
        "env": entry.env,
        "level": entry.level,
        "exception": entry.exception,
        "message": entry.message,
        "location": entry.location.as_ref().map(|(file, line)| json!([file, line])),
        "frames": frames,
        "context": entry.context,
        "raw": entry.raw,
        "source": format!("{}:{}", state.files[item.file].name, entry.line),
        "path": state.files[item.file].path.to_string_lossy(),
        "line": entry.line,
    })
}

// ---- C interface -----------------------------------------------------------

#[no_mangle]
pub extern "C" fn mod_abi_version() -> u32 {
    ABI_VERSION
}

/// # Safety
/// `config` is a NUL-terminated string; `error` is null or writable.
#[no_mangle]
pub unsafe extern "C" fn mod_start(
    config: *const c_char,
    wake: WakeFn,
    data: *mut c_void,
    error: *mut *mut c_char,
) -> *mut c_void {
    let config: Value = if config.is_null() {
        Value::Null
    } else {
        serde_json::from_slice(CStr::from_ptr(config).to_bytes()).unwrap_or(Value::Null)
    };
    let Some(dir) = config["dir"].as_str().filter(|dir| !dir.is_empty()) else {
        if !error.is_null() {
            *error = CString::new("Не указана папка логов.")
                .unwrap_or_default()
                .into_raw();
        }
        return std::ptr::null_mut();
    };
    let reader = Reader::start(PathBuf::from(dir), Some((wake, data as usize)));
    Box::into_raw(Box::new(reader)).cast()
}

/// # Safety
/// `handle` comes from `mod_start`; `json` is NUL-terminated.
#[no_mangle]
pub unsafe extern "C" fn mod_command(handle: *mut c_void, json: *const c_char) {
    if handle.is_null() || json.is_null() {
        return;
    }
    if let Ok(command) = serde_json::from_slice::<Value>(CStr::from_ptr(json).to_bytes()) {
        (*(handle as *const Reader)).command(&command);
    }
}

/// # Safety
/// `handle` comes from `mod_start`; `json` is NUL-terminated.
#[no_mangle]
pub unsafe extern "C" fn mod_request(handle: *mut c_void, json: *const c_char) -> *mut c_char {
    if handle.is_null() || json.is_null() {
        return std::ptr::null_mut();
    }
    let request =
        serde_json::from_slice::<Value>(CStr::from_ptr(json).to_bytes()).unwrap_or(Value::Null);
    let answer = (*(handle as *const Reader)).request(&request);
    CString::new(answer.to_string()).map_or(std::ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// `handle` comes from `mod_start`.
#[no_mangle]
pub unsafe extern "C" fn mod_poll(handle: *mut c_void) -> *mut c_char {
    if handle.is_null() {
        return std::ptr::null_mut();
    }
    let events = (*(handle as *const Reader)).poll();
    if events.is_empty() {
        return std::ptr::null_mut();
    }
    CString::new(Value::Array(events).to_string()).map_or(std::ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// `text` is null or came from this module.
#[no_mangle]
pub unsafe extern "C" fn mod_free(text: *mut c_char) {
    if !text.is_null() {
        drop(CString::from_raw(text));
    }
}

/// # Safety
/// `handle` comes from `mod_start` and is not used after this.
#[no_mangle]
pub unsafe extern "C" fn mod_stop(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle as *mut Reader));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn wait(reader: &Reader, kind: &str) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if reader.poll().iter().any(|event| event["type"] == kind) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("no {kind} event");
    }

    #[test]
    fn reads_filters_and_follows_a_log() {
        let dir = std::env::temp_dir().join(format!("ide-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("laravel.log");
        std::fs::write(
            &log,
            "[2026-10-09 10:00:00] local.INFO: Started\n[2026-10-09 10:00:01] local.ERROR: Boom {\"exception\":\"[object] (RuntimeException(code: 0): Boom at /app/A.php:3)\n[stacktrace]\n#0 /app/B.php(9): a()\n#1 {main}\n\"} \n",
        )
        .unwrap();
        let reader = Reader::start(dir.clone(), None);
        wait(&reader, "loaded");

        let all = reader.request(&json!({"cmd": "query"}));
        assert_eq!(all["total"], 2);
        assert_eq!(all["counts"][3], 1);
        assert_eq!(all["counts"][6], 1);
        let errors = reader.request(&json!({"cmd": "query", "levels": [3]}));
        assert_eq!(errors["ids"].as_array().unwrap().len(), 1);
        let by_text = reader.request(&json!({"cmd": "query", "text": "b.php"}));
        assert_eq!(by_text["ids"].as_array().unwrap().len(), 1);
        let by_regex = reader.request(&json!({"cmd": "query", "text": "^st.rted$", "regex": true}));
        assert_eq!(by_regex["ids"].as_array().unwrap().len(), 1);
        let cased = reader.request(&json!({"cmd": "query", "text": "boom", "case": true}));
        assert!(cased["ids"].as_array().unwrap().is_empty());
        let broken = reader.request(&json!({"cmd": "query", "text": "(", "regex": true}));
        assert!(broken["error"].as_str().unwrap().contains("выражении"));
        let period = reader
            .request(&json!({"cmd": "query", "from": "2026-10-09 10:00:01", "to": "2026-10-09"}));
        assert_eq!(period["ids"].as_array().unwrap().len(), 1);
        assert_eq!(all["first"], "2026-10-09 10:00:00");

        let ids = all["ids"].clone();
        let rows = reader.request(&json!({"cmd": "rows", "ids": ids}));
        // Newest first.
        assert_eq!(rows[0]["message"], "Boom");
        assert_eq!(rows[0]["exception"], "RuntimeException");
        assert_eq!(rows[0]["source"], "laravel.log:2");
        let detail = reader.request(&json!({"cmd": "detail", "id": rows[0]["id"]}));
        assert_eq!(detail["frames"][0]["file"], "/app/B.php");
        assert_eq!(detail["location"][1], 3);

        // Laravel writes on: the new entry shows up.
        let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        writeln!(file, "[2026-10-09 10:00:05] local.WARNING: Later").unwrap();
        drop(file);
        wait(&reader, "updated");
        let all = reader.request(&json!({"cmd": "query"}));
        assert_eq!(all["total"], 3);
        let newest = reader.request(&json!({"cmd": "rows", "ids": [all["ids"][0].clone()]}));
        assert_eq!(newest[0]["message"], "Later");
        drop(reader);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeats_group_together_and_stats_count_them() {
        let dir = std::env::temp_dir().join(format!("ide-log-groups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let error = |time: &str, id: u32| {
            format!("[{time}] local.ERROR: No query results for model [User] {id} {{\"exception\":\"[object] (ModelNotFoundException(code: 0): No query results at /app/vendor/x/Builder.php:5)\n[stacktrace]\n#0 /app/app/Http/Controllers/UserController.php(12): find()\n#1 {{main}}\n\"}} \n")
        };
        let text = [
            error("2026-10-09 10:00:00", 5),
            error("2026-10-10 11:00:00", 17),
            "[2026-10-10 12:00:00] local.WARNING: Slow\n".to_string(),
            error("2026-10-11 09:00:00", 99),
        ]
        .concat();
        std::fs::write(dir.join("laravel.log"), text).unwrap();
        let reader = Reader::start(dir.clone(), None);
        wait(&reader, "loaded");

        let groups = reader.request(&json!({"cmd": "groups", "levels": [3]}));
        let groups = groups.as_array().unwrap();
        assert_eq!(groups.len(), 1, "{groups:?}");
        assert_eq!(groups[0]["count"], 3);
        assert_eq!(groups[0]["first"], "2026-10-09 10:00:00");
        assert_eq!(groups[0]["last"], "2026-10-11 09:00:00");
        assert!(groups[0]["message"].as_str().unwrap().ends_with("99"));
        let key = groups[0]["key"].clone();
        let members = reader.request(&json!({"cmd": "query", "group": key}));
        assert_eq!(members["ids"].as_array().unwrap().len(), 3);

        let stats = reader.request(&json!({"cmd": "stats"}));
        assert_eq!(stats["levels"][3], 3);
        assert_eq!(stats["levels"][4], 1);
        assert_eq!(stats["days"].as_array().unwrap().len(), 3);
        assert_eq!(stats["days"][1]["day"], "2026-10-10");
        assert_eq!(stats["days"][1]["levels"][3], 1);
        assert_eq!(stats["exceptions"][0]["count"], 3);
        assert_eq!(
            stats["files"][0]["name"],
            "/app/app/Http/Controllers/UserController.php"
        );
        drop(reader);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
