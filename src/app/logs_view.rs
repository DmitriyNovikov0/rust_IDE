//! The «Логи» tab: Laravel's `storage/logs`, read by the `laravel_log`
//! module. Level chips with counts, a search, the entries newest first,
//! and the chosen entry on the right: overview, stack trace, context and
//! raw text. A file in the trace opens in the editor.

use std::collections::HashMap;
use std::path::PathBuf;

use egui::{Color32, RichText, Sense, TextEdit};
use egui_extras::{Column, TableBuilder};
use serde_json::{json, Value};

use crate::module::Module;

pub const LEVELS: [&str; 8] = [
    "EMERGENCY",
    "ALERT",
    "CRITICAL",
    "ERROR",
    "WARNING",
    "NOTICE",
    "INFO",
    "DEBUG",
];
/// EMERGENCY..ERROR: what «Ошибки» shows.
const ERROR_LEVELS: usize = 4;

pub fn level_color(level: usize) -> Color32 {
    match level {
        0..=3 => Color32::from_rgb(235, 95, 105),
        4 => Color32::from_rgb(230, 170, 60),
        5 => Color32::from_rgb(80, 200, 210),
        6 => Color32::from_rgb(100, 150, 240),
        _ => Color32::from_rgb(150, 150, 160),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub time: String,
    pub level: usize,
    pub exception: String,
    pub message: String,
    pub source: String,
}

impl Row {
    fn from_json(value: &Value) -> Self {
        let text = |key: &str| value[key].as_str().unwrap_or_default().to_string();
        Self {
            time: text("time"),
            level: value["level"].as_u64().unwrap_or(6) as usize,
            exception: text("exception"),
            message: text("message"),
            source: text("source"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub file: String,
    pub line: u32,
    pub call: String,
    pub vendor: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Detail {
    pub id: u64,
    pub time: String,
    pub env: String,
    pub level: usize,
    pub exception: String,
    pub message: String,
    pub location: Option<(String, u32)>,
    pub frames: Vec<Frame>,
    pub context: String,
    pub raw: String,
    pub source: String,
    /// The log file and the entry's line in it (from 1).
    pub log_path: PathBuf,
    pub log_line: u32,
}

impl Detail {
    fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value[key].as_str().unwrap_or_default().to_string();
        Some(Self {
            id: value["id"].as_u64()?,
            time: text("time"),
            env: text("env"),
            level: value["level"].as_u64().unwrap_or(6) as usize,
            exception: text("exception"),
            message: text("message"),
            location: value["location"].as_array().and_then(|pair| {
                Some((
                    pair.first()?.as_str()?.to_string(),
                    pair.get(1)?.as_u64()? as u32,
                ))
            }),
            frames: value["frames"]
                .as_array()
                .map(|frames| {
                    frames
                        .iter()
                        .map(|frame| Frame {
                            file: frame["file"].as_str().unwrap_or_default().to_string(),
                            line: frame["line"].as_u64().unwrap_or(0) as u32,
                            call: frame["call"].as_str().unwrap_or_default().to_string(),
                            vendor: frame["vendor"].as_bool().unwrap_or(false),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            context: text("context"),
            raw: text("raw"),
            source: text("source"),
            log_path: PathBuf::from(text("path")),
            log_line: value["line"].as_u64().unwrap_or(1) as u32,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum DetailTab {
    #[default]
    Overview,
    Trace,
    Context,
    Raw,
}

/// The three views of the tab, as in Laravel Log Analyzer.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum LogsView {
    #[default]
    Journal,
    Groups,
    Stats,
}

/// One repeating error.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupRow {
    pub key: String,
    pub count: u64,
    pub level: usize,
    pub exception: String,
    pub message: String,
    pub first: String,
    pub last: String,
    pub latest: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub levels: [u64; 8],
    /// Day and counts by level.
    pub days: Vec<(String, [u64; 8])>,
    pub exceptions: Vec<(String, u64)>,
    pub files: Vec<(String, u64)>,
}

impl Stats {
    fn from_json(value: &Value) -> Self {
        let levels = |value: &Value| -> [u64; 8] {
            std::array::from_fn(|level| value[level].as_u64().unwrap_or(0))
        };
        let top = |key: &str| -> Vec<(String, u64)> {
            value[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| {
                    (
                        item["name"].as_str().unwrap_or_default().to_string(),
                        item["count"].as_u64().unwrap_or(0),
                    )
                })
                .collect()
        };
        Self {
            levels: levels(&value["levels"]),
            days: value["days"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|day| {
                    (
                        day["day"].as_str().unwrap_or_default().to_string(),
                        levels(&day["levels"]),
                    )
                })
                .collect(),
            exceptions: top("exceptions"),
            files: top("files"),
        }
    }
}

#[derive(Default)]
pub struct LogsPanel {
    pub view: LogsView,
    /// Search with a regular expression (`.*`), and match case (`Aa`).
    pub regex: bool,
    pub case: bool,
    /// Only entries between `from` and `to` (time text; a day covers itself).
    pub period: bool,
    pub from: String,
    pub to: String,
    /// The oldest and newest entry, to fill the period in.
    pub first: String,
    pub last: String,
    /// Only one group's entries: its key and a label for the chip.
    pub group: Option<(String, String)>,
    pub groups: Vec<GroupRow>,
    pub selected_group: Option<String>,
    pub stats: Stats,
    /// A bad regular expression, shown in place of results.
    pub error: Option<String>,
    pub module: Option<Module>,
    /// The project the module reads; another project starts afresh.
    pub root: PathBuf,
    /// Shown levels.
    pub levels: [bool; 8],
    pub text: String,
    /// One log file, or all when empty.
    pub file: String,
    pub files: Vec<String>,
    /// Matching entries, newest first.
    pub ids: Vec<u64>,
    pub counts: [u64; 8],
    pub total: u64,
    rows: HashMap<u64, Row>,
    pub selected: Option<u64>,
    pub detail: Option<Detail>,
    pub tab: DetailTab,
    pub hide_vendor: bool,
    /// The filters or the files changed: ask again.
    pub dirty: bool,
    pub status: String,
}

/// What the window does for the panel.
pub enum LogsAction {
    /// Open a file (as written in the log) at a line from 1.
    Open(String, u32),
    /// Open the log file itself at the entry.
    OpenLog(PathBuf, u32),
}

impl LogsPanel {
    pub fn new() -> Self {
        Self {
            levels: [true; 8],
            dirty: true,
            ..Self::default()
        }
    }

    /// Reads the module's news and answers the filters.
    pub fn update(&mut self) {
        let Some(module) = self.module.as_ref() else {
            return;
        };
        for event in module.poll() {
            match event["type"].as_str().unwrap_or_default() {
                "loaded" => {
                    self.status = format!(
                        "Записей: {} • разбор {} мс",
                        event["entries"].as_u64().unwrap_or(0),
                        event["ms"].as_u64().unwrap_or(0)
                    );
                    self.dirty = true;
                }
                "updated" => self.dirty = true,
                "error" => self.status = event["message"].as_str().unwrap_or_default().to_string(),
                _ => {}
            }
        }
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let filter = self.filter();
        let answer = module.request(&with_cmd(&filter, "query"));
        self.error = answer["error"].as_str().map(str::to_string);
        if self.error.is_some() {
            self.ids.clear();
            self.groups.clear();
            self.stats = Stats::default();
            return;
        }
        let text = |key: &str| answer[key].as_str().unwrap_or_default().to_string();
        self.first = text("first");
        self.last = text("last");
        // Groups are counted for the tab title, whichever view is open.
        let list = module.request(&with_cmd(&filter, "groups"));
        self.groups = list
            .as_array()
            .into_iter()
            .flatten()
            .map(|group| GroupRow {
                key: group["key"].as_str().unwrap_or_default().to_string(),
                count: group["count"].as_u64().unwrap_or(0),
                level: group["level"].as_u64().unwrap_or(6) as usize,
                exception: group["exception"].as_str().unwrap_or_default().to_string(),
                message: group["message"].as_str().unwrap_or_default().to_string(),
                first: group["first"].as_str().unwrap_or_default().to_string(),
                last: group["last"].as_str().unwrap_or_default().to_string(),
                latest: group["latest"].as_u64().unwrap_or(0),
            })
            .collect();
        if self.view == LogsView::Stats {
            self.stats = Stats::from_json(&module.request(&with_cmd(&filter, "stats")));
        }
        self.ids = answer["ids"]
            .as_array()
            .map(|ids| ids.iter().filter_map(Value::as_u64).collect())
            .unwrap_or_default();
        for (level, count) in answer["counts"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .take(8)
        {
            self.counts[level] = count.as_u64().unwrap_or(0);
        }
        self.total = answer["total"].as_u64().unwrap_or(0);
        self.files = answer["files"]
            .as_array()
            .map(|files| {
                files
                    .iter()
                    .filter_map(|file| file.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        // Re-read entries got new ids; old rows are not shown again.
        let shown: std::collections::HashSet<u64> = self.ids.iter().copied().collect();
        self.rows.retain(|id, _| shown.contains(id));
    }

    /// The filters as the module reads them.
    fn filter(&self) -> Value {
        let levels: Vec<usize> = (0..LEVELS.len())
            .filter(|&level| self.levels[level])
            .collect();
        let (from, to) = if self.period {
            (self.from.trim(), self.to.trim())
        } else {
            ("", "")
        };
        json!({
            "levels": levels,
            "text": self.text.trim(),
            "regex": self.regex,
            "case": self.case,
            "file": self.file,
            "from": from,
            "to": to,
            "group": self.group.as_ref().map(|(key, _)| key.as_str()).unwrap_or_default(),
        })
    }

    fn load_rows(&mut self, wanted: &[u64]) {
        let Some(module) = self.module.as_ref() else {
            return;
        };
        let answer = module.request(&json!({"cmd": "rows", "ids": wanted}));
        for value in answer.as_array().into_iter().flatten() {
            if let Some(id) = value["id"].as_u64() {
                self.rows.insert(id, Row::from_json(value));
            }
        }
    }

    fn select(&mut self, id: u64) {
        self.selected = Some(id);
        self.detail = self.module.as_ref().and_then(|module| {
            Detail::from_json(&module.request(&json!({"cmd": "detail", "id": id})))
        });
        if self
            .detail
            .as_ref()
            .is_some_and(|detail| detail.frames.is_empty())
            && self.tab == DetailTab::Trace
        {
            self.tab = DetailTab::Overview;
        }
    }
}

fn with_cmd(filter: &Value, cmd: &str) -> Value {
    let mut request = filter.clone();
    request["cmd"] = json!(cmd);
    request
}

pub fn show_logs(ui: &mut egui::Ui, panel: &mut LogsPanel) -> Option<LogsAction> {
    let mut action = None;
    ui.set_min_height(ui.available_height());
    filters(ui, panel);
    ui.horizontal(|ui| {
        let views = [
            (
                LogsView::Journal,
                format!("Журнал событий ({})", panel.ids.len()),
            ),
            (
                LogsView::Groups,
                format!("Группы ошибок ({})", panel.groups.len()),
            ),
            (LogsView::Stats, "Статистика и графики".to_string()),
        ];
        for (view, title) in views {
            if ui.selectable_label(panel.view == view, title).clicked() && panel.view != view {
                panel.view = view;
                panel.dirty = true;
            }
        }
        if let Some((_, label)) = panel.group.clone() {
            ui.separator();
            if ui
                .button(
                    RichText::new(format!("Группа: {label}  ×"))
                        .color(Color32::from_rgb(230, 110, 160)),
                )
                .on_hover_text("Показать все записи")
                .clicked()
            {
                panel.group = None;
                panel.dirty = true;
            }
        }
    });
    ui.separator();
    if let Some(error) = &panel.error {
        ui.colored_label(Color32::from_rgb(235, 95, 105), error);
        return None;
    }
    if panel.view == LogsView::Stats {
        return stats_view(ui, panel);
    }
    let height = ui.available_height();
    let width = ui.available_width();
    let column = egui::Layout::top_down(egui::Align::LEFT);
    ui.horizontal_top(|ui| {
        let left = width * 0.58;
        ui.allocate_ui_with_layout(egui::vec2(left, height), column, |ui| {
            ui.set_min_size(egui::vec2(left, height));
            ui.set_max_width(left);
            if panel.view == LogsView::Groups {
                groups_table(ui, panel);
            } else {
                table(ui, panel);
            }
        });
        ui.separator();
        let right = ui.available_width();
        ui.allocate_ui_with_layout(egui::vec2(right, height), column, |ui| {
            ui.set_min_size(egui::vec2(right, height));
            action = detail(ui, panel);
        });
    });
    action
}

fn filters(ui: &mut egui::Ui, panel: &mut LogsPanel) {
    ui.horizontal_wrapped(|ui| {
        let search = ui.add(
            TextEdit::singleline(&mut panel.text)
                .hint_text("Поиск по сообщению, исключению, файлу, stack trace…")
                .desired_width(320.0),
        );
        if search.changed() {
            panel.dirty = true;
        }
        let toggle = |ui: &mut egui::Ui, on: &mut bool, label: &str, hint: &str| {
            let clicked = ui
                .add(egui::Button::new(RichText::new(label).monospace()).selected(*on))
                .on_hover_text(hint)
                .clicked();
            if clicked {
                *on = !*on;
            }
            clicked
        };
        if toggle(ui, &mut panel.regex, ".*", "Регулярное выражение")
            | toggle(ui, &mut panel.case, "Aa", "Учитывать регистр")
        {
            panel.dirty = true;
        }
        for (level, name) in LEVELS.iter().enumerate() {
            let count = panel.counts[level];
            let label = if count > 0 {
                format!("{name} ({count})")
            } else {
                (*name).to_string()
            };
            let color = if panel.levels[level] {
                level_color(level)
            } else {
                Color32::from_gray(90)
            };
            let chip = ui.add(
                egui::Button::new(RichText::new(label).color(color).small())
                    .selected(panel.levels[level]),
            );
            if chip.clicked() {
                panel.levels[level] = !panel.levels[level];
                panel.dirty = true;
            }
        }
        if ui.small_button("Ошибки").clicked() {
            panel.levels = std::array::from_fn(|level| level < ERROR_LEVELS);
            panel.dirty = true;
        }
        if ui.small_button("Все").clicked() {
            panel.levels = [true; 8];
            panel.dirty = true;
        }
        if ui
            .small_button("Перечитать")
            .on_hover_text("Прочитать логи заново")
            .clicked()
        {
            if let Some(module) = panel.module.as_ref() {
                module.command(&json!({"cmd": "reload"}));
                panel.dirty = true;
            }
        }
        if panel.files.len() > 1 {
            let current = if panel.file.is_empty() {
                "Все файлы".to_string()
            } else {
                panel.file.clone()
            };
            egui::ComboBox::from_id_salt("log-file")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(panel.file.is_empty(), "Все файлы")
                        .clicked()
                    {
                        panel.file.clear();
                        panel.dirty = true;
                    }
                    for name in panel.files.clone() {
                        if ui.selectable_label(panel.file == name, &name).clicked() {
                            panel.file = name;
                            panel.dirty = true;
                        }
                    }
                });
        }
        if ui.checkbox(&mut panel.period, "Период:").changed() {
            if panel.period && panel.from.is_empty() {
                panel.from = panel.first.clone();
                panel.to = panel.last.clone();
            }
            panel.dirty = true;
        }
        if panel.period {
            let from = ui.add(
                TextEdit::singleline(&mut panel.from)
                    .desired_width(140.0)
                    .hint_text("2026-10-09"),
            );
            ui.label("—");
            let to = ui.add(
                TextEdit::singleline(&mut panel.to)
                    .desired_width(140.0)
                    .hint_text("2026-11-27 15:40"),
            );
            if from.changed() || to.changed() {
                panel.dirty = true;
            }
        }
        ui.label(
            RichText::new(format!(
                "Показано {} из {} • {}",
                panel.ids.len(),
                panel.total,
                panel.status
            ))
            .color(Color32::GRAY)
            .small(),
        );
    });
}

fn table(ui: &mut egui::Ui, panel: &mut LogsPanel) {
    if panel.module.is_some() && panel.ids.is_empty() {
        ui.label(RichText::new("Записей нет").color(Color32::GRAY));
        return;
    }
    let mut missing = Vec::new();
    let mut clicked = None;
    let row_h = 20.0;
    // Selectable text would take the click from the row.
    ui.style_mut().interaction.selectable_labels = false;
    let room = ui.available_height();
    TableBuilder::new(ui)
        .id_salt("log-table")
        // Within the panel: egui_extras asks 200 px by default, and a
        // table taller than the panel grows it over the code.
        .min_scrolled_height(0.0)
        .max_scroll_height((room - 26.0).max(20.0))
        .drag_to_scroll(false)
        .striped(true)
        .sense(Sense::click())
        .column(Column::exact(140.0))
        .column(Column::exact(78.0))
        .column(Column::initial(150.0).clip(true).resizable(true))
        .column(Column::remainder().clip(true))
        .header(20.0, |mut header| {
            for title in ["Время", "Уровень", "Исключение", "Сообщение"]
            {
                header.col(|ui| {
                    ui.label(RichText::new(title).strong());
                });
            }
        })
        .body(|body| {
            body.rows(row_h, panel.ids.len(), |mut row| {
                let id = panel.ids[row.index()];
                row.set_selected(panel.selected == Some(id));
                let Some(entry) = panel.rows.get(&id) else {
                    missing.push(id);
                    row.col(|ui| {
                        ui.label("…");
                    });
                    return;
                };
                row.col(|ui| {
                    ui.label(RichText::new(&entry.time).monospace());
                });
                row.col(|ui| {
                    ui.label(
                        RichText::new(LEVELS[entry.level.min(7)])
                            .color(level_color(entry.level))
                            .strong(),
                    );
                });
                row.col(|ui| {
                    ui.label(
                        RichText::new(&entry.exception).color(Color32::from_rgb(230, 110, 160)),
                    );
                });
                row.col(|ui| {
                    ui.add(egui::Label::new(&entry.message).truncate());
                });
                if row.response().clicked() {
                    clicked = Some(id);
                }
            });
        });
    if !missing.is_empty() {
        panel.load_rows(&missing);
        ui.ctx().request_repaint();
    }
    if let Some(id) = clicked {
        panel.select(id);
    }
}

fn groups_table(ui: &mut egui::Ui, panel: &mut LogsPanel) {
    if panel.groups.is_empty() {
        ui.label(RichText::new("Нет записей под фильтр").color(Color32::GRAY));
        return;
    }
    ui.style_mut().interaction.selectable_labels = false;
    let mut clicked = None;
    let mut open_group = None;
    let room = ui.available_height();
    TableBuilder::new(ui)
        .id_salt("log-groups")
        // Within the panel: egui_extras asks 200 px by default, and a
        // table taller than the panel grows it over the code.
        .min_scrolled_height(0.0)
        .max_scroll_height((room - 26.0).max(20.0))
        .striped(true)
        .sense(Sense::click())
        .column(Column::exact(56.0))
        .column(Column::exact(78.0))
        .column(Column::initial(150.0).clip(true).resizable(true))
        .column(Column::remainder().clip(true))
        .column(Column::exact(140.0))
        .header(20.0, |mut header| {
            for title in ["Раз", "Уровень", "Исключение", "Сообщение", "Последний раз"]
            {
                header.col(|ui| {
                    ui.label(RichText::new(title).strong());
                });
            }
        })
        .body(|body| {
            body.rows(20.0, panel.groups.len(), |mut row| {
                let group = &panel.groups[row.index()];
                row.set_selected(panel.selected_group.as_deref() == Some(group.key.as_str()));
                row.col(|ui| {
                    ui.label(RichText::new(group.count.to_string()).strong());
                });
                row.col(|ui| {
                    ui.label(
                        RichText::new(LEVELS[group.level.min(7)])
                            .color(level_color(group.level))
                            .strong(),
                    );
                });
                row.col(|ui| {
                    ui.label(
                        RichText::new(&group.exception).color(Color32::from_rgb(230, 110, 160)),
                    );
                });
                row.col(|ui| {
                    ui.add(egui::Label::new(&group.message).truncate());
                });
                row.col(|ui| {
                    ui.label(RichText::new(&group.last).monospace());
                });
                let response = row.response().on_hover_text(format!(
                    "Впервые: {}\nДвойной щелчок — все записи группы",
                    group.first
                ));
                if response.double_clicked() {
                    open_group = Some(row.index());
                } else if response.clicked() {
                    clicked = Some(row.index());
                }
            });
        });
    if let Some(index) = clicked {
        let (key, latest) = (panel.groups[index].key.clone(), panel.groups[index].latest);
        panel.selected_group = Some(key);
        panel.select(latest);
    }
    if let Some(index) = open_group {
        let group = &panel.groups[index];
        let label = if group.exception.is_empty() {
            group.message.chars().take(40).collect()
        } else {
            group.exception.clone()
        };
        panel.group = Some((group.key.clone(), label));
        panel.view = LogsView::Journal;
        panel.dirty = true;
    }
}

/// Counts by level, a bar per day, the commonest exceptions and files.
fn stats_view(ui: &mut egui::Ui, panel: &mut LogsPanel) -> Option<LogsAction> {
    let mut action = None;
    let stats = panel.stats.clone();
    ui.horizontal_wrapped(|ui| {
        for (level, name) in LEVELS.iter().enumerate() {
            if stats.levels[level] > 0 {
                ui.label(
                    RichText::new(format!("{name}: {}", stats.levels[level]))
                        .color(level_color(level))
                        .strong(),
                );
            }
        }
    });
    ui.add_space(4.0);
    let height = ui.available_height();
    let width = ui.available_width();
    let column = egui::Layout::top_down(egui::Align::LEFT);
    ui.horizontal_top(|ui| {
        let chart_w = width * 0.55;
        ui.allocate_ui_with_layout(egui::vec2(chart_w, height), column, |ui| {
            ui.label(RichText::new("По дням").strong());
            day_chart(
                ui,
                &stats.days,
                egui::vec2(chart_w - 8.0, (height - 24.0).max(60.0)),
            );
        });
        ui.separator();
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), height), column, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("log-stats-lists")
                .show(ui, |ui| {
                    ui.label(RichText::new("Частые исключения").strong());
                    for (name, count) in &stats.exceptions {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(count.to_string()).strong());
                            if ui.link(name).on_hover_text("Показать в журнале").clicked()
                            {
                                panel.text = name.clone();
                                panel.regex = false;
                                panel.view = LogsView::Journal;
                                panel.dirty = true;
                            }
                        });
                    }
                    ui.add_space(8.0);
                    ui.label(RichText::new("Файлы приложения с ошибками").strong());
                    for (name, count) in &stats.files {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(count.to_string()).strong());
                            let short = name.rsplit(['/', '\\']).next().unwrap_or(name);
                            if ui.link(short).on_hover_text(name.as_str()).clicked() {
                                action = Some(LogsAction::Open(name.clone(), 1));
                            }
                        });
                    }
                });
        });
    });
    action
}

/// One stacked bar per day: errors (red), warnings (orange), the rest.
fn day_chart(ui: &mut egui::Ui, days: &[(String, [u64; 8])], size: egui::Vec2) {
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, Color32::from_rgb(24, 25, 30));
    if days.is_empty() {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Нет данных",
            egui::FontId::proportional(13.0),
            Color32::GRAY,
        );
        return;
    }
    let buckets = |levels: &[u64; 8]| -> [u64; 3] {
        [
            levels[..4].iter().sum(),
            levels[4],
            levels[5..].iter().sum(),
        ]
    };
    let colors = [level_color(3), level_color(4), level_color(6)];
    let most = days
        .iter()
        .map(|(_, levels)| levels.iter().sum::<u64>())
        .max()
        .unwrap_or(1)
        .max(1);
    let label_h = 16.0;
    let plot = egui::Rect::from_min_max(
        rect.min + egui::vec2(6.0, 6.0),
        rect.max - egui::vec2(6.0, label_h + 4.0),
    );
    let slot = plot.width() / days.len() as f32;
    let bar_w = (slot * 0.7).clamp(2.0, 40.0);
    let hover = response.hover_pos();
    let mut tip = None;
    for (index, (day, levels)) in days.iter().enumerate() {
        let x = plot.left() + slot * index as f32 + (slot - bar_w) / 2.0;
        let mut y = plot.bottom();
        for (part, count) in buckets(levels).iter().enumerate() {
            if *count == 0 {
                continue;
            }
            let h = plot.height() * *count as f32 / most as f32;
            painter.rect_filled(
                egui::Rect::from_min_max(egui::pos2(x, y - h), egui::pos2(x + bar_w, y)),
                1.0,
                colors[part],
            );
            y -= h;
        }
        let column = egui::Rect::from_min_max(
            egui::pos2(plot.left() + slot * index as f32, plot.top()),
            egui::pos2(plot.left() + slot * (index + 1) as f32, rect.bottom()),
        );
        if hover.is_some_and(|pos| column.contains(pos)) {
            let [errors, warnings, rest] = buckets(levels);
            tip = Some(format!(
                "{day}\nошибки: {errors}\nпредупреждения: {warnings}\nостальные: {rest}"
            ));
            painter.rect_stroke(
                column,
                2.0,
                egui::Stroke::new(1.0_f32, Color32::from_gray(90)),
            );
        }
        // Dates under the bars, as many as fit.
        let every = ((70.0 / slot).ceil() as usize).max(1);
        if index % every == 0 {
            painter.text(
                egui::pos2(x + bar_w / 2.0, rect.bottom() - 2.0),
                egui::Align2::CENTER_BOTTOM,
                day.get(5..).unwrap_or(day),
                egui::FontId::proportional(11.0),
                Color32::GRAY,
            );
        }
    }
    if let Some(tip) = tip {
        response.on_hover_text(tip);
    }
}

fn detail(ui: &mut egui::Ui, panel: &mut LogsPanel) -> Option<LogsAction> {
    let mut action = None;
    let Some(detail) = panel.detail.as_ref() else {
        ui.label(RichText::new("Выберите запись слева").color(Color32::GRAY));
        return None;
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(LEVELS[detail.level.min(7)])
                .color(level_color(detail.level))
                .strong(),
        );
        ui.label(RichText::new(&detail.time).strong());
        ui.label(format!("env: {}", detail.env));
        if ui
            .link(&detail.source)
            .on_hover_text("Открыть лог на этой записи")
            .clicked()
        {
            action = Some(LogsAction::OpenLog(
                detail.log_path.clone(),
                detail.log_line,
            ));
        }
        if ui.small_button("Копировать").clicked() {
            ui.ctx().copy_text(detail.raw.clone());
        }
    });
    let trace_title = format!("Stack Trace ({})", detail.frames.len());
    ui.horizontal(|ui| {
        ui.selectable_value(&mut panel.tab, DetailTab::Overview, "Обзор");
        if !detail.frames.is_empty() {
            ui.selectable_value(&mut panel.tab, DetailTab::Trace, trace_title);
        }
        if !detail.context.is_empty() {
            ui.selectable_value(&mut panel.tab, DetailTab::Context, "Контекст");
        }
        ui.selectable_value(&mut panel.tab, DetailTab::Raw, "Сырой текст");
    });
    ui.separator();
    egui::ScrollArea::both()
        .id_salt(("log-detail", detail.id, panel.tab as u8))
        .auto_shrink([false, false])
        .show(ui, |ui| match panel.tab {
            DetailTab::Overview => {
                if !detail.exception.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Исключение:").strong());
                        ui.label(
                            RichText::new(&detail.exception)
                                .color(Color32::from_rgb(230, 110, 160)),
                        );
                    });
                }
                if let Some((file, line)) = &detail.location {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Место:").strong());
                        if ui.link(format!("{file}:{line}")).clicked() {
                            action = Some(LogsAction::Open(file.clone(), *line));
                        }
                    });
                }
                if !detail.frames.is_empty() {
                    let own = detail.frames.iter().filter(|frame| !frame.vendor).count();
                    ui.label(format!(
                        "Кадров стека: {} (приложение: {own})",
                        detail.frames.len()
                    ));
                }
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(&detail.message).monospace()).wrap());
            }
            DetailTab::Trace => {
                ui.checkbox(&mut panel.hide_vendor, "Скрыть vendor/ и внутренние кадры");
                egui::Grid::new("log-trace")
                    .striped(true)
                    .num_columns(3)
                    .show(ui, |ui| {
                        for (index, frame) in detail.frames.iter().enumerate() {
                            if panel.hide_vendor && frame.vendor {
                                continue;
                            }
                            let dim = if frame.vendor {
                                Color32::GRAY
                            } else {
                                Color32::from_rgb(220, 220, 226)
                            };
                            ui.label(RichText::new(format!("#{index}")).color(Color32::GRAY));
                            if frame.file.is_empty() {
                                ui.label(RichText::new("[internal]").color(Color32::GRAY));
                            } else if ui
                                .add(
                                    egui::Label::new(
                                        RichText::new(format!("{}:{}", frame.file, frame.line))
                                            .color(dim),
                                    )
                                    .sense(Sense::click()),
                                )
                                .on_hover_text("Открыть в редакторе")
                                .clicked()
                            {
                                action = Some(LogsAction::Open(frame.file.clone(), frame.line));
                            }
                            ui.label(RichText::new(&frame.call).monospace().color(dim));
                            ui.end_row();
                        }
                    });
            }
            DetailTab::Context => {
                ui.add(egui::Label::new(RichText::new(&detail.context).monospace()).wrap());
            }
            DetailTab::Raw => {
                ui.add(egui::Label::new(RichText::new(&detail.raw).monospace()).wrap());
            }
        });
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_and_filters_read_as_sent() {
        let stats = Stats::from_json(&json!({
            "levels": [0, 0, 0, 3, 1, 0, 0, 0],
            "days": [{"day": "2026-10-10", "levels": [0, 0, 0, 1, 1, 0, 0, 0]}],
            "exceptions": [{"name": "App\\E", "count": 3}],
            "files": [],
        }));
        assert_eq!(stats.levels[3], 3);
        assert_eq!(stats.days[0].1[4], 1);
        assert_eq!(stats.exceptions[0], ("App\\E".to_string(), 3));

        let mut panel = LogsPanel::new();
        panel.levels = std::array::from_fn(|level| level == 3);
        panel.period = true;
        panel.from = " 2026-10-09 ".into();
        panel.group = Some(("k".into(), "E".into()));
        let filter = panel.filter();
        assert_eq!(filter["levels"], json!([3]));
        assert_eq!(filter["from"], "2026-10-09");
        assert_eq!(filter["group"], "k");
        assert_eq!(with_cmd(&filter, "stats")["cmd"], "stats");
        panel.period = false;
        assert_eq!(panel.filter()["from"], "");
    }

    #[test]
    fn detail_reads_frames_and_location() {
        let value = json!({
            "id": 4, "time": "2026-10-09 10:00:01", "env": "local", "level": 3,
            "exception": "RuntimeException", "message": "Boom",
            "location": ["/app/A.php", 3],
            "frames": [{"file": "/app/B.php", "line": 9, "call": "a()", "vendor": false}],
            "context": "", "raw": "x", "source": "laravel.log:2", "path": "/logs/laravel.log", "line": 2
        });
        let detail = Detail::from_json(&value).unwrap();
        assert_eq!(detail.location, Some(("/app/A.php".to_string(), 3)));
        assert_eq!(detail.frames[0].line, 9);
        assert_eq!(detail.log_line, 2);
        assert!(Detail::from_json(&Value::Null).is_none());
    }
}
