//! Colors PHP and Blade. The editor calls `ide_highlight` instead of its
//! built-in highlighter when this DLL is loaded.

use std::cell::RefCell;
use std::ffi::c_char;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use highlight::{BladeHighlighter, Highlighter, LanguageId, PhpHighlighter};
use plugin_api::{
    caps, guard, not_handled, path_arg, text_arg, to_u32, CSpanList, Outgoing, SpanBuf,
};

plugin_api::export_plugin_info!(caps::HIGHLIGHT);

/// Both grammars, built on the first call. A failed grammar stays `None`
/// and that language is reported as "not handled", so the host falls back.
struct Engines {
    php: Option<PhpHighlighter>,
    blade: Option<BladeHighlighter>,
}

static ENGINES: LazyLock<Mutex<Engines>> = LazyLock::new(|| {
    Mutex::new(Engines {
        php: PhpHighlighter::new().ok(),
        blade: BladeHighlighter::new().ok(),
    })
});

// Each thread keeps its own buffer. `CSpan` holds raw pointers, which are
// not `Send`, so this cannot live in a `Mutex` shared by every thread.
thread_local! {
    static OUT: RefCell<SpanBuf> = const { RefCell::new(SpanBuf::new_empty()) };
}

/// Syntax entry. This plugin only colors, so it reports no problems.
#[no_mangle]
pub extern "C" fn ide_check_syntax(
    _text: *const u8,
    _len: usize,
    _path: *const c_char,
) -> CSpanList {
    plugin_api::handled_empty()
}

/// Highlight entry. Spans use [`highlight::Kind::code`] for the color id.
///
/// The returned pointers borrow a buffer inside this DLL. They stay valid
/// until the next `ide_highlight` call on the same thread.
// The host is the only caller; its pointer contract is documented in `plugin-api`.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn ide_highlight(text: *const u8, len: usize, path: *const c_char) -> CSpanList {
    guard(not_handled(), || {
        // SAFETY: the host passes a live buffer and C string for this call.
        let (source, path) = unsafe { (text_arg(text, len), path_arg(path)) };
        highlight_inner(source, &path)
    })
}

fn highlight_inner(source: &str, path: &str) -> CSpanList {
    let mut engines = ENGINES.lock().unwrap_or_else(|err| err.into_inner());
    let colored = match LanguageId::from_path(Path::new(path)) {
        LanguageId::Plain => None,
        LanguageId::Php => engines.php.as_mut().and_then(|e| e.highlight(source).ok()),
        LanguageId::Blade => engines
            .blade
            .as_mut()
            .and_then(|e| e.highlight(source).ok()),
    };
    let Some(spans) = colored else {
        return not_handled();
    };
    let rows: Vec<Outgoing> = spans
        .into_iter()
        .map(|span| Outgoing {
            start: to_u32(span.start),
            end: to_u32(span.end),
            kind: span.kind.code(),
            message: None,
        })
        .collect();
    OUT.with(|buf| buf.borrow_mut().store(&rows))
}
