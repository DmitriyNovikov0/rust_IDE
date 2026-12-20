//! «Создать PHP-класс», as PhpStorm's PHP Class: the namespace follows
//! `composer.json` (`autoload.psr-4`, `autoload-dev.psr-4`), the file is
//! named after the class, and the caret waits inside its body.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// What the file declares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClassKind {
    #[default]
    Class,
    Interface,
    Trait,
    Enum,
}

impl ClassKind {
    pub const ALL: [ClassKind; 4] = [Self::Class, Self::Interface, Self::Trait, Self::Enum];

    pub fn title(self) -> &'static str {
        match self {
            Self::Class => "Класс",
            Self::Interface => "Интерфейс",
            Self::Trait => "Трейт",
            Self::Enum => "Enum",
        }
    }

    fn keyword(self) -> &'static str {
        match self {
            Self::Class => "class",
            Self::Interface => "interface",
            Self::Trait => "trait",
            Self::Enum => "enum",
        }
    }
}

/// The namespace of a class in `dir`: from the nearest `composer.json` at
/// or above `dir` (but not above `root`), by its longest matching PSR-4
/// folder. `None` when nothing maps the folder.
pub fn namespace_for(root: &Path, dir: &Path) -> Option<String> {
    let mut at = Some(dir);
    while let Some(folder) = at {
        let manifest = folder.join("composer.json");
        if manifest.is_file() {
            return psr4_namespace(&std::fs::read_to_string(manifest).ok()?, folder, dir);
        }
        if folder == root {
            break;
        }
        at = folder.parent();
    }
    None
}

/// The namespace `dir` gets from the PSR-4 maps of a `composer.json`
/// whose folder is `base`.
fn psr4_namespace(manifest: &str, base: &Path, dir: &Path) -> Option<String> {
    let json: Value = serde_json::from_str(manifest).ok()?;
    let mut best: Option<(usize, String)> = None;
    for section in ["autoload", "autoload-dev"] {
        let Some(map) = json[section]["psr-4"].as_object() else {
            continue;
        };
        for (prefix, folders) in map {
            let folders: Vec<&str> = match folders {
                Value::String(one) => vec![one.as_str()],
                Value::Array(many) => many.iter().filter_map(Value::as_str).collect(),
                _ => continue,
            };
            for folder in folders {
                let folder = folder.trim_start_matches("./").trim_end_matches('/');
                let mapped = if folder.is_empty() {
                    base.to_path_buf()
                } else {
                    base.join(folder)
                };
                let Ok(rest) = dir.strip_prefix(&mapped) else {
                    continue;
                };
                let depth = mapped.components().count();
                if best.as_ref().is_some_and(|(deepest, _)| *deepest >= depth) {
                    continue;
                }
                let mut parts: Vec<String> = prefix
                    .trim_matches('\\')
                    .split('\\')
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect();
                parts.extend(
                    rest.components()
                        .map(|part| part.as_os_str().to_string_lossy().into_owned()),
                );
                best = Some((depth, parts.join("\\")));
            }
        }
    }
    best.map(|(_, namespace)| namespace)
        .filter(|namespace| !namespace.is_empty())
}

/// The class name typed, checked: `Http/Controllers/UserController` (or
/// with `\`) puts it in sub-folders; `.php` at the end is dropped.
/// Returns the sub-folders and the class name.
pub fn parse_name(typed: &str) -> Result<(Vec<String>, String), String> {
    let typed = typed.trim();
    let typed = typed.strip_suffix(".php").unwrap_or(typed);
    let mut parts: Vec<String> = typed
        .split(['/', '\\'])
        .map(str::trim)
        .map(str::to_string)
        .collect();
    let name = parts.pop().unwrap_or_default();
    if name.is_empty() {
        return Err("Введите имя класса.".to_string());
    }
    for part in parts.iter().chain([&name]) {
        let mut chars = part.chars();
        let first_ok = chars
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_');
        if !first_ok || !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
            return Err(format!(
                "«{part}» не подходит для PHP: латинские буквы, цифры и _, не с цифры."
            ));
        }
    }
    Ok((parts, name))
}

/// The file's text, and the character offset of the caret inside the body.
pub fn source(namespace: Option<&str>, kind: ClassKind, name: &str) -> (String, usize) {
    let mut text = String::from("<?php\n\n");
    if let Some(namespace) = namespace {
        text.push_str(&format!("namespace {namespace};\n\n"));
    }
    text.push_str(&format!("{} {name}\n{{\n    ", kind.keyword()));
    let caret = text.chars().count();
    text.push_str("\n}\n");
    (text, caret)
}

/// Writes the class file into `dir` (and the sub-folders of its name).
/// Returns the path and where the caret goes.
pub fn create(
    root: &Path,
    dir: &Path,
    typed: &str,
    kind: ClassKind,
) -> Result<(PathBuf, usize), String> {
    let (folders, name) = parse_name(typed)?;
    let folder = folders
        .iter()
        .fold(dir.to_path_buf(), |at, part| at.join(part));
    let path = folder.join(format!("{name}.php"));
    if path.exists() {
        return Err(format!("{name}.php уже есть в этой папке."));
    }
    std::fs::create_dir_all(&folder).map_err(|err| format!("{}: {err}", folder.display()))?;
    let namespace = namespace_for(root, &folder);
    let (text, caret) = source(namespace.as_deref(), kind, &name);
    std::fs::write(&path, text).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok((path, caret))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LARAVEL: &str = r#"{
        "autoload": {
            "psr-4": {
                "App\\": "app/",
                "Database\\Factories\\": "database/factories/"
            }
        },
        "autoload-dev": { "psr-4": { "Tests\\": ["tests/"] } }
    }"#;

    #[test]
    fn namespaces_follow_psr4() {
        let base = Path::new("/p");
        let ns = |dir: &str| psr4_namespace(LARAVEL, base, Path::new(dir));
        assert_eq!(ns("/p/app").as_deref(), Some("App"));
        assert_eq!(
            ns("/p/app/Http/Controllers").as_deref(),
            Some("App\\Http\\Controllers")
        );
        assert_eq!(
            ns("/p/database/factories").as_deref(),
            Some("Database\\Factories")
        );
        assert_eq!(ns("/p/tests/Unit").as_deref(), Some("Tests\\Unit"));
        assert_eq!(ns("/p/resources/views"), None);
        // The longest folder wins; an empty prefix maps to plain folders.
        let nested = r#"{"autoload":{"psr-4":{"App\\":"app","Mod\\":"app/Modules","":"src/"}}}"#;
        assert_eq!(
            psr4_namespace(nested, base, Path::new("/p/app/Modules/Shop")).as_deref(),
            Some("Mod\\Shop")
        );
        assert_eq!(
            psr4_namespace(nested, base, Path::new("/p/src/Lib")).as_deref(),
            Some("Lib")
        );
    }

    #[test]
    fn names_are_checked_and_split() {
        assert_eq!(
            parse_name("Http/Controllers/UserController.php").unwrap(),
            (
                vec!["Http".into(), "Controllers".into()],
                "UserController".into()
            )
        );
        assert_eq!(parse_name("Models\\Order").unwrap().1, "Order");
        assert!(parse_name("2Fast").is_err());
        assert!(parse_name("User-Service").is_err());
        assert!(parse_name("").is_err());
    }

    #[test]
    fn the_file_has_namespace_class_and_caret_inside() {
        let (text, caret) = source(Some("App\\Services"), ClassKind::Class, "Billing");
        assert_eq!(
            text,
            "<?php\n\nnamespace App\\Services;\n\nclass Billing\n{\n    \n}\n"
        );
        assert_eq!(
            &text[..caret],
            "<?php\n\nnamespace App\\Services;\n\nclass Billing\n{\n    "
        );
        let (text, _) = source(None, ClassKind::Interface, "Payable");
        assert_eq!(text, "<?php\n\ninterface Payable\n{\n    \n}\n");
    }

    #[test]
    fn create_writes_into_the_psr4_folder() {
        let root = std::env::temp_dir().join(format!("ide-class-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("app")).unwrap();
        std::fs::write(root.join("composer.json"), LARAVEL).unwrap();
        let (path, _) = create(
            &root,
            &root.join("app"),
            "Services/Billing",
            ClassKind::Trait,
        )
        .unwrap();
        assert_eq!(path, root.join("app/Services/Billing.php"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("namespace App\\Services;") && text.contains("trait Billing"));
        assert!(create(
            &root,
            &root.join("app"),
            "Services/Billing",
            ClassKind::Class
        )
        .is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
