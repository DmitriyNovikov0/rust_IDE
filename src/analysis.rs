//! Background coloring and syntax checks.
//!
//! Two worker threads: one colors, one checks. Coloring is fast and runs
//! after every edit; checking may start `php -l`, so it gets its own thread
//! and never delays colors. The window sends a [`Job`] and picks up a
//! [`Done`] on a later frame; nothing here blocks typing.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use crate::highlight::{
    BladeHighlighter, Highlighter, Issue, LanguageId, PhpHighlighter, QueryHighlighter, Span,
};
use crate::languages::FileLanguage;
use crate::plugin::PluginHost;
use crate::Waker;

/// One request: this text, at this buffer generation, for this file.
pub struct Job {
    pub path: PathBuf,
    pub generation: u64,
    pub language: FileLanguage,
    pub text: String,
}

/// What a worker found. `generation` says which edit it belongs to.
pub struct Done {
    pub path: PathBuf,
    pub generation: u64,
    pub outcome: Outcome,
}

pub enum Outcome {
    /// Spans sorted by start, plus a note when no highlighter could run.
    Colors(Vec<Span>, Option<String>),
    Check(Vec<Issue>),
}

/// Built-in highlighters, used when no plugin colors the file.
/// `Err` keeps the load error to show as the tab's note.
pub struct Builtin {
    pub php: Result<PhpHighlighter, String>,
    pub blade: Result<BladeHighlighter, String>,
    /// Package highlighters by package id, built on first use.
    pub packages: HashMap<String, Result<QueryHighlighter, String>>,
}

impl Builtin {
    pub fn new(
        php: Result<PhpHighlighter, String>,
        blade: Result<BladeHighlighter, String>,
    ) -> Self {
        Self {
            php,
            blade,
            packages: HashMap::new(),
        }
    }
}

pub struct Analyzer {
    colors: Sender<Job>,
    checks: Sender<Job>,
    done: Receiver<Done>,
}

impl Analyzer {
    /// Starts both workers. `wake` repaints the window when a result is ready.
    ///
    /// The highlighters move into the coloring thread; the plugin host is
    /// shared, because the window also asks it for comment tokens.
    pub fn start(plugins: Arc<PluginHost>, mut builtin: Builtin, wake: Waker) -> Self {
        let (done_tx, done) = mpsc::channel();

        let color_plugins = Arc::clone(&plugins);
        let colors = spawn_worker("highlight", done_tx.clone(), wake.clone(), move |job| {
            let (spans, note) = match color_plugins.highlight(&job.text, &job.path) {
                Some(spans) => (spans, None),
                None => match builtin_highlight(&job.language, &job.text, &mut builtin) {
                    Ok(spans) => (spans, None),
                    Err(err) => (Vec::new(), Some(err)),
                },
            };
            Outcome::Colors(spans, note)
        });

        let checks = spawn_worker("syntax-check", done_tx, wake, move |job| {
            Outcome::Check(plugins.check_syntax(&job.text, &job.path))
        });

        Self {
            colors,
            checks,
            done,
        }
    }

    pub fn color(&self, job: Job) {
        let _ = self.colors.send(job);
    }

    pub fn check(&self, job: Job) {
        let _ = self.checks.send(job);
    }

    /// Results that arrived since the last frame.
    pub fn poll(&self) -> impl Iterator<Item = Done> + '_ {
        self.done.try_iter()
    }
}

/// A thread that runs `work` on each job, newest first per file.
///
/// Jobs that pile up while one runs are collapsed: only the latest job for
/// each path is kept, so fast typing costs one run, not one per keystroke.
fn spawn_worker(
    name: &str,
    done: Sender<Done>,
    wake: Waker,
    mut work: impl FnMut(&Job) -> Outcome + Send + 'static,
) -> Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let mut queue: VecDeque<Job> = VecDeque::new();
            loop {
                if queue.is_empty() {
                    match rx.recv() {
                        Ok(job) => queue.push_back(job),
                        Err(_) => return,
                    }
                }
                for job in rx.try_iter() {
                    queue.retain(|queued| queued.path != job.path);
                    queue.push_back(job);
                }
                let Some(job) = queue.pop_front() else {
                    continue;
                };
                let outcome = work(&job);
                let result = Done {
                    path: job.path,
                    generation: job.generation,
                    outcome,
                };
                if done.send(result).is_err() {
                    return;
                }
                wake();
            }
        })
        .expect("spawn analysis thread");
    tx
}

fn builtin_highlight(
    language: &FileLanguage,
    text: &str,
    builtin: &mut Builtin,
) -> Result<Vec<Span>, String> {
    let language = match language {
        FileLanguage::Builtin(id) => *id,
        FileLanguage::Package(package) => {
            let engine =
                builtin
                    .packages
                    .entry(package.id.clone())
                    .or_insert_with(|| match &package.language {
                        Some(grammar) => QueryHighlighter::new(grammar, &package.highlights)
                            .map_err(|err| format!("{}: {err}", package.name)),
                        None => Err(package
                            .grammar_error
                            .clone()
                            .unwrap_or_else(|| "грамматика не загружена".into())),
                    });
            return match engine {
                Ok(engine) => engine.highlight(text).map_err(|err| err.to_string()),
                Err(err) => Err(err.clone()),
            };
        }
    };
    match language {
        LanguageId::Plain => Ok(Vec::new()),
        LanguageId::Php => match &mut builtin.php {
            Ok(engine) => engine.highlight(text).map_err(|err| err.to_string()),
            Err(err) => Err(err.clone()),
        },
        LanguageId::Blade => match &mut builtin.blade {
            Ok(engine) => engine.highlight(text).map_err(|err| err.to_string()),
            Err(err) => Err(err.clone()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{Analyzer, Builtin, Job, Outcome};
    use crate::highlight::{BladeHighlighter, LanguageId, PhpHighlighter};
    use crate::languages::FileLanguage;
    use crate::plugin::PluginHost;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn colors_arrive_from_the_worker() {
        let builtin = Builtin::new(
            PhpHighlighter::new().map_err(|err| err.to_string()),
            BladeHighlighter::new().map_err(|err| err.to_string()),
        );
        let analyzer = Analyzer::start(Arc::new(PluginHost::default()), builtin, Arc::new(|| {}));
        for generation in 0..5 {
            analyzer.color(Job {
                path: PathBuf::from("a.php"),
                generation,
                language: FileLanguage::Builtin(LanguageId::Php),
                text: "<?php\n// note\n$a = 1;\n".to_string(),
            });
        }
        let start = Instant::now();
        let mut latest = None;
        while start.elapsed() < Duration::from_secs(5) && latest != Some(4) {
            for done in analyzer.poll() {
                let Outcome::Colors(spans, note) = done.outcome else {
                    panic!("check result from the color worker");
                };
                assert!(note.is_none(), "{note:?}");
                assert!(!spans.is_empty());
                latest = Some(done.generation);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(latest, Some(4), "the newest generation must be colored");
    }
}
