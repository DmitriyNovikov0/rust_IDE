//! Re-export of the shared highlighter. Plugins link the same crate.
//! When `php_highlight` is loaded, the editor calls that DLL instead.

pub use highlight::{
    BladeHighlighter, Highlighter, Issue, Kind, Language, LanguageId, PhpHighlighter,
    QueryHighlighter, Span,
};
