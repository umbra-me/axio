//! Settings from `~/.axio/agent/settings.json`, overlaid by a trusted
//! project's `.axio/settings.json`, and the record of which projects are
//! trusted to supply configuration.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub profile: Option<String>,
    /// Clickable terminal links (OSC 8). Unset means on; `false` turns them
    /// off. They are also off when stdout is not a terminal.
    pub hyperlinks: Option<bool>,
    pub import_from_other_harnesses: Option<String>,
    /// Lets sandboxed commands reach the network.
    pub sandbox_network: Option<bool>,
    /// The model compaction runs on: `fast`, `inherit` or a model.
    pub compact_model: Option<String>,
    /// Fast mode by default, on models that have it.
    pub fast_mode: Option<bool>,
    #[serde(default)]
    pub status_line: StatusLine,
    #[serde(default)]
    pub permissions: PermissionSettings,
    #[serde(default)]
    pub subagents: Subagents,
}

/// `"permissions"` in settings.json, as in Claude Code.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionSettings {
    pub default_mode: Option<String>,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

/// `"statusLine"` in settings.json: which items each status line shows;
/// unset means all of them, an empty list hides the line.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StatusLine {
    pub under_prompt: Option<Vec<String>>,
    pub after_turn: Option<Vec<String>>,
}

/// `"subagents"` in settings.json.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Subagents {
    /// Levels below the main agent that may start sub-agents (0 by default).
    pub nesting: Option<u32>,
    /// Deprecated. Accepted for compatibility and ignored.
    pub parallel: Option<usize>,
    /// The model a role's `fast` means.
    pub fast_model: Option<String>,
    /// Fast mode for sub-agents on models that have it (off by default).
    pub fast: Option<bool>,
    /// Models the main agent may pick for roles set to `choose`.
    pub choices: Option<Vec<String>>,
    /// Characters of a sub-agent's answer returned to the main agent.
    pub result_limit: Option<usize>,
    /// Per-role changes that win over the role file.
    #[serde(default)]
    pub roles: std::collections::BTreeMap<String, RoleSettings>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RoleSettings {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub context: Option<String>,
    pub max_turns: Option<usize>,
    pub sandbox: Option<String>,
}

impl Subagents {
    /// Fields set in `over` win; roles merge field by field.
    fn overlay(mut self, over: Subagents) -> Subagents {
        for (name, o) in over.roles {
            let r = self.roles.entry(name).or_default();
            r.model = o.model.or(r.model.take());
            r.effort = o.effort.or(r.effort.take());
            r.context = o.context.or(r.context.take());
            r.max_turns = o.max_turns.or(r.max_turns);
            r.sandbox = o.sandbox.or(r.sandbox.take());
        }
        Subagents {
            nesting: over.nesting.or(self.nesting),
            parallel: over.parallel.or(self.parallel),
            fast_model: over.fast_model.or(self.fast_model),
            fast: over.fast.or(self.fast),
            choices: over.choices.or(self.choices),
            result_limit: over.result_limit.or(self.result_limit),
            roles: self.roles,
        }
    }
}

impl Settings {
    fn read(path: &Path) -> Result<Settings, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Fields set in `over` win.
    fn overlay(self, over: Settings) -> Settings {
        Settings {
            model: over.model.or(self.model),
            effort: over.effort.or(self.effort),
            profile: over.profile.or(self.profile),
            hyperlinks: over.hyperlinks.or(self.hyperlinks),
            import_from_other_harnesses: over
                .import_from_other_harnesses
                .or(self.import_from_other_harnesses),
            sandbox_network: over.sandbox_network.or(self.sandbox_network),
            compact_model: over.compact_model.or(self.compact_model),
            fast_mode: over.fast_mode.or(self.fast_mode),
            permissions: PermissionSettings {
                default_mode: over
                    .permissions
                    .default_mode
                    .or(self.permissions.default_mode),
                // Rules from every scope apply together.
                allow: [self.permissions.allow, over.permissions.allow].concat(),
                deny: [self.permissions.deny, over.permissions.deny].concat(),
            },
            status_line: StatusLine {
                under_prompt: over
                    .status_line
                    .under_prompt
                    .or(self.status_line.under_prompt),
                after_turn: over.status_line.after_turn.or(self.status_line.after_turn),
            },
            subagents: self.subagents.overlay(over.subagents),
        }
    }

    pub fn load(home: &Path, project: Option<&Path>) -> Result<Settings, String> {
        let global = Settings::read(&home.join("settings.json"))?;
        Ok(match project {
            Some(root) => global.overlay(Settings::read(&root.join(".axio/settings.json"))?),
            None => global,
        })
    }
}

/// What `axio doctor` says about one settings file: `ok`, `warn` or `fail`,
/// and why. Whatever [`Settings::load`] refuses fails; keys it ignores warn.
pub fn examine(path: &Path) -> (&'static str, String) {
    if let Err(e) = Settings::read(path) {
        return ("fail", e);
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return ("ok", "not present; defaults apply".into());
    };
    let Ok(serde_json::Value::Object(doc)) = serde_json::from_str(&text) else {
        return ("fail", "must be a JSON object".into());
    };
    // `hooks` belongs to hooks.rs; `permissions` alone has no
    // deny_unknown_fields, so its extra keys are ignored rather than refused.
    let mut unknown: Vec<String> = doc
        .keys()
        .filter(|k| {
            ![
                "model",
                "effort",
                "profile",
                "importFromOtherHarnesses",
                "sandboxNetwork",
                "compactModel",
                "fastMode",
                "statusLine",
                "permissions",
                "subagents",
                "hooks",
            ]
            .contains(&k.as_str())
        })
        .cloned()
        .collect();
    if let Some(permissions) = doc.get("permissions").and_then(|p| p.as_object()) {
        unknown.extend(
            permissions
                .keys()
                .filter(|k| !["defaultMode", "allow", "deny"].contains(&k.as_str()))
                .map(|k| format!("permissions.{k}")),
        );
    }
    if unknown.is_empty() {
        ("ok", "parses; no unknown keys".into())
    } else {
        (
            "warn",
            format!("ignores {}; check the spelling", unknown.join(", ")),
        )
    }
}

/// Sets one key in `home/settings.json`, keeping the others.
pub fn set(home: &Path, key: &str, value: serde_json::Value) -> Result<(), String> {
    let path = home.join("settings.json");
    let mut doc: serde_json::Map<String, serde_json::Value> = match std::fs::read_to_string(&path) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    doc.insert(key.into(), value);
    std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
    std::fs::write(&path, format!("{:#}\n", serde_json::Value::Object(doc)))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Sets a possibly nested key, such as `["subagents", "nesting"]`, in
/// `home/settings.json`, keeping everything else.
pub fn set_path(home: &Path, path: &[&str], value: serde_json::Value) -> Result<(), String> {
    let Some((first, rest)) = path.split_first() else {
        return Err("no setting named".into());
    };
    if rest.is_empty() {
        return set(home, first, value);
    }
    let file = home.join("settings.json");
    let doc: serde_json::Value = match std::fs::read_to_string(&file) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", file.display()))?,
        Err(_) => serde_json::json!({}),
    };
    let mut section = doc
        .get(*first)
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    // Index assignment aborts on a string, number, or array. Null and a
    // missing key can become an object; anything else is left unchanged.
    let mut at = &mut section;
    for (i, key) in rest.iter().enumerate() {
        if !(at.is_object() || at.is_null()) {
            return Err("not an object".into());
        }
        if i + 1 == rest.len() {
            at[*key] = value;
            break;
        }
        if at.get(*key).is_some_and(|v| !v.is_object() && !v.is_null()) {
            return Err("not an object".into());
        }
        if !at.get(*key).is_some_and(|v| v.is_object()) {
            at[*key] = serde_json::json!({});
        }
        at = at.get_mut(*key).ok_or("not an object")?;
    }
    set(home, first, section)
}

/// The nearest ancestor holding `.git` or `.axio`, else `cwd` itself.
pub fn project_root(cwd: &Path) -> PathBuf {
    root_of(cwd, &crate::context::own_dirs())
}

/// The nearest folder with `.git` or `.axio`. The `.axio` folders in
/// `global` hold axio's own settings, so they never mark a project: the home
/// folder would otherwise become the project of every folder under it.
fn root_of(cwd: &Path, global: &[PathBuf]) -> PathBuf {
    cwd.ancestors()
        .find(|d| {
            let marker = d.join(".axio");
            d.join(".git").exists() || (marker.is_dir() && !global.contains(&marker))
        })
        .unwrap_or(cwd)
        .to_path_buf()
}

/// Files in a project that only load once the project is trusted, because
/// they can make axio run programs.
pub fn project_config(root: &Path) -> Vec<PathBuf> {
    [
        ".axio/settings.json",
        ".axio/plugins",
        ".axio/agents",
        ".mcp.json",
    ]
    .iter()
    // Joined part by part so Windows shows its own separators.
    .map(|p| p.split('/').fold(root.to_path_buf(), |a, c| a.join(c)))
    .filter(|p| p.exists())
    .collect()
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Trust {
    #[serde(default)]
    pub trusted: Vec<PathBuf>,
    #[serde(default)]
    pub declined: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Trusted,
    Declined,
    Unknown,
}

impl Trust {
    pub fn load(home: &Path) -> Trust {
        std::fs::read_to_string(home.join("trust.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn decision(&self, root: &Path) -> Decision {
        if self.trusted.iter().any(|p| p == root) {
            Decision::Trusted
        } else if self.declined.iter().any(|p| p == root) {
            Decision::Declined
        } else {
            Decision::Unknown
        }
    }

    pub fn record(&mut self, home: &Path, root: &Path, trusted: bool) -> Result<(), String> {
        self.trusted.retain(|p| p != root);
        self.declined.retain(|p| p != root);
        if trusted {
            self.trusted.push(root.to_path_buf());
        } else {
            self.declined.push(root.to_path_buf());
        }
        std::fs::create_dir_all(home).map_err(|e| format!("{}: {e}", home.display()))?;
        let path = home.join("trust.json");
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&path, text + "\n").map_err(|e| format!("{}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_global_axio_folder_does_not_make_home_a_project() {
        let t = std::env::temp_dir().join(format!("axio-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let (home, work) = (t.join("home"), t.join("home/notes/today"));
        std::fs::create_dir_all(home.join(".axio/plugins")).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let global = [home.join(".axio")];
        assert_eq!(root_of(&work, &global), work, "home's .axio is axio's own");
        std::fs::create_dir_all(home.join("notes/.axio")).unwrap();
        assert_eq!(root_of(&work, &global), home.join("notes"));
        std::fs::create_dir_all(work.join(".git")).unwrap();
        assert_eq!(root_of(&work, &global), work);
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn set_path_writes_nested_keys_and_keeps_the_rest() {
        let home = std::env::temp_dir().join(format!("axio-set-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("settings.json"),
            r#"{"effort": "high", "subagents": {"nesting": 1}}"#,
        )
        .unwrap();
        set_path(&home, &["subagents", "parallel"], serde_json::json!(2)).unwrap();
        set_path(&home, &["fastMode"], serde_json::json!(true)).unwrap();
        let s = Settings::load(&home, None).unwrap();
        assert_eq!(
            (s.subagents.parallel, s.subagents.nesting),
            (Some(2), Some(1))
        );
        assert_eq!(
            (s.effort.as_deref(), s.fast_mode),
            (Some("high"), Some(true))
        );
    }

    #[test]
    fn set_path_does_not_panic_when_a_parent_is_not_an_object() {
        let home = tmp("set-path-shape");
        let file = home.join("settings.json");
        let original = r#"{"subagents":"nope","a":{"b":1}}"#;
        std::fs::write(&file, original).unwrap();
        // A string where an object is required used to abort in serde_json's
        // index assignment (`cannot access key "parallel" in JSON string`).
        let err = set_path(&home, &["subagents", "parallel"], serde_json::json!(true))
            .expect_err("a string cannot hold a nested setting");
        assert!(err.contains("not an object"), "{err}");
        let err = set_path(&home, &["a", "b", "c"], serde_json::json!(1))
            .expect_err("a number cannot hold a nested setting");
        assert!(err.contains("not an object"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
        let _ = std::fs::remove_dir_all(&home);
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("axio-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn project_settings_overlay_global_ones() {
        let home = tmp("home");
        let root = tmp("proj");
        std::fs::write(
            home.join("settings.json"),
            r#"{"model": "anthropic/a", "effort": "high", "unknownKey": 1}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join(".axio")).unwrap();
        std::fs::write(root.join(".axio/settings.json"), r#"{"model": "openai/b"}"#).unwrap();
        let s = Settings::load(&home, Some(&root)).unwrap();
        assert_eq!(
            (s.model.as_deref(), s.effort.as_deref()),
            (Some("openai/b"), Some("high"))
        );
        let s = Settings::load(&home, None).unwrap();
        assert_eq!(s.model.as_deref(), Some("anthropic/a"));
        assert_eq!(project_config(&root), [root.join(".axio/settings.json")]);
        std::fs::write(home.join("settings.json"), "{").unwrap();
        assert!(
            Settings::load(&home, None).is_err(),
            "a broken settings file is reported"
        );
        for d in [home, root] {
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn finds_the_project_root_above_cwd() {
        let root = tmp("root");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        assert_eq!(project_root(&root.join("a/b")), root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn remembers_trust_decisions() {
        let home = tmp("trust");
        let mut t = Trust::load(&home);
        let p = Path::new("/work/p");
        assert_eq!(t.decision(p), Decision::Unknown);
        t.record(&home, p, false).unwrap();
        assert_eq!(Trust::load(&home).decision(p), Decision::Declined);
        t.record(&home, p, true).unwrap();
        let reloaded = Trust::load(&home);
        assert_eq!(reloaded.decision(p), Decision::Trusted);
        assert!(reloaded.declined.is_empty());
        std::fs::remove_dir_all(home).unwrap();
    }
}
