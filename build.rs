use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let profile = std::env::var("PROFILE").unwrap();
    // The executable lands in `target/<profile>`. `OUT_DIR` is nested under
    // `build/`, so the plugins folder is derived from the manifest instead.
    let plugin_target = manifest.join("target").join("plugin-build");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(&manifest)
        .arg("build")
        .arg("--target-dir")
        .arg(&plugin_target)
        .arg("-p")
        .arg("php-syntax")
        .arg("-p")
        .arg("php-highlight")
        .arg("-p")
        .arg("xdebug")
        .arg("-p")
        .arg("laravel-log")
        .arg("-p")
        .arg("db");
    if profile == "release" {
        cmd.arg("--release");
    }
    let status = cmd.status().expect("spawn cargo for plugins");
    if !status.success() {
        panic!("plugin build failed");
    }
    let built = plugin_target.join(&profile);
    // `cfg!(windows)` here would describe the machine running this script,
    // not the target. Cargo passes the target OS in `CARGO_CFG_TARGET_OS`.
    let names = PluginNames::for_target(&std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default());
    let plugins = ["php_syntax", "php_highlight"];
    // Modules load only when their feature is used (Xdebug), so they live
    // apart from the plugins, which all load at start-up.
    let modules = ["xdebug", "laravel_log", "db"];
    let profile_dir = manifest.join("target").join(&profile);
    copy_plugins(&built, &profile_dir.join("plugins"), &names, &plugins);
    copy_plugins(&built, &profile_dir.join("modules"), &names, &modules);
    if profile == "release" {
        copy_plugins(&built, &manifest.join("plugins"), &names, &plugins);
        copy_plugins(&built, &manifest.join("modules"), &names, &modules);
    }
    println!("cargo:rerun-if-changed=plugins/php-syntax/src/lib.rs");
    println!("cargo:rerun-if-changed=plugins/php-highlight/src/lib.rs");
    println!("cargo:rerun-if-changed=highlight/src/lib.rs");
    println!("cargo:rerun-if-changed=highlight/src/php.rs");
    println!("cargo:rerun-if-changed=highlight/src/blade.rs");
    println!("cargo:rerun-if-changed=plugin-api/src/lib.rs");
    println!("cargo:rerun-if-changed=plugins/xdebug/src/lib.rs");
    println!("cargo:rerun-if-changed=plugins/xdebug/src/dbgp.rs");
    println!("cargo:rerun-if-changed=plugins/laravel-log/src/lib.rs");
    println!("cargo:rerun-if-changed=plugins/laravel-log/src/parse.rs");
    println!("cargo:rerun-if-changed=plugins/db/src/lib.rs");
    println!("cargo:rerun-if-changed=grammars/blade/src/parser.c");
}

/// How cargo names a `cdylib` on the target: `php_syntax.dll` on Windows,
/// `libphp_syntax.so` on Linux, `libphp_syntax.dylib` on macOS.
struct PluginNames {
    prefix: &'static str,
    ext: &'static str,
}

impl PluginNames {
    fn for_target(os: &str) -> Self {
        match os {
            "windows" => Self {
                prefix: "",
                ext: "dll",
            },
            "macos" | "ios" => Self {
                prefix: "lib",
                ext: "dylib",
            },
            _ => Self {
                prefix: "lib",
                ext: "so",
            },
        }
    }
}

/// Copies the named libraries into `dest`. The file keeps cargo's name, so the host
/// finds it by extension on every OS.
///
/// A running IDE keeps its DLLs open, and Windows refuses to overwrite an
/// open DLL, but it does allow renaming one. So a locked plugin is moved
/// aside as `<name>.locked-<pid>` and the fresh copy takes its place; the
/// IDE picks it up on the next start. Leftovers from earlier builds are
/// removed first, once nothing holds them any more.
fn copy_plugins(built: &Path, dest: &Path, names: &PluginNames, libraries: &[&str]) {
    std::fs::create_dir_all(dest).unwrap_or_else(|err| panic!("create {}: {err}", dest.display()));
    remove_stale_copies(dest);
    for name in libraries {
        let file = format!("{}{name}.{}", names.prefix, names.ext);
        let from = built.join(&file);
        let to = dest.join(&file);
        if std::fs::copy(&from, &to).is_ok() {
            continue;
        }
        let aside = dest.join(format!("{file}.locked-{}", std::process::id()));
        std::fs::rename(&to, &aside)
            .unwrap_or_else(|err| panic!("{} is in use and cannot be moved: {err}", to.display()));
        std::fs::copy(&from, &to)
            .unwrap_or_else(|err| panic!("copy {} -> {}: {err}", from.display(), to.display()));
        println!(
            "cargo:warning={} was in use; restart the IDE to load the new plugin",
            to.display()
        );
    }
}

/// Deletes `*.locked-*` copies left by [`copy_plugins`]. A copy still held
/// by a running IDE stays until a later build.
fn remove_stale_copies(dest: &Path) {
    let Ok(entries) = std::fs::read_dir(dest) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if entry.file_name().to_string_lossy().contains(".locked-") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
