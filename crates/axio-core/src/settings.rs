//! Settings from `~/.axio/agent/settings.json`, overlaid by a trusted
//! project's `.axio/settings.json`, and the record of which projects are
//! trusted to supply configuration.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A JSON object, as settings files hold.
pub type Object = Map<String, Value>;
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
    /// Colours for code blocks in the terminal: `dark`, `light` or `none`.
    pub theme: Option<String>,
    /// An unfocused terminal's notification mode, off when not set.
    pub notify: Option<Notify>,
    /// Replaces axio's base system prompt: text, or `@file`.
    pub system_prompt: Option<String>,
    /// Added to the system prompt: text, or `@file`.
    pub append_system_prompt: Option<String>,
    /// Add a short git summary to the system prompt. Off when unset.
    pub git_context: Option<bool>,
    #[serde(default)]
    pub status_line: StatusLine,
    #[serde(default)]
    pub permissions: PermissionSettings,
    #[serde(default)]
    pub subagents: Subagents,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Notify {
    #[default]
    Off,
    Bell,
    Osc,
}

impl Notify {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "bell" => Some(Self::Bell),
            "osc" => Some(Self::Osc),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Bell => "bell",
            Self::Osc => "osc",
        }
    }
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
            theme: over.theme.or(self.theme),
            notify: over.notify.or(self.notify),
            system_prompt: over.system_prompt.or(self.system_prompt),
            append_system_prompt: over.append_system_prompt.or(self.append_system_prompt),
            git_context: over.git_context.or(self.git_context),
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
        let global = Settings::read(&home.join("settings.json"))?.anchor(home);
        Ok(match project {
            Some(root) => {
                global.overlay(Settings::read(&root.join(".axio/settings.json"))?.anchor(root))
            }
            None => global,
        })
    }

    /// `files` overlaid in order, as startup does.
    pub fn from_files(files: &[PathBuf]) -> Result<Settings, String> {
        files.iter().try_fold(Settings::default(), |all, f| {
            Ok(all.overlay(Settings::read(f)?))
        })
    }

    /// Prompt `@file`s made absolute from `dir`, so a relative one is read
    /// beside its settings and never from whatever folder axio runs in.
    fn anchor(mut self, dir: &Path) -> Settings {
        for value in [&mut self.system_prompt, &mut self.append_system_prompt]
            .into_iter()
            .flatten()
        {
            if let Some(name) = value.strip_prefix('@') {
                *value = format!("@{}", crate::path::resolve(dir, name).display());
            }
        }
        self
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
        .filter(|k| k.contains('.') || !KEYS.contains(&k.as_str()))
        .cloned()
        .collect();
    if let Some(permissions) = doc.get("permissions").and_then(|p| p.as_object()) {
        unknown.extend(
            permissions
                .keys()
                .filter(|k| !known(&format!("permissions.{k}")))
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

/// Every key settings.json takes, dotted as `axio settings` names them;
/// `*` stands for any one name.
pub const KEYS: &[&str] = &[
    "model",
    "effort",
    "profile",
    "hyperlinks",
    "fastMode",
    "theme",
    "compactModel",
    "notify",
    "systemPrompt",
    "appendSystemPrompt",
    "gitContext",
    "sandboxNetwork",
    "importFromOtherHarnesses",
    "statusLine",
    "statusLine.underPrompt",
    "statusLine.afterTurn",
    "permissions",
    "permissions.defaultMode",
    "permissions.allow",
    "permissions.deny",
    "subagents",
    "subagents.nesting",
    "subagents.parallel",
    "subagents.fastModel",
    "subagents.fast",
    "subagents.choices",
    "subagents.resultLimit",
    "subagents.roles",
    "subagents.roles.*",
    "subagents.roles.*.model",
    "subagents.roles.*.effort",
    "subagents.roles.*.context",
    "subagents.roles.*.maxTurns",
    "subagents.roles.*.sandbox",
    "hooks",
    "hooks.*",
];

fn matches(pattern: &str, key: &str) -> bool {
    pattern.split('.').count() == key.split('.').count()
        && pattern
            .split('.')
            .zip(key.split('.'))
            .all(|(p, k)| p == "*" || p == k)
}

/// Whether `key` is one settings.json takes: a known key, a hook only for
/// an event axio runs.
fn known(key: &str) -> bool {
    let parts: Vec<&str> = key.split('.').collect();
    if parts.iter().any(|p| p.is_empty()) || !KEYS.iter().any(|p| matches(p, key)) {
        return false;
    }
    match parts.as_slice() {
        ["hooks", event] => crate::hooks::Event::ALL.iter().any(|e| e.name() == *event),
        _ => true,
    }
}

/// Whether settings.json takes `key`; if not, the error names the closest
/// key it does take.
pub fn check_key(key: &str) -> Result<(), String> {
    if known(key) {
        return Ok(());
    }
    let parts: Vec<&str> = key.split('.').collect();
    let mut candidates = Vec::new();
    for pattern in KEYS {
        let segments: Vec<&str> = pattern.split('.').collect();
        if segments.first() == Some(&"hooks") && segments.len() == 2 {
            for e in crate::hooks::Event::ALL {
                candidates.push(format!("hooks.{}", e.name()));
            }
            continue;
        }
        // A role's name is the one typed, when there is one to take.
        let filled: Vec<&str> = segments
            .iter()
            .enumerate()
            .map(|(i, s)| match (*s, parts.get(i)) {
                ("*", Some(typed)) => typed,
                (s, _) => s,
            })
            .collect();
        candidates.push(filled.join("."));
    }
    let closest = candidates
        .into_iter()
        .filter(|k| known(k))
        .min_by_key(|k| distance(&k.to_lowercase(), &key.to_lowercase()))
        .unwrap_or_else(|| "model".into());
    Err(format!(
        "unknown setting `{key}`; did you mean `{closest}`?"
    ))
}

/// Edits from `a` to `b`, by Levenshtein.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (diagonal + usize::from(ca != *cb))
                .min(row[j] + 1)
                .min(above + 1);
            diagonal = above;
        }
    }
    row[b.len()]
}

/// A value from the command line: JSON when it parses, else the text.
pub fn value(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|_| serde_json::Value::String(text.into()))
}

/// A settings file as an object: `None` when it is missing. A file that is
/// there but is not a JSON object is an error, since writing over it would
/// lose what it holds.
fn read_doc(path: &Path) -> Result<Option<serde_json::Map<String, serde_json::Value>>, String> {
    match std::fs::metadata(path) {
        Ok(m) if !m.is_file() => return Err(format!("{} is not a regular file", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        _ => {}
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    match serde_json::from_str(&text) {
        Ok(serde_json::Value::Object(doc)) => Ok(Some(doc)),
        Ok(_) => Err(format!(
            "{} is not a JSON object; fix it and try again",
            path.display()
        )),
        Err(e) => Err(format!(
            "{} does not parse ({e}); fix it and try again",
            path.display()
        )),
    }
}

/// The settings files in effect for `cwd`, in the order they apply: the
/// user's, then a trusted project's.
pub fn files(home: &Path, cwd: &Path) -> Vec<PathBuf> {
    let mut files = vec![home.join("settings.json")];
    let root = project_root(cwd);
    let project = root.join(".axio").join("settings.json");
    if project.is_file() && Trust::load(home).decision(&root) == Decision::Trusted {
        files.push(project);
    }
    files
}

/// What `files` put in effect, merged as startup merges them: later files
/// win key by key, a null leaves the earlier value, and permission rules
/// and hooks from every file apply. Keys startup ignores are left out.
pub fn merged(files: &[PathBuf]) -> Result<Value, String> {
    // Whatever would stop startup stops this too.
    Settings::from_files(files)?;
    let mut all = Map::new();
    for f in files {
        merge(&mut all, read_doc(f)?.unwrap_or_default(), "");
    }
    Ok(Value::Object(all))
}

fn merge(into: &mut Map<String, Value>, over: Map<String, Value>, prefix: &str) {
    for (k, v) in over {
        let key = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        if v.is_null() || !known(&key) {
            continue;
        }
        let adds =
            key.starts_with("hooks.") || key == "permissions.allow" || key == "permissions.deny";
        match (into.entry(k).or_insert(Value::Null), v) {
            (Value::Array(a), Value::Array(b)) if adds => a.extend(b),
            (Value::Object(a), Value::Object(b)) => merge(a, b, &key),
            (here, Value::Object(b)) => {
                let mut fresh = Map::new();
                merge(&mut fresh, b, &key);
                *here = Value::Object(fresh);
            }
            (here, v) => *here = v,
        }
    }
    into.retain(|_, v| !v.is_null() && v.as_object().is_none_or(|m| !m.is_empty()));
}

/// The value of a dotted `key` in effect across `files`, if any sets it.
pub fn get(files: &[PathBuf], key: &str) -> Result<Option<serde_json::Value>, String> {
    let all = merged(files)?;
    Ok(key
        .split('.')
        .try_fold(&all, |at, k| at.get(k))
        .filter(|v| !v.is_null())
        .cloned())
}

/// `doc` as dotted keys and values, down to the keys settings.json names.
pub fn flat(doc: &serde_json::Value) -> Vec<(String, serde_json::Value)> {
    fn walk(prefix: &str, v: &serde_json::Value, out: &mut Vec<(String, serde_json::Value)>) {
        // Known keys go further down: `statusLine` holds `statusLine.afterTurn`.
        let deeper = |p: &str| {
            let n = p.split('.').count();
            KEYS.iter().any(|k| {
                let parts: Vec<&str> = k.split('.').collect();
                parts.len() > n && matches(&parts[..n].join("."), p)
            })
        };
        match v.as_object() {
            Some(map) if prefix.is_empty() || deeper(prefix) => {
                for (k, v) in map {
                    let key = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    walk(&key, v, out);
                }
            }
            _ => out.push((prefix.to_string(), v.clone())),
        }
    }
    let mut out = Vec::new();
    walk("", doc, &mut out);
    out
}

/// What startup would refuse or skip in `doc`, the settings file `file`.
fn problems(doc: &serde_json::Value, file: &Path) -> Vec<String> {
    let mut out = Vec::new();
    // From text, as startup reads it, which also keeps one deserializer.
    let settings = match serde_json::from_str::<Settings>(&doc.to_string()) {
        Ok(s) => s,
        Err(e) => return vec![e.to_string()],
    };
    if let Some(mode) = &settings.permissions.default_mode
        && crate::permissions::Mode::parse(mode).is_none()
    {
        out.push(format!(
            "unknown permission mode {mode}: default, acceptEdits, plan or bypassPermissions"
        ));
    }
    for rule in settings
        .permissions
        .allow
        .iter()
        .chain(&settings.permissions.deny)
    {
        if crate::permissions::Rule::parse(rule).is_none() {
            out.push(format!("{rule:?} is not a permission rule"));
        }
    }
    if let Some(name) = &settings.profile {
        let homes = [
            file.parent().map(Path::to_path_buf),
            Some(crate::context::home()),
        ];
        if !homes
            .iter()
            .flatten()
            .any(|h| crate::profile::load(h, name).is_ok())
        {
            out.push(format!(
                "unknown profile {name}: minimal, standard, full or one in profiles/"
            ));
        }
    }
    if let Some(v) = &settings.import_from_other_harnesses
        && !matches!(v.as_str(), "ask" | "off")
    {
        out.push(format!("{v} is not ask or off"));
    }
    if let Some(v) = &settings.theme
        && !matches!(v.as_str(), "dark" | "light" | "none")
    {
        out.push(format!("{v} is not dark, light or none"));
    }
    let mut hooks = crate::hooks::Hooks::new(PathBuf::new());
    hooks.add(doc, None, file);
    out.extend(hooks.skipped);
    out
}

/// Changes the JSON object in `file` under a lock held from reading it to
/// replacing it, so changes made at once by other axio processes are kept.
/// It is written as `auth.json` is: whole, at 0600, through a file beside
/// it that takes its name, so a failed write leaves the old one whole. A
/// link is followed to the file it names. Refuses a file that does not
/// parse, is not a JSON object or is not a regular file.
pub fn update_object(
    file: &Path,
    change: &mut dyn FnMut(&mut Object) -> Result<(), String>,
) -> Result<(), String> {
    locked(file, &mut |target| {
        let mut doc = read_doc(target)?.unwrap_or_default();
        change(&mut doc)?;
        Ok(doc)
    })
}

/// Writes what `make` gives for the file `file` names, under its lock.
fn locked(
    file: &Path,
    make: &mut dyn FnMut(&Path) -> Result<Object, String>,
) -> Result<(), String> {
    let target = match std::fs::symlink_metadata(file) {
        Ok(m) if m.file_type().is_symlink() => {
            std::fs::canonicalize(file).map_err(|e| format!("{}: {e}", file.display()))?
        }
        _ => file.to_path_buf(),
    };
    if std::fs::metadata(&target).is_ok_and(|m| !m.is_file()) {
        return Err(format!("{} is not a regular file", target.display()));
    }
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let _held = crate::auth::hold_at(&target.with_file_name(format!(".{name}.lock")))?;
    crate::auth::write(&target, &make(&target)?)
}

/// Writes `doc` as the whole of `file`, for axio's own state, where a file
/// that does not parse is only lost state; otherwise as [`update_object`].
pub fn replace(file: &Path, mut doc: Object) -> Result<(), String> {
    locked(file, &mut |_| Ok(std::mem::take(&mut doc)))
}

/// Sets a dotted `key` in the settings file `file`, keeping every other key
/// and the nesting; `null` takes the key out. Refuses an unknown key, a
/// value startup would refuse or skip, and a file that does not parse.
/// Problems the file already had do not stop a change elsewhere.
pub fn write(file: &Path, key: &str, value: serde_json::Value) -> Result<(), String> {
    let mut value = Some(value);
    update_object(file, &mut |doc| {
        let value = value.take().expect("one change");
        let before = problems(&serde_json::Value::Object(doc.clone()), file);
        let parts: Vec<&str> = key.split('.').collect();
        let (last, parents) = parts.split_last().expect("a key has a part");
        let mut at = &mut *doc;
        for (i, part) in parents.iter().enumerate() {
            let next = at
                .entry(part.to_string())
                .or_insert_with(|| serde_json::json!({}));
            at = next.as_object_mut().ok_or_else(|| {
                format!(
                    "{}: {} is not an object; nothing written",
                    file.display(),
                    parts[..=i].join(".")
                )
            })?;
        }
        // After the walk, so a parent that is not an object is named first.
        check_key(key)?;
        if value.is_null() {
            at.remove(*last);
        } else {
            at.insert(last.to_string(), value);
        }
        let after = problems(&serde_json::Value::Object(doc.clone()), file);
        match after.into_iter().find(|p| !before.contains(p)) {
            Some(p) => Err(format!("{key}: {p}; nothing written")),
            None => Ok(()),
        }
    })
}

/// Sets one key in `home/settings.json`, keeping the others.
pub fn set(home: &Path, key: &str, value: serde_json::Value) -> Result<(), String> {
    write(&home.join("settings.json"), key, value)
}

/// Sets a possibly nested key, such as `["subagents", "nesting"]`, in
/// `home/settings.json`, keeping everything else.
pub fn set_path(home: &Path, path: &[&str], value: serde_json::Value) -> Result<(), String> {
    write(&home.join("settings.json"), &path.join("."), value)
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
        assert_eq!(s.git_context, None, "git context stays off unless set");
        std::fs::write(home.join("settings.json"), r#"{"gitContext": true}"#).unwrap();
        assert_eq!(Settings::load(&home, None).unwrap().git_context, Some(true));
        let _ = std::fs::remove_dir_all(&home);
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
    fn notifications_are_off_by_default_and_can_be_overridden() {
        check_key("notify").unwrap();
        assert_eq!(Settings::default().notify.unwrap_or_default(), Notify::Off);
        for mode in [Notify::Off, Notify::Bell, Notify::Osc] {
            let json = format!(r#"{{"notify":"{}"}}"#, mode.name());
            let settings: Settings = serde_json::from_str(&json).unwrap();
            assert_eq!(settings.notify, Some(mode));
            assert_eq!(Notify::parse(mode.name()), Some(mode));
            assert_eq!(
                settings.clone().overlay(Settings::default()).notify,
                Some(mode)
            );
            assert_eq!(Settings::default().overlay(settings).notify, Some(mode));
        }
        assert!(serde_json::from_str::<Settings>(r#"{"notify":"unknown"}"#).is_err());
    }

    #[test]
    fn project_settings_overlay_global_ones() {
        let home = tmp("home");
        let root = tmp("proj");
        std::fs::write(
            home.join("settings.json"),
            r#"{"model": "anthropic/a", "effort": "high", "theme": "light", "unknownKey": 1}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join(".axio")).unwrap();
        std::fs::write(
            root.join(".axio/settings.json"),
            r#"{"model": "openai/b", "theme": "none"}"#,
        )
        .unwrap();
        let s = Settings::load(&home, Some(&root)).unwrap();
        assert_eq!(
            (s.model.as_deref(), s.effort.as_deref(), s.theme.as_deref()),
            (Some("openai/b"), Some("high"), Some("none"))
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
    fn dotted_keys_get_set_and_list() {
        for (i, key) in KEYS.iter().enumerate() {
            assert!(!KEYS[..i].contains(key), "duplicate setting {key}");
        }
        let dir = tmp("dotted");
        let (user, project) = (dir.join("settings.json"), dir.join("project.json"));
        std::fs::write(
            &user,
            r#"{"effort": "high", "statusLine": {"underPrompt": ["model"]}, "permissions": {"allow": ["Read"]}}"#,
        )
        .unwrap();
        write(
            &user,
            "statusLine.afterTurn",
            serde_json::json!(["context", "speed"]),
        )
        .unwrap();
        write(
            &user,
            "subagents.roles.review.model",
            serde_json::json!("fast"),
        )
        .unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&user).unwrap()).unwrap();
        assert_eq!(
            doc["statusLine"],
            serde_json::json!({"underPrompt": ["model"], "afterTurn": ["context", "speed"]}),
            "nested, beside the key already there"
        );
        assert_eq!(doc["subagents"]["roles"]["review"]["model"], "fast");
        assert_eq!(doc["effort"], "high");
        let files = [user.clone()];
        write(&user, "theme", serde_json::json!("dark")).unwrap();
        assert_eq!(
            get(&files, "theme").unwrap(),
            Some(serde_json::json!("dark"))
        );
        write(&user, "systemPrompt", serde_json::json!("use this")).unwrap();
        assert_eq!(
            get(&files, "systemPrompt").unwrap(),
            Some(serde_json::json!("use this"))
        );
        write(&user, "appendSystemPrompt", serde_json::json!("extra")).unwrap();
        assert_eq!(
            get(&files, "appendSystemPrompt").unwrap(),
            Some(serde_json::json!("extra"))
        );
        write(&user, "gitContext", serde_json::json!(true)).unwrap();
        assert_eq!(
            get(&files, "gitContext").unwrap(),
            Some(serde_json::json!(true))
        );
        assert_eq!(
            get(&files, "statusLine.afterTurn").unwrap(),
            Some(serde_json::json!(["context", "speed"]))
        );
        assert_eq!(get(&files, "model").unwrap(), None);
        // A later file wins, and permission rules from every file apply.
        std::fs::write(
            &project,
            r#"{"effort": "low", "permissions": {"allow": ["Bash(ls:*)"]}}"#,
        )
        .unwrap();
        let both = [user.clone(), project.clone()];
        assert_eq!(
            get(&both, "effort").unwrap(),
            Some(serde_json::json!("low"))
        );
        assert_eq!(
            get(&both, "permissions.allow").unwrap(),
            Some(serde_json::json!(["Read", "Bash(ls:*)"]))
        );
        let rows = flat(&merged(&both).unwrap());
        for (key, value) in [
            ("effort", serde_json::json!("low")),
            ("statusLine.underPrompt", serde_json::json!(["model"])),
            (
                "statusLine.afterTurn",
                serde_json::json!(["context", "speed"]),
            ),
            ("subagents.roles.review.model", serde_json::json!("fast")),
        ] {
            assert!(
                rows.iter().any(|(k, v)| k == key && *v == value),
                "{key} in {rows:?}"
            );
        }
        // Null takes a key out.
        write(&user, "effort", serde_json::Value::Null).unwrap();
        assert_eq!(get(&files, "effort").unwrap(), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_and_doctor_recognize_terminal_links() {
        let home = tmp("links");
        let file = home.join("settings.json");
        write(&file, "hyperlinks", serde_json::json!(false)).unwrap();
        assert_eq!(Settings::load(&home, None).unwrap().hyperlinks, Some(false));
        assert_eq!(examine(&file).0, "ok");
        assert_eq!(
            get(&[file], "hyperlinks").unwrap(),
            Some(Value::Bool(false))
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn unknown_keys_name_the_closest_known_one() {
        let e = check_key("statusline.afterturn").unwrap_err();
        assert!(e.contains("`statusLine.afterTurn`"), "{e}");
        let e = check_key("efort").unwrap_err();
        assert!(e.contains("`effort`"), "{e}");
        let e = check_key("subagents.paralel").unwrap_err();
        assert!(e.contains("`subagents.parallel`"), "{e}");
        for known in [
            "model",
            "statusLine.afterTurn",
            "permissions.defaultMode",
            "subagents.roles.review.maxTurns",
            "hooks.PreToolUse",
        ] {
            assert_eq!(check_key(known), Ok(()), "{known}");
        }
        let dir = tmp("unknown");
        let file = dir.join("settings.json");
        std::fs::write(&file, "{\"effort\": \"high\"}").unwrap();
        let e = write(&file, "efort", serde_json::json!("low")).unwrap_err();
        assert!(e.contains("`effort`"), "{e}");
        // A value of the wrong kind would stop axio starting: refused too.
        let e = write(&file, "subagents.parallel", serde_json::json!("lots")).unwrap_err();
        assert!(e.contains("subagents.parallel"), "{e}");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "{\"effort\": \"high\"}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_broken_or_odd_file_is_never_overwritten() {
        let dir = tmp("broken");
        let file = dir.join("settings.json");
        for text in ["{\"effort\": ", "[1, 2]", "\"high\""] {
            std::fs::write(&file, text).unwrap();
            let e = write(&file, "effort", serde_json::json!("low")).unwrap_err();
            assert!(e.contains(&file.display().to_string()), "{e}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
            assert!(
                get(std::slice::from_ref(&file), "effort").is_err(),
                "{text}"
            );
        }
        // A key in the way of a nested one is not replaced either.
        std::fs::write(&file, r#"{"statusLine": "off"}"#).unwrap();
        assert!(write(&file, "statusLine.afterTurn", serde_json::json!([])).is_err());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            r#"{"statusLine": "off"}"#
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn writers_on_different_keys_keep_both() {
        let dir = tmp("writers");
        let file = dir.join("settings.json");
        std::fs::write(&file, "{\"effort\": \"high\"}").unwrap();
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let file = file.clone();
                std::thread::spawn(move || {
                    for i in 0..10 {
                        let key = format!("subagents.roles.r{t}x{i}.model");
                        write(&file, &key, serde_json::json!("fast")).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let roles = doc["subagents"]["roles"].as_object().unwrap();
        assert_eq!(roles.len(), 80, "every writer's change is kept");
        assert_eq!(doc["effort"], "high");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The new file is written beside the old one and takes its name, so a
    /// write that cannot finish leaves the old file as it was.
    #[cfg(unix)]
    #[test]
    fn a_failed_write_leaves_the_file_whole() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp("failed-write");
        let file = dir.join("settings.json");
        let before = "{\"effort\": \"high\", \"model\": \"anthropic/a\"}";
        std::fs::write(&file, before).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        // Root writes anywhere; there is nothing to show then.
        let root = std::fs::write(dir.join("probe"), "").is_ok();
        if !root {
            assert!(write(&file, "effort", serde_json::json!("low")).is_err());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn every_write_leaves_the_file_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp("modes");
        let file = dir.join("settings.json");
        write(&file, "effort", serde_json::json!("high")).unwrap();
        let mode = |f: &Path| std::fs::metadata(f).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o600);
        // A file made readable to others goes back to private, as
        // auth.json does.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        write(&file, "effort", serde_json::json!("low")).unwrap();
        assert_eq!(mode(&file), 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn values_that_stop_or_break_startup_are_refused() {
        let dir = tmp("startup");
        let file = dir.join("settings.json");
        // Already there and only noticed at start: it does not block a change.
        let before = r#"{"hooks": {"Nonsense": []}}"#;
        std::fs::write(&file, before).unwrap();
        write(&file, "effort", serde_json::json!("high")).unwrap();
        let after = std::fs::read_to_string(&file).unwrap();
        for (key, value) in [
            ("permissions.defaultMode", serde_json::json!("acceptedits")),
            ("permissions.allow", serde_json::json!(["Bash(echo"])),
            ("profile", serde_json::json!("no-such-profile")),
            ("importFromOtherHarnesses", serde_json::json!("maybe")),
            ("theme", serde_json::json!("blue")),
            (
                "hooks.Stop",
                serde_json::json!([{"hooks": [{"type": "prompt", "prompt": "x"}]}]),
            ),
        ] {
            let e = write(&file, key, value.clone()).unwrap_err();
            assert!(e.contains(key), "{key}: {e}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), after, "{key}");
        }
        for (key, value) in [
            ("permissions.defaultMode", serde_json::json!("acceptEdits")),
            ("permissions.allow", serde_json::json!(["Bash(echo:*)"])),
            ("profile", serde_json::json!("full")),
            ("theme", serde_json::json!("dark")),
            ("theme", serde_json::json!("light")),
            ("theme", serde_json::json!("none")),
            (
                "hooks.Stop",
                serde_json::json!([{"hooks": [{"type": "command", "command": "true"}]}]),
            ),
        ] {
            assert_eq!(write(&file, key, value), Ok(()), "{key}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn effective_values_follow_the_runtime_merge() {
        let dir = tmp("effective");
        let (user, project) = (dir.join("user.json"), dir.join("project.json"));
        let hook = |c: &str| serde_json::json!({"hooks": [{"type": "command", "command": c}]});
        std::fs::write(
            &user,
            serde_json::json!({"model": "anthropic/a", "hooks": {"Stop": [hook("one")]}})
                .to_string(),
        )
        .unwrap();
        std::fs::write(
            &project,
            serde_json::json!({"model": null, "hooks": {"Stop": [hook("two")]}}).to_string(),
        )
        .unwrap();
        let both = [user.clone(), project.clone()];
        // A null leaves the user's value in effect, as at start.
        assert_eq!(
            get(&both, "model").unwrap(),
            Some(serde_json::json!("anthropic/a"))
        );
        assert_eq!(
            Settings::load(&dir, None).unwrap_or_default().model,
            None,
            "sanity: no settings.json in dir"
        );
        // Hooks from both files run.
        assert_eq!(
            get(&both, "hooks.Stop").unwrap(),
            Some(serde_json::json!([hook("one"), hook("two")]))
        );
        let all = merged(&both).unwrap();
        assert_eq!(all["model"], "anthropic/a");
        assert!(all.get("fastMode").is_none(), "unset keys stay out: {all}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hook_events_are_checked_and_suggestions_are_valid_keys() {
        assert_eq!(check_key("hooks.PreToolUse"), Ok(()));
        let e = check_key("hooks.pretooluse").unwrap_err();
        assert!(e.contains("`hooks.PreToolUse`"), "{e}");
        let e = check_key("hooks.Nonsense").unwrap_err();
        assert!(!e.contains("did you mean `hooks.Nonsense`"), "{e}");
        for bad in [
            "hooks.Nonsense",
            "hooks.pretooluse",
            "subagents.roles..model",
            "subagents.roles.review.modle",
            "statusline",
            "x.y.z.w.v",
            "",
        ] {
            let e = check_key(bad).unwrap_err();
            let suggested = e.split('`').nth(3).unwrap_or_else(|| panic!("{bad}: {e}"));
            assert_eq!(check_key(suggested), Ok(()), "{bad} -> {suggested}");
        }
    }

    #[test]
    fn values_are_json_or_else_text() {
        assert_eq!(value("true"), serde_json::json!(true));
        assert_eq!(value("4"), serde_json::json!(4));
        assert_eq!(
            value(r#"["context","speed"]"#),
            serde_json::json!(["context", "speed"])
        );
        assert_eq!(value("light"), serde_json::json!("light"));
        assert_eq!(
            value("anthropic/claude-opus-5-5"),
            serde_json::json!("anthropic/claude-opus-5-5")
        );
        assert_eq!(value("{"), serde_json::json!("{"));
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
