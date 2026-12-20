use std::cell::RefCell;

use tree_sitter::Parser;
use tree_sitter_language::LanguageFn;

use super::php::PhpHighlighter;
use super::{resolve, HighlightError, Highlighter, Issue, Kind, Span};

extern "C" {
    fn tree_sitter_blade() -> *const ();
}

/// Blade highlighter. It owns a Blade parser and a PHP parser for echoes.
pub struct BladeHighlighter {
    parser: Parser,
    php: PhpHighlighter,
    embedder: super::html::Embedder,
}

impl BladeHighlighter {
    /// Loads the Blade grammar compiled by `build.rs`, plus the PHP grammar.
    /// `Result` reports either failure; the window still opens and shows plain text.
    pub fn new() -> Result<Self, HighlightError> {
        Ok(Self {
            parser: blade_parser()?,
            php: PhpHighlighter::new()?,
            embedder: Default::default(),
        })
    }
}

fn blade_parser() -> Result<Parser, HighlightError> {
    let language_fn = unsafe { LanguageFn::from_raw(tree_sitter_blade) };
    let language = language_fn.into();
    let mut parser = Parser::new();
    parser
        .set_language(&language)
        .map_err(|err| HighlightError::Message(err.to_string()))?;
    Ok(parser)
}

/// Parse errors and unbalanced Laravel directives.
///
/// `Result` is a grammar that failed to load. An empty `Vec` means the
/// template parsed and every block directive has its closer.
pub fn blade_issues(source: &str) -> Result<Vec<Issue>, HighlightError> {
    thread_local! {
        // One parser per thread, built on first use. Building it loads the
        // grammar, which is wasted work if repeated on every check.
        static PARSER: RefCell<Option<Parser>> = const { RefCell::new(None) };
    }
    let tree = PARSER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(blade_parser()?);
        }
        let parser = slot.as_mut().expect("parser was just set");
        parser.parse(source, None).ok_or(HighlightError::Parse)
    })?;
    let mut issues = Vec::new();
    walk_errors(tree.root_node(), source, &mut issues);
    check_directives(tree.root_node(), source, &mut issues);
    Ok(issues)
}

fn walk_errors(node: tree_sitter::Node<'_>, source: &str, issues: &mut Vec<Issue>) {
    if node.is_error() || node.is_missing() {
        let start = node.start_byte().min(source.len());
        let mut end = node.end_byte().min(source.len());
        if end <= start {
            end = (start + 1).min(source.len());
        }
        let message = if node.is_missing() {
            format!("missing {}", node.kind())
        } else {
            "Blade syntax error".to_string()
        };
        issues.push(Issue {
            start,
            end,
            message,
        });
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_errors(child, source, issues);
    }
}

fn check_directives(node: tree_sitter::Node<'_>, source: &str, issues: &mut Vec<Issue>) {
    let mut directives = Vec::new();
    collect_directives(node, &mut directives);
    let mut open: Vec<Open<'_>> = Vec::new();
    for directive in directives {
        let text = node_text(source, directive);
        let name = text.trim_start_matches('@');
        if name.is_empty() {
            continue;
        }
        if name == "empty" && open.last().is_some_and(|item| item.name == "forelse") {
            continue;
        }
        if pair_end(name).is_some() {
            open.push(Open {
                name,
                start: directive.start_byte(),
                close: directive.end_byte(),
            });
            continue;
        }
        if let Some(opens) = closer_for(name) {
            match open.pop() {
                Some(item) if item.name == opens => {}
                Some(item) => {
                    issues.push(Issue {
                        start: item.start,
                        end: item.close,
                        message: format!("unclosed @{}", item.name),
                    });
                    issues.push(Issue {
                        start: directive.start_byte(),
                        end: directive.end_byte(),
                        message: format!("unexpected @{name}"),
                    });
                }
                None => issues.push(Issue {
                    start: directive.start_byte(),
                    end: directive.end_byte(),
                    message: format!("unexpected @{name}"),
                }),
            }
            continue;
        }
        if is_middle(name) && !open.iter().rev().any(|item| middle_fits(item.name, name)) {
            issues.push(Issue {
                start: directive.start_byte(),
                end: directive.end_byte(),
                message: format!("unexpected @{name}"),
            });
        }
    }
    for item in open {
        issues.push(Issue {
            start: item.start,
            end: item.close,
            message: format!("unclosed @{}", item.name),
        });
    }
}

struct Open<'a> {
    name: &'a str,
    start: usize,
    close: usize,
}

fn collect_directives<'a>(node: tree_sitter::Node<'a>, out: &mut Vec<tree_sitter::Node<'a>>) {
    if node.kind() == "directive" {
        out.push(node);
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_directives(child, out);
    }
}

fn node_text<'a>(source: &'a str, node: tree_sitter::Node<'_>) -> &'a str {
    let start = node.start_byte().min(source.len());
    let end = node.end_byte().min(source.len());
    if start > end || !source.is_char_boundary(start) || !source.is_char_boundary(end) {
        ""
    } else {
        &source[start..end]
    }
}

fn pair_end(name: &str) -> Option<&'static str> {
    Some(match name {
        "if" => "endif",
        "unless" => "endunless",
        "isset" => "endisset",
        "empty" => "endempty",
        "auth" => "endauth",
        "guest" => "endguest",
        "foreach" => "endforeach",
        "forelse" => "endforelse",
        "while" => "endwhile",
        "for" => "endfor",
        "switch" => "endswitch",
        "php" => "endphp",
        "section" => "endsection",
        "push" => "endpush",
        "prepend" => "endprepend",
        "once" => "endonce",
        "error" => "enderror",
        "can" => "endcan",
        "cannot" => "endcannot",
        "canany" => "endcanany",
        "production" => "endproduction",
        "env" => "endenv",
        "verbatim" => "endverbatim",
        "component" => "endcomponent",
        "slot" => "endslot",
        _ => return None,
    })
}

fn closer_for(name: &str) -> Option<&'static str> {
    Some(match name {
        "endif" => "if",
        "endunless" => "unless",
        "endisset" => "isset",
        "endempty" => "empty",
        "endauth" => "auth",
        "endguest" => "guest",
        "endforeach" => "foreach",
        "endforelse" => "forelse",
        "endwhile" => "while",
        "endfor" => "for",
        "endswitch" => "switch",
        "endphp" => "php",
        "endsection" => "section",
        "endpush" => "push",
        "endprepend" => "prepend",
        "endonce" => "once",
        "enderror" => "error",
        "endcan" => "can",
        "endcannot" => "cannot",
        "endcanany" => "canany",
        "endproduction" => "production",
        "endenv" => "env",
        "endverbatim" => "verbatim",
        "endcomponent" => "component",
        "endslot" => "slot",
        _ => return None,
    })
}

fn is_middle(name: &str) -> bool {
    matches!(name, "else" | "elseif" | "case" | "break" | "default")
}

fn middle_fits(open: &str, middle: &str) -> bool {
    match middle {
        "else" | "elseif" => matches!(
            open,
            "if" | "unless" | "auth" | "guest" | "isset" | "empty" | "can" | "cannot" | "canany"
        ),
        "case" | "break" | "default" => open == "switch",
        _ => false,
    }
}

impl Highlighter for BladeHighlighter {
    /// Colors Blade directives, comments, and the PHP inside `{{ }}` / `@php`.
    fn highlight(&mut self, source: &str) -> Result<Vec<Span>, HighlightError> {
        let tree = self
            .parser
            .parse(source, None)
            .ok_or(HighlightError::Parse)?;
        let mut spans = Vec::new();
        // Where Blade itself is: the HTML colors go around these.
        let mut blade = Vec::new();
        walk(
            tree.root_node(),
            source,
            &mut spans,
            &mut self.php,
            &mut blade,
        );
        highlight_php_blocks(source, &mut spans, &mut self.php, &mut blade);
        blade.sort_unstable();
        spans.extend(super::html::html_spans(
            source,
            0,
            source.len(),
            &blade,
            &mut self.embedder,
        ));
        Ok(resolve(spans))
    }
}

fn walk(
    node: tree_sitter::Node<'_>,
    source: &str,
    spans: &mut Vec<Span>,
    php: &mut PhpHighlighter,
    blade: &mut Vec<(usize, usize)>,
) {
    if matches!(node.kind(), "comment" | "directive" | "echo" | "raw_echo") {
        blade.push((node.start_byte(), node.end_byte()));
    }
    match node.kind() {
        "comment" => spans.push(Span {
            start: node.start_byte(),
            end: node.end_byte(),
            kind: Kind::Comment,
        }),
        "directive" => {
            spans.push(Span {
                start: node.start_byte(),
                end: node.end_byte(),
                kind: Kind::Directive,
            });
            // `@foreach ($users as $user)`: the parentheses hold PHP.
            if let Some((open, close)) = directive_args(source, node.end_byte()) {
                blade.push((open, close + 1));
                push(spans, open, open + 1, Kind::Punctuation);
                push(spans, close, close + 1, Kind::Punctuation);
                let inner = &source[open + 1..close];
                if let Ok(colored) = php.highlight_expression(inner) {
                    for mut span in colored {
                        span.start += open + 1;
                        span.end += open + 1;
                        spans.push(span);
                    }
                }
            }
        }
        "echo" | "raw_echo" => {
            if let Some(code) = node.child_by_field_name("code") {
                push(
                    spans,
                    node.start_byte(),
                    code.start_byte(),
                    Kind::Punctuation,
                );
                push(spans, code.end_byte(), node.end_byte(), Kind::Punctuation);
                let expr = &source[code.start_byte()..code.end_byte()];
                if let Ok(inner) = php.highlight_expression(expr) {
                    let base = code.start_byte();
                    for mut span in inner {
                        span.start += base;
                        span.end += base;
                        spans.push(span);
                    }
                }
            } else {
                push(spans, node.start_byte(), node.end_byte(), Kind::Punctuation);
            }
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk(child, source, spans, php, blade);
            }
        }
    }
}

/// The `(` and its matching `)` right after a directive (spaces allowed
/// between, not a new line). Quotes are skipped, so `')'` does not close.
fn directive_args(source: &str, after: usize) -> Option<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut at = after;
    while at < bytes.len() && (bytes[at] == b' ' || bytes[at] == b'\t') {
        at += 1;
    }
    if bytes.get(at) != Some(&b'(') {
        return None;
    }
    let open = at;
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    while at < bytes.len() {
        let byte = bytes[at];
        match quote {
            Some(_) if byte == b'\\' => at += 1,
            Some(q) if byte == q => quote = None,
            Some(_) => {}
            None => match byte {
                b'\'' | b'"' => quote = Some(byte),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((open, at));
                    }
                }
                _ => {}
            },
        }
        at += 1;
    }
    None
}

fn push(spans: &mut Vec<Span>, start: usize, end: usize, kind: Kind) {
    if start < end {
        spans.push(Span { start, end, kind });
    }
}

fn highlight_php_blocks(
    source: &str,
    spans: &mut Vec<Span>,
    php: &mut PhpHighlighter,
    blade: &mut Vec<(usize, usize)>,
) {
    let bytes = source.as_bytes();
    let mut index = 0;
    while index + 4 <= bytes.len() {
        if bytes[index..].starts_with(b"@php")
            && !continues_ident(bytes, index + 4)
            && !inside_comment(spans, index)
        {
            let body_start = index + 4;
            if let Some(relative) = find_bytes(&bytes[body_start..], b"@endphp") {
                let body_end = body_start + relative;
                let body = &source[body_start..body_end];
                if let Ok(inner) = php.highlight_block(body) {
                    for mut span in inner {
                        span.start += body_start;
                        span.end += body_start;
                        spans.push(span);
                    }
                }
                index = body_end + "@endphp".len();
                blade.push((body_start - 4, index));
                continue;
            }
        }
        index += 1;
    }
}

fn continues_ident(bytes: &[u8], index: usize) -> bool {
    matches!(
        bytes.get(index),
        Some(b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_')
    )
}

fn inside_comment(spans: &[Span], index: usize) -> bool {
    spans
        .iter()
        .any(|span| span.kind == Kind::Comment && span.start <= index && index < span.end)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::super::{Highlighter, Kind};
    use super::BladeHighlighter;

    #[test]
    fn colors_directives_comments_and_echoed_php() {
        let mut highlighter = BladeHighlighter::new().expect("blade grammar");
        let source =
            "{{-- hi --}}\n@if($ok)\n    {{ $name }}\n@endif\n@php\n$name = 'a';\n@endphp\n";
        let spans = highlighter.highlight(source).expect("highlight");
        assert!(
            spans.iter().any(|span| span.kind == Kind::Comment),
            "{spans:?}"
        );
        assert!(
            spans.iter().any(|span| span.kind == Kind::Directive),
            "{spans:?}"
        );
        assert!(
            spans
                .iter()
                .any(|span| span.kind == Kind::Variable || span.kind == Kind::String),
            "{spans:?}"
        );
    }

    #[test]
    fn html_around_blade_is_colored_and_blade_keeps_its_own() {
        let mut highlighter = BladeHighlighter::new().expect("blade grammar");
        let source = "<div class=\"card {{ $active }}\">\n    @if($ok)\n        <p>{{ $name }}</p>\n    @endif\n</div>\n{{-- <b>not a tag</b> --}}\n";
        let spans = highlighter.highlight(source).expect("highlight");
        let text = |kind: Kind| -> Vec<&str> {
            spans
                .iter()
                .filter(|span| span.kind == kind)
                .map(|span| &source[span.start..span.end])
                .collect()
        };
        assert_eq!(text(Kind::Tag), ["div", "p", "p", "div"], "{spans:?}");
        assert!(
            text(Kind::Variable).contains(&"$ok"),
            "directive arguments are PHP: {spans:?}"
        );
        assert!(text(Kind::Property).contains(&"class"), "{spans:?}");
        assert!(
            text(Kind::Variable).contains(&"$active"),
            "the echo inside a value: {spans:?}"
        );
        assert!(
            text(Kind::Directive).iter().any(|d| d.starts_with("@if")),
            "{spans:?}"
        );
        assert!(
            text(Kind::Comment).contains(&"{{-- <b>not a tag</b> --}}"),
            "a Blade comment stays one comment: {spans:?}"
        );
    }

    #[test]
    fn directive_arguments_end_at_their_own_parenthesis() {
        let source = "@if ($a == ')' && f($b)) x";
        let (open, close) = super::directive_args(source, 3).unwrap();
        assert_eq!(&source[open..=close], "($a == ')' && f($b))");
        assert_eq!(super::directive_args("@else\n(x)", 5), None);
    }

    #[test]
    fn reports_unclosed_and_unexpected_directives() {
        let open = super::blade_issues("@if($ok)\n").expect("parse");
        assert!(
            open.iter()
                .any(|issue| issue.message.contains("unclosed @if")),
            "{open:?}"
        );
        let extra = super::blade_issues("@endif\n").expect("parse");
        assert!(
            extra
                .iter()
                .any(|issue| issue.message.contains("unexpected @endif")),
            "{extra:?}"
        );
        let paired = super::blade_issues("@foreach($xs as $x)\n@endforeach\n").expect("parse");
        assert!(
            paired
                .iter()
                .all(|issue| !issue.message.contains("foreach")),
            "{paired:?}"
        );
    }
}
