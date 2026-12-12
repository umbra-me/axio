//! `axio settings`: read and change settings.json without starting a
//! session, so it works offline and before any sign-in.

use crate::settings;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub const USAGE: &str = "Usage: axio settings [--project [--force]] get <key>
       axio settings [--project [--force]] set <key> <value>
       axio settings [--project] list [--json]
       axio settings path

With no arguments at a terminal, the list /settings shows; each change is
saved as it is made, and Esc leaves it.

  get    a setting's value as the files in effect give it
  set    the value is JSON when it parses, otherwise text; null removes it
  list   every setting that is set, or the whole object with --json
  path   the settings files in effect, in the order they apply

Keys are dotted, such as statusLine.afterTurn. Writes go to
~/.axio/agent/settings.json, or this project's .axio/settings.json with
--project, which also makes get and list read only that file. A project
that is not trusted is written only with --force. Options come before the
command; after it every word is a key or a value, and -- ends the options.";

pub fn main(args: &[String], home: &Path, cwd: &Path) -> Result<ExitCode, String> {
    let (mut project, mut force) = (false, false);
    let mut rest: Vec<&str> = Vec::new();
    let mut words = args.iter().map(String::as_str);
    for a in words.by_ref() {
        match a {
            "--project" => project = true,
            "--force" => force = true,
            "--" => break,
            o if o.starts_with('-') => return Err(format!("unknown option {o}\n\n{USAGE}")),
            command => {
                rest.push(command);
                break;
            }
        }
    }
    rest.extend(words);
    // After the command, `--` only marks where values start.
    if let Some(i) = rest.iter().skip(1).position(|a| *a == "--") {
        rest.remove(i + 1);
    }
    let root = settings::project_root(cwd);
    let project_file = root.join(".axio").join("settings.json");
    let files = if project {
        vec![project_file.clone()]
    } else {
        settings::files(home, cwd)
    };
    match rest.as_slice() {
        [] if project => {
            return Err(
                "the settings list changes your own settings; --project works with get, set and list"
                    .into(),
            );
        }
        [] => return interactive(home, cwd),
        ["get", key] => {
            settings::check_key(key)?;
            match settings::get(&files, key)? {
                Some(serde_json::Value::String(s)) => println!("{s}"),
                Some(v) => println!("{v}"),
                None => return Err(format!("{key} is not set")),
            }
        }
        ["set", key, value] => {
            let file = if project {
                project_target(home, &root, force)?
            } else {
                home.join("settings.json")
            };
            settings::write(&file, key, settings::value(value))?;
        }
        ["list"] => {
            for (key, value) in settings::flat(&settings::merged(&files)?) {
                println!("{key} = {value}");
            }
        }
        ["list", "--json"] => println!("{:#}", settings::merged(&files)?),
        ["path"] => {
            for f in &files {
                println!("{}", f.display());
            }
        }
        _ => return Err(USAGE.into()),
    }
    Ok(ExitCode::SUCCESS)
}

/// The project's settings file to write, said with whether the project is
/// trusted. Never through a link, which could point anywhere (such as the
/// user's own settings), and not in a project that is not trusted unless
/// `force`.
fn project_target(home: &Path, root: &Path, force: bool) -> Result<PathBuf, String> {
    let dir = root.join(".axio");
    let file = dir.join("settings.json");
    for p in [&dir, &file] {
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!(
                "{} is a link; refusing to write through it",
                p.display()
            ));
        }
    }
    if std::fs::symlink_metadata(&file).is_ok_and(|m| !m.is_file()) {
        return Err(format!("{} is not a regular file", file.display()));
    }
    let trusted = settings::Trust::load(home).decision(root) == settings::Decision::Trusted;
    match (trusted, force) {
        (true, _) => eprintln!(
            "axio: {} is trusted; writing {}",
            root.display(),
            file.display()
        ),
        (false, true) => eprintln!(
            "axio: {} is not trusted; writing {} anyway (--force); it applies once you trust the project",
            root.display(),
            file.display()
        ),
        (false, false) => {
            return Err(format!(
                "{} is not trusted, so its settings are not in effect; trust it when axio asks at the next start, or pass --force to write anyway",
                root.display()
            ));
        }
    }
    Ok(file)
}

/// The `/settings` list at a terminal; elsewhere there is nothing to show.
fn interactive(home: &Path, cwd: &Path) -> Result<ExitCode, String> {
    #[cfg(feature = "tui")]
    {
        use std::io::IsTerminal;
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            axio_tui::settings(home, cwd)?;
            return Ok(ExitCode::SUCCESS);
        }
    }
    let _ = (home, cwd);
    Err(USAGE.into())
}
