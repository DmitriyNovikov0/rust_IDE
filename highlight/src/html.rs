//! HTML colors for Blade templates and the HTML around `<?php ?>`: a small
//! tokenizer, not a grammar, so a template with half a tag still colors.
//! Ranges that belong to Blade (`{{ }}`, directives, `@php`, comments) are
//! stepped over, and their own colors stay.

use super::{Kind, Span};

/// What a `<script>` or `<style>` body is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Embed {
    Script,
    Style,
}

/// Colors the code inside `<script>` and `<style>`. With the `embedded`
/// feature (the php_highlight plugin) the JavaScript and CSS grammars load
/// on the first such tag; without it the bodies stay plain.
#[derive(Default)]
pub struct Embedder {
    #[cfg(feature = "embedded")]
    script: Option<Option<super::QueryHighlighter>>,
    #[cfg(feature = "embedded")]
    style: Option<Option<super::QueryHighlighter>>,
}

impl Embedder {
    /// Spans of `code`, offsets from its start.
    #[cfg(feature = "embedded")]
    pub fn color(&mut self, embed: Embed, code: &str) -> Vec<Span> {
        use super::Highlighter;
        let slot = match embed {
            Embed::Script => &mut self.script,
            Embed::Style => &mut self.style,
        };
        let highlighter = slot.get_or_insert_with(|| {
            let (language, query): (super::Language, &str) = match embed {
                Embed::Script => (
                    tree_sitter_javascript::LANGUAGE.into(),
                    tree_sitter_javascript::HIGHLIGHT_QUERY,
                ),
                Embed::Style => (
                    tree_sitter_css::LANGUAGE.into(),
                    tree_sitter_css::HIGHLIGHTS_QUERY,
                ),
            };
            super::QueryHighlighter::new(&language, query).ok()
        });
        highlighter
            .as_mut()
            .and_then(|highlighter| highlighter.highlight(code).ok())
            .unwrap_or_default()
    }

    #[cfg(not(feature = "embedded"))]
    pub fn color(&mut self, _embed: Embed, _code: &str) -> Vec<Span> {
        Vec::new()
    }
}

/// HTML spans of `source[from..to]`, with byte offsets into `source`.
/// `skip` holds sorted, non-overlapping byte ranges that are not HTML;
/// `embedder` colors what `<script>` and `<style>` hold.
pub fn html_spans(
    source: &str,
    from: usize,
    to: usize,
    skip: &[(usize, usize)],
    embedder: &mut Embedder,
) -> Vec<Span> {
    let mut lexer = Lexer {
        bytes: source.as_bytes(),
        at: from,
        end: to.min(source.len()),
        skip,
        spans: Vec::new(),
        bodies: Vec::new(),
    };
    lexer.run();
    let mut spans = lexer.spans;
    for (start, end, embed) in lexer.bodies {
        for mut span in embedder.color(embed, &source[start..end]) {
            span.start += start;
            span.end += start;
            spans.push(span);
        }
    }
    // A value like `class="a {{ $b }} c"` is colored around the echo.
    spans = cut_out(spans, skip);
    spans.retain(|span| span.start < span.end);
    spans.sort_by_key(|span| span.start);
    spans
}

struct Lexer<'a> {
    bytes: &'a [u8],
    at: usize,
    end: usize,
    skip: &'a [(usize, usize)],
    spans: Vec<Span>,
    /// `<script>` and `<style>` bodies: start, end, language.
    bodies: Vec<(usize, usize, Embed)>,
}

impl Lexer<'_> {
    fn run(&mut self) {
        while self.at < self.end {
            if self.jump_skip() {
                continue;
            }
            let rest = &self.bytes[self.at..self.end];
            if rest.starts_with(b"<!--") {
                let close = find(rest, b"-->").map_or(rest.len(), |at| at + 3);
                self.push(self.at, self.at + close, Kind::Comment);
                self.at += close;
            } else if rest.starts_with(b"<!") || rest.starts_with(b"<?xml") {
                let close = self.find_byte(b'>').map_or(self.end, |at| at + 1);
                self.push(self.at, close, Kind::Constant);
                self.at = close;
            } else if rest.len() > 1
                && rest[0] == b'<'
                && (rest[1].is_ascii_alphabetic() || rest[1] == b'/')
            {
                self.tag();
            } else if rest[0] == b'&' {
                self.entity();
            } else {
                self.at += 1;
            }
        }
    }

    /// At the start of a Blade range: past it, `true`.
    fn jump_skip(&mut self) -> bool {
        if let Some(&(_, end)) = self
            .skip
            .iter()
            .find(|(start, end)| *start <= self.at && self.at < *end)
        {
            self.at = end;
            return true;
        }
        false
    }

    fn push(&mut self, start: usize, end: usize, kind: Kind) {
        if start < end {
            self.spans.push(Span { start, end, kind });
        }
    }

    fn find_byte(&self, byte: u8) -> Option<usize> {
        (self.at..self.end).find(|&at| self.bytes[at] == byte)
    }

    /// `<name attr="value" …>` or `</name>`.
    fn tag(&mut self) {
        let open = self.at;
        self.at += 1;
        if self.bytes[self.at] == b'/' {
            self.at += 1;
        }
        self.push(open, self.at, Kind::Punctuation);
        let name_start = self.at;
        while self.at < self.end && is_name(self.bytes[self.at]) {
            self.at += 1;
        }
        let name = String::from_utf8_lossy(&self.bytes[name_start..self.at]).to_ascii_lowercase();
        self.push(name_start, self.at, Kind::Tag);
        let closing = self.bytes[open + 1] == b'/';
        let attributes_from = self.at;
        loop {
            if self.at >= self.end {
                return;
            }
            if self.jump_skip() {
                continue;
            }
            let byte = self.bytes[self.at];
            if byte == b'>' {
                self.push(self.at, self.at + 1, Kind::Punctuation);
                self.at += 1;
                break;
            }
            if byte == b'/' && self.bytes.get(self.at + 1) == Some(&b'>') {
                self.push(self.at, self.at + 2, Kind::Punctuation);
                self.at += 2;
                return;
            }
            if byte == b'<' {
                // A tag that never closed: the next one starts here.
                return;
            }
            if byte.is_ascii_whitespace() {
                self.at += 1;
                continue;
            }
            self.attribute();
        }
        // The body of <script> and <style> is code, not tags.
        if !closing && (name == "script" || name == "style") {
            let close = format!("</{name}");
            let rest = &self.bytes[self.at..self.end];
            let lower: Vec<u8> = rest.iter().map(u8::to_ascii_lowercase).collect();
            let body_start = self.at;
            self.at += find(&lower, close.as_bytes()).unwrap_or(rest.len());
            // `type="text/template"` and the like hold HTML, not code.
            let attributes =
                String::from_utf8_lossy(&self.bytes[attributes_from..body_start]).to_lowercase();
            let template = attributes.contains("template") || attributes.contains("text/html");
            let embed = if name == "script" {
                Embed::Script
            } else {
                Embed::Style
            };
            if !template && body_start < self.at {
                self.bodies.push((body_start, self.at, embed));
            }
        }
    }

    /// `name`, `name=value`, `name="value"`, `name='value'`.
    fn attribute(&mut self) {
        let start = self.at;
        while self.at < self.end {
            let byte = self.bytes[self.at];
            if byte.is_ascii_whitespace()
                || matches!(byte, b'=' | b'>' | b'"' | b'\'' | b'<')
                || (byte == b'/' && self.bytes.get(self.at + 1) == Some(&b'>'))
                || self.in_skip(self.at)
            {
                break;
            }
            self.at += 1;
        }
        if self.at == start {
            // A stray quote or `=`: step over it.
            self.at += 1;
            return;
        }
        self.push(start, self.at, Kind::Property);
        let mut look = self.at;
        while look < self.end && self.bytes[look].is_ascii_whitespace() {
            look += 1;
        }
        if look >= self.end || self.bytes[look] != b'=' {
            return;
        }
        self.push(look, look + 1, Kind::Punctuation);
        self.at = look + 1;
        while self.at < self.end && self.bytes[self.at].is_ascii_whitespace() {
            self.at += 1;
        }
        if self.at >= self.end {
            return;
        }
        let quote = self.bytes[self.at];
        let value_start = self.at;
        if quote == b'"' || quote == b'\'' {
            self.at += 1;
            while self.at < self.end {
                if self.jump_skip() {
                    continue;
                }
                if self.bytes[self.at] == quote {
                    self.at += 1;
                    break;
                }
                self.at += 1;
            }
        } else {
            while self.at < self.end
                && !self.bytes[self.at].is_ascii_whitespace()
                && self.bytes[self.at] != b'>'
                && !self.in_skip(self.at)
            {
                self.at += 1;
            }
        }
        self.push(value_start, self.at, Kind::String);
    }

    /// `&amp;`, `&#160;`, `&#x2014;`.
    fn entity(&mut self) {
        let start = self.at;
        let mut at = start + 1;
        while at < self.end
            && at - start < 12
            && (self.bytes[at].is_ascii_alphanumeric() || self.bytes[at] == b'#')
        {
            at += 1;
        }
        if at < self.end && self.bytes[at] == b';' && at > start + 1 {
            self.push(start, at + 1, Kind::Constant);
            self.at = at + 1;
        } else {
            self.at = start + 1;
        }
    }

    fn in_skip(&self, at: usize) -> bool {
        self.skip
            .iter()
            .any(|(start, end)| *start <= at && at < *end)
    }
}

fn is_name(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':' | b'.')
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Spans with the `skip` ranges cut out of them (split in two if needed).
fn cut_out(spans: Vec<Span>, skip: &[(usize, usize)]) -> Vec<Span> {
    let mut out = Vec::with_capacity(spans.len());
    for span in spans {
        let mut pieces = vec![span];
        for &(start, end) in skip {
            let mut next = Vec::new();
            for piece in pieces {
                if end <= piece.start || piece.end <= start {
                    next.push(piece);
                    continue;
                }
                if piece.start < start {
                    next.push(Span {
                        end: start,
                        ..piece
                    });
                }
                if end < piece.end {
                    next.push(Span {
                        start: end,
                        ..piece
                    });
                }
            }
            pieces = next;
        }
        out.extend(pieces);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(text, kind)` of each span, for reading.
    fn colored(source: &str, skip: &[(usize, usize)]) -> Vec<(String, Kind)> {
        html_spans(source, 0, source.len(), skip, &mut Embedder::default())
            .into_iter()
            .map(|span| (source[span.start..span.end].to_string(), span.kind))
            .collect()
    }

    #[test]
    fn tags_attributes_values_comments() {
        let got = colored(
            "<!DOCTYPE html>\n<!-- hi -->\n<div class=\"row\" hidden data-x=1>a &amp; b</div><br/>",
            &[],
        );
        let want = [
            ("<!DOCTYPE html>", Kind::Constant),
            ("<!-- hi -->", Kind::Comment),
            ("<", Kind::Punctuation),
            ("div", Kind::Tag),
            ("class", Kind::Property),
            ("=", Kind::Punctuation),
            ("\"row\"", Kind::String),
            ("hidden", Kind::Property),
            ("data-x", Kind::Property),
            ("=", Kind::Punctuation),
            ("1", Kind::String),
            (">", Kind::Punctuation),
            ("&amp;", Kind::Constant),
            ("</", Kind::Punctuation),
            ("div", Kind::Tag),
            (">", Kind::Punctuation),
            ("<", Kind::Punctuation),
            ("br", Kind::Tag),
            ("/>", Kind::Punctuation),
        ];
        let want: Vec<(String, Kind)> = want.iter().map(|(t, k)| (t.to_string(), *k)).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn blade_inside_a_value_keeps_its_own_colors() {
        let source = "<a href=\"{{ route('home') }}\" class=\"x\">";
        let echo_start = source.find("{{").unwrap();
        let echo_end = source.find("}}").unwrap() + 2;
        let got = colored(source, &[(echo_start, echo_end)]);
        assert!(got.contains(&("\"".to_string(), Kind::String)), "{got:?}");
        assert!(
            got.iter().all(|(text, _)| !text.contains("route")),
            "{got:?}"
        );
        assert!(
            got.contains(&("class".to_string(), Kind::Property)),
            "{got:?}"
        );
        assert!(
            got.contains(&("\"x\"".to_string(), Kind::String)),
            "{got:?}"
        );
    }

    #[test]
    fn script_bodies_are_not_tags_and_half_tags_do_not_run_on() {
        let got = colored("<script>if (a < b) {}</script><p", &[]);
        assert!(!got.contains(&("b".to_string(), Kind::Tag)), "{got:?}");
        assert_eq!(got.last().unwrap(), &("p".to_string(), Kind::Tag));
    }

    #[cfg(feature = "embedded")]
    #[test]
    fn script_and_style_bodies_get_their_languages() {
        let source = "<style>.card { color: red; }</style>\n<script>const id = {{ $id }}; alert('hi');</script>";
        let echo = source.find("{{").unwrap();
        let skip = [(echo, source.find("}}").unwrap() + 2)];
        let got = colored(source, &skip);
        assert!(
            got.contains(&("const".to_string(), Kind::Keyword)),
            "{got:?}"
        );
        assert!(got.contains(&("'hi'".to_string(), Kind::String)), "{got:?}");
        assert!(got.iter().any(|(text, _)| text == "color"), "{got:?}");
        assert!(
            got.iter().all(|(text, _)| !text.contains("$id")),
            "Blade keeps its own: {got:?}"
        );
        // A template script stays plain.
        let template = colored("<script type=\"text/x-template\"><b>x</b></script>", &[]);
        assert!(template.iter().all(|(text, _)| text != "b"), "{template:?}");
    }
}
