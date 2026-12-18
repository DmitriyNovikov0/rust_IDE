//! The editor's side of PHP debugging. The DBGp work happens in the
//! Xdebug module (`modules/xdebug.dll`), loaded on first use; this file
//! loads it, passes commands in and reads events out.

use std::ffi::{c_char, c_void, CStr, CString};
use std::path::PathBuf;

use libloading::Library;
use plugin_api::xdebug::{
    AbiVersionFn, CommandFn, FreeFn, PollFn, StartFn, StopFn, WakeFn, ABI_VERSION,
};
use serde_json::{json, Value};

use crate::Waker;

/// Xdebug 3's default port.
pub const DEFAULT_PORT: u16 = 9003;

/// One stack frame: the function and where it stands (line from 0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub function: String,
    pub file: PathBuf,
    pub line: usize,
}

/// A variable of the paused script.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Var {
    pub name: String,
    /// The expression that reaches it: `$users[0]->name`.
    pub full: String,
    pub kind: String,
    pub class: String,
    pub value: String,
    pub has_children: bool,
    pub count: u32,
    /// Children that came with it; empty when they still have to be asked for.
    pub items: Vec<Var>,
}

impl Var {
    fn from_json(value: &Value) -> Self {
        let text = |key: &str| value[key].as_str().unwrap_or_default().to_string();
        Self {
            name: text("name"),
            full: text("full"),
            kind: text("type"),
            class: text("class"),
            value: text("value"),
            has_children: value["children"].as_bool().unwrap_or(false),
            count: value["count"]
                .as_u64()
                .and_then(|count| u32::try_from(count).ok())
                .unwrap_or(0),
            items: vars(&value["items"]),
        }
    }
}

fn vars(list: &Value) -> Vec<Var> {
    list.as_array()
        .map(|list| list.iter().map(Var::from_json).collect())
        .unwrap_or_default()
}

/// What the module reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Listening(u16),
    /// A script connected; the file it started from.
    Connected(PathBuf),
    Running,
    /// Execution stopped at this file and line (from 0).
    Break(PathBuf, usize),
    /// The call stack at a pause, innermost first.
    Stack(Vec<Frame>),
    /// The local variables of stack frame `depth`.
    Variables(usize, Vec<Var>),
    /// The children of the variable named first, asked for with `expand`.
    Children(String, Vec<Var>),
    /// The script finished or the connection closed.
    Ended,
    Error(String),
}

impl Event {
    fn from_json(value: &Value) -> Option<Self> {
        let path = || PathBuf::from(value["file"].as_str().unwrap_or_default());
        Some(match value["type"].as_str()? {
            "listening" => Self::Listening(u16::try_from(value["port"].as_u64()?).ok()?),
            "connected" => Self::Connected(path()),
            "running" => Self::Running,
            "break" => Self::Break(path(), usize::try_from(value["line"].as_u64()?).ok()?),
            "stack" => Self::Stack(
                value["frames"]
                    .as_array()?
                    .iter()
                    .map(|frame| Frame {
                        function: frame["function"].as_str().unwrap_or_default().to_string(),
                        file: PathBuf::from(frame["file"].as_str().unwrap_or_default()),
                        line: frame["line"].as_u64().unwrap_or(0) as usize,
                    })
                    .collect(),
            ),
            "variables" => Self::Variables(value["depth"].as_u64()? as usize, vars(&value["vars"])),
            "children" => Self::Children(value["full"].as_str()?.to_string(), vars(&value["vars"])),
            "ended" => Self::Ended,
            "error" => Self::Error(value["message"].as_str().unwrap_or_default().to_string()),
            _ => return None,
        })
    }
}

/// A running listener. Dropping it closes the port and ends a session.
pub struct Debugger {
    handle: *mut c_void,
    command: CommandFn,
    poll: PollFn,
    free: FreeFn,
    stop: StopFn,
    /// The wake-up the module calls; freed after the handle.
    wake: *mut Waker,
    /// Keeps the DLL mapped while the pointers above are used.
    _library: Library,
}

impl Debugger {
    /// Loads the module and listens on `port`.
    pub fn start(port: u16, wake: Waker) -> Result<Self, String> {
        let path = crate::module::module_path("xdebug").ok_or(
            "Нет модуля отладки modules/xdebug: пересоберите IDE (deploy.bat).".to_string(),
        )?;
        // SAFETY: the module comes from the editor's own `modules` folder;
        // every symbol is read with the type `plugin-api` declares, after
        // the version check.
        unsafe {
            let library =
                Library::new(&path).map_err(|error| format!("{}: {error}", path.display()))?;
            let version = library
                .get::<AbiVersionFn>(b"xd_abi_version\0")
                .map(|symbol| symbol())
                .map_err(|_| "Модуль отладки устарел: пересоберите IDE.".to_string())?;
            if version != ABI_VERSION {
                return Err(format!(
                    "Модуль отладки версии {version}, нужна {ABI_VERSION}: пересоберите IDE."
                ));
            }
            let missing = |error: libloading::Error| format!("Модуль отладки повреждён: {error}");
            let start = *library.get::<StartFn>(b"xd_start\0").map_err(missing)?;
            let command = *library.get::<CommandFn>(b"xd_command\0").map_err(missing)?;
            let poll = *library.get::<PollFn>(b"xd_poll\0").map_err(missing)?;
            let free = *library.get::<FreeFn>(b"xd_free\0").map_err(missing)?;
            let stop = *library.get::<StopFn>(b"xd_stop\0").map_err(missing)?;
            let wake = Box::into_raw(Box::new(wake));
            let mut error: *mut c_char = std::ptr::null_mut();
            let handle = start(port, call_wake, wake.cast(), &mut error);
            if handle.is_null() {
                drop(Box::from_raw(wake));
                let message = if error.is_null() {
                    "Не удалось начать отладку.".to_string()
                } else {
                    let text = CStr::from_ptr(error).to_string_lossy().into_owned();
                    free(error);
                    text
                };
                return Err(message);
            }
            Ok(Self {
                handle,
                command,
                poll,
                free,
                stop,
                wake,
                _library: library,
            })
        }
    }

    /// The editor's breakpoints, all of them: the module sets the new ones
    /// and removes the old ones at the next pause.
    pub fn set_breakpoints(&self, list: &[(PathBuf, usize)]) {
        let list: Vec<Value> = list
            .iter()
            .map(|(path, line)| json!([path.to_string_lossy(), line]))
            .collect();
        self.send(&json!({"cmd": "breakpoints", "list": list}));
    }

    /// Asks for the variables of stack frame `depth`.
    pub fn select_frame(&self, depth: usize) {
        self.send(&json!({"cmd": "frame", "depth": depth}));
    }

    /// Asks for the children of variable `full` in stack frame `depth`.
    pub fn expand(&self, full: &str, depth: usize) {
        self.send(&json!({"cmd": "expand", "full": full, "depth": depth}));
    }

    /// `run`, `step_into`, `step_over`, `step_out` or `stop`.
    pub fn send_command(&self, name: &str) {
        self.send(&json!({"cmd": name}));
    }

    fn send(&self, command: &Value) {
        let Ok(text) = CString::new(command.to_string()) else {
            return;
        };
        // SAFETY: `handle` is live until drop; the text is NUL-terminated.
        unsafe { (self.command)(self.handle, text.as_ptr()) };
    }

    pub fn poll(&self) -> Vec<Event> {
        // SAFETY: `handle` is live; the returned text is the module's and
        // goes back to it through `free`.
        let text = unsafe {
            let raw = (self.poll)(self.handle);
            if raw.is_null() {
                return Vec::new();
            }
            let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
            (self.free)(raw);
            text
        };
        serde_json::from_str::<Vec<Value>>(&text)
            .unwrap_or_default()
            .iter()
            .filter_map(Event::from_json)
            .collect()
    }
}

impl Drop for Debugger {
    fn drop(&mut self) {
        // SAFETY: the module stops calling `call_wake` before `stop`
        // returns, so the waker can go after it.
        unsafe {
            (self.stop)(self.handle);
            drop(Box::from_raw(self.wake));
        }
    }
}

unsafe extern "C" fn call_wake(data: *mut c_void) {
    if let Some(wake) = data.cast::<Waker>().as_ref() {
        wake();
    }
}

// The compiler cannot check this signature against the module's, so it
// is pinned here to the type both sides share.
const _: WakeFn = call_wake;

#[cfg(test)]
mod tests {
    use super::Event;
    use serde_json::json;
    use std::path::PathBuf;

    #[test]
    fn events_are_read_from_json() {
        assert_eq!(
            Event::from_json(&json!({"type": "break", "file": "/a.php", "line": 4})),
            Some(Event::Break(PathBuf::from("/a.php"), 4))
        );
        assert_eq!(
            Event::from_json(&json!({"type": "listening", "port": 9003})),
            Some(Event::Listening(9003))
        );
        assert_eq!(
            Event::from_json(&json!({"type": "ended"})),
            Some(Event::Ended)
        );
        assert_eq!(Event::from_json(&json!({"type": "nope"})), None);
        let vars = json!({"type": "variables", "depth": 1, "vars": [
            {"name": "$a", "full": "$a", "type": "array", "children": true, "count": 1,
             "items": [{"name": "0", "full": "$a[0]", "type": "int", "value": "7"}]}
        ]});
        let Some(Event::Variables(1, list)) = Event::from_json(&vars) else {
            panic!("variables expected");
        };
        assert_eq!(list[0].items[0].value, "7");
        assert!(list[0].has_children);
    }
}
