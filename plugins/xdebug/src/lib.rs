//! Xdebug for the editor: listens for PHP debug connections (DBGp, port
//! 9003 by default), sets the editor's breakpoints and reports where the
//! script stopped. The editor loads this DLL only when debugging is
//! switched on, so the program itself stays small.
//!
//! Commands come in and events go out as JSON (see `plugin_api::xdebug`).
//! Events:
//! - `{"type":"listening","port":9003}`
//! - `{"type":"connected","file":"/var/www/public/index.php"}`
//! - `{"type":"running"}`
//! - `{"type":"break","file":"/var/www/app/User.php","line":11}` (line from 0)
//! - `{"type":"stack","frames":[{"function":"greet","file":"…","line":4}]}`
//! - `{"type":"variables","depth":0,"vars":[{"name":"$a","full":"$a","type":"array",
//!   "class":"","value":"","children":true,"count":2,"items":[…]}]}`
//! - `{"type":"children","full":"$a","vars":[…]}`: what `expand` asked for
//! - `{"type":"ended"}`
//! - `{"type":"error","message":"…"}`

mod dbgp;

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::io::{self, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use plugin_api::xdebug::{WakeFn, ABI_VERSION};
use serde_json::{json, Value};

/// What the editor asks of the paused script.
enum Cmd {
    /// The breakpoint list changed: set and remove to match.
    Sync,
    /// `run`, `step_into`, `step_over` or `step_out`.
    Go(&'static str),
    /// The variables of stack frame `depth` (0 is where it stopped).
    Frame(u32),
    /// The children of a variable, in stack frame `depth`.
    Expand(String, u32),
    Stop,
}

struct Shared {
    events: Mutex<Vec<Value>>,
    /// The editor's wake-up call; cleared on stop, so no call reaches an
    /// editor that has let go of the handle.
    wake: Mutex<Option<(WakeFn, usize)>>,
    /// Breakpoints as (file address, line from 1).
    breakpoints: Mutex<Vec<(String, u32)>>,
    /// The connected script, while there is one.
    session: Mutex<Option<(Sender<Cmd>, TcpStream)>>,
    stop: AtomicBool,
}

impl Shared {
    fn emit(&self, event: Value) {
        if let Ok(mut events) = self.events.lock() {
            events.push(event);
        }
        if let Ok(wake) = self.wake.lock() {
            if let Some((function, data)) = *wake {
                // SAFETY: the editor keeps `data` alive until `xd_stop`,
                // which clears this under the same lock first.
                unsafe { function(data as *mut c_void) };
            }
        }
    }
}

pub struct Debugger {
    shared: Arc<Shared>,
    listener: Option<JoinHandle<()>>,
}

impl Debugger {
    /// Listens on `port` of this machine (IPv4 and IPv6 loopback).
    pub fn start(port: u16, wake: Option<(WakeFn, usize)>) -> Result<Self, String> {
        let v4 = TcpListener::bind(("127.0.0.1", port))
            .map_err(|error| format!("Порт {port} занят или недоступен: {error}"))?;
        // Xdebug may resolve `localhost` to ::1 first; that one is optional.
        let v6 = TcpListener::bind(("::1", port)).ok();
        let listeners: Vec<TcpListener> = std::iter::once(v4).chain(v6).collect();
        for listener in &listeners {
            listener
                .set_nonblocking(true)
                .map_err(|error| error.to_string())?;
        }
        let shared = Arc::new(Shared {
            events: Mutex::new(Vec::new()),
            wake: Mutex::new(wake),
            breakpoints: Mutex::new(Vec::new()),
            session: Mutex::new(None),
            stop: AtomicBool::new(false),
        });
        shared.emit(json!({"type": "listening", "port": port}));
        let for_thread = Arc::clone(&shared);
        let listener = std::thread::spawn(move || accept_loop(&listeners, &for_thread));
        Ok(Self {
            shared,
            listener: Some(listener),
        })
    }

    pub fn command(&self, command: &Value) {
        let cmd = match command["cmd"].as_str().unwrap_or_default() {
            "breakpoints" => {
                let list = command["list"]
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .filter_map(|item| {
                                let file = item[0].as_str()?;
                                let line = u32::try_from(item[1].as_u64()?).ok()?;
                                Some((dbgp::to_uri(file), line + 1))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if let Ok(mut breakpoints) = self.shared.breakpoints.lock() {
                    *breakpoints = list;
                }
                Cmd::Sync
            }
            "run" => Cmd::Go("run"),
            "step_into" => Cmd::Go("step_into"),
            "step_over" => Cmd::Go("step_over"),
            "step_out" => Cmd::Go("step_out"),
            "stop" => Cmd::Stop,
            "frame" => Cmd::Frame(depth(command)),
            "expand" => Cmd::Expand(
                command["full"].as_str().unwrap_or_default().to_string(),
                depth(command),
            ),
            _ => return,
        };
        if let Ok(session) = self.shared.session.lock() {
            if let Some((sender, _)) = session.as_ref() {
                let _ = sender.send(cmd);
            }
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

impl Drop for Debugger {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Ok(mut wake) = self.shared.wake.lock() {
            *wake = None;
        }
        // A script that runs on gets its socket closed: Xdebug carries on
        // without the debugger.
        if let Ok(session) = self.shared.session.lock() {
            if let Some((_, stream)) = session.as_ref() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

fn depth(command: &Value) -> u32 {
    command["depth"]
        .as_u64()
        .and_then(|depth| u32::try_from(depth).ok())
        .unwrap_or(0)
}

fn accept_loop(listeners: &[TcpListener], shared: &Arc<Shared>) {
    while !shared.stop.load(Ordering::SeqCst) {
        let mut accepted = false;
        for listener in listeners {
            let Ok((stream, _)) = listener.accept() else {
                continue;
            };
            accepted = true;
            let _ = stream.set_nonblocking(false);
            let busy = shared
                .session
                .lock()
                .map(|session| session.is_some())
                .unwrap_or(true);
            if busy {
                // One script at a time: the next one runs without stopping.
                std::thread::spawn(move || {
                    let _ = detach(stream);
                });
                continue;
            }
            let (sender, receiver) = channel();
            let Ok(clone) = stream.try_clone() else {
                continue;
            };
            if let Ok(mut session) = shared.session.lock() {
                *session = Some((sender, clone));
            }
            let shared = Arc::clone(shared);
            std::thread::spawn(move || {
                if let Err(error) = run_session(stream, &shared, &receiver) {
                    if !shared.stop.load(Ordering::SeqCst)
                        && error.kind() != io::ErrorKind::UnexpectedEof
                    {
                        shared.emit(json!({"type": "error", "message": format!("Связь с Xdebug прервана: {error}")}));
                    }
                }
                if let Ok(mut session) = shared.session.lock() {
                    *session = None;
                }
                shared.emit(json!({"type": "ended"}));
            });
        }
        if !accepted {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Lets a second script go: reads its greeting and detaches.
fn detach(stream: TcpStream) -> io::Result<()> {
    let mut connection = Connection { stream, next_id: 1 };
    connection.read()?;
    connection.send("detach", "")
}

struct Connection {
    stream: TcpStream,
    next_id: u32,
}

impl Connection {
    fn read(&mut self) -> io::Result<dbgp::Packet> {
        Ok(dbgp::parse(&dbgp::read_packet(&mut self.stream)?))
    }

    fn send(&mut self, name: &str, args: &str) -> io::Result<()> {
        let id = self.next_id;
        self.next_id += 1;
        self.stream.write_all(&dbgp::command(name, id, args))
    }

    /// Sends a command and waits for its answer, skipping output and
    /// notices that come in between.
    fn call(&mut self, name: &str, args: &str) -> io::Result<dbgp::Packet> {
        Ok(dbgp::parse(&self.call_raw(name, args)?))
    }

    /// [`Self::call`], with the answer's XML for the caller to read.
    fn call_raw(&mut self, name: &str, args: &str) -> io::Result<String> {
        let id = self.next_id.to_string();
        self.send(name, args)?;
        loop {
            let xml = dbgp::read_packet(&mut self.stream)?;
            let packet = dbgp::parse(&xml);
            if packet.kind == "response" && packet.attr("transaction_id") == id {
                return Ok(xml);
            }
        }
    }
}

fn run_session(stream: TcpStream, shared: &Shared, receiver: &Receiver<Cmd>) -> io::Result<()> {
    let _ = stream.set_nodelay(true);
    let mut connection = Connection { stream, next_id: 1 };
    let init = connection.read()?;
    shared.emit(json!({"type": "connected", "file": dbgp::from_uri(init.attr("fileuri"))}));
    connection.call("feature_set", "-n max_children -v 100")?;
    connection.call("feature_set", "-n max_depth -v 1")?;
    let mut set = HashMap::new();
    sync(&mut connection, shared, &mut set)?;
    if !go(&mut connection, shared, "run")? {
        return Ok(());
    }
    loop {
        match receiver.recv_timeout(Duration::from_millis(200)) {
            Ok(Cmd::Sync) => sync(&mut connection, shared, &mut set)?,
            Ok(Cmd::Go(name)) => {
                if !go(&mut connection, shared, name)? {
                    return Ok(());
                }
            }
            Ok(Cmd::Frame(depth)) => {
                let vars = context(&mut connection, depth)?;
                shared.emit(json!({"type": "variables", "depth": depth, "vars": vars}));
            }
            Ok(Cmd::Expand(full, depth)) => {
                let reply = connection.call_raw(
                    "property_get",
                    &format!("-d {depth} -n {}", dbgp::quote(&full)),
                )?;
                let children = dbgp::properties(&reply)
                    .into_iter()
                    .next()
                    .map(|parent| parent.children)
                    .unwrap_or_default();
                let vars: Vec<Value> = children.iter().map(var_json).collect();
                shared.emit(json!({"type": "children", "full": full, "vars": vars}));
            }
            Ok(Cmd::Stop) => {
                let _ = connection.call("stop", "");
                return Ok(());
            }
            Err(RecvTimeoutError::Timeout) if !shared.stop.load(Ordering::SeqCst) => {}
            Err(_) => return Ok(()),
        }
    }
}

/// Runs or steps; `false` when the script finished.
fn go(connection: &mut Connection, shared: &Shared, name: &str) -> io::Result<bool> {
    shared.emit(json!({"type": "running"}));
    let reply = connection.call(name, "")?;
    match reply.attr("status") {
        "break" => {
            let (file, line) = reply.at.unwrap_or_default();
            shared.emit(json!({
                "type": "break",
                "file": dbgp::from_uri(&file),
                "line": line.saturating_sub(1),
            }));
            // What the debug panel shows at every pause.
            let stack = dbgp::stack(&connection.call_raw("stack_get", "")?);
            let frames: Vec<Value> = stack
                .iter()
                .map(|frame| {
                    json!({
                        "function": frame.function,
                        "file": dbgp::from_uri(&frame.file),
                        "line": frame.line.saturating_sub(1),
                    })
                })
                .collect();
            shared.emit(json!({"type": "stack", "frames": frames}));
            let vars = context(connection, 0)?;
            shared.emit(json!({"type": "variables", "depth": 0, "vars": vars}));
            Ok(true)
        }
        "stopping" | "stopped" => {
            let _ = connection.call("stop", "");
            Ok(false)
        }
        _ => Ok(true),
    }
}

/// The local variables of stack frame `depth`, as JSON.
fn context(connection: &mut Connection, depth: u32) -> io::Result<Vec<Value>> {
    let xml = connection.call_raw("context_get", &format!("-d {depth} -c 0"))?;
    Ok(dbgp::properties(&xml).iter().map(var_json).collect())
}

fn var_json(property: &dbgp::Property) -> Value {
    json!({
        "name": property.name,
        "full": property.fullname,
        "type": property.kind,
        "class": property.class,
        "value": property.value,
        "children": property.has_children,
        "count": property.count,
        "items": property.children.iter().map(var_json).collect::<Vec<_>>(),
    })
}

/// Sets and removes breakpoints until Xdebug has exactly the editor's.
fn sync(
    connection: &mut Connection,
    shared: &Shared,
    set: &mut HashMap<(String, u32), String>,
) -> io::Result<()> {
    let wanted = shared
        .breakpoints
        .lock()
        .map(|list| list.clone())
        .unwrap_or_default();
    let gone: Vec<(String, u32)> = set
        .keys()
        .filter(|key| !wanted.contains(key))
        .cloned()
        .collect();
    for key in gone {
        if let Some(id) = set.remove(&key) {
            connection.call("breakpoint_remove", &format!("-d {id}"))?;
        }
    }
    for (file, line) in wanted {
        if set.contains_key(&(file.clone(), line)) {
            continue;
        }
        let reply = connection.call("breakpoint_set", &format!("-t line -f {file} -n {line}"))?;
        if let Some(error) = reply.error {
            shared.emit(json!({"type": "error", "message": format!("Точка останова не поставлена: {error}")}));
        } else {
            set.insert((file, line), reply.attr("id").to_string());
        }
    }
    Ok(())
}

// ---- C interface -----------------------------------------------------------

#[no_mangle]
pub extern "C" fn xd_abi_version() -> u32 {
    ABI_VERSION
}

/// # Safety
/// `error` is null or points to writable storage for one pointer.
#[no_mangle]
pub unsafe extern "C" fn xd_start(
    port: u16,
    wake: WakeFn,
    data: *mut c_void,
    error: *mut *mut c_char,
) -> *mut c_void {
    match Debugger::start(port, Some((wake, data as usize))) {
        Ok(debugger) => Box::into_raw(Box::new(debugger)).cast(),
        Err(message) => {
            if !error.is_null() {
                *error = CString::new(message).unwrap_or_default().into_raw();
            }
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// `handle` comes from `xd_start`; `json` is a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn xd_command(handle: *mut c_void, json: *const c_char) {
    if handle.is_null() || json.is_null() {
        return;
    }
    let debugger = &*(handle as *const Debugger);
    if let Ok(command) = serde_json::from_slice::<Value>(CStr::from_ptr(json).to_bytes()) {
        debugger.command(&command);
    }
}

/// # Safety
/// `handle` comes from `xd_start`.
#[no_mangle]
pub unsafe extern "C" fn xd_poll(handle: *mut c_void) -> *mut c_char {
    if handle.is_null() {
        return std::ptr::null_mut();
    }
    let events = (*(handle as *const Debugger)).poll();
    if events.is_empty() {
        return std::ptr::null_mut();
    }
    CString::new(Value::Array(events).to_string()).map_or(std::ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// `text` is null or came from this module.
#[no_mangle]
pub unsafe extern "C" fn xd_free(text: *mut c_char) {
    if !text.is_null() {
        drop(CString::from_raw(text));
    }
}

/// # Safety
/// `handle` comes from `xd_start` and is not used after this.
#[no_mangle]
pub unsafe extern "C" fn xd_stop(handle: *mut c_void) {
    if !handle.is_null() {
        drop(Box::from_raw(handle as *mut Debugger));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::time::Instant;

    /// A stand-in for Xdebug: greets, answers each command in order.
    fn fake_xdebug(port: u16, answers: Vec<&'static str>) -> std::thread::JoinHandle<Vec<String>> {
        std::thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let send = |stream: &mut TcpStream, xml: &str| {
                stream
                    .write_all(format!("{}\0{}\0", xml.len(), xml).as_bytes())
                    .unwrap();
            };
            send(
                &mut stream,
                r#"<init fileuri="file:///var/www/index.php" idekey="ide"/>"#,
            );
            let mut commands = Vec::new();
            for answer in answers {
                let mut line = Vec::new();
                let mut byte = [0u8; 1];
                while stream.read_exact(&mut byte).is_ok() && byte[0] != 0 {
                    line.push(byte[0]);
                }
                let line = String::from_utf8(line).unwrap();
                let id = line
                    .split(" -i ")
                    .nth(1)
                    .unwrap()
                    .split(' ')
                    .next()
                    .unwrap()
                    .to_string();
                commands.push(line);
                send(&mut stream, &answer.replace("ID", &id));
            }
            commands
        })
    }

    fn wait_for(debugger: &Debugger, kind: &str) -> Vec<Value> {
        let start = Instant::now();
        let mut seen = Vec::new();
        while start.elapsed() < Duration::from_secs(5) {
            seen.extend(debugger.poll());
            if seen.iter().any(|event| event["type"] == kind) {
                return seen;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no {kind} event in {seen:?}");
    }

    #[test]
    fn a_session_sets_breakpoints_stops_and_ends() {
        let port = 39_003;
        let debugger = Debugger::start(port, None).unwrap();
        debugger.command(&json!({"cmd": "breakpoints", "list": [["/var/www/app/User.php", 9]]}));
        let ok = r#"<response command="x" transaction_id="ID"/>"#;
        let client = fake_xdebug(
            port,
            vec![
                ok,
                ok,
                r#"<response command="breakpoint_set" transaction_id="ID" id="77"/>"#,
                r#"<response command="run" transaction_id="ID" status="break"><xdebug:message filename="file:///var/www/app/User.php" lineno="10"/></response>"#,
                r#"<response command="stack_get" transaction_id="ID"><stack where="greet" level="0" filename="file:///var/www/app/User.php" lineno="10"/><stack where="{main}" level="1" filename="file:///var/www/index.php" lineno="3"/></response>"#,
                r#"<response command="context_get" transaction_id="ID"><property name="$name" fullname="$name" type="string" encoding="base64"><![CDATA[QW5u]]></property></response>"#,
                r#"<response command="property_get" transaction_id="ID"><property name="$users" fullname="$users" type="array" children="1" numchildren="1"><property name="0" fullname="$users[0]" type="int"><![CDATA[7]]></property></property></response>"#,
                r#"<response command="run" transaction_id="ID" status="stopping"/>"#,
                r#"<response command="stop" transaction_id="ID" status="stopped"/>"#,
            ],
        );
        // Break, stack and variables come together at the pause.
        let events = wait_for(&debugger, "variables");
        assert!(events
            .iter()
            .any(|event| event["type"] == "connected" && event["file"] == "/var/www/index.php"));
        let stop = events
            .iter()
            .find(|event| event["type"] == "break")
            .unwrap();
        assert_eq!(stop["file"], "/var/www/app/User.php");
        assert_eq!(stop["line"], 9);
        let stack = events
            .iter()
            .find(|event| event["type"] == "stack")
            .unwrap();
        assert_eq!(stack["frames"][1]["function"], "{main}");
        assert_eq!(stack["frames"][1]["line"], 2);
        let vars = events
            .iter()
            .find(|event| event["type"] == "variables")
            .unwrap();
        assert_eq!(vars["vars"][0]["value"], "Ann");
        debugger.command(&json!({"cmd": "expand", "full": "$users", "depth": 0}));
        let events = wait_for(&debugger, "children");
        let children = events
            .iter()
            .find(|event| event["type"] == "children")
            .unwrap();
        assert_eq!(children["full"], "$users");
        assert_eq!(children["vars"][0]["full"], "$users[0]");
        debugger.command(&json!({"cmd": "run"}));
        wait_for(&debugger, "ended");
        let commands = client.join().unwrap();
        assert_eq!(
            commands[2],
            "breakpoint_set -i 3 -t line -f file:///var/www/app/User.php -n 10"
        );
        assert_eq!(commands[3], "run -i 4");
        assert_eq!(commands[4], "stack_get -i 5");
        assert_eq!(commands[5], "context_get -i 6 -d 0 -c 0");
        assert_eq!(commands[6], "property_get -i 7 -d 0 -n $users");
        assert!(commands[8].starts_with("stop "));
    }

    #[test]
    fn a_busy_port_is_reported() {
        let _taken = TcpListener::bind(("127.0.0.1", 39_004)).unwrap();
        let error = Debugger::start(39_004, None).err().unwrap();
        assert!(error.contains("39004"), "{error}");
    }
}
