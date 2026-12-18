//! The DBGp wire format: Xdebug's packets, the editor's commands, and the
//! `file://` addresses both use for source files.
//!
//! Xdebug sends `<length>\0<xml>\0`; the editor answers with one line
//! `name -i <id> -x value…\0` per command.

use std::collections::HashMap;
use std::io::{self, Read};

use quick_xml::events::Event;
use quick_xml::Reader;

/// One packet from Xdebug, reduced to what the editor reads.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Packet {
    /// The root element: `init`, `response`, `stream` or `notify`.
    pub kind: String,
    /// The root element's attributes: `command`, `status`, `transaction_id`…
    pub attrs: HashMap<String, String>,
    /// `<xdebug:message filename=… lineno=…>`: where execution stopped.
    pub at: Option<(String, u32)>,
    /// `<error><message>…</message></error>`: why a command failed.
    pub error: Option<String>,
}

impl Packet {
    pub fn attr(&self, name: &str) -> &str {
        self.attrs.get(name).map_or("", String::as_str)
    }
}

/// Reads one packet's XML text.
pub fn read_packet(reader: &mut impl Read) -> io::Result<String> {
    let mut length = 0usize;
    let mut digits = 0;
    loop {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte)?;
        match byte[0] {
            0 if digits > 0 => break,
            digit @ b'0'..=b'9' if digits < 9 => {
                length = length * 10 + usize::from(digit - b'0');
                digits += 1;
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bad DBGp length",
                ))
            }
        }
    }
    let mut body = vec![0u8; length + 1];
    reader.read_exact(&mut body)?;
    body.pop();
    String::from_utf8(body)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "DBGp packet is not UTF-8"))
}

/// The bytes of one command: `breakpoint_set -i 3 -t line -f … -n 12\0`.
pub fn command(name: &str, id: u32, args: &str) -> Vec<u8> {
    let mut line = format!("{name} -i {id}");
    if !args.is_empty() {
        line.push(' ');
        line.push_str(args);
    }
    line.push('\0');
    line.into_bytes()
}

pub fn parse(xml: &str) -> Packet {
    let mut reader = Reader::from_str(xml);
    let mut packet = Packet::default();
    let mut in_error = false;
    let mut in_message = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(tag)) | Ok(Event::Empty(tag)) => {
                let name = String::from_utf8_lossy(tag.name().as_ref()).into_owned();
                let attrs: HashMap<String, String> = tag
                    .attributes()
                    .flatten()
                    .map(|attr| {
                        let key = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
                        let value = attr
                            .unescape_value()
                            .map(|value| value.into_owned())
                            .unwrap_or_else(|_| String::from_utf8_lossy(&attr.value).into_owned());
                        (key, value)
                    })
                    .collect();
                if packet.kind.is_empty() {
                    packet.kind = name;
                    packet.attrs = attrs;
                } else if name == "xdebug:message" {
                    let file = attrs.get("filename").cloned().unwrap_or_default();
                    let line = attrs
                        .get("lineno")
                        .and_then(|line| line.parse().ok())
                        .unwrap_or(0);
                    if !file.is_empty() {
                        packet.at = Some((file, line));
                    }
                } else if name == "error" {
                    in_error = true;
                    packet.error.get_or_insert_with(String::new);
                } else if name == "message" && in_error {
                    in_message = true;
                }
            }
            Ok(Event::End(tag)) => match tag.name().as_ref() {
                b"error" => in_error = false,
                b"message" => in_message = false,
                _ => {}
            },
            Ok(Event::Text(text)) if in_message => {
                if let (Some(error), Ok(text)) = (packet.error.as_mut(), text.unescape()) {
                    error.push_str(&text);
                }
            }
            Ok(Event::CData(text)) if in_message => {
                if let Some(error) = packet.error.as_mut() {
                    error.push_str(&String::from_utf8_lossy(&text));
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    packet
}

/// One variable from `context_get` or `property_get`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Property {
    pub name: String,
    /// The expression that reaches it, e.g. `$users[0]->name`.
    pub fullname: String,
    /// `string`, `int`, `array`, `object`, `null`…
    pub kind: String,
    pub class: String,
    /// The value as text: decoded strings, numbers; empty for arrays.
    pub value: String,
    /// It has children (array items, object fields), loaded or not.
    pub has_children: bool,
    pub count: u32,
    /// The children Xdebug sent with it (one level, see `max_depth`).
    pub children: Vec<Property>,
}

/// The `<property>` elements of a reply, nested as they came.
pub fn properties(xml: &str) -> Vec<Property> {
    let mut reader = Reader::from_str(xml);
    let mut roots = Vec::new();
    // Open properties, innermost last, each with its `encoding`.
    let mut open: Vec<(Property, bool)> = Vec::new();
    let finish =
        |done: Property, open: &mut Vec<(Property, bool)>, roots: &mut Vec<Property>| match open
            .last_mut()
        {
            Some((parent, _)) => parent.children.push(done),
            None => roots.push(done),
        };
    loop {
        match reader.read_event() {
            Ok(Event::Start(tag)) if tag.name().as_ref() == b"property" => {
                open.push(property_from(&tag));
            }
            Ok(Event::Empty(tag)) if tag.name().as_ref() == b"property" => {
                let (done, _) = property_from(&tag);
                finish(done, &mut open, &mut roots);
            }
            Ok(Event::End(tag)) if tag.name().as_ref() == b"property" => {
                if let Some((done, _)) = open.pop() {
                    finish(done, &mut open, &mut roots);
                }
            }
            Ok(Event::CData(text)) => {
                if let Some((property, base64)) = open.last_mut() {
                    property.value.push_str(&decode_value(&text, *base64));
                }
            }
            Ok(Event::Text(text)) => {
                if let (Some((property, base64)), Ok(text)) = (open.last_mut(), text.unescape()) {
                    let text = text.trim();
                    if !text.is_empty() {
                        property
                            .value
                            .push_str(&decode_value(text.as_bytes(), *base64));
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    roots
}

fn property_from(tag: &quick_xml::events::BytesStart<'_>) -> (Property, bool) {
    let mut property = Property::default();
    let mut base64 = false;
    for attr in tag.attributes().flatten() {
        let value = attr
            .unescape_value()
            .map(|value| value.into_owned())
            .unwrap_or_default();
        match attr.key.as_ref() {
            b"name" => property.name = value,
            b"fullname" => property.fullname = value,
            b"type" => property.kind = value,
            b"classname" => property.class = value,
            b"children" => property.has_children = value == "1",
            b"numchildren" => property.count = value.parse().unwrap_or(0),
            b"encoding" => base64 = value == "base64",
            _ => {}
        }
    }
    (property, base64)
}

fn decode_value(raw: &[u8], base64: bool) -> String {
    if base64 {
        String::from_utf8_lossy(&decode_base64(raw)).into_owned()
    } else {
        String::from_utf8_lossy(raw).into_owned()
    }
}

/// Plain base64 (with `=` padding; whitespace skipped).
pub fn decode_base64(text: &[u8]) -> Vec<u8> {
    let value = |byte: u8| match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0;
    for sextet in text.iter().copied().filter_map(value) {
        buffer = (buffer << 6) | u32::from(sextet);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    out
}

/// One frame of `stack_get`: function, file address, line from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub function: String,
    pub file: String,
    pub line: u32,
}

pub fn stack(xml: &str) -> Vec<Frame> {
    let mut reader = Reader::from_str(xml);
    let mut frames = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(tag)) | Ok(Event::Empty(tag)) if tag.name().as_ref() == b"stack" => {
                let mut frame = Frame {
                    function: String::new(),
                    file: String::new(),
                    line: 0,
                };
                for attr in tag.attributes().flatten() {
                    let value = attr
                        .unescape_value()
                        .map(|value| value.into_owned())
                        .unwrap_or_default();
                    match attr.key.as_ref() {
                        b"where" => frame.function = value,
                        b"filename" => frame.file = value,
                        b"lineno" => frame.line = value.parse().unwrap_or(0),
                        _ => {}
                    }
                }
                frames.push(frame);
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    frames
}

/// A command argument with spaces or quotes, quoted as DBGp reads it:
/// `$a["x y"]` becomes `"$a[\"x y\"]"`.
pub fn quote(arg: &str) -> String {
    if !arg.contains([' ', '"', '\\', '\0']) {
        return arg.to_string();
    }
    let mut quoted = String::from("\"");
    for ch in arg.chars() {
        if ch == '"' || ch == '\\' {
            quoted.push('\\');
        }
        if ch != '\0' {
            quoted.push(ch);
        }
    }
    quoted.push('"');
    quoted
}

/// A source path as the `file://` address Xdebug uses.
pub fn to_uri(path: &str) -> String {
    let path = path
        .strip_prefix(r"\\?\")
        .unwrap_or(path)
        .replace('\\', "/");
    let mut uri = String::from("file://");
    if !path.starts_with('/') {
        uri.push('/');
    }
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:-_.~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// A `file://` address back as a path on this machine: `D:\site\a.php` on
/// Windows, `/var/www/a.php` elsewhere.
pub fn from_uri(uri: &str) -> String {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    let bytes = rest.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes
            .get(at + 1..at + 3)
            .and_then(|pair| std::str::from_utf8(pair).ok());
        match (
            bytes[at],
            hex.and_then(|pair| u8::from_str_radix(pair, 16).ok()),
        ) {
            (b'%', Some(byte)) => {
                decoded.push(byte);
                at += 3;
            }
            (byte, _) => {
                decoded.push(byte);
                at += 1;
            }
        }
    }
    let path = String::from_utf8_lossy(&decoded).into_owned();
    // `/D:/site/a.php`: a Windows drive.
    let drive = path.len() > 2 && path.as_bytes()[0] == b'/' && path.as_bytes()[2] == b':';
    if drive {
        path[1..].replace('/', "\\")
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_are_framed_and_parsed() {
        let xml = r#"<?xml version="1.0" encoding="iso-8859-1"?>
<response xmlns="urn:debugger_protocol_v1" xmlns:xdebug="https://xdebug.org/dbgp/xdebug" command="run" transaction_id="4" status="break" reason="ok"><xdebug:message filename="file:///var/www/app/a%20b.php" lineno="12"></xdebug:message></response>"#;
        let wire = format!("{}\0{}\0", xml.len(), xml);
        let text = read_packet(&mut wire.as_bytes()).unwrap();
        let packet = parse(&text);
        assert_eq!(packet.kind, "response");
        assert_eq!(packet.attr("status"), "break");
        assert_eq!(packet.attr("transaction_id"), "4");
        assert_eq!(
            packet.at,
            Some(("file:///var/www/app/a%20b.php".into(), 12))
        );

        let error = parse(
            r#"<response command="breakpoint_set" transaction_id="2"><error code="200"><message><![CDATA[can not set breakpoint]]></message></error></response>"#,
        );
        assert_eq!(error.error.as_deref(), Some("can not set breakpoint"));
        assert!(read_packet(&mut "x\0".as_bytes()).is_err());
    }

    #[test]
    fn variables_nest_and_strings_are_decoded() {
        let xml = r#"<response command="context_get" transaction_id="7" context="0">
<property name="$name" fullname="$name" type="string" size="3" encoding="base64"><![CDATA[QW5u]]></property>
<property name="$n" fullname="$n" type="int"><![CDATA[42]]></property>
<property name="$users" fullname="$users" type="array" children="1" numchildren="2" page="0" pagesize="100">
  <property name="0" fullname="$users[0]" type="string" size="3" encoding="base64"><![CDATA[QW5u]]></property>
  <property name="1" fullname="$users[1]" type="string" size="3" encoding="base64"><![CDATA[Qm9i]]></property>
</property>
<property name="$u" fullname="$u" type="object" classname="App\Models\User" children="1" numchildren="5"/>
<property name="$none" fullname="$none" type="uninitialized"/>
</response>"#;
        let vars = properties(xml);
        assert_eq!(vars.len(), 5);
        assert_eq!(
            (vars[0].kind.as_str(), vars[0].value.as_str()),
            ("string", "Ann")
        );
        assert_eq!(vars[1].value, "42");
        assert!(vars[2].has_children);
        assert_eq!(vars[2].count, 2);
        assert_eq!(vars[2].children[1].fullname, "$users[1]");
        assert_eq!(vars[2].children[1].value, "Bob");
        assert_eq!(vars[3].class, "App\\Models\\User");
        assert!(vars[3].children.is_empty());
        assert_eq!(decode_base64(b"SGVsbG8sIOKCrA=="), "Hello, €".as_bytes());
    }

    #[test]
    fn stack_frames_and_quoting() {
        let xml = r#"<response command="stack_get" transaction_id="8">
<stack where="greet" level="0" type="file" filename="file:///tmp/t.php" lineno="5"></stack>
<stack where="{main}" level="1" type="file" filename="file:///tmp/t.php" lineno="11"></stack></response>"#;
        let frames = stack(xml);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].function, "greet");
        assert_eq!(frames[1].line, 11);
        assert_eq!(quote("$a[0]"), "$a[0]");
        assert_eq!(quote(r#"$a["x y"]"#), r#""$a[\"x y\"]""#);
    }

    #[test]
    fn commands_end_with_a_zero_byte() {
        assert_eq!(command("run", 3, ""), b"run -i 3\0");
        assert_eq!(
            command("feature_set", 1, "-n max_depth -v 1"),
            b"feature_set -i 1 -n max_depth -v 1\0"
        );
    }

    #[test]
    fn paths_and_uris_round_trip() {
        assert_eq!(to_uri("/var/www/a b.php"), "file:///var/www/a%20b.php");
        assert_eq!(
            to_uri(r"\\?\D:\site\app\User.php"),
            "file:///D:/site/app/User.php"
        );
        assert_eq!(
            to_uri(r"D:\Мой сайт\a.php"),
            "file:///D:/%D0%9C%D0%BE%D0%B9%20%D1%81%D0%B0%D0%B9%D1%82/a.php"
        );
        assert_eq!(from_uri("file:///var/www/a%20b.php"), "/var/www/a b.php");
        assert_eq!(
            from_uri("file:///D:/site/app/User.php"),
            r"D:\site\app\User.php"
        );
        assert_eq!(
            from_uri(&to_uri(r"D:\Мой сайт\a.php")),
            r"D:\Мой сайт\a.php"
        );
    }
}
