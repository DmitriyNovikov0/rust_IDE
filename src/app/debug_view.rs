//! The «Отладка» tab of the bottom panel while a PHP script is debugged:
//! step buttons, the call stack and the variables of the chosen frame,
//! with arrays and objects opened level by level as in PhpStorm.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use egui::{Color32, RichText, Sense};

use crate::xdebug::{Frame, Var};

/// Longest value shown on a row; the full text is in the tooltip.
const VALUE_CHARS: usize = 160;
const INDENT: f32 = 16.0;

#[derive(Default)]
pub struct DebugPanel {
    pub frames: Vec<Frame>,
    /// The stack frame whose variables are shown (0: where it stopped).
    pub frame: usize,
    pub vars: Vec<Var>,
    /// Open variables, by full name. Kept across steps, so an open array
    /// stays open while stepping.
    pub expanded: HashSet<String>,
    /// Children asked for with `expand`, by full name.
    pub loaded: HashMap<String, Vec<Var>>,
    /// `expand` sent, no answer yet.
    pub loading: HashSet<String>,
}

impl DebugPanel {
    /// The open variables whose children are neither here nor on the way.
    pub fn missing_children(&self) -> Vec<String> {
        let mut missing = Vec::new();
        self.collect_missing(&self.vars, &mut missing);
        missing
    }

    fn collect_missing(&self, vars: &[Var], missing: &mut Vec<String>) {
        for var in vars {
            if !var.has_children || !self.expanded.contains(&var.full) {
                continue;
            }
            match self.children_of(var) {
                Some(children) => self.collect_missing(children, missing),
                None if !self.loading.contains(&var.full) => missing.push(var.full.clone()),
                None => {}
            }
        }
    }

    fn children_of<'a>(&'a self, var: &'a Var) -> Option<&'a [Var]> {
        if !var.items.is_empty() {
            Some(&var.items)
        } else {
            self.loaded.get(&var.full).map(Vec::as_slice)
        }
    }
}

pub enum DebugAction {
    /// `run`, `step_over`, `step_into` or `step_out`.
    Go(&'static str),
    Stop,
    /// Show this frame's variables and open its line.
    Frame(usize, PathBuf, usize),
    /// Open or close a variable.
    Toggle(String),
}

pub fn show_debug(ui: &mut egui::Ui, panel: &DebugPanel, paused: bool) -> Option<DebugAction> {
    let mut action = None;
    // The panel keeps its height; a short list would shrink it.
    ui.set_min_height(ui.available_height());
    ui.horizontal(|ui| {
        ui.add_enabled_ui(paused, |ui| {
            let buttons: [(&str, &str, &'static str); 4] = [
                ("▶ Продолжить", "F9", "run"),
                ("Шаг через", "F8", "step_over"),
                ("Шаг внутрь", "F7", "step_into"),
                ("Выйти из функции", "Shift+F8", "step_out"),
            ];
            for (label, key, command) in buttons {
                if ui.button(label).on_hover_text(key).clicked() {
                    action = Some(DebugAction::Go(command));
                }
            }
        });
        if ui.button("■ Остановить").on_hover_text("Ctrl+F2").clicked() {
            action = Some(DebugAction::Stop);
        }
        if !paused {
            ui.label(
                RichText::new("Скрипт выполняется или ещё не подключился…").color(Color32::GRAY),
            );
        }
    });
    ui.separator();
    let height = ui.available_height();
    ui.columns(2, |columns| {
        columns[0].label(RichText::new("Стек вызовов").strong());
        egui::ScrollArea::vertical()
            .id_salt("debug-frames")
            .max_height(height - 24.0)
            .auto_shrink([false, false])
            .show(&mut columns[0], |ui| {
                for (index, frame) in panel.frames.iter().enumerate() {
                    let file = frame
                        .file
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let text = format!("{}   {}:{}", frame.function, file, frame.line + 1);
                    let row = ui
                        .selectable_label(index == panel.frame, text)
                        .on_hover_text(frame.file.display().to_string());
                    if row.clicked() {
                        action = Some(DebugAction::Frame(index, frame.file.clone(), frame.line));
                    }
                }
                if panel.frames.is_empty() {
                    ui.label(RichText::new("Нет остановки").color(Color32::GRAY));
                }
            });
        columns[1].label(RichText::new("Переменные").strong());
        egui::ScrollArea::both()
            .id_salt("debug-vars")
            .max_height(height - 24.0)
            .auto_shrink([false, false])
            .show(&mut columns[1], |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                for var in &panel.vars {
                    var_rows(ui, panel, var, 0, &mut action);
                }
                if panel.vars.is_empty() && !panel.frames.is_empty() {
                    ui.label(RichText::new("Переменных нет").color(Color32::GRAY));
                }
            });
    });
    action
}

fn var_rows(
    ui: &mut egui::Ui,
    panel: &DebugPanel,
    var: &Var,
    level: usize,
    action: &mut Option<DebugAction>,
) {
    let open = var.has_children && panel.expanded.contains(&var.full);
    ui.horizontal(|ui| {
        ui.add_space(level as f32 * INDENT);
        let arrow = match (var.has_children, open) {
            (false, _) => "  ",
            (true, false) => "▸",
            (true, true) => "▾",
        };
        let name = RichText::new(format!("{arrow} {}", var.name))
            .monospace()
            .color(Color32::from_rgb(200, 160, 230));
        let (value, color) = preview(var);
        let shown: String = value.chars().take(VALUE_CHARS).collect();
        let row = ui
            .add(egui::Label::new(name).sense(Sense::click()))
            .on_hover_text(format!("{} ({})", var.full, var.kind));
        let value_label = ui.add(
            egui::Label::new(RichText::new(format!("= {shown}")).monospace().color(color))
                .sense(Sense::click()),
        );
        let value_label = if value.chars().count() > VALUE_CHARS {
            value_label.on_hover_text(value)
        } else {
            value_label
        };
        if var.has_children && (row.clicked() || value_label.clicked()) {
            *action = Some(DebugAction::Toggle(var.full.clone()));
        }
    });
    if !open {
        return;
    }
    match panel.children_of(var) {
        Some(children) => {
            for child in children {
                var_rows(ui, panel, child, level + 1, action);
            }
        }
        None => {
            ui.horizontal(|ui| {
                ui.add_space((level + 1) as f32 * INDENT);
                ui.label(RichText::new("загрузка…").color(Color32::GRAY));
            });
        }
    }
}

/// The value as PhpStorm writes it, with its color.
pub fn preview(var: &Var) -> (String, Color32) {
    let string = Color32::from_rgb(220, 160, 100);
    let number = Color32::from_rgb(110, 170, 240);
    let keyword = Color32::from_rgb(200, 120, 200);
    let plain = Color32::from_rgb(200, 200, 205);
    match var.kind.as_str() {
        "string" => (format!("\"{}\"", var.value), string),
        "int" | "float" => (var.value.clone(), number),
        "bool" => (
            (if var.value == "1" { "true" } else { "false" }).to_string(),
            keyword,
        ),
        "null" => ("null".to_string(), keyword),
        "array" => (format!("array({})", var.count), plain),
        "object" => (format!("{{{}}} ({})", var.class, var.count), plain),
        "uninitialized" => ("не задана".to_string(), Color32::GRAY),
        other => (format!("{} {}", other, var.value).trim().to_string(), plain),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(full: &str, kind: &str, items: Vec<Var>) -> Var {
        Var {
            name: full.to_string(),
            full: full.to_string(),
            kind: kind.to_string(),
            has_children: kind == "array",
            count: items.len() as u32,
            items,
            ..Var::default()
        }
    }

    #[test]
    fn open_variables_without_children_are_asked_for() {
        let mut panel = DebugPanel {
            vars: vec![
                var("$a", "array", vec![var("$a[0]", "array", Vec::new())]),
                var("$b", "array", Vec::new()),
                var("$c", "int", Vec::new()),
            ],
            ..DebugPanel::default()
        };
        assert!(panel.missing_children().is_empty());
        panel.expanded.extend([
            "$a".to_string(),
            "$a[0]".to_string(),
            "$b".to_string(),
            "$c".to_string(),
        ]);
        assert_eq!(panel.missing_children(), ["$a[0]", "$b"]);
        panel.loading.insert("$b".to_string());
        panel.loaded.insert(
            "$a[0]".to_string(),
            vec![var("$a[0][0]", "array", Vec::new())],
        );
        panel.expanded.insert("$a[0][0]".to_string());
        assert_eq!(panel.missing_children(), ["$a[0][0]"]);
    }

    #[test]
    fn values_read_as_in_phpstorm() {
        let mut text = var("$s", "string", Vec::new());
        text.value = "Ann".into();
        assert_eq!(preview(&text).0, "\"Ann\"");
        let mut flag = var("$f", "bool", Vec::new());
        flag.value = "0".into();
        assert_eq!(preview(&flag).0, "false");
        let mut object = var("$u", "object", Vec::new());
        object.class = "App\\Models\\User".into();
        object.count = 3;
        assert_eq!(preview(&object).0, "{App\\Models\\User} (3)");
        assert_eq!(
            preview(&var("$a", "array", vec![var("$a[0]", "int", Vec::new())])).0,
            "array(1)"
        );
    }
}
