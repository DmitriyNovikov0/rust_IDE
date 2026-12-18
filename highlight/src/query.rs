//! Highlighting for any tree-sitter grammar: the language and its
//! `highlights.scm` come from a language package at run time.

use streaming_iterator::StreamingIterator;
use tree_sitter::{Language, Parser, Query, QueryCursor};

use std::collections::HashMap;

use super::{kind_from_capture, priority, resolve, HighlightError, Highlighter, Kind, Span};

/// One grammar plus its highlight query, ready to color text.
pub struct QueryHighlighter {
    parser: Parser,
    query: Query,
    /// Color class and specificity (dot-separated parts of the name) for
    /// each capture index; `None` captures are ignored.
    kinds: Vec<Option<(Kind, usize)>>,
}

impl QueryHighlighter {
    /// `Err` when the grammar's ABI is not supported by this tree-sitter, or
    /// the query names nodes the grammar does not have.
    pub fn new(language: &Language, highlights: &str) -> Result<Self, HighlightError> {
        let abi = language.abi_version();
        if !(tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION..=tree_sitter::LANGUAGE_VERSION)
            .contains(&abi)
        {
            return Err(HighlightError::Message(format!(
                "грамматика ABI {abi}, поддерживаются {}–{}",
                tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION,
                tree_sitter::LANGUAGE_VERSION
            )));
        }
        let mut parser = Parser::new();
        parser
            .set_language(language)
            .map_err(|err| HighlightError::Message(err.to_string()))?;
        let query = Query::new(language, highlights)
            .map_err(|err| HighlightError::Message(format!("highlights.scm: {err}")))?;
        let kinds = query
            .capture_names()
            .iter()
            .map(|name| kind_from_capture(name).map(|kind| (kind, name.split('.').count())))
            .collect();
        Ok(Self {
            parser,
            query,
            kinds,
        })
    }
}

impl Highlighter for QueryHighlighter {
    fn highlight(&mut self, source: &str) -> Result<Vec<Span>, HighlightError> {
        let tree = self
            .parser
            .parse(source, None)
            .ok_or(HighlightError::Parse)?;
        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(&self.query, tree.root_node(), source.as_bytes());
        // One color per node. When two patterns capture the same node, the
        // more specific name wins (`string.special.key` over `string`), then
        // the usual color priority.
        let mut best: HashMap<(usize, usize), (usize, Kind)> = HashMap::new();
        while let Some(query_match) = matches.next() {
            for capture in query_match.captures() {
                let Some(Some((kind, depth))) = self.kinds.get(capture.index as usize) else {
                    continue;
                };
                let range = (capture.node.start_byte(), capture.node.end_byte());
                let candidate = (*depth, *kind);
                best.entry(range)
                    .and_modify(|held| {
                        if (candidate.0, priority(candidate.1)) > (held.0, priority(held.1)) {
                            *held = candidate;
                        }
                    })
                    .or_insert(candidate);
            }
        }
        let spans = best
            .into_iter()
            .map(|((start, end), (_, kind))| Span { start, end, kind })
            .collect();
        Ok(resolve(spans))
    }
}

#[cfg(test)]
mod tests {
    use super::QueryHighlighter;
    use crate::{Highlighter, Kind};

    /// The PHP grammar stands in for a package grammar: same code path.
    #[test]
    fn any_grammar_and_query_color_text() {
        let language = tree_sitter_php::LANGUAGE_PHP.into();
        let mut engine =
            QueryHighlighter::new(&language, "(comment) @comment (string) @string").unwrap();
        let spans = engine.highlight("<?php // hi\n$a = 'x';").unwrap();
        let kinds: Vec<Kind> = spans.iter().map(|span| span.kind).collect();
        assert_eq!(kinds, [Kind::Comment, Kind::String]);
    }

    #[test]
    fn the_more_specific_capture_of_a_node_wins() {
        let language = tree_sitter_php::LANGUAGE_PHP.into();
        let query = "(string) @string (string) @string.special.key";
        let mut engine = QueryHighlighter::new(&language, query).unwrap();
        let spans = engine.highlight("<?php $a = 'x';").unwrap();
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].kind, Kind::Property);
    }

    #[test]
    fn a_query_for_another_grammar_is_an_error() {
        let language = tree_sitter_php::LANGUAGE_PHP.into();
        let err = QueryHighlighter::new(&language, "(no_such_node) @keyword")
            .err()
            .unwrap();
        assert!(err.to_string().contains("highlights.scm"), "{err}");
    }
}
