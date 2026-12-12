//! `~/.axio/agent/auth.json`: provider keys and MCP sign-in tokens, readable
//! only by the user. Environment variables still win over the file.
//!
//! ```json
//! {"anthropic": {"apiKey": "sk-ant-…"},
//!  "openrouter": {"apiKey": "…"},
//!  "local": {"baseUrl": "http://localhost:11434/v1"},
//!  "mcp": {"https://server/mcp": {"access_token": "…"}}}
//! ```
//!
//! A key or token can instead be what a program prints:
//! `{"apiKey": {"type": "command", "command": ["op", "read", "op://…"]}}`.
//! The program runs without a shell, in this file's folder, at most once per
//! process ([`forget_command`] runs it again). Only this file, in the user's
//! own axio folder, can name one: no project file is read for credentials.

use serde_json::{Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

static PATH: OnceLock<PathBuf> = OnceLock::new();

/// Uses `home/auth.json`, folding in an older `mcp-auth.json` once.
pub fn set_home(home: &Path) {
    migrate(home);
    if PATH.set(home.join("auth.json")).is_ok() {
        // Warn at startup with or without a prompt or a model list request.
        crate::provider::responses::configured();
    }
}

fn migrate(home: &Path) {
    let path = home.join("auth.json");
    let old = home.join("mcp-auth.json");
    if let Ok(text) = std::fs::read_to_string(&old)
        && let Ok(Value::Object(tokens)) = serde_json::from_str(&text)
    {
        // Under the lock, onto what the file holds then: a copy read before
        // could put back a refresh token another session has since spent.
        let folded = update_section(&path, "mcp", |mcp| {
            for (k, v) in tokens {
                mcp.entry(k).or_insert(v);
            }
        });
        if folded.is_ok() {
            let _ = std::fs::remove_file(&old);
        }
    }
}

pub fn path() -> Option<&'static PathBuf> {
    PATH.get()
}

/// The file as a change starts from it: missing is empty, but a file that
/// cannot be read or parsed is an error, since writing over it would lose
/// every key it holds. `axio doctor` reads its JSON files the same way.
pub fn read_whole(path: &Path) -> Result<Map<String, Value>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    match serde_json::from_str(&text) {
        Ok(Value::Object(all)) => Ok(all),
        _ => Err(format!(
            "{} is not a JSON object; repair or remove it, then try again",
            path.display()
        )),
    }
}

pub fn read(path: &Path) -> Map<String, Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn make_dir(path: &Path) -> Result<(), String> {
    if let Some(dir) = path.parent()
        && !dir.exists()
    {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

/// The store's lock. Every axio process changes the file only while it
/// holds it, on what the file holds then: refresh tokens are single-use,
/// so a change written over another's can put back a spent one, and the
/// provider then ends the sign-in.
pub struct Held {
    _lock: std::fs::File,
}

pub fn hold(path: &Path) -> Result<Held, String> {
    hold_at(&path.with_extension("lock"))
}

/// Holds the lock file `lock`, made when missing, until the guard drops.
pub fn hold_at(lock: &Path) -> Result<Held, String> {
    make_dir(lock)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock)
        .and_then(|f| f.lock().map(|()| f))
        .map_err(|e| format!("could not lock {}: {e}", lock.display()))?;
    Ok(Held { _lock: file })
}

/// Changes the file under its lock, starting from what it holds now.
pub fn update<T>(
    path: &Path,
    change: impl FnOnce(&mut Map<String, Value>) -> T,
) -> Result<T, String> {
    let held = hold(path)?;
    change_held(&held, path, change)
}

/// [`update`] for one section, created empty when missing.
pub fn update_section<T>(
    path: &Path,
    key: &str,
    change: impl FnOnce(&mut Map<String, Value>) -> T,
) -> Result<T, String> {
    let held = hold(path)?;
    change_section(&held, path, key, change)
}

/// [`update_section`] for a caller already holding the lock.
pub fn change_section<T>(
    held: &Held,
    path: &Path,
    key: &str,
    change: impl FnOnce(&mut Map<String, Value>) -> T,
) -> Result<T, String> {
    change_held(held, path, |all| {
        let section = all
            .entry(key.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !section.is_object() {
            *section = Value::Object(Map::new());
        }
        change(section.as_object_mut().expect("made an object above"))
    })
}

fn change_held<T>(
    _held: &Held,
    path: &Path,
    change: impl FnOnce(&mut Map<String, Value>) -> T,
) -> Result<T, String> {
    let mut all = read_whole(path)?;
    let out = change(&mut all);
    write(path, &all)?;
    Ok(out)
}

/// Writes the whole file with 0600 permissions, in a 0700 folder when new.
/// It goes to a file beside it that then takes its name, so a reader sees
/// the old file or the new one, never one half written. Callers hold the
/// lock ([`update`]).
pub fn write(path: &Path, all: &Map<String, Value>) -> Result<(), String> {
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    make_dir(path)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("auth.json");
    let n = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = path.with_file_name(format!(".{name}.{}.{n}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = (|| {
        let mut f = options
            .open(&temp)
            .map_err(|e| format!("{}: {e}", temp.display()))?;
        let value = Value::Object(all.clone());
        #[cfg(feature = "ordered-json")]
        let value = {
            let mut value = value;
            value.sort_all_objects();
            value
        };
        writeln!(f, "{value:#}").map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
        std::fs::rename(&temp, path).map_err(|e| format!("{}: {e}", path.display()))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

pub fn section(path: &Path, key: &str) -> Map<String, Value> {
    read(path)
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// Replaces one section whole, keeping the others as the file holds them.
/// The code changes sections through [`update_section`]; tests use this to
/// stand for another session saving one.
#[cfg(test)]
pub fn set_section(path: &Path, key: &str, value: Map<String, Value>) -> Result<(), String> {
    update(path, |all| {
        all.insert(key.to_string(), Value::Object(value));
    })
}

/// The environment variable if set, else `provider.field` from the file.
pub fn get(env: &str, provider: &str, field: &str) -> Result<Option<String>, String> {
    get_from(path().map(PathBuf::as_path), env, provider, field)
}

fn get_from(
    path: Option<&Path>,
    env: &str,
    provider: &str,
    field: &str,
) -> Result<Option<String>, String> {
    match crate::provider::env(env) {
        Some(v) => Ok(Some(v)),
        None => path
            .and_then(|p| saved_value(p, provider, field))
            .transpose(),
    }
}

/// How long a credential command may take.
const COMMAND_WAIT: Duration = Duration::from_secs(10);

/// What credential commands printed: provider, field, value.
static FROM_COMMANDS: Mutex<Vec<(String, String, String)>> = Mutex::new(Vec::new());

/// `provider.field` in the file at `path`: the value saved there, or what
/// its command prints, kept for the rest of the process.
fn saved_value(path: &Path, provider: &str, field: &str) -> Option<Result<String, String>> {
    let v = read(path).get(provider)?.get(field)?.clone();
    if let Some(s) = v.as_str() {
        return (!s.is_empty()).then(|| Ok(s.to_string()));
    }
    if v["type"] != "command" {
        return None;
    }
    // Held while the command runs, so two threads never run it at once.
    let mut kept = FROM_COMMANDS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((.., value)) = kept.iter().find(|(p, f, _)| p == provider && f == field) {
        return Some(Ok(value.clone()));
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    Some(match run_command(&v["command"], dir, COMMAND_WAIT) {
        Ok(value) => {
            kept.push((provider.into(), field.into(), value.clone()));
            Ok(value)
        }
        Err(e) => Err(format!(
            "the {field} command for {provider} in {}: {e}",
            path.display()
        )),
    })
}

/// Drops the keys `provider`'s commands printed, so the next request runs
/// them again; `false` when none of its keys came from a command.
pub fn forget_command(provider: &str) -> bool {
    let mut kept = FROM_COMMANDS.lock().unwrap_or_else(PoisonError::into_inner);
    let before = kept.len();
    kept.retain(|(p, ..)| p != provider);
    kept.len() < before
}

/// Runs `command`, a program and its arguments, and returns its stdout less
/// one trailing newline. Neither the value nor stdout ever goes into an
/// error; stderr's first line does, short and with likely secrets left out.
fn run_command(command: &Value, dir: &Path, wait: Duration) -> Result<String, String> {
    let list = command
        .as_array()
        .filter(|a| a.iter().all(Value::is_string));
    let argv: Vec<&str> = list
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let [program, args @ ..] = argv.as_slice() else {
        return Err(
            "\"command\" must be a list of strings: the program, then its arguments".into(),
        );
    };
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).current_dir(dir);
    let (code, out, err) = crate::process::output(cmd, "", wait)
        .map_err(|e| format!("could not start {program}: {e}"))?
        .ok_or_else(|| format!("{program} did not finish within {wait:?}"))?;
    if code != Some(0) {
        let code = code.map_or("a signal".into(), |c| format!("code {c}"));
        return Err(format!("{program} exited with {code}{}", brief(&err, &out)));
    }
    let value = out.strip_suffix('\n').unwrap_or(&out);
    let value = value.strip_suffix('\r').unwrap_or(value);
    if value.is_empty() {
        return Err(format!("{program} printed nothing"));
    }
    Ok(value.to_string())
}

/// The first line of a failed command's stderr, at most 160 characters,
/// with words it also printed on stdout and long unbroken words (keys,
/// tokens) left out.
fn brief(err: &str, out: &str) -> String {
    let line = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let words: Vec<&str> = line
        .split_whitespace()
        .map(|w| {
            if w.len() >= 16 || out.split_whitespace().any(|o| o == w) {
                "[redacted]"
            } else {
                w
            }
        })
        .collect();
    let text: String = words.join(" ").chars().take(160).collect();
    if text.is_empty() {
        text
    } else {
        format!(": {text}")
    }
}

/// Saves `provider.field`, keeping the provider's other fields.
pub fn save(path: &Path, provider: &str, field: &str, value: &str) -> Result<(), String> {
    update_section(path, provider, |entry| {
        entry.insert(field.to_string(), Value::String(value.to_string()));
    })
}

/// `provider`'s API key: each of its environment names in order
/// ([`key_names`]), then the key `/login` saved for it.
pub fn api_key(provider: &str) -> Result<Option<String>, String> {
    api_key_under(
        crate::provider::env,
        || saved_value(path()?, provider, "apiKey"),
        provider,
    )
}

/// [`api_key`] with the environment read through `env` and the saved key
/// through `saved`, which is asked only when no environment name is set.
pub(crate) fn api_key_under(
    env: impl Fn(&str) -> Option<String>,
    saved: impl FnOnce() -> Option<Result<String, String>>,
    provider: &str,
) -> Result<Option<String>, String> {
    match key_names(provider).into_iter().find_map(|name| env(&name)) {
        Some(key) => Ok(Some(key)),
        None => saved().transpose(),
    }
}

/// Whether `provider.field` is set in one of `env` or the file, without
/// running its command.
fn has(path: Option<&Path>, env: &[String], provider: &str, field: &str) -> bool {
    env.iter().any(|n| crate::provider::env(n).is_some())
        || path.is_some_and(|p| {
            let all = Value::Object(read(p));
            let v = &all[provider][field];
            v.as_str().is_some_and(|s| !s.is_empty()) || v["type"] == "command"
        })
}

/// The environment names `provider`'s API key may have: axio's own
/// `<NAME>_API_KEY` first, then the name OpenCode's own tools read. Ollama's
/// `OLLAMA_API_KEY` is left out on purpose: it is often set for a local or
/// private Ollama, and reading it would send that key to ollama.com.
pub fn key_names(provider: &str) -> Vec<String> {
    let mut names = vec![format!(
        "{}_API_KEY",
        provider.to_uppercase().replace('-', "_")
    )];
    if provider == crate::provider::opencode::PROVIDER {
        names.push("OPENCODE_API_KEY".into());
    }
    names
}

/// Removes a provider's saved entry; `false` when there was none.
pub fn forget(path: &Path, provider: &str) -> Result<bool, String> {
    update(path, |all| all.remove(provider).is_some())
}

/// Providers with something saved, leaving out MCP sign-ins.
pub fn saved(path: &Path) -> Vec<String> {
    read(path)
        .into_iter()
        .map(|(k, _)| k)
        .filter(|k| k != "mcp")
        .collect()
}

/// Whether `provider` lacks the key it needs. Other chat completions
/// endpoints treat their key as optional.
pub fn missing_key(provider: &str) -> bool {
    let path = path().map(PathBuf::as_path);
    match provider {
        "anthropic" => {
            let set = |env: &str, field| has(path, &[env.into()], provider, field);
            !set("ANTHROPIC_API_KEY", "apiKey") && !set("ANTHROPIC_AUTH_TOKEN", "authToken")
        }
        "chatgpt" => !crate::chatgpt::signed_in(),
        "openai"
        | "openrouter"
        | crate::provider::OLLAMA_CLOUD
        | crate::provider::responses::PROVIDER
        | crate::provider::opencode::PROVIDER => {
            !has(path, &key_names(provider), provider, "apiKey")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processes_saving_at_once_keep_each_others_sections() {
        let dir = std::env::temp_dir().join(format!("axio-auth-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        let writers: Vec<_> = ["a", "b", "c"]
            .into_iter()
            .map(|key| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for n in 0..200 {
                        let Value::Object(v) = serde_json::json!({"n": n}) else {
                            unreachable!()
                        };
                        set_section(&path, key, v).unwrap();
                        // A reader never sees a half-written file.
                        assert!(
                            read(&path).contains_key(key),
                            "{key} lost after its own save"
                        );
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let all = read(&path);
        for key in ["a", "b", "c"] {
            assert_eq!(all[key]["n"], 199, "{key} kept its last save");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folding_in_the_old_file_never_puts_back_an_older_token() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let home = std::env::temp_dir().join(format!("axio-auth-fold-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join("auth.json");
        let done = std::sync::Arc::new(AtomicBool::new(false));
        // Another session refreshing its MCP sign-in meanwhile.
        let refresher = {
            let (path, done) = (path.clone(), done.clone());
            std::thread::spawn(move || {
                let (mut n, mut put_back) = (0, 0);
                while !done.load(Ordering::SeqCst) {
                    n += 1;
                    update_section(&path, "mcp", |mcp| {
                        // Only this thread saves this sign-in: finding anything
                        // but its own last save means an older one was put back.
                        let found = mcp.get("https://s/mcp").map(|v| v["n"].clone());
                        if n > 1 && found != Some(serde_json::json!(n - 1)) {
                            put_back += 1;
                        }
                        mcp.insert("https://s/mcp".into(), serde_json::json!({"n": n}));
                    })
                    .unwrap();
                }
                put_back
            })
        };
        for _ in 0..300 {
            std::fs::write(home.join("mcp-auth.json"), r#"{"https://t/mcp": {"n": 0}}"#).unwrap();
            migrate(&home);
        }
        done.store(true, Ordering::SeqCst);
        assert_eq!(refresher.join().unwrap(), 0, "no older token was put back");
        assert_eq!(
            read(&path)["mcp"]["https://t/mcp"]["n"],
            0,
            "the old file was folded in"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_service_key_is_found_under_axios_name_or_its_own() {
        assert_eq!(key_names("ollama-cloud"), ["OLLAMA_CLOUD_API_KEY"]);
        assert_eq!(
            key_names("opencode-go"),
            ["OPENCODE_GO_API_KEY", "OPENCODE_API_KEY"]
        );
        assert_eq!(key_names("openrouter"), ["OPENROUTER_API_KEY"]);
        let set = |names: &[&'static str]| {
            let names = names.to_vec();
            move |env: &str| names.contains(&env).then(|| format!("from {env}"))
        };
        let saved = || Some(Ok("saved".to_string()));
        assert_eq!(
            // A local Ollama's key never signs axio in to Ollama Cloud.
            api_key_under(set(&["OLLAMA_API_KEY"]), || None, "ollama-cloud"),
            Ok(None)
        );
        assert_eq!(
            api_key_under(set(&["OPENCODE_API_KEY"]), saved, "opencode-go")
                .unwrap()
                .as_deref(),
            Some("from OPENCODE_API_KEY"),
            "every environment name comes before the saved key"
        );
        assert_eq!(
            // Axio's own name is the more specific one, so it wins.
            api_key_under(
                set(&["OPENCODE_API_KEY", "OPENCODE_GO_API_KEY"]),
                saved,
                "opencode-go"
            )
            .unwrap()
            .as_deref(),
            Some("from OPENCODE_GO_API_KEY")
        );
        assert_eq!(
            api_key_under(set(&[]), saved, "opencode-go")
                .unwrap()
                .as_deref(),
            Some("saved")
        );
        assert_eq!(
            api_key_under(set(&["OPENCODE_API_KEY"]), || None, "ollama-cloud"),
            Ok(None),
            "one service's key never serves another"
        );
    }

    #[test]
    fn a_damaged_store_is_left_as_it_is_not_written_over() {
        let dir = std::env::temp_dir().join(format!("axio-auth-damaged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        std::fs::write(&path, "{\"anthropic\": {\"apiKey\": \"k\"").unwrap();
        let err = save(&path, "openai", "apiKey", "o").unwrap_err();
        assert!(err.contains("auth.json"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"anthropic\": {\"apiKey\": \"k\"",
            "the other keys are still there to repair"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_forget_and_list_providers() {
        let dir = std::env::temp_dir().join(format!("axio-auth-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        save(&path, "local", "baseUrl", "http://127.0.0.1:1234/v1").unwrap();
        save(&path, "local", "apiKey", "k1").unwrap();
        set_section(&path, "mcp", Map::new()).unwrap();
        assert_eq!(
            get_from(Some(&path), "AXIO_TEST_UNSET", "local", "baseUrl")
                .unwrap()
                .as_deref(),
            Some("http://127.0.0.1:1234/v1")
        );
        assert_eq!(saved(&path), vec!["local".to_string()]);
        assert!(forget(&path, "local").unwrap());
        assert!(!forget(&path, "local").unwrap());
        assert!(saved(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folds_in_the_old_token_file() {
        let home = std::env::temp_dir().join(format!("axio-auth-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("mcp-auth.json"),
            r#"{"https://s/mcp": {"access_token": "old"}}"#,
        )
        .unwrap();
        write(
            &home.join("auth.json"),
            &serde_json::from_str(r#"{"anthropic": {"apiKey": "k"}}"#).unwrap(),
        )
        .unwrap();
        migrate(&home);
        assert!(!home.join("mcp-auth.json").exists());
        let all = read(&home.join("auth.json"));
        assert_eq!(all["mcp"]["https://s/mcp"]["access_token"], "old");
        assert_eq!(all["anthropic"]["apiKey"], "k");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn auth_json_bytes_match_default_order() {
        let dir = std::env::temp_dir().join(format!("axio-auth-json-bytes-{}", std::process::id()));
        let path = dir.join("auth.json");
        let all =
            serde_json::from_str(r#"{"openai":{"refresh":"r","access":"a"},"mcp":{}}"#).unwrap();
        write(&path, &all).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            bytes,
            b"{\n  \"mcp\": {},\n  \"openai\": {\n    \"access\": \"a\",\n    \"refresh\": \"r\"\n  }\n}\n"
        );
    }

    #[test]
    fn writes_privately_and_keeps_sections_apart() {
        let dir = std::env::temp_dir().join(format!("axio-auth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("auth.json");
        let mut all = Map::new();
        all.insert(
            "openai".into(),
            serde_json::json!({"apiKey": "sk-1234567890"}),
        );
        write(&path, &all).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        let mut mcp = Map::new();
        mcp.insert(
            "https://x/mcp".into(),
            serde_json::json!({"access_token": "t"}),
        );
        set_section(&path, "mcp", mcp).unwrap();
        let back = read(&path);
        assert_eq!(
            back["openai"]["apiKey"], "sk-1234567890",
            "other sections survive"
        );
        assert_eq!(section(&path, "mcp")["https://x/mcp"]["access_token"], "t");
        let from_file = get_from(Some(&path), "AXIO_TEST_UNSET_KEY", "openai", "apiKey").unwrap();
        assert_eq!(from_file.as_deref(), Some("sk-1234567890"));
        // SAFETY: test-only variable that no other test reads.
        unsafe { std::env::set_var("AXIO_TEST_SET_KEY", "from-env") };
        let from_env = get_from(Some(&path), "AXIO_TEST_SET_KEY", "openai", "apiKey").unwrap();
        assert_eq!(
            from_env.as_deref(),
            Some("from-env"),
            "the environment wins"
        );
        assert_eq!(
            get_from(Some(&path), "AXIO_TEST_UNSET_KEY", "anthropic", "apiKey"),
            Ok(None)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A stub credential command: Bash running `script`, as the hooks run.
    fn stub(script: &str) -> Value {
        serde_json::json!([crate::sandbox::bash_program(), "-c", script])
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("axio-cmd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const WAIT: std::time::Duration = std::time::Duration::from_secs(10);

    #[test]
    fn a_command_prints_the_key_less_one_trailing_newline() {
        let dir = scratch("ok");
        let run = |s: &str| run_command(&stub(s), &dir, WAIT);
        assert_eq!(run("printf 's3cret\\n'").as_deref(), Ok("s3cret"));
        assert_eq!(run("printf 's3cret\\r\\n'").as_deref(), Ok("s3cret"));
        assert_eq!(run("printf 'k\\n\\n'").as_deref(), Ok("k\n"), "only one");
        assert_eq!(run("printf k").as_deref(), Ok("k"));
        // It runs in the store's own folder, never the project's.
        assert_eq!(run("echo k > here; printf k").as_deref(), Ok("k"));
        assert!(dir.join("here").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_command_that_fails_says_so_without_the_secret() {
        let dir = scratch("fail");
        let run = |s: &str| run_command(&stub(s), &dir, WAIT).unwrap_err();
        let err =
            run("printf sk-live-0123456789abcdef; echo bad sk-live-0123456789abcdef >&2; exit 3");
        assert!(err.contains("3") && err.contains("bad"), "{err}");
        assert!(!err.contains("sk-live"), "{err}");
        let err = run("printf hunter2; echo 'no hunter2 here' >&2; exit 1");
        assert!(err.contains("no") && !err.contains("hunter2"), "{err}");
        let err = run(&format!("echo {} >&2; exit 1", "word ".repeat(200)));
        assert!(err.len() < 300, "stderr is capped: {err}");
        for empty in ["true", "printf '\\n'"] {
            assert!(run(empty).contains("printed nothing"), "{empty}");
        }
        let err = run_command(&serde_json::json!("op read x"), &dir, WAIT).unwrap_err();
        assert!(err.contains("list"), "a shell string is refused: {err}");
        let err = run_command(&serde_json::json!([]), &dir, WAIT).unwrap_err();
        assert!(err.contains("list"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_command_that_hangs_is_stopped() {
        let dir = scratch("slow");
        let started = std::time::Instant::now();
        let short = std::time::Duration::from_millis(300);
        let err = run_command(&stub("printf secret-so-far; sleep 30"), &dir, short).unwrap_err();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{err}"
        );
        assert!(err.contains("did not finish"), "{err}");
        assert!(!err.contains("secret-so-far"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_key_from_a_command_is_kept_until_forgotten() {
        let dir = scratch("cache");
        let path = dir.join("auth.json");
        let count = r#"n=$(cat n 2>/dev/null || echo 0); n=$((n+1)); echo $n > n; printf "key-$n""#;
        let entry = serde_json::json!({"apiKey": {"type": "command", "command": stub(count)}});
        let Value::Object(entry) = entry else {
            unreachable!()
        };
        set_section(&path, "cmd-cache", entry).unwrap();
        let get = || get_from(Some(&path), "AXIO_TEST_UNSET", "cmd-cache", "apiKey");
        assert_eq!(get(), Ok(Some("key-1".into())));
        assert_eq!(get(), Ok(Some("key-1".into())), "run once per process");
        assert!(
            has(Some(&path), &[], "cmd-cache", "apiKey"),
            "set up without running it"
        );
        assert!(!forget_command("cmd-other"));
        assert!(forget_command("cmd-cache"));
        assert_eq!(get(), Ok(Some("key-2".into())));
        let failing = serde_json::json!({"apiKey": {"type": "command", "command": stub("exit 1")}});
        let Value::Object(failing) = failing else {
            unreachable!()
        };
        set_section(&path, "cmd-broken", failing).unwrap();
        let err = get_from(Some(&path), "AXIO_TEST_UNSET", "cmd-broken", "apiKey").unwrap_err();
        assert!(
            err.contains("cmd-broken") && err.contains("apiKey"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
