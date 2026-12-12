//! First run: whether setup runs before a terminal session (one file stat
//! once it has finished), the questions `axio setup` asks, and which of
//! them are answered on disk already. Asking them is the terminal front
//! end's.

use crate::settings::Settings;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The first-run questions, in the order they are asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    SignIn,
    Model,
    Import,
    Profile,
    Theme,
    Pieces,
}

impl Step {
    pub const ALL: [Step; 6] = [
        Step::SignIn,
        Step::Model,
        Step::Import,
        Step::Profile,
        Step::Theme,
        Step::Pieces,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Step::SignIn => "sign-in",
            Step::Model => "model",
            Step::Import => "import",
            Step::Profile => "profile",
            Step::Theme => "theme",
            Step::Pieces => "pieces",
        }
    }

    pub fn parse(name: &str) -> Result<Step, String> {
        if matches!(name, "login" | "signin") {
            return Ok(Step::SignIn);
        }
        Step::ALL
            .into_iter()
            .find(|s| s.name() == name)
            .ok_or_else(|| {
                let names: Vec<&str> = Step::ALL.iter().map(|s| s.name()).collect();
                format!("no setup step {name}; the steps are {}", names.join(", "))
            })
    }
}

/// Setup finished, or a start found the model's provider usable before
/// setup ever ran: a normal start looks at this file and nothing more.
fn done_file(home: &Path) -> PathBuf {
    home.join("setup.done")
}

/// Setup began and has not finished: the next start at a terminal resumes
/// it, even though signing in, its first step, already worked.
fn started_file(home: &Path) -> PathBuf {
    home.join("setup.started")
}

/// Whether a start at a terminal runs setup first. `usable` says whether
/// the model axio would use has what its provider needs; it is asked only
/// while setup has never finished.
pub fn needed(home: &Path, usable: impl FnOnce() -> bool) -> bool {
    if done_file(home).exists() {
        return false;
    }
    if started_file(home).exists() {
        return true;
    }
    if usable() {
        let _ = mark(&done_file(home));
        return false;
    }
    true
}

/// Records that setup began, before its first question.
pub fn begin(home: &Path) -> Result<(), String> {
    mark(&started_file(home))
}

/// Records that setup ran to its end, answered or skipped.
pub fn finish(home: &Path) -> Result<(), String> {
    mark(&done_file(home))?;
    match std::fs::remove_file(started_file(home)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {e}", started_file(home).display()))
        }
        _ => Ok(()),
    }
}

fn mark(file: &Path) -> Result<(), String> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(file, "").map_err(|e| format!("{}: {e}", file.display()))
}

/// One line naming what to run when `provider` has no key, for the runs
/// that cannot ask: `-p`, pipes, `axio work` and `CI`.
pub fn hint(provider: &str) -> Option<String> {
    if !crate::auth::missing_key(provider) {
        return None;
    }
    Some(match provider {
        crate::provider::responses::PROVIDER => crate::provider::responses::CONFIG_HINT.into(),
        crate::chatgpt::PROVIDER => "not signed in to ChatGPT; run ax setup".to_string(),
        p => format!(
            "not signed in; run ax setup or set {}",
            crate::auth::key_names(p)[0]
        ),
    })
}

/// `pieces.json`, where the installer writes its choices (`preset`, the
/// pieces). It sits beside the agent folder in `~/.axio`, or in
/// `AXIO_HOME` when that is set.
pub fn pieces_file() -> PathBuf {
    if let Some(dir) = std::env::var_os("AXIO_HOME") {
        return PathBuf::from(dir).join("pieces.json");
    }
    match crate::context::home().parent() {
        Some(axio) => axio.join("pieces.json"),
        None => PathBuf::from("pieces.json"),
    }
}

/// `pieces.json` as an object; missing or unreadable is empty.
pub fn pieces(file: &Path) -> Value {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}))
}

/// Sets `key` in `pieces.json`, keeping the rest, under the same lock and
/// whole-file replace as settings. A file that is there but is not a JSON
/// object is left alone.
pub fn save_piece(file: &Path, key: &str, value: Value) -> Result<(), String> {
    let mut value = Some(value);
    crate::settings::update_object(file, &mut |doc| {
        doc.insert(key.into(), value.take().unwrap_or_default());
        Ok(())
    })
}

/// The questions setup asks: all but those answered in settings or by the
/// installer in `pieces`, and the sign-in once the model's provider is
/// usable (`signed_in`), as when setup resumes after it. The installer's
/// `preset` is no profile: only a profile in settings skips that question.
pub fn unanswered(settings: &Settings, pieces: &Value, signed_in: bool) -> Vec<Step> {
    Step::ALL
        .into_iter()
        .filter(|s| match s {
            Step::SignIn => !signed_in,
            Step::Model => settings.model.is_none(),
            Step::Import => settings.import_from_other_harnesses.is_none(),
            Step::Profile => settings.profile.is_none(),
            Step::Theme => settings.theme.is_none(),
            Step::Pieces => pieces.get("pieces").is_none(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("axio-first-run-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn setup_runs_until_it_finishes_and_then_costs_a_stat() {
        let home = scratch("markers");
        // Never set up and nothing usable: set up.
        assert!(needed(&home, || false));
        // Never set up but the model's provider works (an older install,
        // or a key in the environment): no setup, and never asked again.
        assert!(!needed(&home, || true));
        assert!(!needed(&home, || panic!("only the done file is looked at")));
        // Setup that began and did not finish resumes even once signed in,
        // which is what a sign-in in its first step does.
        let fresh = scratch("markers-fresh");
        begin(&fresh).unwrap();
        assert!(needed(&fresh, || true));
        finish(&fresh).unwrap();
        assert!(!needed(&fresh, || panic!(
            "only the done file is looked at"
        )));
        std::fs::remove_dir_all(home).unwrap();
        std::fs::remove_dir_all(fresh).unwrap();
    }

    #[test]
    fn answers_on_disk_are_not_asked_again() {
        let none = Settings::default();
        assert_eq!(unanswered(&none, &serde_json::json!({}), false), Step::ALL);
        let set: Settings =
            serde_json::from_str(r#"{"model": "openai/x", "theme": "light", "profile": "full"}"#)
                .unwrap();
        let installer = serde_json::json!({"preset": "full", "pieces": ["gui"]});
        assert_eq!(
            unanswered(&set, &installer, false),
            [Step::SignIn, Step::Import]
        );
        // The installer's preset alone is no profile: it is still asked.
        let preset_only: Settings = serde_json::from_str(r#"{"model": "openai/x"}"#).unwrap();
        assert!(unanswered(&preset_only, &installer, false).contains(&Step::Profile));
        let profile: Settings = serde_json::from_str(r#"{"profile": "minimal"}"#).unwrap();
        assert!(!unanswered(&profile, &serde_json::json!({}), false).contains(&Step::Profile));
        // Resuming once a provider works starts after the sign-in.
        assert_eq!(
            unanswered(&none, &serde_json::json!({}), true),
            Step::ALL[1..]
        );
    }

    #[test]
    fn steps_by_name() {
        assert_eq!(Step::parse("theme"), Ok(Step::Theme));
        assert_eq!(Step::parse("login"), Ok(Step::SignIn));
        let e = Step::parse("colours").unwrap_err();
        assert!(
            e.contains("no setup step colours") && e.contains("theme"),
            "{e}"
        );
    }

    #[test]
    fn pieces_keep_what_the_installer_wrote() {
        let dir = std::env::temp_dir().join(format!("axio-pieces-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("pieces.json");
        assert_eq!(pieces(&file), serde_json::json!({}));
        save_piece(&file, "pieces", serde_json::json!([])).unwrap();
        std::fs::write(&file, r#"{"preset": "standard"}"#).unwrap();
        save_piece(&file, "pieces", serde_json::json!(["gui"])).unwrap();
        assert_eq!(
            pieces(&file),
            serde_json::json!({"preset": "standard", "pieces": ["gui"]})
        );
        std::fs::write(&file, "[").unwrap();
        assert!(save_piece(&file, "pieces", serde_json::json!([])).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pieces_writers_keep_each_others_answers() {
        let dir = scratch("pieces-race");
        let file = dir.join("pieces.json");
        let writers: Vec<_> = (0..8)
            .map(|t| {
                let file = file.clone();
                std::thread::spawn(move || {
                    for i in 0..10 {
                        save_piece(&file, &format!("k{t}x{i}"), serde_json::json!(i)).unwrap();
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        assert_eq!(pieces(&file).as_object().unwrap().len(), 80);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
