//! Window loop and layout. eframe owns the window; this module borrows it per frame.

mod artisan_view;
mod commands;
mod completion;
mod db_view;
mod debug_view;
mod dialogs;
mod diff_view;
mod editor_view;
mod file_dialog;
mod find_bar;
mod git_log_view;
mod git_view;
mod goto_file;
mod history;
mod hover_view;
mod icons;
mod logs_view;
mod menu_bar;
mod palette;
mod picker;
mod problems_view;
mod search_view;
mod servers;
mod settings_view;
mod sql_view;
mod tab_bar;
mod table_view;
mod terminal_view;
mod tree_view;
mod usages_view;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Color32, Event, Key, Modifiers, RichText, ViewportCommand};

use crate::analysis::{Analyzer, Builtin, Done, Job, Outcome};
use crate::editor::{Buffer, Folding};
use crate::fs::{
    create_dir, create_file, match_ranges, move_to_trash, pretty_path, read_text, relative_path,
    rename, reveal, search_folder, write_text, DirWatch, FileHit, FileIndex, FileTree, IndexedFile,
    Loaded,
};
use crate::git::diff::{line_marks, Marks};
use crate::git::BaseLoader;
use crate::highlight::{BladeHighlighter, Issue, PhpHighlighter, Span};
use crate::languages::FileLanguage;
use crate::lsp::{
    byte_to_character, character_to_byte, same_file, Encoding, LspCompletion, LspDiagnostic,
    LspLocation, LspUpdate, NavKind, ServerState,
};
use crate::plugin::PluginHost;
use crate::pty::PtySession;
use crate::session::{last_project, Session};
use crate::settings::Settings;
use crate::text::LineEnding;
use crate::Waker;

use artisan_view::{show_artisan, ArtisanAction, ArtisanUi};
use commands::{Command, Keymap};

/// The `server` of a completion list of Laravel names, built here rather
/// than by a language server.
const LARAVEL_LIST: &str = "laravel";
use completion::{handle_keys, show_popup, Completion, PopupAction};
use db_view::{env_form, initial_form, show_db, DbAction, DbForm};
use debug_view::{show_debug, DebugAction, DebugPanel};
use dialogs::{pick_file, pick_folder};
use diff_view::{show_diff, DiffAction, DiffView};
use editor_view::{focus_editor, show_editor, Severity, Underline};
use file_dialog::{show_file_dialog, DialogResult, FileDialog};
use find_bar::{show_find_bar, FindBar};
use git_log_view::{diff_sides, file_path, show_git_log, GitLogAction, GitLogPanel};
use git_view::{delete_dialog, show_git, tool_strip, CommitForm, GitAction, LeftTab};
use goto_file::{show_goto_file, show_recent_files, touch_recent, GotoAction};
use history::{History, Place};
use hover_view::{show_hover, Block};
use logs_view::{show_logs, LogsAction, LogsPanel};
use menu_bar::show_menu_bar;
use palette::{show_palette, PaletteAction};
use picker::PickerState;
use problems_view::{show_problems, tab_title, FileProblems, ProblemRow};
use search_view::{show_search, FolderSearch, SearchAction};
use servers::{request_for, Servers};
use settings_view::{show_settings, SettingsAction};
use sql_view::{show_sql, SqlConsole};
use tab_bar::{show_tab_bar, TabBarAction, TabInfo, TabStrip};
use table_view::{show_table, TableAction, TableView};
use terminal_view::{show_terminal, terminal_has_focus, terminal_header, PhpMenu, TermAction};
use tree_view::{show_tree, TreeAction};
use usages_view::{show_usages, UsageFile, UsageRow, Usages};

/// Files above this many bytes are shown without colors or checks.
const HIGHLIGHT_LIMIT: usize = 500_000;

/// Quiet time after the last edit before the syntax plugins run again.
///
/// Colors update on every keystroke; `php -l` starts a process, so it waits
/// until typing pauses instead of running once per character.
const CHECK_DELAY: Duration = Duration::from_millis(400);

/// How long a menu «Вставить» waits for the clipboard to answer.
const PASTE_TIMEOUT: Duration = Duration::from_secs(1);

/// Generation value that never matches a buffer, so the first frame always runs.
const NEVER: u64 = u64::MAX;

/// Which tab of the bottom panel is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BottomTab {
    Terminal,
    Problems,
    Usages,
    Sql,
    Debug,
    Logs,
    GitLog,
}

/// A Ctrl+click or Alt+F7 waiting for the server's answer.
struct NavWait {
    /// Server key ([`servers::ServerRequest::key`]) and request id.
    server: String,
    id: i64,
    /// Where the click was: file and LSP position.
    path: PathBuf,
    position: (u32, u32),
    /// The word clicked, for the list title.
    word: String,
}

/// The info popup for the word under a resting pointer.
struct HoverState {
    path: PathBuf,
    /// First character of the word.
    start: usize,
    server: String,
    id: i64,
    /// Where the pointer rested.
    pos: egui::Pos2,
    /// `None` until the server answers.
    blocks: Option<Vec<Block>>,
}

/// What a server answered to a completion request.
/// Ctrl+Alt+L waiting for its answer. The text is applied only if the
/// file did not change meanwhile.
enum FormatWait {
    Tool {
        path: PathBuf,
        generation: u64,
        name: &'static str,
        receiver: std::sync::mpsc::Receiver<Result<String, String>>,
    },
    Server {
        path: PathBuf,
        generation: u64,
        server: String,
        id: i64,
        encoding: Encoding,
    },
}

struct CompletionAnswer {
    server: String,
    id: i64,
    items: Vec<LspCompletion>,
    incomplete: bool,
}

/// What a server answered to a navigation request.
struct NavAnswer {
    server: String,
    id: i64,
    kind: NavKind,
    encoding: Encoding,
    items: Vec<LspLocation>,
}

pub struct IdeApp {
    banner: Option<String>,
    /// The open tab of the left panel; `None` hides the panel.
    left: Option<LeftTab>,
    /// The open changes window.
    diff: Option<DiffView>,
    /// A short message in the status bar that goes away by itself
    /// («Объявление не найдено»).
    notice: Option<(String, std::time::Instant)>,
    nav: Option<NavWait>,
    usages: Option<Usages>,
    /// Give the editor the keyboard on the next frame (after a jump).
    focus_requested: bool,
    /// Back / Forward.
    history: History,
    /// The caret jumped inside its file this frame (see [`History`]).
    jumped: bool,
    /// The open completion list.
    completion: Option<Completion>,
    hover: Option<HoverState>,
    /// Ask for completion after this frame's text reaches the server:
    /// `(opened by Ctrl+Space, trigger character)`.
    completion_wanted: Option<(bool, Option<String>)>,
    /// «Настройки → Языки», gathered when the window opens.
    language_rows: Vec<servers::LanguageRow>,
    bottom: BottomTab,
    workspace: Option<Workspace>,
    plugins: Arc<PluginHost>,
    analyzer: Analyzer,
    wake: Waker,
    /// A question waiting for the user: close a modified tab, or quit.
    confirm: Option<Confirm>,
    /// Set once the user chose how to quit, so the next close goes through.
    exit_approved: bool,
    /// Which keys run which commands. One table for menus, editor, and Find Action.
    keymap: Keymap,
    /// Find Action (Ctrl+Shift+A); `Some` while its popup is open.
    palette: Option<PickerState>,
    /// A formatting run in progress (Ctrl+Alt+L).
    format_wait: Option<FormatWait>,
    /// The Xdebug listener while debugging is on (the module is loaded).
    debugger: Option<crate::xdebug::Debugger>,
    debug_state: DebugState,
    /// The breakpoints last given to the debugger.
    debug_sent: Vec<(PathBuf, usize)>,
    /// Where a paused script stands: highlighted in its file.
    exec_line: Option<(PathBuf, usize)>,
    /// Stack and variables of the paused script («Отладка» tab).
    debug_panel: DebugPanel,
    /// Laravel's logs («Логи» tab); the module loads when the tab opens.
    logs: LogsPanel,
    /// «Выполнить команду Artisan…» (Ctrl+Alt+R) while it is open.
    artisan: Option<ArtisanUi>,
    /// The project's artisan commands, once read, and the folder they are of.
    artisan_commands: Option<(PathBuf, Vec<crate::artisan::ArtisanCommand>)>,
    /// Reading the list; `artisan_status` says how it went.
    artisan_loader: Option<crate::artisan::ListLoader>,
    artisan_status: String,
    /// Go to File (Ctrl+Shift+N); `Some` while its popup is open.
    goto: Option<PickerState>,
    /// Recent Files (Ctrl+E); `Some` while its popup is open.
    recent: Option<PickerState>,
    /// New / Rename / Delete dialog from the tree; `Some` while open.
    file_dialog: Option<FileDialog>,
    /// Settings in effect, loaded at start and saved by the settings window.
    settings: Settings,
    /// PHP, Composer and other programs from the `tools` folder.
    tools: crate::tools::Tools,
    /// The PHP picked in the terminal's menu (a folder name in `tools`).
    php_choice: Option<String>,
    /// The PHP in use for the open project, and where it came from.
    php_pick: crate::tools::PhpPick,
    /// composer.phar being downloaded into `tools`.
    composer_job: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// The settings window's working copy; `Some` while the window is open.
    settings_draft: Option<Settings>,
    /// Tabs, active tab, and open folders as last written to the session
    /// file. A change triggers a save, so a crash loses at most carets.
    saved_layout: Option<SessionLayout>,
    /// When the menu asked the OS for the clipboard. The answer arrives as a
    /// `Paste` event on a later frame and goes into the active tab.
    paste_requested: Option<Instant>,
}

/// The parts of a session whose change is worth an immediate save.
/// Carets are left out: they move on every keystroke.
#[derive(Clone, PartialEq, Eq)]
struct SessionLayout {
    tabs: Vec<PathBuf>,
    active: usize,
    open_dirs: Vec<PathBuf>,
    recent: Vec<PathBuf>,
    breakpoints: Vec<(PathBuf, usize)>,
}

/// Where debugging stands, for the status bar and the commands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum DebugState {
    Off,
    /// Waiting for a script on this port.
    Listening(u16),
    /// A script runs between pauses.
    Running,
    /// Stopped at a breakpoint or after a step.
    Paused,
}

/// What the confirmation dialog is asking about.
enum Confirm {
    /// The tab for this file has unsaved edits and is about to close.
    CloseTab(PathBuf),
    /// The window is closing while something is unsaved.
    Exit,
}

/// The button the user pressed in the confirmation dialog.
#[derive(Clone, Copy)]
enum Choice {
    Save,
    Discard,
    Cancel,
}

struct Workspace {
    /// The open folder. For loose files it is the first file's folder: the
    /// terminal starts there, and nothing else reads it.
    root: PathBuf,
    /// `false`: files were opened one by one, no folder is open. The tree is
    /// empty, nothing is indexed or watched, and no session is kept.
    folder: bool,
    tree: FileTree,
    watch: Option<DirWatch>,
    watch_warning: Option<String>,
    tabs: Vec<Tab>,
    active: usize,
    search: Option<FolderSearch>,
    find: FindBar,
    pty: Result<PtySession, String>,
    term: vt100::Parser,
    term_scroll: usize,
    wake: Waker,
    tab_strip: TabStrip,
    /// Every project file, for Go to File. Rebuilt when the folder changes.
    index: FileIndex,
    /// Language servers, one per language, started on demand.
    servers: Servers,
    /// `git status` of the folder; `None` for loose files.
    git: Option<crate::git::GitWatch>,
    /// Committed texts of open files, for the change marks.
    bases: Option<BaseLoader>,
    /// The database from `.env`; loaded the first time its tab opens.
    db: Option<crate::db::SchemaLoader>,
    /// The connection form of the database panel, made when it first shows.
    db_form: Option<DbForm>,
    /// The table filter of the database tab.
    db_filter: String,
    /// The SQL console of the bottom panel.
    sql: SqlConsole,
    /// Database tables open as editor tabs, after the files.
    tables: Vec<TableView>,
    /// The table tab shown instead of the active file, if any.
    data_tab: Option<usize>,
    /// The commit part of the Git panel, and a commit that is running.
    commit_form: CommitForm,
    /// A Git command running in the background (commit, checkout, pull);
    /// `true` for a commit, whose success clears the form.
    commit_job: Option<(bool, std::sync::mpsc::Receiver<Result<String, String>>)>,
    /// The «Журнал Git» tab.
    git_log: GitLogPanel,
    /// Recently focused files, newest first (Ctrl+E). Saved with the session.
    recent: Vec<PathBuf>,
    /// Breakpoints of files with no open tab; an open tab's buffer holds
    /// its own. Saved with the session.
    breakpoints: std::collections::BTreeMap<PathBuf, std::collections::BTreeSet<usize>>,
}

struct Tab {
    buffer: Buffer,
    /// How the file ended its lines on disk. Saves write the same style back.
    ending: LineEnding,
    spans: Vec<Span>,
    diagnostics: Vec<Issue>,
    /// Problems from the language server, already in bytes of the text,
    /// each with the message shown above the editor.
    lsp_problems: Vec<(Underline, String)>,
    /// Foldable blocks and the folded ones.
    folding: Folding,
    /// The file as the last commit has it; `None` when it is not in Git.
    git_base: Option<String>,
    /// Ask Git for `git_base` (again) on the next frame.
    base_wanted: bool,
    /// Bumps when `git_base` changes.
    base_version: u64,
    /// Change marks next to the line numbers, and what they were made from.
    change_marks: Marks,
    marks_for: Option<(u64, u64)>,
    /// Generation of the newest colors received; `spans` belong to it.
    colored_gen: u64,
    /// Generation of the newest diagnostics received.
    checked_gen: u64,
    /// Last generation sent to the coloring worker.
    color_sent: u64,
    /// Last generation sent to the checking worker.
    check_sent: u64,
    /// When `color_sent` last moved, i.e. the last edit we saw.
    changed_at: Instant,
    language: FileLanguage,
    note: Option<String>,
}

impl Tab {
    fn new(path: PathBuf, loaded: Loaded) -> Self {
        Self {
            language: FileLanguage::detect(&path),
            buffer: Buffer::open(path, loaded.text),
            ending: loaded.ending,
            spans: Vec::new(),
            diagnostics: Vec::new(),
            lsp_problems: Vec::new(),
            folding: Folding::default(),
            git_base: None,
            base_wanted: true,
            base_version: 0,
            change_marks: Marks::default(),
            marks_for: None,
            colored_gen: NEVER,
            checked_gen: NEVER,
            color_sent: NEVER,
            check_sent: NEVER,
            changed_at: Instant::now(),
            note: None,
        }
    }

    fn path(&self) -> Option<&Path> {
        self.buffer.path()
    }

    /// Everything to underline: plugin checks (errors) and server problems.
    fn underlines(&self) -> Vec<Underline> {
        self.diagnostics
            .iter()
            .map(|issue| Underline {
                start: issue.start,
                end: issue.end,
                severity: Severity::Error,
            })
            .chain(self.lsp_problems.iter().map(|(underline, _)| *underline))
            .collect()
    }

    /// Problems for the «Ошибки» tab: plugin checks (errors), then server
    /// errors and warnings, by position. Hints are only underlined.
    fn problems(&self) -> Vec<ProblemRow> {
        let mut rows: Vec<ProblemRow> = self
            .diagnostics
            .iter()
            .map(|issue| (issue.start, Severity::Error, issue.message.clone()))
            .chain(
                self.lsp_problems
                    .iter()
                    .filter(|(underline, _)| underline.severity != Severity::Hint)
                    .map(|(underline, message)| {
                        (underline.start, underline.severity, message.clone())
                    }),
            )
            .map(|(byte, severity, message)| {
                let at = self.buffer.byte_to_char(byte.min(self.buffer.len_bytes()));
                (at, severity, message)
            })
            .map(|(at, severity, message)| ProblemRow {
                at,
                line: self.buffer.line_of(at) + 1,
                severity,
                message,
            })
            .collect();
        rows.sort_by_key(|row| (row.at, row.severity != Severity::Error));
        rows
    }

    /// Switches the language by hand (status bar). Colors and checks run
    /// again; the server of the new language takes the file over.
    fn set_language(&mut self, language: FileLanguage) {
        if self.language == language {
            return;
        }
        self.language = language;
        self.spans.clear();
        self.diagnostics.clear();
        self.lsp_problems.clear();
        self.color_sent = NEVER;
        self.check_sent = NEVER;
        self.colored_gen = NEVER;
        self.checked_gen = NEVER;
    }

    /// Diffs the text against the last commit when either changed.
    fn update_change_marks(&mut self) {
        let key = (self.buffer.generation(), self.base_version);
        if self.marks_for == Some(key) {
            return;
        }
        self.marks_for = Some(key);
        self.change_marks = match &self.git_base {
            Some(base) => line_marks(base, self.buffer.text_ref()),
            None => Marks::default(),
        };
    }

    fn job(&self) -> Job {
        Job {
            path: self.path().map(Path::to_path_buf).unwrap_or_default(),
            generation: self.buffer.generation(),
            language: self.language.clone(),
            text: self.buffer.text(),
        }
    }

    /// Takes a worker result if it is newer than what the tab already shows.
    ///
    /// Results come back in order per worker, but a result can be for an
    /// edit the user has already typed past. It is still closer to the
    /// current text than the previous one, so it is shown until the next
    /// result arrives.
    fn accept(&mut self, done: Done) {
        let newer = |seen: u64| seen == NEVER || done.generation > seen;
        match done.outcome {
            Outcome::Colors(spans, note) if newer(self.colored_gen) => {
                self.colored_gen = done.generation;
                self.spans = spans;
                self.note = note;
            }
            Outcome::Check(issues) if newer(self.checked_gen) => {
                self.checked_gen = done.generation;
                self.diagnostics = issues;
            }
            _ => {}
        }
    }
}

impl IdeApp {
    /// Builds the shell. Highlighters and plugins load once, here, and move
    /// into the analysis workers.
    pub fn new(ctx: &egui::Context, initial: Option<PathBuf>) -> Self {
        let wake: Waker = {
            let ctx = ctx.clone();
            Arc::new(move || ctx.request_repaint())
        };
        let plugins = Arc::new(PluginHost::load());
        let builtin = Builtin::new(
            PhpHighlighter::new().map_err(|err| err.to_string()),
            BladeHighlighter::new().map_err(|err| err.to_string()),
        );
        let warning = startup_warning(&plugins, &builtin);
        let analyzer = Analyzer::start(Arc::clone(&plugins), builtin, wake.clone());
        let mut app = Self {
            banner: None,
            workspace: None,
            plugins,
            analyzer,
            wake,
            confirm: None,
            keymap: Keymap::default(),
            palette: None,
            format_wait: None,
            debugger: None,
            debug_state: DebugState::Off,
            debug_sent: Vec::new(),
            exec_line: None,
            debug_panel: DebugPanel::default(),
            logs: LogsPanel::new(),
            artisan: None,
            artisan_commands: None,
            artisan_loader: None,
            artisan_status: String::new(),
            goto: None,
            recent: None,
            file_dialog: None,
            settings: Settings::load(),
            tools: crate::tools::Tools::scan(),
            php_choice: crate::tools::load_choice(),
            php_pick: crate::tools::PhpPick {
                name: None,
                source: crate::tools::PhpSource::Newest,
            },
            composer_job: None,
            settings_draft: None,
            saved_layout: None,
            exit_approved: false,
            paste_requested: None,
            bottom: BottomTab::Terminal,
            left: Some(LeftTab::Project),
            diff: None,
            notice: None,
            nav: None,
            usages: None,
            focus_requested: false,
            history: History::default(),
            jumped: false,
            completion: None,
            hover: None,
            completion_wanted: None,
            language_rows: Vec::new(),
        };
        app.refresh_php(None);
        // No path on the command line: reopen the last project, as PhpStorm does.
        if let Some(path) = initial.or_else(last_project) {
            app.open_path(path);
        }
        if app.banner.is_none() {
            app.banner = warning;
        }
        app
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.workspace.as_ref()?.active_tab()
    }

    fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.workspace.as_mut()?.active_tab_mut()
    }

    fn search(&self) -> Option<&FolderSearch> {
        self.workspace.as_ref()?.search.as_ref()
    }

    fn search_mut(&mut self) -> Option<&mut FolderSearch> {
        self.workspace.as_mut()?.search.as_mut()
    }

    /// Opens a folder as the project. A file opens on its own (see
    /// [`Self::open_single_file`]); its folder is not loaded.
    fn open_path(&mut self, path: PathBuf) {
        if path.as_os_str().is_empty() {
            self.banner = Some("No folder to open.".to_string());
            return;
        }
        let root = match path.canonicalize() {
            Ok(path) => path,
            Err(err) => {
                self.banner = Some(format!("{}: {err}", path.display()));
                return;
            }
        };
        if !root.is_dir() {
            self.open_single_file(root);
            return;
        }
        if self.has_unsaved() {
            self.banner = Some("Сначала сохраните или закройте изменённые файлы.".to_string());
            return;
        }
        // Before the terminal starts: it gets this project's PHP.
        self.refresh_php(Some(&root));
        match Workspace::open(root, self.wake.clone()) {
            Ok(workspace) => {
                self.save_session();
                self.workspace = Some(workspace);
                self.banner = None;
                self.restore_session();
            }
            Err(err) => {
                self.banner = Some(err);
                let root = self.project_root();
                self.refresh_php(root.as_deref());
            }
        }
    }

    /// Opens one file in a tab, as VS Code and PhpStorm do: the open
    /// project stays; with no project, the window holds loose files.
    fn open_single_file(&mut self, file: PathBuf) {
        if self.workspace.is_none() {
            let Some(dir) = file.parent().map(Path::to_path_buf) else {
                self.banner = Some("That file has no parent folder.".to_string());
                return;
            };
            self.refresh_php(None);
            self.workspace = Some(Workspace::loose(dir, self.wake.clone()));
        }
        self.open_file(file);
    }

    /// The open project's tabs, carets, and expanded folders.
    fn capture_session(&self) -> Option<(PathBuf, Session)> {
        let workspace = self
            .workspace
            .as_ref()
            .filter(|workspace| workspace.folder)?;
        let tabs = workspace
            .tabs
            .iter()
            .filter_map(|tab| Some((tab.path()?.to_path_buf(), tab.buffer.cursor())))
            .collect();
        let session = Session {
            tabs,
            active: workspace.active,
            open_dirs: workspace.tree.open_dirs(),
            recent: workspace.recent.clone(),
            breakpoints: workspace.all_breakpoints(),
        };
        Some((workspace.root.clone(), session))
    }

    /// Writes the session file. Failures go to stderr only: a read-only
    /// profile folder must not nag on every tab switch.
    fn save_session(&mut self) {
        let Some((root, session)) = self.capture_session() else {
            return;
        };
        self.saved_layout = Some(layout_of(&session));
        if let Err(err) = session.save(&root) {
            eprintln!("session not saved: {err}");
        }
    }

    /// Saves when tabs, the active tab, or expanded folders changed.
    fn autosave_session(&mut self) {
        let Some((_, session)) = self.capture_session() else {
            return;
        };
        if self.saved_layout.as_ref() != Some(&layout_of(&session)) {
            self.save_session();
        }
    }

    /// Reopens what was open last time in the folder just loaded.
    ///
    /// Files deleted since are skipped silently; folders are expanded
    /// parents first; each caret goes back where it was.
    fn restore_session(&mut self) {
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        let Some(session) = Session::load(&workspace.root) else {
            return;
        };
        for dir in &session.open_dirs {
            let _ = workspace.tree.expand(dir);
        }
        workspace.recent = session
            .recent
            .iter()
            .filter(|path| path.is_file())
            .cloned()
            .collect();
        workspace.breakpoints.clear();
        for (path, line) in &session.breakpoints {
            workspace
                .breakpoints
                .entry(path.clone())
                .or_default()
                .insert(*line);
        }
        let mut opened = 0;
        let mut active = 0;
        for (index, (path, caret)) in session.tabs.iter().enumerate() {
            if !path.is_file() {
                continue;
            }
            self.open_file(path.clone());
            if let Some(tab) = self.active_tab_mut() {
                tab.buffer.set_cursor(*caret, false);
                if index <= session.active {
                    active = opened;
                }
                opened += 1;
            }
        }
        if let Some(workspace) = self.workspace.as_mut() {
            if opened > 0 {
                workspace.active = active;
            }
        }
        self.banner = None;
        self.saved_layout = self
            .capture_session()
            .map(|(_, session)| layout_of(&session));
    }

    /// Opens a file from the native dialog in a tab of its own.
    fn open_picked_file(&mut self, path: PathBuf) {
        match path.canonicalize() {
            Ok(file) if file.is_dir() => self.open_path(file),
            Ok(file) => self.open_single_file(file),
            Err(err) => self.banner = Some(format!("{}: {err}", path.display())),
        }
    }

    fn dialog_start(&self) -> Option<PathBuf> {
        self.workspace
            .as_ref()
            .map(|workspace| workspace.root.clone())
    }

    /// Focuses the tab for `path`, reading the file first if no tab has it.
    fn open_file(&mut self, path: PathBuf) {
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        workspace.data_tab = None;
        if let Some(index) = workspace.tab_index(&path) {
            workspace.active = index;
            return;
        }
        match read_text(&path) {
            Ok(loaded) => {
                let mut tab = Tab::new(path.clone(), loaded);
                if let Some(lines) = workspace.breakpoints.get(&path) {
                    tab.buffer.set_breakpoints(lines.iter().copied());
                }
                workspace.tabs.push(tab);
                workspace.active = workspace.tabs.len() - 1;
                self.banner = None;
            }
            Err(err) => self.banner = Some(err),
        }
    }

    /// Writes tab `index` to disk. `false` means the write failed (see the banner).
    fn save_tab(&mut self, index: usize) -> bool {
        let Some(tab) = self
            .workspace
            .as_mut()
            .and_then(|workspace| workspace.tabs.get_mut(index))
        else {
            return false;
        };
        let Some(path) = tab.path().map(Path::to_path_buf) else {
            self.banner = Some("No file to save.".to_string());
            return false;
        };
        match write_text(&path, tab.buffer.text_ref(), tab.ending) {
            Ok(()) => {
                tab.buffer.mark_saved();
                let language = tab.language.clone();
                if let Some(git) = self
                    .workspace
                    .as_mut()
                    .and_then(|workspace| workspace.git.as_mut())
                {
                    git.refresh();
                }
                if let Some(lsp) = self
                    .workspace
                    .as_mut()
                    .and_then(|workspace| workspace.servers.client_for(&language))
                {
                    lsp.save(&path);
                }
                self.banner = None;
                true
            }
            Err(err) => {
                self.banner = Some(err);
                false
            }
        }
    }

    fn save_active(&mut self) {
        match self.workspace.as_ref().map(|workspace| workspace.active) {
            Some(active) if self.active_tab().is_some() => {
                self.save_tab(active);
            }
            _ => self.banner = Some("No file to save.".to_string()),
        }
    }

    /// Saves every modified tab and a modified search snippet.
    /// `false` when any write failed; the others are still written.
    fn save_all(&mut self) -> bool {
        let dirty: Vec<usize> = self
            .workspace
            .iter()
            .flat_map(|workspace| workspace.tabs.iter().enumerate())
            .filter(|(_, tab)| tab.buffer.is_dirty())
            .map(|(index, _)| index)
            .collect();
        let mut ok = true;
        for index in dirty {
            ok &= self.save_tab(index);
        }
        ok & self.commit_search(false)
    }

    /// Anything that would be lost on quit: a modified tab or search snippet.
    fn has_unsaved(&self) -> bool {
        self.unsaved_count() > 0
    }

    fn unsaved_count(&self) -> usize {
        let Some(workspace) = self.workspace.as_ref() else {
            return 0;
        };
        let tabs = workspace
            .tabs
            .iter()
            .filter(|tab| tab.buffer.is_dirty())
            .count();
        let snippet = usize::from(
            self.search()
                .is_some_and(|search| search.pending_save().is_some()),
        );
        tabs + snippet
    }

    /// Closes tab `index`, asking first when it has unsaved edits.
    fn request_close_tab(&mut self, index: usize) {
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        let Some(tab) = workspace.tabs.get(index) else {
            return;
        };
        match tab.path() {
            Some(path) if tab.buffer.is_dirty() => {
                self.confirm = Some(Confirm::CloseTab(path.to_path_buf()));
            }
            _ => workspace.close_tab(index),
        }
    }

    fn close_active(&mut self) {
        if let Some(active) = self.workspace.as_ref().map(|workspace| workspace.active) {
            self.request_close_tab(active);
        }
    }

    /// Moves the active tab by `step`, wrapping at both ends.
    fn cycle_tab(&mut self, forward: bool) {
        if let Some(workspace) = self.workspace.as_mut() {
            let len = workspace.tabs.len();
            if len > 0 {
                workspace.active = if forward {
                    (workspace.active + 1) % len
                } else {
                    (workspace.active + len - 1) % len
                };
            }
        }
    }

    /// Правка → Найти, same bar as Ctrl+F.
    fn open_find(&mut self) {
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        if let Some(tab) = workspace.tabs.get(workspace.active) {
            workspace.find.open_from(&tab.buffer);
        }
    }

    /// Ctrl+/. The plugin picks the token from the file name.
    ///
    /// `None` is JSON: the shortcut returns before the buffer is touched.
    fn toggle_comment(&mut self) {
        let Some(active) = self.active_tab() else {
            return;
        };
        let path = active.path().map(Path::to_path_buf);
        // A package's own tokens decide, even "none" (JSON has no comments).
        let token = match (&active.language, path.as_deref()) {
            (FileLanguage::Package(package), _) => package.comment_tokens(),
            (_, Some(path)) => self.plugins.line_comment(path),
            (_, None) => Some(("//".to_string(), String::new())),
        };
        if let (Some((prefix, suffix)), Some(tab)) = (token, self.active_tab_mut()) {
            tab.buffer.toggle_line_comments(&prefix, &suffix);
        }
    }

    /// Runs one command, whether it came from the menu, a key, or Find Action.
    fn run(&mut self, command: Command, ctx: &egui::Context, frame: &eframe::Frame) {
        match command {
            Command::OpenFolder => {
                let start = self.dialog_start();
                if let Some(path) = pick_folder(frame, start.as_deref()) {
                    self.open_path(path);
                }
            }
            Command::OpenFile => {
                let start = self.dialog_start();
                if let Some(path) = pick_file(frame, start.as_deref()) {
                    self.open_picked_file(path);
                }
            }
            Command::Save
                if self
                    .workspace
                    .as_ref()
                    .is_some_and(|w| w.data_tab.is_some()) =>
            {
                self.save_table()
            }
            Command::Save => self.save_active(),
            Command::SaveAll => {
                self.save_all();
            }
            Command::Exit => ctx.send_viewport_cmd(ViewportCommand::Close),
            Command::CloseTab => self.close_active(),
            Command::Find => {
                self.open_find();
                ctx.request_repaint();
            }
            Command::Replace => {
                if let Some(workspace) = self.workspace.as_mut() {
                    if let Some(tab) = workspace.tabs.get(workspace.active) {
                        workspace.find.open_replace_from(&tab.buffer);
                    }
                }
                ctx.request_repaint();
            }
            Command::FindInFiles => self.open_folder_search(false),
            Command::ReplaceInFiles => self.open_folder_search(true),
            Command::GoToDeclaration => self.navigate(NavKind::Definition),
            Command::FindUsages => self.navigate(NavKind::References),
            Command::Complete => self.completion_wanted = Some((true, None)),
            Command::Fold | Command::Unfold | Command::FoldAll | Command::UnfoldAll => {
                self.fold(command)
            }
            Command::Back => self.go_history(false),
            Command::Forward => self.go_history(true),
            Command::ToggleComment => self.toggle_comment(),
            Command::Settings => self.open_settings(),
            Command::FindAction => self.palette = Some(PickerState::default()),
            Command::Artisan => self.open_artisan(),
            Command::FormatCode => self.format_code(),
            Command::ToggleBreakpoint => self.toggle_breakpoint(),
            Command::DebugListen => self.toggle_debug_listen(),
            Command::DebugResume => self.debug_go("run"),
            Command::DebugStepOver => self.debug_go("step_over"),
            Command::DebugStepInto => self.debug_go("step_into"),
            Command::DebugStepOut => self.debug_go("step_out"),
            Command::DebugStop => self.debug_stop(),
            Command::GoToFile => {
                if self.workspace.is_some() {
                    self.goto = Some(PickerState::default());
                }
            }
            Command::NewFile | Command::NewFolder | Command::NewPhpClass => {
                // Next to the open file, as PhpStorm does; the root otherwise.
                let dir = self
                    .active_tab()
                    .and_then(Tab::path)
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
                    .or_else(|| {
                        self.workspace
                            .as_ref()
                            .map(|workspace| workspace.root.clone())
                    });
                if let Some(dir) = dir {
                    self.file_dialog = Some(match command {
                        Command::NewPhpClass => FileDialog::class(dir),
                        command => FileDialog::create(dir, command == Command::NewFolder),
                    });
                }
            }
            Command::RenameFile => {
                if let Some(path) = self.active_tab().and_then(Tab::path) {
                    self.file_dialog = Some(FileDialog::rename(path.to_path_buf()));
                }
            }
            Command::RecentFiles => {
                if self.workspace.is_some() {
                    // Row 0 is the file already open; row 1 is where Enter should go.
                    self.recent = Some(PickerState {
                        query: String::new(),
                        selected: 1,
                    });
                }
            }
            Command::NextTab => self.cycle_tab(true),
            Command::PrevTab => self.cycle_tab(false),
            Command::Paste => {
                // The OS answers with a `Paste` event on a later frame.
                self.paste_requested = Some(Instant::now());
                ctx.send_viewport_cmd(ViewportCommand::RequestPaste);
            }
            Command::Undo
            | Command::Redo
            | Command::Cut
            | Command::Copy
            | Command::SelectAll
            | Command::SelectNextMatch
            | Command::UnselectMatch
            | Command::SelectAllMatches => {
                let Some(tab) = self.active_tab_mut() else {
                    return;
                };
                let buffer = &mut tab.buffer;
                match command {
                    Command::Undo => {
                        buffer.undo();
                    }
                    Command::Redo => {
                        buffer.redo();
                    }
                    Command::SelectAll => buffer.select_all(),
                    Command::SelectNextMatch => buffer.select_next_match(),
                    Command::UnselectMatch => buffer.unselect_last_match(),
                    Command::SelectAllMatches => buffer.select_all_matches(),
                    Command::Copy | Command::Cut if buffer.has_extra_carets() => {
                        let text = buffer.selected_texts();
                        if !text.is_empty() {
                            ctx.copy_text(text);
                            if command == Command::Cut {
                                buffer.delete_each();
                            }
                        }
                    }
                    Command::Copy | Command::Cut => {
                        if let Some(text) = buffer.selected_text() {
                            ctx.copy_text(text);
                            if command == Command::Cut {
                                buffer.backspace();
                            }
                        }
                    }
                    _ => unreachable!("outer match lists these commands"),
                }
            }
        }
    }

    /// Draws Go to File while it is open and opens the picked file.
    fn show_goto_window(&mut self, ctx: &egui::Context) {
        let (Some(state), Some(workspace)) = (self.goto.as_mut(), self.workspace.as_ref()) else {
            self.goto = None;
            return;
        };
        let files = workspace.index.files();
        let open: Vec<IndexedFile> = workspace
            .tabs
            .iter()
            .filter_map(|tab| tab.path()?.strip_prefix(&workspace.root).ok())
            .map(|relative| IndexedFile::new(relative.to_string_lossy().replace('\\', "/")))
            .collect();
        match show_goto_file(ctx, state, files.as_deref().map(Vec::as_slice), &open) {
            GotoAction::None => {}
            GotoAction::Close => self.goto = None,
            GotoAction::Open(relative) => {
                self.goto = None;
                let path = workspace.root.join(relative);
                self.open_file(path);
            }
        }
    }

    /// Draws Recent Files while it is open and opens the picked file.
    fn show_recent_window(&mut self, ctx: &egui::Context) {
        let (Some(state), Some(workspace)) = (self.recent.as_mut(), self.workspace.as_ref()) else {
            self.recent = None;
            return;
        };
        let list: Vec<IndexedFile> = workspace
            .recent
            .iter()
            .filter_map(|path| path.strip_prefix(&workspace.root).ok())
            .map(|relative| IndexedFile::new(relative.to_string_lossy().replace('\\', "/")))
            .collect();
        match show_recent_files(ctx, state, &list) {
            GotoAction::None => {}
            GotoAction::Close => self.recent = None,
            GotoAction::Open(relative) => {
                self.recent = None;
                let path = workspace.root.join(relative);
                if path.is_file() {
                    self.open_file(path);
                } else {
                    self.banner = Some(format!("{} больше нет на диске", path.display()));
                }
            }
        }
    }

    /// Puts the focused file at the front of the recent list.
    fn note_recent(&mut self) {
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        if let Some(path) = workspace.tabs.get(workspace.active).and_then(Tab::path) {
            let path = path.to_path_buf();
            touch_recent(&mut workspace.recent, &path);
        }
    }

    /// Ctrl+Shift+F / Ctrl+Shift+R: the search window over the whole project.
    /// An open window is reused, so its query and hits stay.
    fn open_folder_search(&mut self, replace: bool) {
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        let search = workspace
            .search
            .get_or_insert_with(|| FolderSearch::new(workspace.root.clone()));
        search.set_replace_mode(replace);
    }

    /// Replaces the query in every file of the hit list.
    ///
    /// A file open in a tab is changed in its buffer: the edit can be seen,
    /// undone with Ctrl+Z, and is saved by the user. Other files are read,
    /// changed, and written back with their own line endings.
    fn replace_in_files(&mut self) {
        // The snippet editor may hold unsaved edits to one of these files.
        if !self.commit_search(false) {
            return;
        }
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        let Some(search) = workspace.search.as_ref() else {
            return;
        };
        let (query, with) = (search.query().to_string(), search.replacement().to_string());
        let mut replaced = 0;
        let mut files = 0;
        let mut failed = Vec::new();
        for path in search.hit_paths() {
            let count = match workspace.tab_index(&path) {
                Some(index) => {
                    let buffer = &mut workspace.tabs[index].buffer;
                    let marks = match_ranges(buffer.text_ref(), &query);
                    Ok(buffer.replace_byte_ranges(&marks, &with))
                }
                None => replace_on_disk(&path, &query, &with),
            };
            match count {
                Ok(0) => {}
                Ok(count) => {
                    replaced += count;
                    files += 1;
                }
                Err(err) => failed.push(err),
            }
        }
        self.run_folder_search();
        let mut message = format!("Заменено {replaced} вхожд. в файлах: {files}.");
        if !failed.is_empty() {
            message.push_str(&format!(" Ошибки: {}", failed.join("; ")));
        }
        if let Some(search) = self.search_mut() {
            search.set_message(message);
        }
    }

    /// Acts on a click or context-menu row from the project tree.
    fn handle_tree(&mut self, action: TreeAction, ctx: &egui::Context) {
        match action {
            TreeAction::OpenFile(path) => self.open_file(path),
            TreeAction::SearchFolder(path) => {
                if self.commit_search(true) {
                    if let Some(workspace) = self.workspace.as_mut() {
                        workspace.search = Some(FolderSearch::new(path));
                    }
                }
            }
            TreeAction::NewFile(dir) => self.file_dialog = Some(FileDialog::create(dir, false)),
            TreeAction::NewFolder(dir) => self.file_dialog = Some(FileDialog::create(dir, true)),
            TreeAction::NewPhpClass(dir) => self.file_dialog = Some(FileDialog::class(dir)),
            TreeAction::Rename(path) => self.file_dialog = Some(FileDialog::rename(path)),
            TreeAction::Delete(path) => {
                let Some(workspace) = self.workspace.as_ref() else {
                    return;
                };
                let inside: Vec<&Tab> = workspace
                    .tabs
                    .iter()
                    .filter(|tab| {
                        tab.path()
                            .is_some_and(|tab_path| tab_path.starts_with(&path))
                    })
                    .collect();
                self.file_dialog = Some(FileDialog::Delete {
                    open_tabs: inside.len(),
                    dirty_tabs: inside.iter().filter(|tab| tab.buffer.is_dirty()).count(),
                    path,
                });
            }
            TreeAction::CopyPath(path) => ctx.copy_text(pretty_path(&path)),
            TreeAction::CopyRelativePath(path) => {
                if let Some(workspace) = self.workspace.as_ref() {
                    if let Some(relative) = relative_path(&workspace.root, &path) {
                        ctx.copy_text(relative);
                    }
                }
            }
            TreeAction::Reveal(path) => {
                if let Err(err) = reveal(&path) {
                    self.banner = Some(err);
                }
            }
        }
    }

    /// Draws the New / Rename / Delete dialog and carries out the answer.
    /// An error keeps the dialog open with the message under the field.
    fn show_file_dialog_window(&mut self, ctx: &egui::Context) {
        let (Some(dialog), Some(workspace)) = (self.file_dialog.as_mut(), self.workspace.as_ref())
        else {
            self.file_dialog = None;
            return;
        };
        match show_file_dialog(ctx, dialog, &workspace.root) {
            DialogResult::None => return,
            DialogResult::Cancel => {
                self.file_dialog = None;
                return;
            }
            DialogResult::Confirm => {}
        }
        let Some(dialog) = self.file_dialog.take() else {
            return;
        };
        let outcome = match &dialog {
            FileDialog::Create {
                dir, folder, name, ..
            } => self.create_item(dir, name, *folder),
            FileDialog::Class {
                dir, name, kind, ..
            } => self.create_class(dir, name, *kind),
            FileDialog::Rename { path, name, .. } => self.rename_item(path, name),
            FileDialog::Delete { path, .. } => self.delete_item(path),
        };
        if let Err(err) = outcome {
            let mut dialog = dialog;
            dialog.set_error(err);
            self.file_dialog = Some(dialog);
        }
    }

    /// The open project folder; `None` for loose files or nothing open.
    fn project_root(&self) -> Option<PathBuf> {
        self.workspace
            .as_ref()
            .filter(|workspace| workspace.folder)
            .map(|workspace| workspace.root.clone())
    }

    /// Picks the PHP for `root` and gives it to the processes started from
    /// now on. `true` when it changed.
    fn refresh_php(&mut self, root: Option<&Path>) -> bool {
        let pick = self.tools.pick_for(root, self.php_choice.as_deref());
        let changed = pick.name != self.php_pick.name;
        self.tools.apply(pick.name.as_deref());
        self.php_pick = pick;
        changed
    }

    /// Runs a choice from the terminal's tools menu. `true`: the shell
    /// should restart to get the new PATH.
    fn tools_action(&mut self, action: TermAction) -> bool {
        let root = self.project_root();
        let rescan = |app: &mut Self| {
            app.tools = crate::tools::Tools::scan();
            app.refresh_php(root.as_deref());
        };
        match action {
            TermAction::UsePhp(name) => {
                match &root {
                    // In a project the choice is the project's own.
                    Some(root) => crate::tools::save_project_choice(root, Some(&name)),
                    None => {
                        crate::tools::save_choice(&name);
                        self.php_choice = Some(name);
                    }
                }
                self.refresh_php(root.as_deref())
            }
            TermAction::ForgetProjectPhp => {
                if let Some(root) = &root {
                    crate::tools::save_project_choice(root, None);
                }
                self.refresh_php(root.as_deref())
            }
            TermAction::DownloadComposer => {
                let Some(dir) = self.tools.dir.clone() else {
                    return false;
                };
                if self.composer_job.is_some() {
                    return false;
                }
                let php = self
                    .tools
                    .chosen_php(self.php_pick.name.as_deref())
                    .map(|php| php.binary.clone());
                let (sender, receiver) = std::sync::mpsc::channel();
                let wake = self.wake.clone();
                std::thread::spawn(move || {
                    let _ = sender.send(crate::tools::download_composer(&dir, php.as_deref()));
                    wake();
                });
                self.composer_job = Some(receiver);
                false
            }
            TermAction::DefaultPhp(name) => {
                crate::tools::save_choice(&name);
                self.php_choice = Some(name);
                self.refresh_php(root.as_deref())
            }
            TermAction::Rescan => {
                rescan(self);
                true
            }
            TermAction::CreateTools => {
                match crate::tools::new_tools_dir() {
                    Some(dir) => match std::fs::create_dir_all(&dir) {
                        Ok(()) => {
                            let _ = crate::tools::open_folder(&dir);
                            rescan(self);
                            self.banner = Some(format!(
                                "Папка {} создана: положите туда PHP, composer, node… и нажмите «Найти заново».",
                                dir.display()
                            ));
                        }
                        Err(err) => self.banner = Some(format!("{}: {err}", dir.display())),
                    },
                    None => self.banner = Some("Не понять, где лежит программа.".to_string()),
                }
                false
            }
            TermAction::OpenTools => {
                if let Some(dir) = &self.tools.dir {
                    if let Err(err) = crate::tools::open_folder(dir) {
                        self.banner = Some(err);
                    }
                }
                false
            }
            TermAction::MakeIni(name) => {
                let php = self.tools.php.iter().find(|php| php.name == name).cloned();
                if let Some(php) = php {
                    match crate::tools::make_php_ini(&php) {
                        Ok(done) => self.notice(done),
                        Err(err) => self.banner = Some(err),
                    }
                }
                true
            }
            TermAction::ExternalConsole => {
                let root = self
                    .workspace
                    .as_ref()
                    .map(|workspace| workspace.root.clone());
                if let Some(root) = root {
                    match crate::tools::open_console(&self.tools, &root) {
                        Ok(done) => self.notice(done),
                        Err(err) => self.banner = Some(err),
                    }
                }
                false
            }
            TermAction::ShowLog => {
                if let Err(err) = crate::fs::reveal(&crate::pty::log_path()) {
                    self.banner = Some(err);
                }
                false
            }
            TermAction::None | TermAction::Restart => false,
        }
    }

    /// Writes a PHP class file, shows it in the tree, and opens it with
    /// the caret inside the class body.
    fn create_class(
        &mut self,
        dir: &Path,
        name: &str,
        kind: crate::php_class::ClassKind,
    ) -> Result<(), String> {
        let root = self
            .workspace
            .as_ref()
            .map_or_else(|| dir.to_path_buf(), |workspace| workspace.root.clone());
        let (path, caret) = crate::php_class::create(&root, dir, name, kind)?;
        if let Some(workspace) = self.workspace.as_mut() {
            workspace.refresh_files();
            workspace.expand_to(path.parent().unwrap_or(&path));
        }
        self.open_file(path);
        if let Some(tab) = self.active_tab_mut() {
            tab.buffer.set_cursor(caret, false);
        }
        self.focus_requested = true;
        Ok(())
    }

    /// Creates a file or folder, shows it in the tree, and opens a new file.
    fn create_item(&mut self, dir: &Path, name: &str, folder: bool) -> Result<(), String> {
        let path = if folder {
            create_dir(dir, name)?
        } else {
            create_file(dir, name)?
        };
        if let Some(workspace) = self.workspace.as_mut() {
            workspace.refresh_files();
            let shown = if folder {
                path.as_path()
            } else {
                path.parent().unwrap_or(&path)
            };
            workspace.expand_to(shown);
        }
        if !folder {
            self.open_file(path);
            // The caret under the template, ready to type.
            if let Some(tab) = self.active_tab_mut() {
                let end = tab.buffer.len();
                tab.buffer.set_cursor(end, false);
            }
            self.focus_requested = true;
        }
        Ok(())
    }

    /// Renames a file or folder and points open tabs and the recent list
    /// at the new path. Tabs keep their text, carets, and undo history.
    fn rename_item(&mut self, path: &Path, name: &str) -> Result<(), String> {
        let new_path = rename(path, name)?;
        self.history.rename(path, &new_path);
        let Some(workspace) = self.workspace.as_mut() else {
            return Ok(());
        };
        let was_open: Vec<PathBuf> = workspace.tree.open_dirs();
        for tab in &mut workspace.tabs {
            let Some(moved) = tab.path().and_then(|old| moved_path(old, path, &new_path)) else {
                continue;
            };
            tab.language = FileLanguage::detect(&moved);
            tab.buffer.set_path(moved);
            // The extension may have changed: color and check again.
            tab.color_sent = NEVER;
            tab.check_sent = NEVER;
            tab.colored_gen = NEVER;
            tab.checked_gen = NEVER;
        }
        for entry in &mut workspace.recent {
            if let Some(moved) = moved_path(entry, path, &new_path) {
                *entry = moved;
            }
        }
        workspace.refresh_files();
        for dir in was_open {
            let dir = moved_path(&dir, path, &new_path).unwrap_or(dir);
            let _ = workspace.tree.expand(&dir);
        }
        workspace.expand_to(new_path.parent().unwrap_or(&new_path));
        Ok(())
    }

    /// Moves a file or folder to the trash and closes the tabs inside it.
    fn delete_item(&mut self, path: &Path) -> Result<(), String> {
        move_to_trash(path)?;
        let Some(workspace) = self.workspace.as_mut() else {
            return Ok(());
        };
        for index in (0..workspace.tabs.len()).rev() {
            if workspace.tabs[index]
                .path()
                .is_some_and(|tab| tab.starts_with(path))
            {
                workspace.close_tab(index);
            }
        }
        workspace.recent.retain(|entry| !entry.starts_with(path));
        workspace.refresh_files();
        Ok(())
    }

    /// Draws Find Action while it is open and runs the picked command.
    fn show_palette_window(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let Some(palette) = self.palette.as_mut() else {
            return;
        };
        match show_palette(ctx, palette, &self.keymap) {
            PaletteAction::None => {}
            PaletteAction::Close => self.palette = None,
            PaletteAction::Run(command) => {
                self.palette = None;
                self.run(command, ctx, frame);
            }
        }
    }

    /// Turns listening for Xdebug on or off. On loads the debug module.
    fn toggle_debug_listen(&mut self) {
        if self.debugger.take().is_some() {
            self.debug_state = DebugState::Off;
            self.exec_line = None;
            self.debug_panel = DebugPanel::default();
            if self.bottom == BottomTab::Debug {
                self.bottom = BottomTab::Terminal;
            }
            self.notice("Отладка выключена.".to_string());
            return;
        }
        let wake = self.wake.clone();
        match crate::xdebug::Debugger::start(crate::xdebug::DEFAULT_PORT, wake) {
            Ok(debugger) => {
                self.debug_sent = self
                    .workspace
                    .as_ref()
                    .map(Workspace::all_breakpoints)
                    .unwrap_or_default();
                debugger.set_breakpoints(&self.debug_sent);
                self.debugger = Some(debugger);
            }
            Err(why) => self.notice(why),
        }
    }

    /// F9 (and later the steps): only while a script is paused.
    fn debug_go(&mut self, command: &str) {
        match (&self.debugger, &self.debug_state) {
            (Some(debugger), DebugState::Paused) => {
                debugger.send_command(command);
                self.exec_line = None;
                self.debug_state = DebugState::Running;
            }
            (Some(_), _) => self.notice("Скрипт не на паузе.".to_string()),
            (None, _) => {
                self.notice("Отладка не включена: «Запуск → Слушать отладку PHP».".to_string())
            }
        }
    }

    /// Ctrl+F2: ends the script being debugged; listening goes on.
    fn debug_stop(&mut self) {
        match (&self.debugger, &self.debug_state) {
            (Some(debugger), DebugState::Paused | DebugState::Running) => {
                debugger.send_command("stop");
                self.exec_line = None;
            }
            _ => self.notice("Нечего останавливать.".to_string()),
        }
    }

    /// Reads the debugger's news and gives it changed breakpoints.
    fn poll_debugger(&mut self, ctx: &egui::Context) {
        let Some(debugger) = self.debugger.as_ref() else {
            return;
        };
        let events = debugger.poll();
        let breakpoints = self
            .workspace
            .as_ref()
            .map(Workspace::all_breakpoints)
            .unwrap_or_default();
        if breakpoints != self.debug_sent {
            debugger.set_breakpoints(&breakpoints);
            self.debug_sent = breakpoints;
        }
        for event in events {
            use crate::xdebug::Event;
            match event {
                Event::Listening(port) => self.debug_state = DebugState::Listening(port),
                Event::Connected(_) | Event::Running => {
                    self.debug_state = DebugState::Running;
                    self.exec_line = None;
                }
                Event::Break(file, line) => {
                    self.debug_state = DebugState::Paused;
                    self.bottom = BottomTab::Debug;
                    let file = file.canonicalize().unwrap_or(file);
                    self.open_or_add_file(file.clone());
                    self.jump_to(&file, (line as u32, 0), Encoding::Utf8);
                    self.exec_line = Some((file, line));
                    // The browser had the focus; the editor comes forward.
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                Event::Stack(frames) => {
                    self.debug_panel.frames = frames;
                    self.debug_panel.frame = 0;
                }
                Event::Variables(depth, vars) => {
                    if depth == self.debug_panel.frame {
                        self.debug_panel.vars = vars;
                        self.debug_panel.loaded.clear();
                        self.debug_panel.loading.clear();
                    }
                }
                Event::Children(full, vars) => {
                    self.debug_panel.loading.remove(&full);
                    self.debug_panel.loaded.insert(full, vars);
                }
                Event::Ended => {
                    self.exec_line = None;
                    self.debug_panel.frames.clear();
                    self.debug_panel.vars.clear();
                    self.debug_state = DebugState::Listening(crate::xdebug::DEFAULT_PORT);
                }
                Event::Error(message) => self.notice(message),
            }
        }
        self.load_open_variables();
    }

    /// `storage/logs` of the open Laravel project, when it has one.
    fn logs_dir(&self) -> Option<PathBuf> {
        let workspace = self
            .workspace
            .as_ref()
            .filter(|workspace| workspace.folder)?;
        let dir = workspace.root.join("storage").join("logs");
        (crate::laravel::is_project(&workspace.root) && dir.is_dir()).then_some(dir)
    }

    /// Starts the log module when the tab is shown, follows the project,
    /// and reads the module's news.
    fn update_logs(&mut self, dir: Option<&Path>) {
        let root = self
            .workspace
            .as_ref()
            .map(|workspace| workspace.root.clone())
            .unwrap_or_default();
        if self.logs.root != root {
            self.logs = LogsPanel::new();
            self.logs.root = root;
            if self.bottom == BottomTab::Logs && dir.is_none() {
                self.bottom = BottomTab::Terminal;
            }
        }
        if let (true, None, Some(dir)) = (self.bottom == BottomTab::Logs, &self.logs.module, dir) {
            let config = serde_json::json!({"dir": dir.to_string_lossy()});
            match crate::module::Module::start("laravel_log", &config, self.wake.clone()) {
                Ok(module) => {
                    self.logs.module = Some(module);
                    self.logs.status = "Чтение логов…".to_string();
                }
                Err(why) => {
                    self.notice(why);
                    self.bottom = BottomTab::Terminal;
                }
            }
        }
        self.logs.update();
    }

    fn handle_git_log_action(&mut self, action: GitLogAction) {
        match action {
            GitLogAction::Diff { hash, parent, file } => {
                let Some(workspace) = self.workspace.as_ref() else {
                    return;
                };
                let (before, after) = diff_sides(&workspace.root, &hash, parent.as_deref(), &file);
                let path = file_path(&workspace.root, &file);
                let short = &hash[..hash.len().min(8)];
                self.diff = Some(
                    DiffView::new(path, &workspace.root, before.as_deref(), after.as_deref())
                        .for_commit(short),
                );
            }
            // Both rewrite files on disk: open files are saved first, as
            // for the branch menu.
            GitLogAction::CreateBranch { hash, name } => {
                if self.save_all() {
                    self.start_git_job(false, move |root| {
                        crate::git::log::create_branch_at(root, &name, &hash)
                    });
                } else {
                    self.notice("Не все файлы сохранились, операция отменена.".to_string());
                }
            }
            GitLogAction::Git(action) => self.branch_action(action),
            GitLogAction::Checkout(hash) => {
                if self.save_all() {
                    self.start_git_job(false, move |root| {
                        crate::git::log::checkout_commit(root, &hash)
                    });
                } else {
                    self.notice("Не все файлы сохранились, операция отменена.".to_string());
                }
            }
        }
    }

    fn handle_logs_action(&mut self, action: LogsAction) {
        let (file, line) = match action {
            LogsAction::Open(written, line) => {
                let root = self.logs.root.clone();
                match crate::laravel::local_file(&root, &written) {
                    Some(file) => (file, line),
                    None => {
                        self.notice(format!("Файл не найден на этом компьютере: {written}"));
                        return;
                    }
                }
            }
            LogsAction::OpenLog(path, line) => (path, line),
        };
        self.open_or_add_file(file.clone());
        self.jump_to(&file, (line.saturating_sub(1), 0), Encoding::Utf8);
    }

    /// Asks for the children of open variables that do not have them yet.
    fn load_open_variables(&mut self) {
        let Some(debugger) = self.debugger.as_ref() else {
            return;
        };
        for full in self.debug_panel.missing_children() {
            debugger.expand(&full, self.debug_panel.frame);
            self.debug_panel.loading.insert(full);
        }
    }

    fn handle_debug_action(&mut self, action: DebugAction) {
        match action {
            DebugAction::Go(command) => self.debug_go(command),
            DebugAction::Stop => self.debug_stop(),
            DebugAction::Frame(depth, file, line) => {
                if let Some(debugger) = self.debugger.as_ref() {
                    debugger.select_frame(depth);
                }
                self.debug_panel.frame = depth;
                self.debug_panel.loaded.clear();
                self.debug_panel.loading.clear();
                let file = file.canonicalize().unwrap_or(file);
                self.open_or_add_file(file.clone());
                self.jump_to(&file, (line as u32, 0), Encoding::Utf8);
            }
            DebugAction::Toggle(full) => {
                if !self.debug_panel.expanded.remove(&full) {
                    self.debug_panel.expanded.insert(full);
                }
            }
        }
        self.load_open_variables();
    }

    /// Opens `file` in a tab, also when it is outside the project.
    fn open_or_add_file(&mut self, file: PathBuf) {
        if self.workspace.is_some() {
            self.open_file(file);
        } else {
            self.open_single_file(file);
        }
    }

    /// Ctrl+Alt+L: the project's formatter, else the language server,
    /// else indentation by brackets. With a selection, only its lines.
    fn format_code(&mut self) {
        if self.format_wait.is_some() {
            self.notice("Форматирование ещё идёт.".to_string());
            return;
        }
        let wake = self.wake.clone();
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        let root = workspace.root.clone();
        let folder = workspace.folder;
        let Some(tab) = workspace.tabs.get(workspace.active) else {
            return;
        };
        let Some(path) = tab.path().map(Path::to_path_buf) else {
            self.notice("Сохраните файл, чтобы его отформатировать.".to_string());
            return;
        };
        let buffer = &tab.buffer;
        let generation = buffer.generation();
        let (start, end) = buffer.selection();
        let selection = (start < end).then(|| {
            let first = buffer.line_of(start);
            let mut last = buffer.line_of(end);
            // A selection that ends at a line's start does not take that line.
            if last > first && buffer.line_start(last) == end {
                last -= 1;
            }
            (first, last)
        });
        let text = buffer.text_ref().to_string();
        let unit = crate::format::indent_unit(&text);

        if selection.is_none() && folder {
            if let Some(tool) = crate::format::project_tool(&root, &path) {
                let receiver = crate::format::run(&tool, &root, &path, text, wake);
                self.notice(format!("Форматирование: {}…", tool.name));
                self.format_wait = Some(FormatWait::Tool {
                    path,
                    generation,
                    name: tool.name,
                    receiver,
                });
                return;
            }
        }
        let language = tab.language.clone();
        let range = selection.map(|(first, last)| {
            let end = if last + 1 < buffer.line_count() {
                ((last + 1) as u32, 0)
            } else {
                let (from, to) = buffer.line_bytes(last);
                let line_text = &buffer.text_ref()[from..to];
                (last as u32, line_text.encode_utf16().count() as u32)
            };
            ((first as u32, 0), end)
        });
        if let (Some(request), true) = (request_for(&language), folder) {
            if let Some(lsp) = workspace
                .servers
                .client_for(&language)
                .filter(|lsp| lsp.can_format(range.is_some()))
            {
                let encoding = lsp.encoding();
                // The end column above is in UTF-16; for a UTF-8 server
                // ask to the line's end in bytes.
                let range = range.map(|(start, (line, col))| {
                    if col == 0 || encoding == Encoding::Utf16 {
                        (start, (line, col))
                    } else {
                        let (from, to) = buffer.line_bytes(line as usize);
                        (start, (line, (to - from) as u32))
                    }
                });
                let tab_size = if unit == "\t" { 4 } else { unit.len() as u32 };
                if let Some(id) = lsp.format(&path, range, tab_size, unit != "\t") {
                    self.format_wait = Some(FormatWait::Server {
                        path,
                        generation,
                        server: request.key,
                        id,
                        encoding,
                    });
                    return;
                }
            }
        }
        if !crate::format::can_reindent(&path) {
            self.notice("Для этого файла нет форматтера: установите Pint или Prettier в проект или языковой сервер.".to_string());
            return;
        }
        let (first, last) = selection.unwrap_or((0, usize::MAX));
        let formatted = crate::format::reindent(&text, first, last, &unit);
        self.apply_formatted(&path, generation, &formatted, "отступы по скобкам");
    }

    /// Waits for a project formatter started by [`Self::format_code`].
    fn poll_format(&mut self) {
        let Some(FormatWait::Tool { receiver, .. }) = self.format_wait.as_ref() else {
            return;
        };
        let Ok(result) = receiver.try_recv() else {
            return;
        };
        let Some(FormatWait::Tool {
            path,
            generation,
            name,
            ..
        }) = self.format_wait.take()
        else {
            return;
        };
        match result {
            Ok(text) => self.apply_formatted(&path, generation, &text, name),
            Err(why) => self.notice(why),
        }
    }

    /// Puts the formatted text in the tab as one undo step: only the part
    /// that differs is replaced, and the caret keeps its line and column.
    fn apply_formatted(&mut self, path: &Path, generation: u64, formatted: &str, by: &str) {
        let Some(tab) = self.workspace.as_mut().and_then(|workspace| {
            workspace
                .tabs
                .iter_mut()
                .find(|tab| tab.path() == Some(path))
        }) else {
            return;
        };
        if tab.buffer.generation() != generation {
            self.notice(
                "Файл изменился во время форматирования: нажмите Ctrl+Alt+L ещё раз.".to_string(),
            );
            return;
        }
        let old = tab.buffer.text_ref();
        let Some((from, to, insert)) = changed_part(old, formatted) else {
            self.notice(format!("Уже отформатировано ({by})."));
            return;
        };
        let insert = insert.to_string();
        let (line, col) = caret_place(&tab.buffer);
        tab.buffer.replace_bytes(from, to, &insert);
        restore_caret(&mut tab.buffer, line, col);
        self.notice(format!("Отформатировано: {by}."));
    }

    /// The language server's formatting edits, as asked by [`Self::format_code`].
    fn finish_format(&mut self, server: &str, id: i64, edits: Option<Vec<crate::lsp::LspEdit>>) {
        let Some(FormatWait::Server {
            server: wanted,
            id: wanted_id,
            ..
        }) = self.format_wait.as_ref()
        else {
            return;
        };
        if wanted != server || *wanted_id != id {
            return;
        }
        let Some(FormatWait::Server {
            path,
            generation,
            encoding,
            ..
        }) = self.format_wait.take()
        else {
            return;
        };
        let Some(edits) = edits else {
            self.notice("Языковой сервер не смог отформатировать файл.".to_string());
            return;
        };
        let Some(tab) = self.workspace.as_mut().and_then(|workspace| {
            workspace
                .tabs
                .iter_mut()
                .find(|tab| tab.path() == Some(path.as_path()))
        }) else {
            return;
        };
        if tab.buffer.generation() != generation {
            self.notice(
                "Файл изменился во время форматирования: нажмите Ctrl+Alt+L ещё раз.".to_string(),
            );
            return;
        }
        let buffer = &tab.buffer;
        let bytes: Vec<(usize, usize, String)> = edits
            .iter()
            .map(|edit| {
                let start = buffer.char_to_byte(lsp_index(buffer, edit.start, encoding));
                let end = buffer.char_to_byte(lsp_index(buffer, edit.end, encoding));
                (start, end, edit.text.replace("\r\n", "\n"))
            })
            .filter(|(start, end, text)| buffer.text_ref().get(*start..*end) != Some(text.as_str()))
            .collect();
        if bytes.is_empty() {
            self.notice("Уже отформатировано (языковой сервер).".to_string());
            return;
        }
        let (line, col) = caret_place(&tab.buffer);
        tab.buffer.apply_edits(&bytes, 0);
        restore_caret(&mut tab.buffer, line, col);
        self.notice("Отформатировано: языковой сервер.".to_string());
    }

    /// Ctrl+F8: a breakpoint on the caret's line, or none.
    fn toggle_breakpoint(&mut self) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if !tab.path().is_some_and(editor_view::can_break) {
            self.notice("Точки останова ставятся в PHP-файлах.".to_string());
            return;
        }
        let line = tab.buffer.line_of(tab.buffer.cursor());
        tab.buffer.toggle_breakpoint(line);
    }

    /// Opens the Artisan list. The commands are read again each time (a new
    /// `make:command` shows up); the last list is shown meanwhile.
    fn open_artisan(&mut self) {
        let Some(workspace) = self.workspace.as_ref().filter(|workspace| workspace.folder) else {
            self.notice("Откройте папку Laravel-проекта.".to_string());
            return;
        };
        if !crate::laravel::is_project(&workspace.root) {
            self.notice(
                "Artisan есть только в Laravel-проекте: в корне папки нет файла artisan."
                    .to_string(),
            );
            return;
        }
        let root = workspace.root.clone();
        if self
            .artisan_commands
            .as_ref()
            .is_some_and(|(of, _)| *of != root)
        {
            self.artisan_commands = None;
        }
        if self.artisan_loader.is_none() {
            self.artisan_loader = Some(crate::artisan::ListLoader::start(
                &root,
                workspace.wake.clone(),
            ));
            self.artisan_status = "Загрузка команд artisan…".to_string();
        }
        self.artisan = Some(ArtisanUi::Pick(PickerState::default()));
    }

    fn show_artisan_window(&mut self, ctx: &egui::Context) {
        if let Some(answer) = self
            .artisan_loader
            .as_ref()
            .and_then(|loader| loader.poll())
        {
            let loader = self.artisan_loader.take().expect("polled above");
            match answer {
                Ok(commands) => self.artisan_commands = Some((loader.root, commands)),
                Err(why) => {
                    self.artisan_status = why.clone();
                    if self.artisan_commands.is_none() {
                        self.notice(why);
                    }
                }
            }
        }
        let Some(state) = self.artisan.as_mut() else {
            return;
        };
        let commands = self
            .artisan_commands
            .as_ref()
            .map(|(_, list)| list.as_slice());
        match show_artisan(ctx, state, commands, &self.artisan_status) {
            ArtisanAction::None => {}
            ArtisanAction::Close => {
                self.artisan = None;
                self.focus_requested = true;
            }
            ArtisanAction::Ask(command) => {
                self.artisan = Some(ArtisanUi::Args {
                    command,
                    input: String::new(),
                });
            }
            ArtisanAction::Run(line) => {
                self.artisan = None;
                self.run_in_terminal(ctx, &line);
            }
        }
    }

    /// Types `line` into the terminal and presses Enter there; the
    /// terminal tab comes up with the keyboard in it.
    fn run_in_terminal(&mut self, ctx: &egui::Context, line: &str) {
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        let sent = match workspace.pty.as_mut() {
            Ok(pty) => pty.send(format!("{line}\r").as_bytes()),
            Err(why) => Err(why.clone()),
        };
        match sent {
            Ok(()) => {
                workspace.term_scroll = 0;
                self.bottom = BottomTab::Terminal;
                terminal_view::focus_terminal(ctx);
            }
            Err(why) => self.notice(format!(
                "Терминал не запущен ({why}). Нажмите «Перезапустить» во вкладке «Терминал»."
            )),
        }
    }

    /// Delivers a clipboard answer to the menu's «Вставить».
    ///
    /// The `Paste` events are taken out of the input, so a focused editor
    /// does not insert the same text a second time.
    fn deliver_paste(&mut self, ctx: &egui::Context) {
        let Some(asked) = self.paste_requested else {
            return;
        };
        let pasted: Vec<String> = ctx.input_mut(|input| {
            let mut pasted = Vec::new();
            input.events.retain(|event| match event {
                Event::Paste(text) => {
                    pasted.push(text.clone());
                    false
                }
                _ => true,
            });
            pasted
        });
        if !pasted.is_empty() || asked.elapsed() > PASTE_TIMEOUT {
            self.paste_requested = None;
        }
        if let Some(tab) = self.active_tab_mut() {
            for text in pasted {
                tab.buffer.insert(&text);
            }
        }
    }

    fn open_settings(&mut self) {
        self.settings_draft = Some(self.settings);
        self.language_rows = servers::language_rows();
    }

    /// Draws the settings window while it is open and applies its buttons.
    fn show_settings_window(&mut self, ctx: &egui::Context) {
        let Some(draft) = self.settings_draft.as_mut() else {
            return;
        };
        let roots = &crate::languages::registry().roots;
        let action = show_settings(ctx, draft, &self.settings, &self.language_rows, roots);
        let draft = *draft;
        match action {
            SettingsAction::None => {}
            SettingsAction::Cancel => self.settings_draft = None,
            SettingsAction::Apply | SettingsAction::Ok => {
                self.settings = draft;
                if let Err(err) = self.settings.save() {
                    self.banner = Some(format!("Настройки не сохранены: {err}"));
                }
                if action == SettingsAction::Ok {
                    self.settings_draft = None;
                }
            }
        }
    }

    /// Intercepts the window's close button while something is unsaved.
    fn guard_exit(&mut self, ctx: &egui::Context) {
        let closing = ctx.input(|input| input.viewport().close_requested());
        if closing && !self.exit_approved && self.has_unsaved() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.confirm = Some(Confirm::Exit);
        }
    }

    /// Draws the confirmation dialog, if one is pending, and acts on the answer.
    fn show_confirm(&mut self, ctx: &egui::Context) {
        let (title, question) = match &self.confirm {
            None => return,
            Some(Confirm::CloseTab(path)) => {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                (
                    "Несохранённые изменения",
                    format!("Сохранить изменения в «{name}»?"),
                )
            }
            Some(Confirm::Exit) => (
                "Выход",
                format!(
                    "Несохранённых файлов: {}. Сохранить перед выходом?",
                    self.unsaved_count()
                ),
            ),
        };
        let mut choice = None;
        egui::Window::new(title)
            .id(egui::Id::new("confirm-dialog"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(question);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Сохранить").clicked() {
                        choice = Some(Choice::Save);
                    }
                    if ui.button("Не сохранять").clicked() {
                        choice = Some(Choice::Discard);
                    }
                    if ui.button("Отмена").clicked() {
                        choice = Some(Choice::Cancel);
                    }
                });
            });
        if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            choice = Some(Choice::Cancel);
        }
        let Some(choice) = choice else {
            return;
        };
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        match (confirm, choice) {
            (_, Choice::Cancel) => {}
            (Confirm::CloseTab(path), choice) => {
                let Some(index) = self
                    .workspace
                    .as_ref()
                    .and_then(|workspace| workspace.tab_index(&path))
                else {
                    return;
                };
                if matches!(choice, Choice::Save) && !self.save_tab(index) {
                    return;
                }
                if let Some(workspace) = self.workspace.as_mut() {
                    workspace.close_tab(index);
                }
            }
            (Confirm::Exit, choice) => {
                if matches!(choice, Choice::Save) && !self.save_all() {
                    return;
                }
                self.exit_approved = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    /// Sends the active tab to the workers after an edit, and takes their results.
    ///
    /// Colors go out on every new generation. The syntax check goes out
    /// once the buffer has been quiet for [`CHECK_DELAY`]; until then a
    /// repaint is scheduled for the moment it becomes due.
    fn schedule_analysis(&mut self, ctx: &egui::Context) {
        let results: Vec<Done> = self.analyzer.poll().collect();
        if let Some(workspace) = self.workspace.as_mut() {
            for done in results {
                if let Some(index) = workspace.tab_index(&done.path) {
                    workspace.tabs[index].accept(done);
                }
            }
        }
        let Some(tab) = self.workspace.as_mut().and_then(Workspace::active_tab_mut) else {
            return;
        };
        let generation = tab.buffer.generation();
        if tab.buffer.len_bytes() > HIGHLIGHT_LIMIT {
            if tab.color_sent != generation {
                tab.color_sent = generation;
                tab.check_sent = generation;
                tab.spans.clear();
                tab.diagnostics.clear();
                tab.note = Some("file too large to highlight".to_string());
            }
            return;
        }
        if tab.color_sent != generation {
            tab.color_sent = generation;
            tab.changed_at = Instant::now();
            self.analyzer.color(tab.job());
        }
        if tab.check_sent != generation {
            let quiet = tab.changed_at.elapsed();
            if tab.check_sent == NEVER || quiet >= CHECK_DELAY {
                tab.check_sent = generation;
                self.analyzer.check(tab.job());
            } else {
                ctx.request_repaint_after(CHECK_DELAY - quiet);
            }
        }
    }

    /// Keeps the language server in step with the PHP tabs and takes its
    /// diagnostics.
    ///
    /// Every PHP tab is opened with the server; a tab whose text changed
    /// (typing, or Replace in Files on a background tab) sends its whole
    /// text again; a closed tab is closed there too. Cheap when nothing
    /// changed: one version comparison per tab.
    /// Ctrl+click, Ctrl+B and Alt+F7: asks the file's language server
    /// about the word at the caret. The answer arrives in [`Self::finish_nav`].
    fn navigate(&mut self, kind: NavKind) {
        let Some(path) = self
            .active_tab()
            .and_then(|tab| tab.path().map(Path::to_path_buf))
        else {
            return;
        };
        if kind == NavKind::Definition && self.laravel_jump(&path) {
            return;
        }
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        let Some(tab) = workspace.tabs.get(workspace.active) else {
            return;
        };
        let Some(request) = request_for(&tab.language) else {
            let note = format!(
                "Для языка «{}» нет языкового сервера.",
                tab.language.label()
            );
            self.notice(note);
            return;
        };
        let buffer = &tab.buffer;
        let word = editor_view::word_at(buffer, buffer.cursor())
            .map(|(start, end)| {
                let (from, to) = (buffer.char_to_byte(start), buffer.char_to_byte(end));
                buffer.text_ref()[from..to].to_string()
            })
            .unwrap_or_default();
        let caret = buffer.char_to_byte(buffer.cursor());
        let line = buffer.line_of(buffer.cursor());
        let (line_from, line_to) = buffer.line_bytes(line);
        let line_text = buffer.text_ref()[line_from..line_to].to_string();
        let version = buffer.generation() as i64;
        let text = buffer.text_ref().to_string();
        let language = tab.language.clone();
        let Some(lsp) = workspace.servers.client_for(&language) else {
            self.notice(format!("Языковой сервер {} не запущен.", request.name));
            return;
        };
        // The server must see the text as it is now, edits included.
        match lsp.version(&path) {
            None => lsp.open(&path, &request.language_id, version, &text),
            Some(sent) if sent != version => lsp.change(&path, version, &text),
            Some(_) => {}
        }
        let character = byte_to_character(&line_text, caret - line_from, lsp.encoding());
        let position = (line as u32, character);
        match lsp.navigate(kind, &path, position) {
            Some(id) => {
                self.nav = Some(NavWait {
                    server: request.key,
                    id,
                    path,
                    position,
                    word,
                });
            }
            None => self.notice(format!(
                "{} ещё запускается, попробуйте через секунду.",
                request.name
            )),
        }
    }

    /// Ctrl+click and Ctrl+B on the name in `view('…')`, `route('…')` or
    /// `config('…')` in a Laravel project: opens the template, the route
    /// or the config key. `false` when the caret is not on such a name,
    /// and the language server is asked instead.
    fn laravel_jump(&mut self, path: &Path) -> bool {
        let Some(workspace) = self.workspace.as_ref() else {
            return false;
        };
        let php = path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(".php"));
        if !php || !workspace.folder || !crate::laravel::is_project(&workspace.root) {
            return false;
        }
        let Some(tab) = workspace.tabs.get(workspace.active) else {
            return false;
        };
        let buffer = &tab.buffer;
        let line = buffer.line_of(buffer.cursor());
        let (from, to) = buffer.line_bytes(line);
        let caret = buffer.char_to_byte(buffer.cursor()) - from;
        let Some(reference) = crate::laravel::reference_at(&buffer.text_ref()[from..to], caret)
        else {
            return false;
        };
        let targets = match crate::laravel::resolve(&workspace.root, &reference) {
            Ok(targets) => targets,
            Err(why) => {
                self.notice(why);
                return true;
            }
        };
        let items: Vec<LspLocation> = targets
            .into_iter()
            .map(|target| {
                let at = (target.line as u32, target.column as u32);
                LspLocation {
                    path: target.path,
                    start: at,
                    end: at,
                }
            })
            .collect();
        if let [item] = items.as_slice() {
            self.jump_to(&item.path, item.start, Encoding::Utf8);
        } else {
            let title = format!("Маршрут «{}» ({})", reference.name, items.len());
            self.usages = Some(self.usage_list(title, Encoding::Utf8, &items));
            self.bottom = BottomTab::Usages;
        }
        true
    }

    /// Acts on a server's answer, as PhpStorm does: one place opens at
    /// once; several are listed in «Использования»; a Ctrl+click on a
    /// declaration itself shows its usages.
    fn finish_nav(&mut self, answer: NavAnswer) {
        let Some(wait) = self
            .nav
            .take_if(|wait| wait.server == answer.server && wait.id == answer.id)
        else {
            return;
        };
        let on_declaration = answer.items.iter().any(|item| {
            same_file(&item.path, &wait.path)
                && item.start <= wait.position
                && wait.position <= item.end
        });
        match answer.kind {
            NavKind::Definition if on_declaration => {
                self.nav = Some(wait);
                self.navigate_again(NavKind::References);
            }
            NavKind::Definition if answer.items.is_empty() => {
                self.notice("Объявление не найдено.".to_string());
            }
            NavKind::References if answer.items.is_empty() => {
                self.notice(format!("Использования «{}» не найдены.", wait.word));
            }
            _ if answer.items.len() == 1 => {
                let item = &answer.items[0];
                self.jump_to(&item.path, item.start, answer.encoding);
            }
            kind => {
                let title = match kind {
                    NavKind::Definition => format!("Объявления «{}»", wait.word),
                    NavKind::References => {
                        format!("Использования «{}» ({})", wait.word, answer.items.len())
                    }
                };
                self.usages = Some(self.usage_list(title, answer.encoding, &answer.items));
                self.bottom = BottomTab::Usages;
            }
        }
    }

    /// Asks the same server again about the place of the last request:
    /// usages after a Ctrl+click on a declaration.
    fn navigate_again(&mut self, kind: NavKind) {
        let Some(wait) = self.nav.take() else {
            return;
        };
        let Some(server) = self
            .workspace
            .as_mut()
            .and_then(|workspace| workspace.servers.by_key.get_mut(&wait.server))
        else {
            return;
        };
        let Ok(lsp) = server.client.as_mut() else {
            return;
        };
        if let Some(id) = lsp.navigate(kind, &wait.path, wait.position) {
            self.nav = Some(NavWait { id, ..wait });
        }
    }

    /// Opens `path` and puts the caret at an LSP position in it.
    fn jump_to(&mut self, path: &Path, position: (u32, u32), encoding: Encoding) {
        let open = self
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.tab_index(path));
        match (open, self.workspace.as_mut()) {
            (Some(index), Some(workspace)) => workspace.active = index,
            _ => {
                let file = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
                self.open_file(file);
            }
        }
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if !tab.path().is_some_and(|tab_path| same_file(tab_path, path)) {
            return;
        }
        let index = lsp_index(&tab.buffer, position, encoding);
        tab.buffer.set_cursor(index, false);
        self.focus_requested = true;
        self.jumped = true;
    }

    /// Ctrl+− / Ctrl+= and the «Код → Свёртка» menu, on the active tab.
    fn fold(&mut self, command: Command) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let Tab {
            buffer, folding, ..
        } = tab;
        folding.refresh(buffer);
        let line = buffer.line_of(buffer.cursor());
        match command {
            Command::Fold => {
                folding.fold_at(buffer, line);
                if let Some(region) = folding.region_at(line) {
                    editor_view::keep_caret_visible(buffer, folding, region.start);
                }
            }
            Command::Unfold => folding.unfold_at(line),
            Command::FoldAll => {
                folding.fold_all(buffer);
                // The caret goes to the outermost visible line above it.
                let mut at = line;
                while folding.is_hidden(at) && at > 0 {
                    at -= 1;
                }
                editor_view::keep_caret_visible(buffer, folding, at);
            }
            _ => folding.unfold_all(),
        }
        self.focus_requested = true;
    }

    /// Saves the open files, then commits (and pushes) on a background
    /// thread; [`Self::poll`] takes the result.
    fn start_commit(&mut self, paths: Vec<PathBuf>, message: String, amend: bool, push: bool) {
        // What is committed is what is on disk: unsaved edits go first.
        if !self.save_all() {
            if let Some(workspace) = self.workspace.as_mut() {
                workspace.commit_form.result =
                    Some(Err("Не все файлы сохранились, коммит отменён.".to_string()));
            }
            return;
        }
        self.start_git_job(true, move |root| {
            crate::git::commit(root, &paths, &message, amend).and_then(|done| {
                if !push {
                    return Ok(format!("Закоммичено: {done}"));
                }
                match crate::git::push(root) {
                    Ok(pushed) => Ok(format!("Закоммичено: {done}. {pushed}")),
                    Err(err) => Err(format!("Закоммичено: {done}, но push не прошёл: {err}")),
                }
            })
        });
    }

    /// Runs a Git command on a background thread; [`Self::poll`] shows
    /// its result and reloads what it changed on disk.
    fn start_git_job(
        &mut self,
        commit: bool,
        job: impl FnOnce(&Path) -> Result<String, String> + Send + 'static,
    ) {
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        if workspace.commit_job.is_some() {
            return;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let root = workspace.root.clone();
        let wake = workspace.wake.clone();
        std::thread::spawn(move || {
            let _ = sender.send(job(&root));
            wake();
        });
        workspace.commit_form.busy = true;
        workspace.commit_form.result = None;
        workspace.commit_job = Some((commit, receiver));
    }

    /// Branch menu actions: they change files on disk, so open files are
    /// saved first and read again after.
    fn branch_action(&mut self, action: GitAction) {
        if let GitAction::LoadBranches = action {
            if let Some(workspace) = self.workspace.as_mut() {
                let root = &workspace.root;
                workspace.commit_form.branches = Some(crate::git::branches(root));
                workspace.commit_form.stashes = Some(crate::git::stashes(root));
            }
            return;
        }
        if let GitAction::Ask(ask) = action {
            if let Some(workspace) = self.workspace.as_mut() {
                workspace.commit_form.ask = Some(ask);
            }
            return;
        }
        if !self.save_all() {
            if let Some(workspace) = self.workspace.as_mut() {
                workspace.commit_form.result = Some(Err(
                    "Не все файлы сохранились, операция отменена.".to_string(),
                ));
            }
            return;
        }
        match action {
            GitAction::Checkout(name) => {
                self.start_git_job(false, move |root| crate::git::checkout(root, &name));
            }
            GitAction::CreateBranch(name) => {
                if let Some(workspace) = self.workspace.as_mut() {
                    workspace.commit_form.new_branch.clear();
                }
                self.start_git_job(false, move |root| crate::git::create_branch(root, &name));
            }
            GitAction::Pull => self.start_git_job(false, crate::git::pull),
            GitAction::Init { gitignore, commit } => {
                self.start_git_job(false, move |root| crate::git::init(root, gitignore, commit));
            }
            GitAction::Fetch => self.start_git_job(false, crate::git::fetch),
            GitAction::Merge(what) => {
                self.start_git_job(false, move |root| crate::git::merge(root, &what));
            }
            GitAction::FinishMerge => self.start_git_job(false, crate::git::finish_merge),
            GitAction::AbortMerge => self.start_git_job(false, crate::git::abort_merge),
            GitAction::DeleteBranch { name, force } => {
                self.start_git_job(false, move |root| {
                    crate::git::delete_branch(root, &name, force)
                });
            }
            GitAction::Push => self.start_git_job(false, crate::git::push),
            GitAction::CherryPick(hash) => {
                self.start_git_job(false, move |root| crate::git::cherry_pick(root, &hash));
            }
            GitAction::DeleteRemote(name) => {
                self.start_git_job(false, move |root| {
                    crate::git::delete_remote_branch(root, &name)
                });
            }
            GitAction::Stash(message) => {
                if let Some(workspace) = self.workspace.as_mut() {
                    workspace.commit_form.stash_message.clear();
                }
                self.start_git_job(false, move |root| crate::git::stash_save(root, &message));
            }
            GitAction::StashApply { id, keep } => {
                self.start_git_job(false, move |root| crate::git::stash_apply(root, &id, keep));
            }
            GitAction::DropStash(id) => {
                self.start_git_job(false, move |root| crate::git::stash_drop(root, &id));
            }
            _ => {}
        }
    }

    /// Runs `sql` against the project's database in the background.
    fn run_sql(&mut self, sql: String) {
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        let Some(config) = workspace.db.as_ref().and_then(|db| db.config.clone().ok()) else {
            return;
        };
        if workspace.sql.runner.running() {
            return;
        }
        let wake = workspace.wake.clone();
        workspace.sql.runner.run(config, sql, wake);
    }

    /// Writes the changes of the table tab shown.
    fn save_table(&mut self) {
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        let config = workspace.db.as_ref().and_then(|db| db.config.as_ref().ok());
        if let Some(view) = workspace
            .data_tab
            .and_then(|index| workspace.tables.get_mut(index))
        {
            view.save(config, &workspace.wake);
        }
    }

    /// Shows `table` in a tab of the editor, opening one if needed.
    fn open_table(&mut self, table: String) {
        let Some(workspace) = self.workspace.as_mut() else {
            return;
        };
        if let Some(index) = workspace.tables.iter().position(|view| view.name == table) {
            workspace.data_tab = Some(index);
            return;
        }
        let Some(db) = workspace.db.as_ref() else {
            return;
        };
        let Ok(config) = db.config.as_ref() else {
            return;
        };
        let columns = match &db.schema {
            Some(Ok(tables)) => tables
                .iter()
                .find(|known| known.name == table)
                .map(|known| known.columns.clone())
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        workspace
            .tables
            .push(TableView::new(table, config.kind, columns));
        workspace.data_tab = Some(workspace.tables.len() - 1);
    }

    /// Opens the changes window for `path`: the last commit against the
    /// text now (the open tab's, edits included, or the file on disk).
    fn open_diff(&mut self, path: PathBuf) {
        let Some(workspace) = self.workspace.as_ref() else {
            return;
        };
        let old = crate::git::head_text(&path);
        let new = match workspace.tab_index(&path) {
            Some(index) => Some(workspace.tabs[index].buffer.text()),
            None => read_text(&path).ok().map(|loaded| loaded.text),
        };
        self.diff = Some(DiffView::new(
            path,
            &workspace.root,
            old.as_deref(),
            new.as_deref(),
        ));
    }

    /// Active file and its edit count: a change between two calls means
    /// the editor changed the text.
    fn active_generation(&self) -> Option<(PathBuf, u64)> {
        let tab = self.workspace.as_ref()?.active_tab()?;
        Some((tab.path()?.to_path_buf(), tab.buffer.generation()))
    }

    /// The caret's place now, for the history.
    fn current_place(&self) -> Option<Place> {
        let tab = self.workspace.as_ref()?.active_tab()?;
        Some(Place {
            path: tab.path()?.to_path_buf(),
            index: tab.buffer.cursor(),
        })
    }

    /// Back (`forward == false`) or Forward. A place in a closed file
    /// opens it again; a deleted file is skipped.
    fn go_history(&mut self, forward: bool) {
        loop {
            let Some(current) = self.current_place() else {
                return;
            };
            let target = if forward {
                self.history.forward(current)
            } else {
                self.history.back(current)
            };
            let Some(target) = target else {
                return;
            };
            let open = self
                .workspace
                .as_ref()
                .and_then(|workspace| workspace.tab_index(&target.path));
            match (open, self.workspace.as_mut()) {
                (Some(index), Some(workspace)) => workspace.active = index,
                _ if target.path.is_file() => self.open_file(target.path.clone()),
                _ => continue,
            }
            if let Some(tab) = self.active_tab_mut() {
                let index = target.index.min(tab.buffer.len());
                tab.buffer.set_cursor(index, false);
            }
            self.focus_requested = true;
            return;
        }
    }

    /// Places with their line text, grouped by file in a stable order.
    fn usage_list(&self, title: String, encoding: Encoding, items: &[LspLocation]) -> Usages {
        let root = self
            .workspace
            .as_ref()
            .map(|workspace| workspace.root.clone());
        let mut sorted: Vec<&LspLocation> = items.iter().collect();
        sorted.sort_by(|a, b| (&a.path, a.start).cmp(&(&b.path, b.start)));
        let mut files: Vec<UsageFile> = Vec::new();
        for item in sorted {
            if files
                .last()
                .is_none_or(|file| !same_file(&file.path, &item.path))
            {
                let folder = item
                    .path
                    .parent()
                    .map(|dir| {
                        root.as_deref()
                            .and_then(|root| crate::fs::relative_path(root, dir))
                            .unwrap_or_else(|| crate::fs::pretty_path(dir))
                    })
                    .unwrap_or_default();
                files.push(UsageFile {
                    path: item.path.clone(),
                    name: item
                        .path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    folder,
                    rows: Vec::new(),
                });
            }
            let preview = self.line_text(&item.path, item.start.0 as usize);
            if let Some(file) = files.last_mut() {
                file.rows.push(UsageRow {
                    position: item.start,
                    preview: preview.trim().to_string(),
                });
            }
        }
        Usages {
            title,
            encoding,
            files,
        }
    }

    /// Line `line` of a file: from its tab when open (edits included),
    /// else from disk.
    fn line_text(&self, path: &Path, line: usize) -> String {
        let tab = self.workspace.as_ref().and_then(|workspace| {
            workspace
                .tab_index(path)
                .and_then(|index| workspace.tabs.get(index))
        });
        if let Some(tab) = tab {
            if line >= tab.buffer.line_count() {
                return String::new();
            }
            let (from, to) = tab.buffer.line_bytes(line);
            return tab.buffer.text_ref()[from..to].to_string();
        }
        read_text(path)
            .ok()
            .and_then(|loaded| loaded.text.lines().nth(line).map(str::to_string))
            .unwrap_or_default()
    }

    fn notice(&mut self, text: String) {
        self.notice = Some((text, std::time::Instant::now()));
    }

    /// Asks for completions at the caret. Runs after [`Self::sync_lsp`], so
    /// the server already has this frame's text.
    fn request_completion(&mut self, manual: bool, trigger: Option<String>) {
        if self.laravel_completion(manual) {
            return;
        }
        let Some(workspace) = self.workspace.as_mut().filter(|workspace| workspace.folder) else {
            return;
        };
        let Some(tab) = workspace.tabs.get(workspace.active) else {
            return;
        };
        let Some(path) = tab.path().map(Path::to_path_buf) else {
            return;
        };
        let Some(request) = request_for(&tab.language) else {
            if manual {
                let note = format!(
                    "Для языка «{}» нет языкового сервера.",
                    tab.language.label()
                );
                self.notice(note);
            }
            return;
        };
        let buffer = &tab.buffer;
        let cursor = buffer.cursor();
        let start = if trigger.is_some() {
            cursor
        } else {
            word_start(buffer, cursor)
        };
        let line = buffer.line_of(cursor);
        let (from, to) = buffer.line_bytes(line);
        let line_text = &buffer.text_ref()[from..to];
        let caret = buffer.char_to_byte(cursor) - from;
        let language = tab.language.clone();
        let Some(lsp) = workspace.servers.client_for(&language) else {
            if manual {
                self.notice(format!("Языковой сервер {} не запущен.", request.name));
            }
            return;
        };
        let encoding = lsp.encoding();
        let position = (line as u32, byte_to_character(line_text, caret, encoding));
        let Some(id) = lsp.complete(&path, position, trigger.as_deref()) else {
            if manual {
                self.notice(format!("{} ещё запускается.", request.name));
            }
            return;
        };
        match self.completion.as_mut() {
            // Still the same word: keep showing the old list until the new one comes.
            Some(open) if open.path == path && open.start == start => {
                open.id = id;
                open.waiting = true;
                open.manual |= manual;
            }
            _ => {
                self.completion = Some(Completion::new(
                    request.key,
                    path,
                    id,
                    encoding,
                    start,
                    manual,
                ));
            }
        }
    }

    /// In a Laravel project, the caret inside the string of `view('…')`,
    /// `route('…')` or `config('…')`: the helper, the character index where
    /// the name starts and the part of it already typed.
    fn laravel_typing(&self) -> Option<(crate::laravel::Kind, usize, String)> {
        let workspace = self
            .workspace
            .as_ref()
            .filter(|workspace| workspace.folder)?;
        let tab = workspace.active_tab()?;
        let php = tab
            .path()?
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(".php"));
        if !php || !crate::laravel::is_project(&workspace.root) {
            return None;
        }
        let buffer = &tab.buffer;
        let cursor = buffer.cursor();
        let (from, to) = buffer.line_bytes(buffer.line_of(cursor));
        let caret = buffer.char_to_byte(cursor) - from;
        let line = &buffer.text_ref()[from..to];
        let (kind, start) = crate::laravel::typing_at(line, caret)?;
        let typed = line[start..caret].to_string();
        Some((kind, buffer.byte_to_char(from + start), typed))
    }

    /// Opens the list of template, route or config names when the caret is
    /// in such a string. `false` leaves completion to the language server.
    fn laravel_completion(&mut self, manual: bool) -> bool {
        let Some((kind, start, prefix)) = self.laravel_typing() else {
            return false;
        };
        let Some(workspace) = self.workspace.as_ref() else {
            return false;
        };
        let Some(path) = workspace
            .active_tab()
            .and_then(|tab| tab.path().map(Path::to_path_buf))
        else {
            return false;
        };
        let badge = match kind {
            crate::laravel::Kind::View => 17,
            crate::laravel::Kind::Route => 18,
            crate::laravel::Kind::Config => 10,
        };
        let items = crate::laravel::names(&workspace.root, kind)
            .into_iter()
            .map(|name| LspCompletion {
                label: name.name.clone(),
                kind: badge,
                detail: name.detail,
                filter: name.name.clone(),
                sort: name.name.clone(),
                insert: name.name,
                edit: None,
                extra: Vec::new(),
            })
            .collect();
        let mut completion = Completion::new(
            LARAVEL_LIST.to_string(),
            path,
            0,
            Encoding::Utf8,
            start,
            manual,
        );
        completion.fill(items, false, &prefix);
        if completion.shown.is_empty() {
            self.completion = None;
            if manual {
                self.notice("Нет вариантов.".to_string());
            }
        } else {
            self.completion = Some(completion);
        }
        true
    }

    /// Asks for and shows the info of the word under a resting pointer.
    /// A key, a click or the completion list hides it.
    fn update_hover(&mut self, ctx: &egui::Context, modal: bool) {
        let keys = ctx.input(|input| {
            input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key { pressed: true, .. }
                        | egui::Event::Text(_)
                        | egui::Event::MouseWheel { .. }
                )
            })
        });
        if keys {
            editor_view::reset_hover(ctx);
        }
        let want = editor_view::hover_word(ctx).filter(|_| !modal && self.completion.is_none());
        let active = self
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.active_tab())
            .and_then(|tab| tab.path().map(Path::to_path_buf));
        let (Some((start, pos)), Some(path)) = (want, active) else {
            self.hover = None;
            return;
        };
        if let Some(hover) = self
            .hover
            .as_ref()
            .filter(|hover| hover.path == path && hover.start == start)
        {
            if let Some(blocks) = hover.blocks.as_ref().filter(|blocks| !blocks.is_empty()) {
                show_hover(ctx, blocks, hover.pos + egui::vec2(0.0, 22.0));
            }
            return;
        }
        self.hover = None;
        let Some(workspace) = self.workspace.as_mut().filter(|workspace| workspace.folder) else {
            return;
        };
        let Some(tab) = workspace.tabs.get(workspace.active) else {
            return;
        };
        let Some(request) = request_for(&tab.language) else {
            return;
        };
        let buffer = &tab.buffer;
        let line = buffer.line_of(start.min(buffer.len()));
        let (from, to) = buffer.line_bytes(line);
        let caret = buffer.char_to_byte(start) - from;
        let line_text = buffer.text_ref()[from..to].to_string();
        let language = tab.language.clone();
        let Some(lsp) = workspace.servers.client_for(&language) else {
            return;
        };
        let character = byte_to_character(&line_text, caret, lsp.encoding());
        if let Some(id) = lsp.hover(&path, (line as u32, character)) {
            self.hover = Some(HoverState {
                path,
                start,
                server: request.key,
                id,
                pos,
                blocks: None,
            });
        }
    }

    /// The text typed since the list's word started.
    fn completion_prefix(&self) -> Option<String> {
        let completion = self.completion.as_ref()?;
        let tab = self.workspace.as_ref()?.active_tab()?;
        let cursor = tab.buffer.cursor();
        if cursor < completion.start {
            return None;
        }
        let from = tab.buffer.char_to_byte(completion.start);
        let to = tab.buffer.char_to_byte(cursor);
        let prefix = &tab.buffer.text_ref()[from..to];
        (!prefix.contains('\n')).then(|| prefix.to_string())
    }

    /// After an edit in the active tab: opens, narrows or closes the list.
    /// `typed` is the text typed this frame (empty for Backspace, paste...).
    fn completion_after_edit(&mut self, typed: &str) {
        if self.laravel_after_edit(typed.chars().last(), typed.chars().count()) {
            return;
        }
        let Some(tab) = self
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.active_tab())
        else {
            return;
        };
        // Completion inserts at one caret; with several it stays closed.
        if tab.buffer.has_extra_carets() {
            self.completion = None;
            return;
        }
        let last = typed.chars().last();
        let is_trigger = |ch: char| {
            let language = tab.language.clone();
            self.workspace
                .as_ref()
                .and_then(|workspace| workspace.servers.for_language(&language))
                .and_then(|server| server.client.as_ref().ok())
                .is_some_and(|lsp| lsp.is_trigger(&ch.to_string()))
        };
        if self.completion.is_some() {
            match last {
                Some(ch) if !is_word_char(ch) => {
                    let trigger = is_trigger(ch);
                    self.completion = None;
                    if trigger {
                        self.completion_wanted = Some((false, Some(ch.to_string())));
                    }
                }
                _ => match self.completion_prefix() {
                    None => self.completion = None,
                    Some(prefix) => {
                        let completion = self.completion.as_mut().expect("checked above");
                        if completion.incomplete {
                            self.completion_wanted = Some((false, None));
                        } else if !completion.waiting {
                            completion.refilter(&prefix);
                            if completion.shown.is_empty() {
                                self.completion = None;
                            }
                        }
                    }
                },
            }
            return;
        }
        // One typed character opens the list: a letter of a word, or a
        // trigger such as `.` or `>` of `->`.
        if typed.chars().count() != 1 {
            return;
        }
        match last {
            Some(ch) if is_word_char(ch) && !ch.is_ascii_digit() => {
                self.completion_wanted = Some((false, None));
            }
            Some(ch) if is_trigger(ch) => {
                self.completion_wanted = Some((false, Some(ch.to_string())));
            }
            _ => {}
        }
    }

    /// [`Self::completion_after_edit`] inside a Laravel name string. `true`
    /// when handled: the list of names narrows, closes or is asked for.
    fn laravel_after_edit(&mut self, last: Option<char>, count: usize) -> bool {
        let multi = self
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.active_tab())
            .is_some_and(|tab| tab.buffer.has_extra_carets());
        if multi {
            return false;
        }
        let open = self
            .completion
            .as_ref()
            .is_some_and(|completion| completion.server == LARAVEL_LIST);
        if open {
            match (last, self.completion_prefix()) {
                (Some(ch), Some(prefix)) if crate::laravel::is_name_char(ch) => {
                    let completion = self.completion.as_mut().expect("checked above");
                    completion.refilter(&prefix);
                    if completion.shown.is_empty() {
                        self.completion = None;
                    }
                }
                (None, Some(prefix)) => {
                    let completion = self.completion.as_mut().expect("checked above");
                    completion.refilter(&prefix);
                }
                _ => self.completion = None,
            }
            return true;
        }
        if self.laravel_typing().is_none() {
            return false;
        }
        // The opening quote (its pair comes with it) or a name character.
        if count <= 2
            && last.is_some_and(|ch| ch == '\'' || ch == '"' || crate::laravel::is_name_char(ch))
        {
            self.completion_wanted = Some((false, None));
        }
        true
    }

    /// Closes the list when the caret left its word or the tab changed.
    fn completion_follow_caret(&mut self) {
        let Some(completion) = &self.completion else {
            return;
        };
        let same_tab = self
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.active_tab())
            .and_then(|tab| tab.path())
            .is_some_and(|path| path == completion.path);
        let prefix = self.completion_prefix();
        let name_char: fn(char) -> bool = if completion.server == LARAVEL_LIST {
            crate::laravel::is_name_char
        } else {
            is_word_char
        };
        let inside = prefix
            .as_deref()
            .is_some_and(|prefix| prefix.chars().all(name_char));
        if !same_tab || !inside {
            self.completion = None;
        }
    }

    fn finish_completion(&mut self, answer: CompletionAnswer) {
        let prefix = self.completion_prefix();
        let Some(completion) = self.completion.as_mut() else {
            return;
        };
        if completion.server != answer.server || completion.id != answer.id {
            return;
        }
        let Some(prefix) = prefix else {
            self.completion = None;
            return;
        };
        completion.fill(answer.items, answer.incomplete, &prefix);
        if completion.shown.is_empty() {
            let manual = completion.manual;
            self.completion = None;
            if manual {
                self.notice("Нет вариантов.".to_string());
            }
        }
    }

    /// Inserts the chosen suggestion: it replaces the typed word, and the
    /// server's extra edits (a `use` line) go in with it, as one undo step.
    fn accept_completion(&mut self) {
        let Some(completion) = self.completion.take() else {
            return;
        };
        let Some(item) = completion.current().cloned() else {
            return;
        };
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if tab.path() != Some(completion.path.as_path()) {
            return;
        }
        let buffer = &mut tab.buffer;
        let cursor = buffer.cursor();
        let start = item
            .edit
            .as_ref()
            .map(|edit| lsp_index(buffer, edit.start, completion.encoding))
            .filter(|&start| start <= cursor)
            .unwrap_or(completion.start)
            .min(cursor);
        let mut edits = vec![(
            buffer.char_to_byte(start),
            buffer.char_to_byte(cursor),
            item.insert.clone(),
        )];
        for extra in &item.extra {
            let from = buffer.char_to_byte(lsp_index(buffer, extra.start, completion.encoding));
            let to = buffer.char_to_byte(lsp_index(buffer, extra.end, completion.encoding));
            // An extra edit that overlaps the word is the server's mistake.
            if to <= edits[0].0 || from >= edits[0].1 {
                edits.push((from, to, extra.text.clone()));
            }
        }
        buffer.apply_edits(&edits, 0);
        self.focus_requested = true;
    }

    fn sync_lsp(&mut self) {
        let Some(workspace) = self.workspace.as_mut().filter(|workspace| workspace.folder) else {
            return;
        };
        let mut answers = Vec::new();
        let mut completions = Vec::new();
        let mut hovers = Vec::new();
        let mut formats = Vec::new();
        let Workspace {
            servers,
            tabs,
            root,
            wake,
            ..
        } = workspace;
        for tab in tabs.iter() {
            if let Some(request) = request_for(&tab.language) {
                servers.ensure(&request, root, wake);
            }
        }
        for server in servers.by_key.values_mut() {
            let Ok(lsp) = server.client.as_mut() else {
                continue;
            };
            let encoding = lsp.encoding();
            for update in lsp.poll() {
                let (path, items) = match update {
                    LspUpdate::Diagnostics { path, items } => (path, items),
                    LspUpdate::Completions {
                        id,
                        items,
                        incomplete,
                    } => {
                        completions.push(CompletionAnswer {
                            server: server.request.key.clone(),
                            id,
                            items,
                            incomplete,
                        });
                        continue;
                    }
                    LspUpdate::Hover { id, text } => {
                        hovers.push((server.request.key.clone(), id, text));
                        continue;
                    }
                    LspUpdate::Formatted { id, edits } => {
                        formats.push((server.request.key.clone(), id, edits));
                        continue;
                    }
                    LspUpdate::Locations { id, kind, items } => {
                        answers.push(NavAnswer {
                            server: server.request.key.clone(),
                            id,
                            kind,
                            encoding,
                            items,
                        });
                        continue;
                    }
                };
                let tab = tabs.iter_mut().find(|tab| {
                    tab.path()
                        .is_some_and(|tab_path| same_file(tab_path, &path))
                });
                if let Some(tab) = tab {
                    tab.lsp_problems = items
                        .iter()
                        .map(|item| lsp_problem(&tab.buffer, item, encoding))
                        .collect();
                }
            }
            if matches!(lsp.state(), ServerState::Failed(_)) {
                continue;
            }
            let key = &server.request.key;
            let mine = |tab: &&Tab| request_for(&tab.language).is_some_and(|r| &r.key == key);
            for tab in tabs.iter().filter(mine) {
                let Some(path) = tab.path() else {
                    continue;
                };
                let version = tab.buffer.generation() as i64;
                match lsp.version(path) {
                    None => lsp.open(
                        path,
                        &server.request.language_id,
                        version,
                        tab.buffer.text_ref(),
                    ),
                    Some(sent) if sent != version => {
                        lsp.change(path, version, tab.buffer.text_ref())
                    }
                    Some(_) => {}
                }
            }
            // Closed tabs, and tabs renamed to another language.
            for path in lsp.open_paths() {
                if !tabs
                    .iter()
                    .filter(mine)
                    .any(|tab| tab.path() == Some(path.as_path()))
                {
                    lsp.close(&path);
                }
            }
        }
        for answer in answers {
            self.finish_nav(answer);
        }
        for answer in completions {
            self.finish_completion(answer);
        }
        for (server, id, edits) in formats {
            self.finish_format(&server, id, edits);
        }
        for (server, id, text) in hovers {
            if let Some(hover) = self
                .hover
                .as_mut()
                .filter(|hover| hover.server == server && hover.id == id)
            {
                hover.blocks = Some(hover_view::blocks(&text));
            }
        }
    }

    /// Drains the directory watch and the shell. `Some` is a tree reload error.
    fn poll(&mut self) -> Option<String> {
        let workspace = self.workspace.as_mut()?;
        if let Ok(pty) = workspace.pty.as_mut() {
            let bytes = pty.drain();
            if !bytes.is_empty() {
                workspace.term.process(&bytes);
            }
        }
        workspace.sql.runner.poll();
        let config = workspace.db.as_ref().and_then(|db| db.config.as_ref().ok());
        for table in &mut workspace.tables {
            table.update(config, &workspace.wake);
        }
        if let Some((commit, result)) = workspace
            .commit_job
            .as_ref()
            .and_then(|(commit, job)| job.try_recv().ok().map(|result| (*commit, result)))
        {
            workspace.commit_job = None;
            // A checkout or pull rewrote files: open tabs follow the disk.
            reload_clean_tabs(workspace);
            let form = &mut workspace.commit_form;
            form.busy = false;
            form.branches = None;
            form.stashes = None;
            // A commit that went in clears the form, even if the push failed.
            let committed = commit
                && match &result {
                    Ok(_) => true,
                    Err(err) => err.starts_with("Закоммичено"),
                };
            if committed {
                form.message.clear();
                form.amend = false;
                form.unchecked.clear();
            }
            // A merge stopped on conflicts: the Git tab shows what to do.
            if result
                .as_ref()
                .is_err_and(|err| err.starts_with("Конфликт"))
            {
                self.left = Some(LeftTab::Git);
            }
            workspace.git_log.status = Some(result.clone());
            workspace.git_log.dirty = true;
            form.result = Some(result);
            if let Some(git) = workspace.git.as_mut() {
                git.refresh();
            }
        }
        // A new status may mean a commit or a checkout: committed texts
        // are read again.
        if workspace.git.as_mut().is_some_and(|git| git.poll()) {
            for tab in &mut workspace.tabs {
                tab.base_wanted = true;
            }
            // A commit, checkout or fetch from anywhere: the log follows.
            workspace.git_log.dirty = true;
        }
        if let Some(bases) = &workspace.bases {
            for tab in workspace.tabs.iter_mut().filter(|tab| tab.base_wanted) {
                tab.base_wanted = false;
                if let Some(path) = tab.path() {
                    bases.request(path.to_path_buf());
                }
            }
            for (path, text) in bases.poll() {
                if let Some(index) = workspace.tab_index(&path) {
                    let tab = &mut workspace.tabs[index];
                    if tab.git_base != text {
                        tab.git_base = text;
                        tab.base_version += 1;
                    }
                }
            }
        }
        // A commit or checkout in the terminal: the Git panel follows.
        if workspace.watch.as_ref().is_some_and(DirWatch::poll_git) {
            if let Some(git) = workspace.git.as_mut() {
                git.refresh();
            }
        }
        let dirty = workspace.watch.as_ref().is_some_and(DirWatch::poll);
        if !dirty {
            return None;
        }
        // Changed by another program: unedited tabs show the new text.
        reload_clean_tabs(workspace);
        if let Some(git) = workspace.git.as_mut() {
            git.refresh();
        }
        workspace.index.rebuild();
        workspace
            .tree
            .reload_open_dirs()
            .err()
            .map(|err| err.to_string())
    }

    fn show_search_window(&mut self, ctx: &egui::Context) -> SearchAction {
        let keymap = &self.keymap;
        match self
            .workspace
            .as_mut()
            .and_then(|workspace| workspace.search.as_mut())
        {
            Some(search) if search.is_open() => show_search(ctx, search, keymap),
            _ => SearchAction::None,
        }
    }

    fn handle_search(&mut self, action: SearchAction) {
        match action {
            SearchAction::None => {}
            SearchAction::Find => self.run_folder_search(),
            SearchAction::ReplaceAll => self.replace_in_files(),
            SearchAction::Save => {
                self.commit_search(false);
            }
            SearchAction::Select(index) => {
                if self.commit_search(true) {
                    self.load_search_hit(index);
                }
            }
            SearchAction::Open(path) => {
                if !self.commit_search(true) {
                    return;
                }
                let index = self.search().and_then(|search| search.hit_index(&path));
                let already = self.search().and_then(FolderSearch::selected);
                if let Some(index) = index.filter(|index| already != Some(*index)) {
                    self.load_search_hit(index);
                }
                self.open_file(path);
                // Unpinned, the window has done its job, as in PhpStorm.
                if self.search().is_some_and(|search| !search.pinned) {
                    if let Some(workspace) = self.workspace.as_mut() {
                        workspace.search = None;
                    }
                }
            }
            SearchAction::Close => {
                if self.commit_search(true) {
                    if let Some(workspace) = self.workspace.as_mut() {
                        workspace.search = None;
                    }
                }
            }
        }
    }

    /// Writes the snippet back when it is dirty.
    ///
    /// `require_apply` is the checkbox path: skip the write when the box is
    /// clear. `false` is Ctrl+S, which always writes a dirty snippet.
    /// Returns `false` only when a write was attempted and failed.
    fn commit_search(&mut self, require_apply: bool) -> bool {
        let Some(search) = self.search() else {
            return true;
        };
        if require_apply && !search.apply_changes() {
            return true;
        }
        let Some(pending) = search.pending_save() else {
            return true;
        };
        if let Err(err) = write_text(&pending.path, &pending.text, pending.ending) {
            self.banner = Some(err);
            return false;
        }
        self.banner = None;
        if let Some(workspace) = self.workspace.as_mut() {
            if let Some(search) = workspace.search.as_mut() {
                search.note_saved(&pending.text);
            }
            if let Some(index) = workspace.tab_index(&pending.path) {
                workspace.tabs[index].buffer.set_text(&pending.text);
            }
        }
        true
    }

    fn run_folder_search(&mut self) {
        if !self.commit_search(true) {
            return;
        }
        let Some(search) = self.search() else {
            return;
        };
        let folder = search.folder().to_path_buf();
        let query = search.query().to_string();
        if query.trim().is_empty() {
            if let Some(search) = self.search_mut() {
                search.clear_hits("Введите текст для поиска.");
            }
            return;
        }
        match search_folder(&folder, &query) {
            Ok(mut report) => {
                if let Some(workspace) = self.workspace.as_ref() {
                    overlay_open_tabs(&mut report.hits, &workspace.tabs, &folder, &query);
                }
                let message = search_summary(
                    report.hits.len(),
                    report.skipped_large,
                    report.stopped_early,
                );
                if let Some(search) = self.search_mut() {
                    search.set_hits(report.hits, message);
                }
            }
            Err(err) => self.banner = Some(format!("{}: {err}", folder.display())),
        }
    }

    /// Shows hit `index` in the preview. An open tab's text wins over the disk copy.
    fn load_search_hit(&mut self, index: usize) {
        let Some(workspace) = self.workspace.as_ref() else {
            return;
        };
        let Some(path) = workspace
            .search
            .as_ref()
            .and_then(|search| search.hit_path(index))
            .map(Path::to_path_buf)
        else {
            return;
        };
        let loaded = match workspace.tab_index(&path) {
            Some(open) => {
                let tab = &workspace.tabs[open];
                Ok(Loaded {
                    text: tab.buffer.text(),
                    ending: tab.ending,
                })
            }
            None => read_text(&path),
        };
        match loaded {
            Ok(loaded) => {
                if let Some(search) = self.search_mut() {
                    search.show_hit(index, loaded.text, loaded.ending);
                }
                self.banner = None;
            }
            Err(err) => self.banner = Some(err),
        }
    }
}

/// The byte range of `old` that `new` changes and what goes there; `None`
/// when they are the same. Only the middle is replaced, so breakpoints and
/// folds above and below stay where they are.
fn changed_part<'a>(old: &str, new: &'a str) -> Option<(usize, usize, &'a str)> {
    if old == new {
        return None;
    }
    let mut prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let max_suffix = old.len().min(new.len()) - prefix;
    let mut suffix = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    Some((prefix, old.len() - suffix, &new[prefix..new.len() - suffix]))
}

/// The caret's line and column (characters).
fn caret_place(buffer: &Buffer) -> (usize, usize) {
    let cursor = buffer.cursor();
    let line = buffer.line_of(cursor);
    (line, cursor - buffer.line_start(line))
}

/// Puts the caret back on `line`, at `col` or the line's end.
fn restore_caret(buffer: &mut Buffer, line: usize, col: usize) {
    let line = line.min(buffer.line_count().saturating_sub(1));
    let index = buffer.line_start(line) + col.min(buffer.line_len(line));
    buffer.set_cursor(index, false);
}

fn layout_of(session: &Session) -> SessionLayout {
    SessionLayout {
        tabs: session.tabs.iter().map(|(path, _)| path.clone()).collect(),
        active: session.active,
        open_dirs: session.open_dirs.clone(),
        recent: session.recent.clone(),
        breakpoints: session.breakpoints.clone(),
    }
}

/// Swaps disk results for the text of modified tabs, as PhpStorm searches
/// documents, not files: an unsaved edit is found (and replaced) where the
/// user sees it, and a match the user already edited away is dropped.
fn overlay_open_tabs(hits: &mut Vec<FileHit>, tabs: &[Tab], folder: &Path, query: &str) {
    for tab in tabs.iter().filter(|tab| tab.buffer.is_dirty()) {
        let Some(path) = tab.path().filter(|path| path.starts_with(folder)) else {
            continue;
        };
        hits.retain(|hit| hit.path != path);
        let text = tab.buffer.text_ref();
        let ranges = match_ranges(text, query);
        if let Some(&(first, _)) = ranges.first() {
            hits.push(FileHit {
                path: path.to_path_buf(),
                first: crate::text::byte_to_char(text, first),
                count: ranges.len(),
            });
        }
    }
    hits.sort_by(|left, right| left.path.cmp(&right.path));
}

/// Replaces `query` with `with` in a closed file. Returns how many.
fn replace_on_disk(path: &Path, query: &str, with: &str) -> Result<usize, String> {
    let loaded = read_text(path)?;
    let marks = match_ranges(&loaded.text, query);
    if marks.is_empty() {
        return Ok(0);
    }
    let text = crate::text::replace_ranges(&loaded.text, &marks, with);
    write_text(path, &text, loaded.ending)?;
    Ok(marks.len())
}

/// Where `path` lives after `from` was renamed to `to`: `to` itself, or a
/// path inside it. `None` when `path` is not `from` or inside it.
fn moved_path(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

/// First plugin error, or a built-in highlighter that failed while no plugin colors.
fn startup_warning(plugins: &PluginHost, builtin: &Builtin) -> Option<String> {
    if let Some(err) = plugins.errors().first() {
        return Some(err.clone());
    }
    if let Some(err) = crate::languages::registry().errors.first() {
        return Some(format!("Языковой пакет {err}"));
    }
    if plugins.handles_highlight() {
        return None;
    }
    match (&builtin.php, &builtin.blade) {
        (Err(err), _) => Some(format!("PHP highlight: {err}")),
        (_, Err(err)) => Some(format!("Blade highlight: {err}")),
        _ => None,
    }
}

impl eframe::App for IdeApp {
    /// One frame. `eframe` owns the window; `ctx` is borrowed and must not be stored.
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // No timer repaint: the shell, the file watch, and the analysis
        // workers wake the window themselves when they have something new.
        self.guard_exit(ctx);
        if let Some(err) = self.poll() {
            self.banner = Some(err);
        }
        self.poll_debugger(ctx);
        self.poll_format();
        editor_view::set_exec_line(ctx, self.exec_line.clone());
        self.deliver_paste(ctx);
        let modal = self.confirm.is_some()
            || self.settings_draft.is_some()
            || self.palette.is_some()
            || self.artisan.is_some()
            || self.goto.is_some()
            || self.recent.is_some()
            || self.file_dialog.is_some();
        if !modal {
            for command in self.keymap.take_global(ctx, terminal_has_focus(ctx)) {
                self.run(command, ctx, frame);
            }
        }

        // The list takes ↑ ↓ Enter Tab Esc before the editor does.
        if let Some(completion) = self.completion.as_mut().filter(|_| !modal) {
            match handle_keys(ctx, completion) {
                PopupAction::Accept => self.accept_completion(),
                PopupAction::Close => {
                    self.completion = None;
                    // egui drops the focus on Esc; the caret stays in the code.
                    self.focus_requested = true;
                }
                PopupAction::None => {}
            }
        }
        let generation_before = self.active_generation();

        let menu_action = egui::TopBottomPanel::top("menu_bar")
            .show(ctx, |ui| {
                if modal {
                    ui.disable();
                }
                show_menu_bar(ui, &self.keymap)
            })
            .inner;
        if let Some(command) = menu_action {
            self.run(command, ctx, frame);
        }

        let mut debug_toggle = false;
        egui::TopBottomPanel::bottom("status")
            .exact_height(26.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(status_line(self.workspace.as_ref()));
                    if let Some(language) = self
                        .workspace
                        .as_ref()
                        .and_then(|workspace| workspace.active_tab())
                        .map(|tab| tab.language.clone())
                    {
                        if let Some(picked) = language_picker(ui, &language) {
                            if let Some(tab) = self.active_tab_mut() {
                                tab.set_language(picked);
                            }
                        }
                    }
                    if let Some(workspace) = self.workspace.as_ref() {
                        let status = ui.label(server_status(workspace));
                        // Why the IDE runs without a server, on hover.
                        if let Some(note) = server_note(workspace) {
                            status.on_hover_text(note);
                        }
                    }
                    if let Some((notice, _)) = &self.notice {
                        ui.label(RichText::new(notice).color(Color32::from_rgb(230, 190, 90)));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (text, color) = match &self.debug_state {
                            DebugState::Off => {
                                ("Xdebug: выкл".to_string(), Color32::from_rgb(130, 130, 140))
                            }
                            DebugState::Listening(port) => (
                                format!("Xdebug: слушаю {port}"),
                                Color32::from_rgb(120, 200, 140),
                            ),
                            DebugState::Running => (
                                "Xdebug: выполняется".to_string(),
                                Color32::from_rgb(110, 160, 240),
                            ),
                            DebugState::Paused => (
                                "Xdebug: пауза (F9 — дальше)".to_string(),
                                Color32::from_rgb(230, 170, 80),
                            ),
                        };
                        let toggle = ui
                            .add(
                                egui::Label::new(RichText::new(text).color(color))
                                    .sense(egui::Sense::click()),
                            )
                            .on_hover_text(
                                "Щелчок включает или выключает приём подключений Xdebug",
                            );
                        if toggle.clicked() {
                            debug_toggle = true;
                        }
                    });
                    if let Some(warning) = self
                        .workspace
                        .as_ref()
                        .and_then(|workspace| workspace.watch_warning.as_ref())
                    {
                        ui.label(RichText::new(warning).color(Color32::from_rgb(220, 180, 80)));
                    }
                });
            });

        if debug_toggle {
            self.toggle_debug_listen();
        }
        let mut restart = false;
        let mut tools_action = TermAction::None;
        let mut jump = None;
        let mut usage_jump = None;
        let mut debug_action = None;
        let mut logs_action = None;
        let mut git_log_action = None;
        if self.bottom == BottomTab::GitLog {
            if let Some(workspace) = self.workspace.as_mut() {
                let root = workspace.root.clone();
                let wake = workspace.wake.clone();
                workspace.git_log.update(&root, &wake);
            }
        }
        let logs_dir = self.logs_dir();
        self.update_logs(logs_dir.as_deref());
        let mut sql_run = None;
        let problems = self
            .workspace
            .as_ref()
            .map(problem_list)
            .unwrap_or_default();
        egui::TopBottomPanel::bottom("terminal")
            .resizable(true)
            .default_height(220.0)
            .min_height(90.0)
            .show(ctx, |ui| {
                if modal {
                    ui.disable();
                }
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.bottom, BottomTab::Terminal, "Терминал");
                    ui.selectable_value(
                        &mut self.bottom,
                        BottomTab::Problems,
                        tab_title(&problems),
                    );
                    if let Some(usages) = &self.usages {
                        let title = format!("Использования ({})", usages.count());
                        ui.selectable_value(&mut self.bottom, BottomTab::Usages, title);
                    }
                    if self.workspace.as_ref().is_some_and(|w| w.db.is_some()) {
                        ui.selectable_value(&mut self.bottom, BottomTab::Sql, "SQL");
                    }
                    if self.debugger.is_some() {
                        ui.selectable_value(&mut self.bottom, BottomTab::Debug, "Отладка");
                    }
                    if self.workspace.as_ref().is_some_and(|w| w.git.is_some()) {
                        ui.selectable_value(&mut self.bottom, BottomTab::GitLog, "Журнал Git");
                    }
                    if logs_dir.is_some() {
                        ui.selectable_value(&mut self.bottom, BottomTab::Logs, "Логи");
                    }
                    if self.bottom == BottomTab::Terminal {
                        if let Some(workspace) = self.workspace.as_mut() {
                            ui.separator();
                            let php = PhpMenu {
                                tools: &self.tools,
                                pick: &self.php_pick,
                                project: workspace.folder,
                                default: self.php_choice.as_deref(),
                                downloading: self.composer_job.is_some(),
                            };
                            let action = match &mut workspace.pty {
                                Ok(session) => terminal_header(ui, Some(session), None, &php),
                                Err(err) => terminal_header(ui, None, Some(err.as_str()), &php),
                            };
                            match action {
                                TermAction::Restart => restart = true,
                                TermAction::None => {}
                                other => tools_action = other,
                            }
                        }
                    }
                });
                match (self.bottom, self.workspace.as_mut()) {
                    (BottomTab::Problems, _) => jump = show_problems(ui, &problems),
                    (BottomTab::Logs, _) => logs_action = show_logs(ui, &mut self.logs),
                    (BottomTab::GitLog, _) => {
                        if let Some(workspace) = self.workspace.as_mut() {
                            let root = workspace.root.clone();
                            git_log_action = show_git_log(ui, &mut workspace.git_log, &root);
                        }
                    }
                    (BottomTab::Debug, _) => {
                        let paused = self.debug_state == DebugState::Paused;
                        debug_action = show_debug(ui, &self.debug_panel, paused);
                    }
                    (BottomTab::Sql, Some(workspace)) => {
                        let connection = workspace
                            .db
                            .as_ref()
                            .and_then(|db| db.config.as_ref().ok())
                            .map(crate::db::DbConfig::label);
                        sql_run = show_sql(ui, &mut workspace.sql, connection.as_deref());
                    }
                    (BottomTab::Sql, None) => {}
                    (BottomTab::Usages, _) => {
                        if let Some(usages) = &self.usages {
                            usage_jump = show_usages(ui, usages)
                                .map(|(path, position)| (path, position, usages.encoding));
                        }
                    }
                    (BottomTab::Terminal, Some(workspace)) => {
                        let term = &mut workspace.term;
                        let scroll = &mut workspace.term_scroll;
                        show_terminal(ui, workspace.pty.as_mut().ok(), term, scroll);
                    }
                    (BottomTab::Terminal, None) => {
                        ui.label("Откройте папку: терминал запустится в ней.");
                    }
                }
            });
        if let Some(sql) = sql_run {
            self.run_sql(sql);
        }
        if let Some(action) = debug_action {
            self.handle_debug_action(action);
        }
        if let Some(action) = logs_action {
            self.handle_logs_action(action);
        }
        if let Some(action) = git_log_action {
            self.handle_git_log_action(action);
        }
        if let Some((path, position, encoding)) = usage_jump {
            self.jump_to(&path, position, encoding);
        }
        if let Some((tab, at)) = jump {
            if let Some(workspace) = self.workspace.as_mut() {
                if let Some(target) = workspace.tabs.get_mut(tab) {
                    target.buffer.set_cursor(at, false);
                    workspace.active = tab;
                    focus_editor(ctx);
                    self.jumped = true;
                }
            }
        }
        if self.tools_action(tools_action) {
            restart = true;
        }
        if let Some(result) = self
            .composer_job
            .as_ref()
            .and_then(|job| job.try_recv().ok())
        {
            self.composer_job = None;
            match result {
                Ok(done) => {
                    self.notice(done);
                    // The new phar goes into the shim and the shell's PATH.
                    restart |= self.tools_action(TermAction::Rescan);
                }
                Err(err) => self.banner = Some(err),
            }
        }
        if restart {
            if let Some(workspace) = self.workspace.as_mut() {
                restart_shell(workspace);
            }
        }

        let mut tree_action = None;
        let mut open_folder_clicked = false;
        // Back in the window: a commit or checkout in another program
        // may have changed the status.
        let focused = ctx.input(|input| {
            input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::WindowFocused(true)))
        });
        if focused {
            if let Some(git) = self.workspace.as_mut().and_then(|w| w.git.as_mut()) {
                git.refresh();
            }
        }
        egui::SidePanel::left("tool-strip")
            .exact_width(44.0)
            .resizable(false)
            .show(ctx, |ui| {
                if modal {
                    ui.disable();
                }
                ui.vertical_centered(|ui| tool_strip(ui, &mut self.left));
            });
        let mut git_action = self
            .workspace
            .as_mut()
            .and_then(|workspace| delete_dialog(ctx, &mut workspace.commit_form));
        let mut db_action = None;
        if let Some(left) = self.left {
            egui::SidePanel::left("tree")
                .resizable(true)
                .default_width(260.0)
                .width_range(180.0..=520.0)
                .show(ctx, |ui| {
                    if modal {
                        ui.disable();
                    }
                    let loose = self
                        .workspace
                        .as_ref()
                        .is_some_and(|workspace| !workspace.folder);
                    match left {
                        LeftTab::Project => {
                            ui.label(RichText::new("Проект").strong());
                            ui.separator();
                        }
                        LeftTab::Git if loose || self.workspace.is_none() => {
                            ui.label(RichText::new("Git").strong());
                            ui.separator();
                        }
                        LeftTab::Database if loose || self.workspace.is_none() => {
                            ui.label(RichText::new("База данных").strong());
                            ui.separator();
                        }
                        LeftTab::Git | LeftTab::Database => {}
                    }
                    if loose || self.workspace.is_none() {
                        ui.label(RichText::new("Папка не открыта").color(Color32::GRAY));
                        ui.add_space(6.0);
                        if ui.button("Открыть папку…").clicked() {
                            open_folder_clicked = true;
                        }
                    } else if let Some(workspace) = self.workspace.as_mut() {
                        match left {
                            LeftTab::Project => {
                                // The tab's path is cloned: the tree borrows the workspace mutably.
                                let active = workspace
                                    .active_tab()
                                    .and_then(Tab::path)
                                    .map(Path::to_path_buf);
                                let git = workspace.git.as_ref().and_then(|git| git.current());
                                tree_action =
                                    show_tree(ui, &mut workspace.tree, active.as_deref(), git);
                            }
                            LeftTab::Database => {
                                // Connects the first time the tab is opened.
                                let wake = workspace.wake.clone();
                                let root = workspace.root.clone();
                                let loader = workspace.db.get_or_insert_with(|| {
                                    let mut loader = crate::db::SchemaLoader::new(&root, wake);
                                    loader.refresh(&root);
                                    loader
                                });
                                loader.poll();
                                let form = workspace
                                    .db_form
                                    .get_or_insert_with(|| initial_form(loader, &root));
                                form.poll();
                                db_action = show_db(ui, loader, form, &mut workspace.db_filter);
                            }
                            LeftTab::Git => {
                                let status =
                                    workspace.git.as_ref().and_then(|git| git.status.as_ref());
                                if let Some(picked) = show_git(
                                    ui,
                                    &workspace.root,
                                    status,
                                    &mut workspace.commit_form,
                                ) {
                                    git_action = Some(picked);
                                }
                            }
                        }
                    }
                });
        }
        match db_action {
            Some(DbAction::Refresh) => {
                if let Some(workspace) = self.workspace.as_mut() {
                    let root = workspace.root.clone();
                    if let Some(loader) = workspace.db.as_mut() {
                        loader.refresh(&root);
                    }
                }
            }
            Some(DbAction::FormFromEnv) => {
                if let Some(workspace) = self.workspace.as_mut() {
                    let root = workspace.root.clone();
                    match env_form(&root) {
                        Ok(mut filled) => {
                            filled.open = true;
                            filled.result = Some(Ok("Поля заполнены из .env.".to_string()));
                            workspace.db_form = Some(filled);
                        }
                        Err(why) => {
                            if let Some(form) = workspace.db_form.as_mut() {
                                form.result = Some(Err(why));
                            }
                        }
                    }
                }
            }
            Some(DbAction::FormTest) => {
                if let Some(workspace) = self.workspace.as_mut() {
                    let root = workspace.root.clone();
                    let wake = workspace.wake.clone();
                    if let Some(form) = workspace.db_form.as_mut() {
                        form.start_test(&root, wake);
                    }
                }
            }
            Some(DbAction::FormSave) => {
                if let Some(workspace) = self.workspace.as_mut() {
                    let root = workspace.root.clone();
                    if let Some(form) = workspace.db_form.as_mut() {
                        let saved = form
                            .config(&root)
                            .and_then(|config| crate::db::save_config(&root, &config));
                        match saved {
                            Ok(()) => {
                                form.open = false;
                                form.result = None;
                                if let Some(loader) = workspace.db.as_mut() {
                                    loader.refresh(&root);
                                }
                                self.notice("Подключение сохранено; .env не изменён.".to_string());
                            }
                            Err(why) => form.result = Some(Err(why)),
                        }
                    }
                }
            }
            Some(DbAction::FormReset) => {
                if let Some(workspace) = self.workspace.as_mut() {
                    let root = workspace.root.clone();
                    crate::db::forget_config(&root);
                    if let Some(loader) = workspace.db.as_mut() {
                        loader.refresh(&root);
                        let mut form = initial_form(loader, &root);
                        form.open = true;
                        form.result = Some(Ok("Настройки снова берутся из .env.".to_string()));
                        workspace.db_form = Some(form);
                    }
                }
            }
            Some(DbAction::OpenConsole) => self.bottom = BottomTab::Sql,
            Some(DbAction::OpenTable(table)) => self.open_table(table),
            Some(DbAction::TableToConsole(table)) => {
                let kind = self
                    .workspace
                    .as_ref()
                    .and_then(|w| w.db.as_ref())
                    .and_then(|db| db.config.as_ref().ok())
                    .map(|config| config.kind);
                if let (Some(kind), Some(workspace)) = (kind, self.workspace.as_mut()) {
                    workspace.sql.text = crate::db::select_all(kind, &table);
                    let sql = workspace.sql.text.clone();
                    self.bottom = BottomTab::Sql;
                    self.run_sql(sql);
                }
            }
            Some(DbAction::OpenEnv) => {
                if let Some(root) = self
                    .workspace
                    .as_ref()
                    .map(|workspace| workspace.root.clone())
                {
                    let env = root.join(".env");
                    if env.is_file() {
                        self.open_file(env);
                    } else {
                        self.notice("В корне проекта нет .env.".to_string());
                    }
                }
            }
            None => {}
        }
        match git_action {
            Some(GitAction::Diff(path)) => self.open_diff(path),
            Some(GitAction::Commit {
                paths,
                message,
                amend,
                push,
            }) => self.start_commit(paths, message, amend, push),

            Some(GitAction::Open(path)) => {
                let file = path.canonicalize().unwrap_or(path);
                self.open_file(file);
                self.focus_requested = true;
            }
            Some(GitAction::Refresh) => {
                if let Some(git) = self.workspace.as_mut().and_then(|w| w.git.as_mut()) {
                    git.refresh();
                }
            }
            // Branches, merges, stashes: the branch menu's actions.
            Some(action) => self.branch_action(action),
            None => {}
        }
        if let Some(action) = tree_action {
            self.handle_tree(action, ctx);
        }
        if open_folder_clicked {
            self.run(Command::OpenFolder, ctx, frame);
        }

        let mut editor_action = None;
        let mut close = None;
        let mut table_action = None;
        let keymap = &self.keymap;
        egui::CentralPanel::default().show(ctx, |ui| {
            if modal {
                ui.disable();
            }
            if let Some(banner) = &self.banner {
                ui.colored_label(Color32::from_rgb(240, 180, 80), banner);
            }
            let Some(workspace) = self.workspace.as_mut() else {
                ui.centered_and_justified(|ui| {
                    ui.label("Откройте папку проекта или файл: меню «Файл».");
                });
                return;
            };
            if workspace.tabs.is_empty() && workspace.tables.is_empty() {
                ui.label("Open a file from the tree. Ctrl+S saves, Ctrl+Z undoes.");
                return;
            }
            if workspace.tabs.is_empty() && workspace.data_tab.is_none() {
                workspace.data_tab = Some(0);
            }
            let names: Vec<String> = workspace
                .tabs
                .iter()
                .map(|tab| tab.buffer.file_name())
                .collect();
            let infos: Vec<TabInfo<'_>> = workspace
                .tabs
                .iter()
                .zip(&names)
                .map(|(tab, name)| TabInfo {
                    name,
                    path: tab.path(),
                    dirty: tab.buffer.is_dirty(),
                    table: false,
                })
                .chain(workspace.tables.iter().map(|table| TabInfo {
                    name: &table.name,
                    path: None,
                    dirty: table.pending() > 0,
                    table: true,
                }))
                .collect();
            let files = workspace.tabs.len();
            let shown = workspace
                .data_tab
                .map_or(workspace.active, |index| files + index);
            match show_tab_bar(
                ui,
                &infos,
                shown,
                self.settings.tab_layout,
                &mut workspace.tab_strip,
            ) {
                TabBarAction::Select(index) if index >= files => {
                    workspace.data_tab = Some(index - files);
                }
                TabBarAction::Select(index) => {
                    workspace.active = index;
                    workspace.data_tab = None;
                }
                TabBarAction::Close(index)
                    if index >= files && workspace.tables[index - files].pending() > 0 =>
                {
                    workspace.data_tab = Some(index - files);
                    self.banner = Some(format!(
                        "В таблице {} есть несохранённые изменения: сохраните их или отмените.",
                        workspace.tables[index - files].name
                    ));
                }
                TabBarAction::Close(index) if index >= files => {
                    let closed = index - files;
                    workspace.tables.remove(closed);
                    let left = workspace.tables.len();
                    workspace.data_tab = match workspace.data_tab {
                        // The shown table closed: back to the file, or to
                        // the next table when no file is open.
                        Some(open) if open == closed => {
                            (files == 0 && left > 0).then(|| closed.min(left - 1))
                        }
                        Some(open) if open > closed => Some(open - 1),
                        other => other,
                    };
                }
                TabBarAction::Close(index) => close = Some(index),
                TabBarAction::None => {}
            }
            if let Some(index) = workspace.data_tab {
                if let Some(view) = workspace.tables.get_mut(index) {
                    table_action = show_table(ui, view);
                }
                return;
            }
            // Split borrow: the find bar and the active tab are separate fields.
            let find = &mut workspace.find;
            if let Some(tab) = workspace.tabs.get_mut(workspace.active) {
                if let Some(note) = &tab.note {
                    ui.colored_label(Color32::from_rgb(220, 160, 90), note);
                }
                let underlines = tab.underlines();
                tab.update_change_marks();
                let mut editor_rect = ui.max_rect();
                if find.is_open() {
                    find.follow(&mut tab.buffer);
                }
                let marks = find.marks(tab.buffer.text_ref());
                let hit_count = marks.len();
                egui::Frame::none()
                    .fill(Color32::from_rgb(30, 30, 34))
                    .inner_margin(4.0)
                    .show(ui, |ui| {
                        editor_rect = ui.max_rect();
                        editor_action = show_editor(
                            ui,
                            &mut tab.buffer,
                            &tab.spans,
                            &underlines,
                            &marks,
                            keymap,
                            &mut tab.folding,
                            &tab.change_marks,
                        );
                    });
                if find.is_open() {
                    show_find_bar(ui.ctx(), find, &mut tab.buffer, editor_rect, hit_count);
                }
            }
        });
        if let Some(index) = close {
            self.request_close_tab(index);
        }
        match table_action {
            Some(TableAction::Save) => self.save_table(),
            Some(TableAction::ToConsole(sql)) => {
                if let Some(workspace) = self.workspace.as_mut() {
                    workspace.sql.text = sql.clone();
                }
                self.bottom = BottomTab::Sql;
                self.run_sql(sql);
            }
            None => {}
        }
        if let Some(command) = editor_action {
            self.run(command, ctx, frame);
        }

        // Typing in the editor opens or narrows the completion list.
        let generation_after = self.active_generation();
        if generation_after.is_some() && generation_after != generation_before {
            let typed: String = ctx.input(|input| {
                input
                    .events
                    .iter()
                    .filter_map(|event| match event {
                        egui::Event::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect()
            });
            self.completion_after_edit(&typed);
        }
        self.completion_follow_caret();

        let search_action = self.show_search_window(ctx);
        self.handle_search(search_action);
        // After the editor: this frame's edit is already in the buffer.
        self.schedule_analysis(ctx);
        self.sync_lsp();
        if let Some((manual, trigger)) = self.completion_wanted.take() {
            self.request_completion(manual, trigger);
        }
        self.update_hover(ctx, modal);
        let caret = editor_view::caret_rect(ctx);
        if let (Some(completion), Some(caret)) = (self.completion.as_mut(), caret) {
            let anchor = caret.left_bottom() + egui::vec2(0.0, 2.0);
            if show_popup(ctx, completion, anchor) == PopupAction::Accept {
                self.accept_completion();
            }
        }
        // Mouse side buttons, as in a browser and in PhpStorm.
        let (mouse_back, mouse_forward) = ctx.input(|input| {
            (
                input.pointer.button_pressed(egui::PointerButton::Extra1),
                input.pointer.button_pressed(egui::PointerButton::Extra2),
            )
        });
        if mouse_back {
            self.go_history(false);
        } else if mouse_forward {
            self.go_history(true);
        }
        let place = self.current_place();
        self.history
            .observe(place, std::mem::take(&mut self.jumped));
        if std::mem::take(&mut self.focus_requested) {
            focus_editor(ctx);
        }
        if let Some((_, since)) = &self.notice {
            let left = std::time::Duration::from_secs(4).saturating_sub(since.elapsed());
            if left.is_zero() {
                self.notice = None;
            } else {
                ctx.request_repaint_after(left);
            }
        }
        self.show_settings_window(ctx);
        if let Some(view) = self.diff.as_mut() {
            match show_diff(ctx, view) {
                DiffAction::None => {}
                DiffAction::Close => self.diff = None,
                DiffAction::OpenFile(path) => {
                    self.diff = None;
                    let file = path.canonicalize().unwrap_or(path);
                    self.open_file(file);
                    self.focus_requested = true;
                }
            }
        }
        self.show_palette_window(ctx, frame);
        self.show_artisan_window(ctx);
        self.show_goto_window(ctx);
        self.show_recent_window(ctx);
        self.show_file_dialog_window(ctx);
        self.show_confirm(ctx);
        self.note_recent();
        self.autosave_session();
    }

    /// Last chance to write the session: carets included.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_session();
    }
}

impl Workspace {
    /// Every breakpoint: those of open tabs as they are now, and those
    /// kept for closed files. Sorted by file, then line.
    fn all_breakpoints(&self) -> Vec<(PathBuf, usize)> {
        let mut map = self.breakpoints.clone();
        for tab in &self.tabs {
            if let Some(path) = tab.path() {
                map.insert(path.to_path_buf(), tab.buffer.breakpoints().clone());
            }
        }
        map.into_iter()
            .flat_map(|(path, lines)| lines.into_iter().map(move |line| (path.clone(), line)))
            .collect()
    }

    /// Re-reads open tree folders and the file index after a file operation,
    /// without waiting for the folder watch.
    fn refresh_files(&mut self) {
        if !self.folder {
            return;
        }
        if let Err(err) = self.tree.reload_open_dirs() {
            eprintln!("tree reload: {err}");
        }
        self.index.rebuild();
    }

    /// Expands every folder from the root down to `dir`, so `dir` is visible.
    fn expand_to(&mut self, dir: &Path) {
        let Ok(relative) = dir.strip_prefix(&self.root) else {
            return;
        };
        let mut current = self.root.clone();
        for part in relative.components() {
            current.push(part);
            let _ = self.tree.expand(&current);
        }
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    /// Index of the tab showing `path`, if one is open.
    fn tab_index(&self, path: &Path) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| tab.path().is_some_and(|tab_path| same_file(tab_path, path)))
    }

    /// Closes tab `index` and keeps the same tab focused when it can.
    ///
    /// Closing a tab left of the active one shifts the active index down,
    /// so the focus does not jump to a neighbour.
    fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(index);
        // Its breakpoints stay for the next time the file opens.
        if let Some(path) = tab.path() {
            let lines = tab.buffer.breakpoints().clone();
            if lines.is_empty() {
                self.breakpoints.remove(path);
            } else {
                self.breakpoints.insert(path.to_path_buf(), lines);
            }
        }
        self.active = active_after_close(self.active, index, self.tabs.len());
    }

    /// Opens `root`, its top-level tree, a directory watch, and a shell.
    /// `Err` is only a missing or unreadable folder. A failed watch or PTY is kept as a warning.
    fn open(root: PathBuf, wake: Waker) -> Result<Self, String> {
        if !root.is_dir() {
            return Err(format!("{} is not a folder", root.display()));
        }
        let tree = FileTree::load(&root).map_err(|err| err.to_string())?;
        let (watch, watch_warning) = match DirWatch::open(&root, wake.clone()) {
            Ok(watch) => (Some(watch), None),
            Err(err) => (None, Some(format!("file watch off: {err}"))),
        };
        let pty = PtySession::spawn_shell(&root, wake.clone());
        let index = FileIndex::build(root.clone(), wake.clone());
        let git = crate::git::GitWatch::new(root.clone(), wake.clone());
        let bases = BaseLoader::new(wake.clone());
        Ok(Self {
            root,
            folder: true,
            tree,
            watch,
            watch_warning,
            tabs: Vec::new(),
            active: 0,
            search: None,
            find: FindBar::default(),
            pty,
            term: vt100::Parser::new(24, 80, 1_000),
            term_scroll: 0,
            wake,
            tab_strip: TabStrip::default(),
            index,
            recent: Vec::new(),
            breakpoints: Default::default(),
            git: Some(git),
            bases: Some(bases),
            commit_form: CommitForm::default(),
            commit_job: None,
            git_log: GitLogPanel::new(),
            db: None,
            db_form: None,
            db_filter: String::new(),
            sql: SqlConsole::default(),
            tables: Vec::new(),
            data_tab: None,
            servers: Servers::default(),
        })
    }
}

impl Workspace {
    /// A window for single files: no tree, no index, no watch, no server.
    fn loose(dir: PathBuf, wake: Waker) -> Self {
        Self {
            tree: FileTree::empty(&dir),
            index: FileIndex::empty(dir.clone(), wake.clone()),
            pty: PtySession::spawn_shell(&dir, wake.clone()),
            root: dir,
            folder: false,
            watch: None,
            watch_warning: None,
            tabs: Vec::new(),
            active: 0,
            search: None,
            find: FindBar::default(),
            term: vt100::Parser::new(24, 80, 1_000),
            term_scroll: 0,
            wake,
            tab_strip: TabStrip::default(),
            recent: Vec::new(),
            breakpoints: Default::default(),
            servers: Servers::default(),
            git: None,
            bases: None,
            commit_form: CommitForm::default(),
            commit_job: None,
            git_log: GitLogPanel::new(),
            db: None,
            db_form: None,
            db_filter: String::new(),
            sql: SqlConsole::default(),
            tables: Vec::new(),
            data_tab: None,
        }
    }
}

fn restart_shell(workspace: &mut Workspace) {
    let (rows, cols) = workspace.term.screen().size();
    workspace.pty = PtySession::spawn_shell(&workspace.root, workspace.wake.clone());
    workspace.term = vt100::Parser::new(rows.max(4), cols.max(20), 1_000);
    workspace.term_scroll = 0;
}

fn status_line(workspace: Option<&Workspace>) -> String {
    let Some(workspace) = workspace else {
        return "No folder open".to_string();
    };
    let Some(tab) = workspace.tabs.get(workspace.active) else {
        return workspace.root.display().to_string();
    };
    let (line, column) = tab.buffer.line_col();
    let saved = if tab.buffer.is_dirty() {
        "modified"
    } else {
        "saved"
    };
    let mode = if tab.buffer.overwrite() {
        "Overwrite"
    } else {
        "Insert"
    };
    let carets = match tab.buffer.carets().len() {
        1 => String::new(),
        count => format!("    курсоров: {count}"),
    };
    format!(
        "{}    Ln {line}, Col {column}{carets}    {}    {mode}    {saved}",
        tab.buffer.file_name(),
        tab.ending.label(),
    )
}

/// The language of the active file as a button; a click lists every
/// language, as VS Code's «Select Language Mode». Returns the pick.
fn language_picker(ui: &mut egui::Ui, current: &FileLanguage) -> Option<FileLanguage> {
    let button = ui
        .add(egui::Button::new(current.label()).frame(false))
        .on_hover_text("Язык файла: щёлкните, чтобы сменить");
    let popup = ui.make_persistent_id("language-picker");
    if button.clicked() {
        ui.memory_mut(|memory| memory.toggle_popup(popup));
    }
    let mut picked = None;
    egui::popup_above_or_below_widget(
        ui,
        popup,
        &button,
        egui::AboveOrBelow::Above,
        egui::PopupCloseBehavior::CloseOnClick,
        |ui| {
            ui.set_min_width(200.0);
            egui::ScrollArea::vertical()
                .max_height(420.0)
                .show(ui, |ui| {
                    for language in FileLanguage::all() {
                        let chosen = language == *current;
                        if ui.selectable_label(chosen, language.label()).clicked() {
                            picked = Some(language);
                        }
                    }
                });
        },
    );
    picked
}

/// Reads every open file without unsaved edits again when the disk has
/// another text (a checkout, a pull, another editor). Tabs with edits keep
/// them; a file gone from disk keeps its tab and says so.
fn reload_clean_tabs(workspace: &mut Workspace) {
    for tab in &mut workspace.tabs {
        if tab.buffer.is_dirty() {
            continue;
        }
        let Some(path) = tab.path().map(Path::to_path_buf) else {
            continue;
        };
        match read_text(&path) {
            Ok(loaded) => {
                if loaded.text != tab.buffer.text_ref() {
                    tab.buffer.set_text(&loaded.text);
                    tab.ending = loaded.ending;
                    tab.note = None;
                }
                tab.base_wanted = true;
            }
            Err(_) if !path.exists() => {
                tab.note = Some("Файла больше нет на диске.".to_string());
            }
            Err(_) => {}
        }
    }
}

/// Character index of an LSP position in `buffer`.
fn lsp_index(buffer: &Buffer, position: (u32, u32), encoding: Encoding) -> usize {
    let line = (position.0 as usize).min(buffer.line_count().saturating_sub(1));
    let (from, to) = buffer.line_bytes(line);
    let byte = from + character_to_byte(&buffer.text_ref()[from..to], position.1, encoding);
    buffer.byte_to_char(byte)
}

/// Letters, digits, `_` and `$`: what a completion word is made of.
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '$'
}

/// Where the word that ends at `cursor` starts.
fn word_start(buffer: &Buffer, cursor: usize) -> usize {
    let line_start = buffer.line_start(buffer.line_of(cursor));
    let from = buffer.char_to_byte(line_start);
    let to = buffer.char_to_byte(cursor);
    let before = &buffer.text_ref()[from..to];
    let word = before
        .chars()
        .rev()
        .take_while(|&ch| is_word_char(ch))
        .count();
    cursor - word
}

/// Problems of every open tab, in tab order, for the «Ошибки» tab.
fn problem_list(workspace: &Workspace) -> Vec<FileProblems> {
    workspace
        .tabs
        .iter()
        .enumerate()
        .map(|(index, tab)| {
            let folder = tab
                .path()
                .and_then(Path::parent)
                .map(|dir| match dir.strip_prefix(&workspace.root) {
                    Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
                    Err(_) => crate::fs::pretty_path(dir),
                })
                .unwrap_or_default();
            FileProblems {
                tab: index,
                name: tab.buffer.file_name(),
                folder,
                rows: tab.problems(),
            }
        })
        .collect()
}

/// "PHP: PHPantom — работает" and friends for the active tab's language;
/// empty for plain text.
fn server_status(workspace: &Workspace) -> String {
    let Some(tab) = workspace.active_tab() else {
        return String::new();
    };
    if request_for(&tab.language).is_none() {
        return String::new();
    }
    if !workspace.folder {
        return format!("{}: без сервера", tab.language.label());
    }
    workspace
        .servers
        .for_language(&tab.language)
        .map(|server| server.status())
        .unwrap_or_default()
}

/// Why the active tab's language has no server, for the status tooltip.
fn server_note(workspace: &Workspace) -> Option<&str> {
    let tab = workspace.active_tab()?;
    request_for(&tab.language)?;
    if !workspace.folder {
        return Some(
            "Папка не открыта: языковые серверы работают в проекте («Файл → Открыть папку»).",
        );
    }
    workspace.servers.for_language(&tab.language)?.note()
}

/// A server diagnostic as an underline in bytes of the current text, with
/// its message prefixed by the 1-based line number.
fn lsp_problem(buffer: &Buffer, item: &LspDiagnostic, encoding: Encoding) -> (Underline, String) {
    let last_line = buffer.line_count().saturating_sub(1);
    let at = |(line, character): (u32, u32)| {
        let line = (line as usize).min(last_line);
        let (start, end) = buffer.line_bytes(line);
        start + character_to_byte(&buffer.text_ref()[start..end], character, encoding)
    };
    let start = at(item.start);
    let end = at(item.end).max(start);
    let severity = match item.severity {
        1 => Severity::Error,
        2 => Severity::Warning,
        _ => Severity::Hint,
    };
    (
        Underline {
            start,
            end,
            severity,
        },
        item.message.clone(),
    )
}

/// Status line under the folder search box.
fn search_summary(files: usize, skipped_large: usize, stopped_early: bool) -> String {
    let mut message = if files == 0 {
        "Ничего не найдено.".to_string()
    } else {
        format!("Найдено файлов: {files}.")
    };
    if skipped_large > 0 {
        message.push_str(&format!(" Пропущено больших файлов: {skipped_large}."));
    }
    if stopped_early {
        message.push_str(" Поиск остановлен: слишком много файлов.");
    }
    message
}

/// Active tab index after tab `closed` is removed, leaving `remaining` tabs.
fn active_after_close(active: usize, closed: usize, remaining: usize) -> usize {
    if closed < active || active >= remaining {
        active.saturating_sub(1)
    } else {
        active
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_changed_middle_is_replaced() {
        assert_eq!(super::changed_part("abc", "abc"), None);
        assert_eq!(super::changed_part("a  b\nc", "a b\nc"), Some((2, 3, "")));
        assert_eq!(super::changed_part("x", "xy"), Some((1, 1, "y")));
        // Never inside a character: «я» and «ю» share their first byte.
        assert_eq!(super::changed_part("я", "ю"), Some((0, 2, "ю")));
    }

    use super::{active_after_close, moved_path, search_summary};
    use std::path::{Path, PathBuf};

    #[test]
    fn replace_on_disk_keeps_crlf_and_counts() {
        let path =
            std::env::temp_dir().join(format!("rust-ide-replace-{}.php", std::process::id()));
        std::fs::write(&path, "$old = 1;\r\necho $old;\r\n").unwrap();
        assert_eq!(super::replace_on_disk(&path, "$old", "$new"), Ok(2));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "$new = 1;\r\necho $new;\r\n"
        );
        assert_eq!(super::replace_on_disk(&path, "$old", "$new"), Ok(0));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn renaming_a_folder_moves_the_paths_inside_it() {
        let (from, to) = (Path::new("/p/app/Http"), Path::new("/p/app/Web"));
        assert_eq!(
            moved_path(from, from, to),
            Some(PathBuf::from("/p/app/Web"))
        );
        assert_eq!(
            moved_path(Path::new("/p/app/Http/Kernel.php"), from, to),
            Some(PathBuf::from("/p/app/Web/Kernel.php"))
        );
        // A sibling whose name only starts the same is not inside.
        assert_eq!(
            moved_path(Path::new("/p/app/HttpClient.php"), from, to),
            None
        );
    }

    #[test]
    fn closing_a_tab_keeps_focus_on_the_same_file() {
        // Tabs a b [c] d: closing b keeps c focused, now at index 1.
        assert_eq!(active_after_close(2, 1, 3), 1);
        // Closing d (right of c) leaves c where it was.
        assert_eq!(active_after_close(2, 3, 3), 2);
        // Closing the active last tab moves focus to its left neighbour.
        assert_eq!(active_after_close(3, 3, 3), 2);
        // Closing the active middle tab focuses the tab that slid into its place.
        assert_eq!(active_after_close(1, 1, 3), 1);
        // Closing the only tab.
        assert_eq!(active_after_close(0, 0, 0), 0);
    }

    #[test]
    fn search_summary_mentions_limits() {
        assert_eq!(search_summary(0, 0, false), "Ничего не найдено.");
        assert_eq!(
            search_summary(2, 1, true),
            "Найдено файлов: 2. Пропущено больших файлов: 1. Поиск остановлен: слишком много файлов."
        );
    }
}
