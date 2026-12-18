//! «Выполнить команду Artisan…» (Ctrl+Alt+R): a searchable list of the
//! project's `php artisan` commands. A command with arguments asks for
//! them in a second step; the line then runs in the terminal.

use egui::{Align2, Color32, Key, Modifiers, RichText, TextEdit};

use super::picker::{show_picker, PickerResult, PickerRow, PickerState};
use crate::artisan::{command_line, ArtisanCommand};
use crate::fuzzy::fuzzy_score;

/// Hints of options listed under the arguments field, at most.
const OPTIONS_SHOWN: usize = 12;

pub enum ArtisanUi {
    /// Choosing the command.
    Pick(PickerState),
    /// Typing the arguments of the chosen one.
    Args {
        command: ArtisanCommand,
        input: String,
    },
}

pub enum ArtisanAction {
    None,
    Close,
    /// Run this line in the terminal.
    Run(String),
    /// Ask for the arguments of this command.
    Ask(ArtisanCommand),
}

/// The commands matching `query`, best first: by name, then (weaker) by
/// description, so "миграц" finds nothing but "migrate" and "model" do.
pub fn matches<'a>(commands: &'a [ArtisanCommand], query: &str) -> Vec<&'a ArtisanCommand> {
    let query = query.trim();
    let mut scored: Vec<(i32, &ArtisanCommand)> = commands
        .iter()
        .filter_map(|command| {
            if query.is_empty() {
                return Some((0, command));
            }
            let by_name = fuzzy_score(&command.name, query).map(|score| score + 1000);
            let by_text = fuzzy_score(&command.description, query);
            by_name.or(by_text).map(|score| (score, command))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    scored.into_iter().map(|(_, command)| command).collect()
}

/// Draws the current step. `commands` is `None` while the list loads;
/// `status` then says so (or why it failed).
pub fn show_artisan(
    ctx: &egui::Context,
    state: &mut ArtisanUi,
    commands: Option<&[ArtisanCommand]>,
    status: &str,
) -> ArtisanAction {
    match state {
        ArtisanUi::Pick(picker) => {
            let found = commands
                .map(|all| matches(all, &picker.query))
                .unwrap_or_default();
            let rows: Vec<PickerRow<'_>> = found
                .iter()
                .map(|command| PickerRow {
                    title: &command.name,
                    detail: &command.description,
                    right: None,
                    icon: None,
                })
                .collect();
            let empty = if commands.is_some() {
                "Нет такой команды"
            } else {
                status
            };
            match show_picker(
                ctx,
                "artisan",
                "php artisan",
                "Команда, например «make:model» или «migrate»",
                empty,
                picker,
                &rows,
            ) {
                PickerResult::None => ArtisanAction::None,
                PickerResult::Close => ArtisanAction::Close,
                PickerResult::Pick(index) => {
                    let command = found[index].clone();
                    if command.arguments.is_empty() {
                        ArtisanAction::Run(command_line(&command.name, ""))
                    } else {
                        ArtisanAction::Ask(command)
                    }
                }
            }
        }
        ArtisanUi::Args { command, input } => show_args(ctx, command, input),
    }
}

/// The second step: one line for the arguments, the command's arguments
/// and options listed under it. Enter runs, Esc cancels.
fn show_args(ctx: &egui::Context, command: &ArtisanCommand, input: &mut String) -> ArtisanAction {
    let (enter, escape) = ctx.input_mut(|input| {
        (
            input.consume_key(Modifiers::NONE, Key::Enter),
            input.consume_key(Modifiers::NONE, Key::Escape),
        )
    });
    if escape {
        return ArtisanAction::Close;
    }
    let mut action = if enter {
        ArtisanAction::Run(command_line(&command.name, input))
    } else {
        ArtisanAction::None
    };
    let dim = Color32::from_rgb(140, 140, 150);
    egui::Window::new("artisan-args")
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_TOP, [0.0, 60.0])
        .fixed_size([560.0, 0.0])
        .show(ctx, |ui| {
            ui.label(
                RichText::new(format!("php artisan {}", command.name))
                    .monospace()
                    .strong(),
            );
            if !command.description.is_empty() {
                ui.label(RichText::new(&command.description).color(dim));
            }
            ui.add_space(4.0);
            let hint: Vec<String> = command
                .arguments
                .iter()
                .map(|arg| {
                    if arg.required {
                        format!("<{}>", arg.name)
                    } else {
                        format!("[{}]", arg.name)
                    }
                })
                .collect();
            let field = ui.add(
                TextEdit::singleline(input)
                    .desired_width(f32::INFINITY)
                    .font(egui::TextStyle::Monospace)
                    .hint_text(hint.join(" ")),
            );
            if !field.has_focus() {
                field.request_focus();
            }
            ui.add_space(6.0);
            egui::Grid::new("artisan-params")
                .num_columns(2)
                .spacing([12.0, 2.0])
                .show(ui, |ui| {
                    for arg in &command.arguments {
                        let name = if arg.required {
                            format!("{} *", arg.name)
                        } else {
                            arg.name.clone()
                        };
                        ui.label(RichText::new(name).monospace());
                        ui.label(RichText::new(&arg.description).color(dim));
                        ui.end_row();
                    }
                    for option in command.options.iter().take(OPTIONS_SHOWN) {
                        ui.label(RichText::new(&option.name).monospace().color(dim));
                        ui.label(RichText::new(&option.description).color(dim));
                        ui.end_row();
                    }
                });
            if command.options.len() > OPTIONS_SHOWN {
                let more = command.options.len() - OPTIONS_SHOWN;
                ui.label(RichText::new(format!("…и ещё {more} параметров (--help)")).color(dim));
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Выполнить").clicked() {
                    action = ArtisanAction::Run(command_line(&command.name, input));
                }
                if ui.button("Отмена").clicked() {
                    action = ArtisanAction::Close;
                }
                ui.label(RichText::new("* обязательный аргумент").color(dim));
            });
        });
    action
}

#[cfg(test)]
mod tests {
    use super::matches;
    use crate::artisan::ArtisanCommand;

    fn command(name: &str, description: &str) -> ArtisanCommand {
        ArtisanCommand {
            name: name.into(),
            description: description.into(),
            arguments: Vec::new(),
            options: Vec::new(),
        }
    }

    #[test]
    fn names_match_before_descriptions() {
        let all = [
            command("about", "Display basic information"),
            command("make:model", "Create a new Eloquent model class"),
            command("migrate", "Run the database migrations"),
        ];
        let names = |query| -> Vec<String> {
            matches(&all, query)
                .into_iter()
                .map(|c| c.name.clone())
                .collect()
        };
        assert_eq!(names(""), ["about", "make:model", "migrate"]);
        assert_eq!(names("mig")[0], "migrate");
        assert_eq!(names("mm"), ["make:model"]);
        assert_eq!(names("eloquent"), ["make:model"]);
        assert!(names("zzz").is_empty());
    }
}
