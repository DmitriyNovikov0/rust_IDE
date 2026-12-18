//! `php artisan`: the project's command list, read in the background from
//! `php artisan list --format=json`, and the line typed into the terminal
//! to run one.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{channel, Receiver};

use serde_json::Value;

use crate::Waker;

/// One argument or option of a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    /// `name` for an argument, `--force` for an option.
    pub name: String,
    pub description: String,
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtisanCommand {
    pub name: String,
    pub description: String,
    pub arguments: Vec<Param>,
    /// The command's own options; the ones every command has are left out.
    pub options: Vec<Param>,
}

/// Options of every Symfony console command: noise in each hint.
const COMMON_OPTIONS: [&str; 9] = [
    "help",
    "silent",
    "quiet",
    "verbose",
    "version",
    "ansi",
    "no-ansi",
    "no-interaction",
    "env",
];

/// The commands in the output of `php artisan list --format=json`,
/// hidden ones left out, sorted by name.
pub fn parse_list(json: &str) -> Result<Vec<ArtisanCommand>, String> {
    // Warnings printed before the JSON (a deprecated PHP setting) are skipped.
    let start = json.find('{').ok_or("artisan не вернул список команд.")?;
    let value: Value = serde_json::from_str(&json[start..])
        .map_err(|error| format!("Не удалось разобрать список команд: {error}"))?;
    let commands = value["commands"]
        .as_array()
        .ok_or("В ответе artisan нет списка команд.")?;
    let mut out: Vec<ArtisanCommand> = commands
        .iter()
        .filter(|command| !command["hidden"].as_bool().unwrap_or(false))
        .filter_map(|command| {
            let name = command["name"].as_str()?.to_string();
            let definition = &command["definition"];
            let arguments = params(&definition["arguments"], |key, param| {
                (key != "command").then(|| Param {
                    name: key.to_string(),
                    description: text(&param["description"]),
                    required: param["is_required"].as_bool().unwrap_or(false),
                })
            });
            let options = params(&definition["options"], |key, param| {
                (!COMMON_OPTIONS.contains(&key)).then(|| Param {
                    name: format!("--{key}"),
                    description: text(&param["description"]),
                    required: false,
                })
            });
            Some(ArtisanCommand {
                name,
                description: text(&command["description"]),
                arguments,
                options,
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup_by(|a, b| a.name == b.name);
    Ok(out)
}

/// The entries of a JSON object in file order. An empty definition comes
/// as `[]` instead of `{}`: no entries.
fn params(value: &Value, each: impl Fn(&str, &Value) -> Option<Param>) -> Vec<Param> {
    value
        .as_object()
        .map(|map| {
            map.iter()
                .filter_map(|(key, param)| each(key, param))
                .collect()
        })
        .unwrap_or_default()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().trim().to_string()
}

/// The line typed into the terminal: `php artisan make:model Post -m`.
pub fn command_line(name: &str, args: &str) -> String {
    let args = args.trim();
    if args.is_empty() {
        format!("php artisan {name}")
    } else {
        format!("php artisan {name} {args}")
    }
}

/// Reads the command list without blocking the window: `php artisan`
/// boots the whole application, which takes a second in a big project.
pub struct ListLoader {
    pub root: PathBuf,
    receiver: Receiver<Result<Vec<ArtisanCommand>, String>>,
}

impl ListLoader {
    pub fn start(root: &Path, wake: Waker) -> Self {
        let (sender, receiver) = channel();
        let dir = root.to_path_buf();
        std::thread::spawn(move || {
            let _ = sender.send(load(&dir));
            wake();
        });
        Self {
            root: root.to_path_buf(),
            receiver,
        }
    }

    /// The answer, once it came.
    pub fn poll(&self) -> Option<Result<Vec<ArtisanCommand>, String>> {
        self.receiver.try_recv().ok()
    }
}

fn load(root: &Path) -> Result<Vec<ArtisanCommand>, String> {
    let mut command = Command::new("php");
    command
        .args(["artisan", "list", "--format=json", "--no-ansi"])
        .current_dir(root);
    crate::git::hide_console(&mut command);
    let output = command.output().map_err(|error| {
        format!("Не удалось запустить php ({error}). Проверьте, что PHP установлен и есть в PATH.")
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || !stdout.contains('{') {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr
            .lines()
            .chain(stdout.lines())
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("без сообщения")
            .to_string();
        return Err(format!("php artisan list завершился с ошибкой: {reason}"));
    }
    parse_list(&stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"Warning: something deprecated
{
  "application": {"name": "Laravel Framework", "version": "11.0"},
  "commands": [
    {"name": "migrate", "description": "Run the database migrations", "hidden": false,
     "definition": {"arguments": [], "options": {
        "help": {"name": "--help", "description": "Display help"},
        "force": {"name": "--force", "description": "Force the operation to run when in production"},
        "seed": {"name": "--seed", "description": "Indicates if the seed task should be re-run"}}}},
    {"name": "make:model", "description": "Create a new Eloquent model class", "hidden": false,
     "definition": {"arguments": {
        "command": {"name": "command", "is_required": true, "description": "The command to execute"},
        "name": {"name": "name", "is_required": true, "description": "The name of the model"},
        "a_table": {"name": "a_table", "is_required": false, "description": "Table"}},
      "options": {"migration": {"name": "--migration", "description": "Create a new migration file for the model"}}}},
    {"name": "secret:thing", "description": "", "hidden": true, "definition": {"arguments": [], "options": []}},
    {"name": "about", "description": "Display basic information about your application", "hidden": false,
     "definition": {"arguments": [], "options": []}}
  ]
}"#;

    #[test]
    fn the_list_is_parsed_without_hidden_and_common_parts() {
        let commands = parse_list(LIST).unwrap();
        let names: Vec<&str> = commands
            .iter()
            .map(|command| command.name.as_str())
            .collect();
        assert_eq!(names, ["about", "make:model", "migrate"]);
        let model = &commands[1];
        // In the order artisan expects them, not sorted.
        assert_eq!(
            model.arguments,
            [
                Param {
                    name: "name".into(),
                    description: "The name of the model".into(),
                    required: true,
                },
                Param {
                    name: "a_table".into(),
                    description: "Table".into(),
                    required: false,
                },
            ]
        );
        assert_eq!(model.options[0].name, "--migration");
        let migrate = &commands[2];
        assert!(migrate.arguments.is_empty());
        let options: Vec<&str> = migrate
            .options
            .iter()
            .map(|option| option.name.as_str())
            .collect();
        assert_eq!(options, ["--force", "--seed"]);
    }

    #[test]
    fn errors_and_lines() {
        assert!(parse_list("PHP Fatal error: nope").is_err());
        assert!(parse_list("{\"x\": 1}").is_err());
        assert_eq!(command_line("migrate", "  "), "php artisan migrate");
        assert_eq!(
            command_line("make:model", " Post -m "),
            "php artisan make:model Post -m"
        );
    }
}
