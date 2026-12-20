//! PhpStorm-style menu bar. Live rows are [`Command`]s and show their key
//! from the [`Keymap`]. Every other row is a placeholder: drawn, disabled,
//! and not wired.

use super::commands::{Command, Keymap};

/// Draws the bar and returns the command that was clicked.
///
/// `ui` is borrowed for this call only. Returning a `Command` (instead
/// of taking `&mut IdeApp`) keeps that borrow from overlapping the app.
pub fn show_menu_bar(ui: &mut egui::Ui, keymap: &Keymap) -> Option<Command> {
    let mut action = None;
    egui::menu::bar(ui, |ui| {
        ui.style_mut().spacing.button_padding = egui::vec2(8.0, 2.0);
        ui.menu_button("Файл", |ui| {
            // «New» first, as in PhpStorm.
            item(ui, keymap, Command::NewFile, &mut action);
            item(ui, keymap, Command::NewFolder, &mut action);
            item(ui, keymap, Command::NewPhpClass, &mut action);
            ui.separator();
            item(ui, keymap, Command::OpenFile, &mut action);
            item(ui, keymap, Command::OpenFolder, &mut action);
            item(ui, keymap, Command::CloseTab, &mut action);
            ui.separator();
            item(ui, keymap, Command::Save, &mut action);
            item(ui, keymap, Command::SaveAll, &mut action);
            ui.separator();
            item(ui, keymap, Command::RenameFile, &mut action);
            // Placeholders: visible PhpStorm rows, disabled, no command yet.
            placeholder(ui, "Открыть недавние");
            placeholder(ui, "Перезагрузить всё с диска");
            item(ui, keymap, Command::Settings, &mut action);
            ui.separator();
            item(ui, keymap, Command::Exit, &mut action);
        });
        ui.menu_button("Правка", |ui| {
            item(ui, keymap, Command::Undo, &mut action);
            item(ui, keymap, Command::Redo, &mut action);
            ui.separator();
            item(ui, keymap, Command::Cut, &mut action);
            item(ui, keymap, Command::Copy, &mut action);
            item(ui, keymap, Command::Paste, &mut action);
            item(ui, keymap, Command::SelectAll, &mut action);
            item(ui, keymap, Command::SelectNextMatch, &mut action);
            item(ui, keymap, Command::UnselectMatch, &mut action);
            item(ui, keymap, Command::SelectAllMatches, &mut action);
            ui.separator();
            item(ui, keymap, Command::Find, &mut action);
            item(ui, keymap, Command::Replace, &mut action);
            item(ui, keymap, Command::FindInFiles, &mut action);
            item(ui, keymap, Command::ReplaceInFiles, &mut action);
            ui.separator();
            item(ui, keymap, Command::ToggleComment, &mut action);
            item(ui, keymap, Command::FormatCode, &mut action);
        });
        ui.menu_button("Вид", |ui| {
            // Placeholders: visible PhpStorm rows, disabled, no command yet.
            placeholder(ui, "Окна инструментов");
            placeholder(ui, "Внешний вид");
            ui.separator();
            placeholder(ui, "Увеличить");
            placeholder(ui, "Уменьшить");
            ui.separator();
            placeholder(ui, "Строка состояния");
        });
        ui.menu_button("Навигация", |ui| {
            // Placeholders: visible PhpStorm rows, disabled, no command yet.
            item(ui, keymap, Command::Back, &mut action);
            item(ui, keymap, Command::Forward, &mut action);
            ui.separator();
            placeholder(ui, "Перейти к классу…");
            item(ui, keymap, Command::GoToFile, &mut action);
            placeholder(ui, "Перейти к символу…");
            ui.separator();
            item(ui, keymap, Command::GoToDeclaration, &mut action);
            item(ui, keymap, Command::FindUsages, &mut action);
            ui.separator();
            item(ui, keymap, Command::RecentFiles, &mut action);
        });
        ui.menu_button("Код", |ui| {
            item(ui, keymap, Command::Complete, &mut action);
            ui.separator();
            ui.menu_button("Свёртка", |ui| {
                item(ui, keymap, Command::Fold, &mut action);
                item(ui, keymap, Command::Unfold, &mut action);
                ui.separator();
                item(ui, keymap, Command::FoldAll, &mut action);
                item(ui, keymap, Command::UnfoldAll, &mut action);
            });
            ui.separator();
            // Placeholders: visible PhpStorm rows, disabled, no command yet.
            placeholder(ui, "Сгенерировать…");
            placeholder(ui, "Переопределить методы…");
            placeholder(ui, "Реализовать методы…");
            ui.separator();
            placeholder(ui, "Окружить с помощью…");
            placeholder(ui, "Переформатировать код");
        });
        ui.menu_button("Рефакторинг", |ui| {
            // Placeholders: visible PhpStorm rows, disabled, no command yet.
            placeholder(ui, "Переименовать…");
            placeholder(ui, "Изменить сигнатуру…");
            placeholder(ui, "Переместить…");
            placeholder(ui, "Копировать…");
            placeholder(ui, "Безопасное удаление…");
            placeholder(ui, "Извлечь метод…");
        });
        ui.menu_button("Запуск", |ui| {
            // Placeholders: visible PhpStorm rows, disabled, no command yet.
            placeholder(ui, "Запустить…");
            item(ui, keymap, Command::DebugListen, &mut action);
            item(ui, keymap, Command::DebugResume, &mut action);
            item(ui, keymap, Command::DebugStepOver, &mut action);
            item(ui, keymap, Command::DebugStepInto, &mut action);
            item(ui, keymap, Command::DebugStepOut, &mut action);
            item(ui, keymap, Command::DebugStop, &mut action);
            ui.separator();
            item(ui, keymap, Command::ToggleBreakpoint, &mut action);
            ui.separator();
            placeholder(ui, "Изменить конфигурации…");
        });
        ui.menu_button("Инструменты", |ui| {
            item(ui, keymap, Command::Artisan, &mut action);
            ui.separator();
            // Placeholders: visible PhpStorm rows, disabled, no command yet.
            placeholder(ui, "Задачи и контексты");
            placeholder(ui, "Создать команду…");
            placeholder(ui, "Сохранить файл как шаблон…");
        });
        ui.menu_button("VCS", |ui| {
            // Placeholders: visible PhpStorm rows, disabled, no command yet.
            placeholder(ui, "Включить интеграцию с системой контроля версий…");
            placeholder(ui, "Фиксация…");
            placeholder(ui, "Обновить проект…");
            placeholder(ui, "Отправить…");
            placeholder(ui, "Ветки…");
        });
        ui.menu_button("Окно", |ui| {
            item(ui, keymap, Command::NextTab, &mut action);
            item(ui, keymap, Command::PrevTab, &mut action);
            ui.separator();
            // Placeholders: visible PhpStorm rows, disabled, no command yet.
            placeholder(ui, "Сохранить раскладку как…");
            placeholder(ui, "Восстановить раскладку по умолчанию");
        });
        ui.menu_button("Справка", |ui| {
            // Placeholders: visible PhpStorm rows, disabled, no command yet.
            item(ui, keymap, Command::FindAction, &mut action);
            placeholder(ui, "Справка");
            ui.separator();
            placeholder(ui, "О программе");
        });
    });
    action
}

/// One live row: the command's title and its key from the keymap.
fn item(ui: &mut egui::Ui, keymap: &Keymap, command: Command, action: &mut Option<Command>) {
    let mut button = egui::Button::new(command.title());
    if let Some(key) = keymap.label(ui.ctx(), command) {
        button = button.shortcut_text(key);
    }
    if ui.add(button).clicked() {
        *action = Some(command);
        ui.close_menu();
    }
}

/// Grey menu row that ignores clicks.
///
/// `add_enabled(false, …)` still paints the label. `clicked()` stays false,
/// so a placeholder cannot change the editor. These rows are placeholders.
fn placeholder(ui: &mut egui::Ui, label: &str) {
    ui.add_enabled(false, egui::Button::new(label));
}
