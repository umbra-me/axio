//! The first-run questions, again with `axio setup`: each with a default,
//! skippable with Esc, and saved as it is answered, so a run cut short
//! resumes where it stopped.

use crate::first_run::{self, Step};
use crate::interactive::{self, ModelCache, note};
use crate::menu::{self, Choice, Picker};
use crate::provider::{self, Model};
use crate::{settings, ui};
use std::path::{Path, PathBuf};

/// Asks `steps` in order, before any session: what they save is what the
/// next session starts from.
pub fn ask(steps: &[Step], term: &mut ui::Term, home: &Path, models: &mut ModelCache) {
    let mut signed = None;
    for step in steps {
        match step {
            Step::SignIn => signed = sign_in(term),
            Step::Model => model(term, home, models, signed.as_deref()),
            Step::Import => import(term, home),
            Step::Profile => profile(term, home),
            Step::Theme => theme(term, home),
            Step::Pieces => pieces(term),
        }
    }
}

/// A picker that starts on `default`; `None` is Esc.
fn pick(term: &mut ui::Term, title: &str, choices: Vec<Choice>, default: usize) -> Option<usize> {
    let keys = term.keys.as_mut().expect("keys");
    let picker =
        Picker::new(title, choices, Some(default)).with_hint("↑↓ move · Enter chooses · Esc skips");
    menu::pick(keys, picker, term.color)
}

fn current(home: &Path) -> settings::Settings {
    settings::Settings::load(home, None).unwrap_or_default()
}

fn save(term: &ui::Term, home: &Path, key: &str, value: serde_json::Value, said: &str) {
    match settings::set(home, key, value) {
        Ok(()) => note(term, said),
        Err(e) => note(term, &format!("axio: {e}")),
    }
}

/// The existing list; the default is the first provider with a key in the
/// environment, else Anthropic.
fn sign_in(term: &mut ui::Term) -> Option<String> {
    let choices = interactive::provider_choices(&provider::signed_in(), "");
    let names: Vec<String> = choices.iter().map(|c| c.label.clone()).collect();
    let default = names
        .iter()
        .position(|p| !interactive::keys_in_environment(p).is_empty())
        .unwrap_or(0);
    match pick(term, "Sign in to", choices, default) {
        Some(i) => interactive::login_to(term, &names[i]),
        None => {
            note(
                term,
                "not signed in: /login signs in from a session, and ax setup asks again",
            );
            None
        }
    }
}

/// The models of the provider just signed in, else of the default model's
/// provider, else of the first one signed in. The default is the one
/// configured, else axio's default model, else the first listed.
fn model(term: &mut ui::Term, home: &Path, models: &mut ModelCache, signed: Option<&str>) {
    let configured = current(home).model;
    let signed_in = provider::signed_in();
    let Some(provider) = signed
        .map(String::from)
        .or_else(|| {
            configured
                .as_deref()
                .map(|m| Model::parse(m).provider)
                .filter(|p| signed_in.contains(p))
        })
        .or_else(|| signed_in.first().cloned())
    else {
        return note(
            term,
            "no provider is signed in, so there is no model to pick yet",
        );
    };
    interactive::load_models(std::slice::from_ref(&provider), models, term);
    let specs = models.get(&provider).cloned().unwrap_or_default();
    // Free text here would be saved and sent as the model, even a key
    // pasted by mistake: with no list, name the command instead.
    let spec = if specs.is_empty() {
        return note(
            term,
            &format!(
                "no model list from {provider}; axio settings set model {provider}/<model> sets the default"
            ),
        );
    } else {
        let recommended = specs.iter().position(|s| s == provider::DEFAULT_MODEL);
        let default = configured
            .as_ref()
            .and_then(|c| specs.iter().position(|s| s == c))
            .or(recommended)
            .unwrap_or(0);
        let shown = configured.as_deref().unwrap_or("");
        let choices = specs
            .iter()
            .map(|s| {
                let short = s.strip_prefix(&format!("{provider}/")).unwrap_or(s);
                let detail =
                    interactive::model_detail(s, &provider, shown, Some(provider::DEFAULT_MODEL));
                Choice::new(short, detail)
            })
            .collect();
        match pick(term, "Default model", choices, default) {
            Some(i) => specs[i].clone(),
            None => return,
        }
    };
    save(
        term,
        home,
        "model",
        serde_json::json!(spec),
        &format!("model: {spec} (default for new sessions)"),
    );
}

/// Only when `axio import` would find something. Default: no.
fn import(term: &mut ui::Term, home: &Path) {
    let Some(user_home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let items = crate::import::scan(&user_home);
    let mut record = crate::import::Record::load(home);
    let pending = record.pending(&items);
    if record.never || pending.is_empty() {
        return;
    }
    let mut harnesses: Vec<&str> = pending.iter().map(|i| i.harness).collect();
    harnesses.dedup();
    let choices = vec![
        Choice::new(
            "no",
            "keep to axio's own; `axio import` offers them any time",
        ),
        Choice::new(
            "yes",
            format!(
                "skills and roles from {}; hooks, plugins and MCP servers wait for `axio import`",
                harnesses.join(", ")
            ),
        ),
    ];
    match pick(term, "Import from other tools?", choices, 0) {
        None => {}
        Some(0) => save(
            term,
            home,
            "importFromOtherHarnesses",
            serde_json::json!("off"),
            "import: no",
        ),
        // Only harness names were shown, so nothing that starts a program
        // is taken here: `axio import` lists each of those.
        Some(_) => {
            let (taken, left) = record.accept_inert(&pending);
            if let Err(e) = record.save(home) {
                return note(term, &format!("axio: {e}"));
            }
            let left = match left {
                0 => String::new(),
                n => format!(
                    "; {n} hook, plugin or MCP server item(s) left for `axio import`, which lists each"
                ),
            };
            save(
                term,
                home,
                "importFromOtherHarnesses",
                serde_json::json!("ask"),
                &format!("import: {taken} item(s) from other harnesses{left}"),
            );
        }
    }
}

fn profile(term: &mut ui::Term, home: &Path) {
    const PROFILES: [(&str, &str); 3] = [
        ("minimal", "Read, Write, Edit and Bash only"),
        (
            "standard",
            "adds search, a task list, background commands, sub-agents and web search",
        ),
        ("full", "standard plus WebFetch and a sandbox for Bash"),
    ];
    let configured = current(home).profile;
    let want = configured.as_deref().unwrap_or(crate::profile::DEFAULT);
    let default = PROFILES.iter().position(|(p, _)| *p == want).unwrap_or(1);
    let choices = PROFILES.iter().map(|(p, d)| Choice::new(*p, *d)).collect();
    let Some(i) = pick(term, "Profile", choices, default) else {
        return;
    };
    match crate::profile::set_default(home, PROFILES[i].0) {
        Ok(name) => note(term, &format!("profile: {name}")),
        Err(e) => note(term, &format!("axio: {e}")),
    }
}

fn theme(term: &mut ui::Term, home: &Path) {
    // Both colour themes use the terminal's own palette, so they look the
    // same today; `light` is kept so the choice stands when they differ.
    const THEMES: [(&str, &str); 3] = [
        ("dark", "colour in the terminal's own palette"),
        ("light", "the same as dark for now: the terminal's palette"),
        ("none", "no colour, as with NO_COLOR"),
    ];
    let configured = current(home).theme;
    let fallback = if std::env::var_os("NO_COLOR").is_some() {
        "none"
    } else {
        "dark"
    };
    let default = THEMES
        .iter()
        .position(|(t, _)| *t == configured.as_deref().unwrap_or(fallback))
        .unwrap_or(0);
    // A sample in the terminal's own colours, which both colour themes use.
    eprintln!(
        "{} src/main.rs {} {} {}",
        term.paint("\x1b[36m", "● Edit"),
        term.paint("\x1b[32m", "+12"),
        term.paint("\x1b[31m", "-3"),
        term.dim("· 1.2k tokens · 3.4s")
    );
    let choices = THEMES.iter().map(|(t, d)| Choice::new(*t, *d)).collect();
    let Some(i) = pick(term, "Theme", choices, default) else {
        return;
    };
    let name = THEMES[i].0;
    save(
        term,
        home,
        "theme",
        serde_json::json!(name),
        &format!("theme: {name}"),
    );
    term.set_theme(Some(name));
    if name == "none" {
        term.color = false;
    }
}

/// The pieces to add beside axio. Default: none.
fn pieces(term: &mut ui::Term) {
    const CHOICES: [(&str, &str, &[&str]); 4] = [
        ("none", "axio alone", &[]),
        (
            "desktop app",
            "axio-gui, the same sessions in a window",
            &["gui"],
        ),
        (
            "dictation",
            "push-to-talk, speech to text on this machine",
            &["dictation"],
        ),
        (
            "both",
            "the desktop app and dictation",
            &["gui", "dictation"],
        ),
    ];
    let file = first_run::pieces_file();
    let chosen = first_run::pieces(&file)["pieces"].clone();
    let default = CHOICES
        .iter()
        .position(|(_, _, ids)| serde_json::json!(ids) == chosen)
        .unwrap_or(0);
    let choices = CHOICES
        .iter()
        .map(|(p, d, _)| Choice::new(*p, *d))
        .collect();
    let Some(i) = pick(term, "Pieces to add", choices, default) else {
        return;
    };
    let (label, _, ids) = CHOICES[i];
    match first_run::save_piece(&file, "pieces", serde_json::json!(ids)) {
        Ok(()) if ids.is_empty() => note(term, "pieces: none"),
        Ok(()) => note(
            term,
            &format!("pieces: {label}, noted in {}", file.display()),
        ),
        Err(e) => note(term, &format!("axio: {e}")),
    }
}
