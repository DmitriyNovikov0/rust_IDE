use streaming_iterator::StreamingIterator;
use tree_sitter::{Parser, Query, QueryCursor};

use super::{resolve, HighlightError, Highlighter, Span};

/// PHP highlighter. It owns the tree-sitter parser and the compiled query.
pub struct PhpHighlighter {
    parser: Parser,
    query: Query,
    names: Vec<String>,
    embedder: super::html::Embedder,
}

impl PhpHighlighter {
    /// Loads the PHP grammar. `Result` is a bad grammar or a query that does not match it.
    pub fn new() -> Result<Self, HighlightError> {
        let language = tree_sitter_php::LANGUAGE_PHP.into();
        let mut parser = Parser::new();
        parser
            .set_language(&language)
            .map_err(|err| HighlightError::Message(err.to_string()))?;
        let query = Query::new(&language, tree_sitter_php::HIGHLIGHTS_QUERY)
            .map_err(|err| HighlightError::Message(err.to_string()))?;
        let names = query
            .capture_names()
            .iter()
            .map(|name| name.to_string())
            .collect();
        Ok(Self {
            parser,
            query,
            names,
            embedder: Default::default(),
        })
    }

    /// Highlights a PHP expression that has no `<?php` tag of its own.
    /// Used for `{{ $user }}`. The wrapper prefix is not part of the returned spans.
    pub fn highlight_expression(&mut self, expr: &str) -> Result<Vec<Span>, HighlightError> {
        self.highlight_wrapped(expr, "<?php ")
    }

    /// Highlights a block of PHP statements, such as the body of `@php`.
    pub fn highlight_block(&mut self, block: &str) -> Result<Vec<Span>, HighlightError> {
        self.highlight_wrapped(block, "<?php\n")
    }

    fn highlight_wrapped(
        &mut self,
        source: &str,
        prefix: &str,
    ) -> Result<Vec<Span>, HighlightError> {
        let mut wrapped = String::with_capacity(prefix.len() + source.len() + 1);
        wrapped.push_str(prefix);
        let start = wrapped.len();
        wrapped.push_str(source);
        let end = wrapped.len();
        let spans = self.highlight(&wrapped)?;
        Ok(spans
            .into_iter()
            .filter_map(|span| {
                let from = span.start.max(start);
                let to = span.end.min(end);
                if from >= to {
                    None
                } else {
                    Some(Span {
                        start: from - start,
                        end: to - start,
                        kind: span.kind,
                    })
                }
            })
            .collect())
    }
}

impl Highlighter for PhpHighlighter {
    /// Borrows `source` for the parse and returns owned spans.
    /// The parser keeps no reference to `source` after this returns.
    fn highlight(&mut self, source: &str) -> Result<Vec<Span>, HighlightError> {
        let tree = self
            .parser
            .parse(source, None)
            .ok_or(HighlightError::Parse)?;
        let mut cursor = QueryCursor::new();
        let mut spans = Vec::new();
        let mut matches = cursor.matches(&self.query, tree.root_node(), source.as_bytes());
        while let Some(query_match) = matches.next() {
            for capture in query_match.captures() {
                let name = self
                    .names
                    .get(capture.index as usize)
                    .map(String::as_str)
                    .unwrap_or("");
                let Some(kind) = super::kind_from_capture(name) else {
                    continue;
                };
                spans.push(Span {
                    start: capture.node.start_byte(),
                    end: capture.node.end_byte(),
                    kind,
                });
            }
        }
        // The HTML around `<?php ?>` (a template, a view): its own colors.
        let mut text = Vec::new();
        inline_html(tree.root_node(), &mut text);
        for (from, to) in text {
            spans.extend(super::html::html_spans(
                source,
                from,
                to,
                &[],
                &mut self.embedder,
            ));
        }
        Ok(resolve(spans))
    }
}

/// The `text` nodes outside PHP tags: the page's HTML.
/// Anywhere in the tree: `foreach (…):` blocks hold their HTML deeper.
fn inline_html(node: tree_sitter::Node<'_>, out: &mut Vec<(usize, usize)>) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let parent_holds_html = matches!(node.kind(), "program" | "text_interpolation");
        if child.kind() == "text" && parent_holds_html {
            out.push((child.start_byte(), child.end_byte()));
        } else if child.child_count() > 0 {
            inline_html(child, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Highlighter, Kind};
    use super::PhpHighlighter;

    #[test]
    fn the_html_around_php_tags_is_colored() {
        let mut highlighter = PhpHighlighter::new().expect("php grammar");
        let source = "<ul class=\"menu\">\n<?php foreach ($items as $item): ?>\n  <li><?= $item ?></li>\n<?php endforeach; ?>\n</ul>\n";
        let spans = highlighter.highlight(source).expect("highlight");
        let tags: Vec<&str> = spans
            .iter()
            .filter(|span| span.kind == Kind::Tag)
            .map(|span| &source[span.start..span.end])
            // `<?php` and `?>` are PHP's own tags.
            .filter(|tag| !tag.contains('?'))
            .collect();
        assert_eq!(tags, ["ul", "li", "li", "ul"], "{spans:?}");
        assert!(
            spans.iter().any(
                |span| span.kind == Kind::Keyword && &source[span.start..span.end] == "foreach"
            ),
            "{spans:?}"
        );
    }

    #[test]
    fn colors_a_function_and_a_string() {
        let mut highlighter = PhpHighlighter::new().expect("php grammar");
        let source = "<?php\n// note\nfunction greet($name) {\n    return \"hello\";\n}\n";
        let spans = highlighter.highlight(source).expect("highlight");
        assert!(
            spans.iter().any(|span| span.kind == Kind::Comment),
            "{spans:?}"
        );
        assert!(
            spans.iter().any(|span| span.kind == Kind::Keyword),
            "{spans:?}"
        );
        assert!(
            spans.iter().any(|span| span.kind == Kind::String),
            "{spans:?}"
        );
        assert!(
            spans
                .iter()
                .any(|span| span.kind == Kind::Function || span.kind == Kind::Variable),
            "{spans:?}"
        );
    }
}
