//! `axio settings` on a throwaway HOME: get, set, list and path on the files
//! `~/.axio/agent/settings.json` and a project's `.axio/settings.json`. It
//! never starts a model, needs a sign-in or makes a network call.

use serde_json::{Value, json};
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

struct Fixture {
    root: PathBuf,
    /// Stands in as the proxy: a connection to it is a network call.
    proxy: TcpListener,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let root =
            std::env::temp_dir().join(format!("axio-settings-cli-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["home", "work/.git", "tmp"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        // Resolved, as axio's working directory is (macOS: /var is /private/var).
        let root = root.canonicalize().unwrap();
        // Win32 reports the working directory without the verbatim drive
        // prefix that canonicalize adds. Trust records match the cwd exactly.
        #[cfg(windows)]
        let root = match root.components().next() {
            Some(std::path::Component::Prefix(p))
                if matches!(p.kind(), std::path::Prefix::VerbatimDisk(_)) =>
            {
                PathBuf::from(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap())
            }
            _ => root,
        };
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        Fixture { root, proxy }
    }

    fn user_file(&self) -> PathBuf {
        self.root
            .join("home")
            .join(".axio")
            .join("agent")
            .join("settings.json")
    }

    fn project_file(&self) -> PathBuf {
        self.root.join("work").join(".axio").join("settings.json")
    }

    fn run(&self, args: &[&str]) -> Output {
        let proxy = format!("http://{}", self.proxy.local_addr().unwrap());
        let mut axio = Command::new(env!("CARGO_BIN_EXE_axio"));
        axio.arg("settings")
            .args(args)
            .current_dir(self.root.join("work"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("TEMP", self.root.join("tmp"))
            .env("TMP", self.root.join("tmp"))
            .env("NO_COLOR", "1")
            .env("LC_ALL", "C")
            .stdin(Stdio::null());
        for name in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
            axio.env(name, &proxy);
        }
        for name in ["SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(name) {
                axio.env(name, value);
            }
        }
        axio.output().unwrap()
    }

    /// Runs and expects success, returning stdout.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "axio settings {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// Runs and expects a failure, returning stderr.
    fn fails(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            !out.status.success(),
            "axio settings {} succeeded: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8(out.stderr).unwrap()
    }

    fn json(path: &PathBuf) -> Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        assert!(
            self.proxy.accept().is_err(),
            "axio settings made a network call"
        );
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn set_get_and_list_dotted_keys_in_the_user_file() {
    let f = Fixture::new("user");
    f.ok(&["set", "effort", "high"]);
    f.ok(&["set", "statusLine.afterTurn", r#"["context","speed"]"#]);
    f.ok(&["set", "fastMode", "true"]);
    assert_eq!(
        Fixture::json(&f.user_file()),
        json!({"effort": "high", "fastMode": true, "statusLine": {"afterTurn": ["context", "speed"]}})
    );
    assert_eq!(f.ok(&["get", "effort"]), "high\n");
    assert_eq!(
        f.ok(&["get", "statusLine.afterTurn"]),
        "[\"context\",\"speed\"]\n"
    );
    assert_eq!(f.ok(&["get", "fastMode"]), "true\n");
    let unset = f.fails(&["get", "model"]);
    assert!(unset.contains("model is not set"), "{unset}");
    let list = f.ok(&["list"]);
    for line in [
        "effort = \"high\"",
        "fastMode = true",
        "statusLine.afterTurn = [\"context\",\"speed\"]",
    ] {
        assert!(list.lines().any(|l| l == line), "{line} in {list}");
    }
    let listed: Value = serde_json::from_str(&f.ok(&["list", "--json"])).unwrap();
    assert_eq!(listed, Fixture::json(&f.user_file()));
    // Nothing else was made: no session, no sign-in, no project file, no
    // temporary file left behind; only the lock that writes take.
    let mut made: Vec<String> = fs::read_dir(f.root.join("home/.axio/agent"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    made.sort();
    assert_eq!(made, [".settings.json.lock", "settings.json"]);
    assert!(!f.project_file().exists());
}

#[test]
fn unknown_keys_and_broken_files_are_refused() {
    let f = Fixture::new("refused");
    let e = f.fails(&["set", "statusline.afterturn", "[]"]);
    assert!(e.contains("`statusLine.afterTurn`"), "{e}");
    let e = f.fails(&["get", "efort"]);
    assert!(e.contains("`effort`"), "{e}");
    assert!(
        !f.user_file().exists(),
        "nothing written for an unknown key"
    );
    fs::create_dir_all(f.user_file().parent().unwrap()).unwrap();
    for text in ["{\"effort\": \"high\",", "[\"effort\"]"] {
        fs::write(f.user_file(), text).unwrap();
        let e = f.fails(&["set", "effort", "low"]);
        assert!(e.contains("settings.json"), "{e}");
        assert_eq!(fs::read_to_string(f.user_file()).unwrap(), text);
    }
    let e = f.fails(&[]);
    assert!(e.to_lowercase().contains("usage: axio settings"), "{e}");
}

#[test]
fn project_writes_need_the_flag_and_path_lists_the_files_in_effect() {
    let f = Fixture::new("project");
    f.ok(&["set", "effort", "high"]);
    // Not trusted: the project's settings are not in effect, so a write
    // there is refused unless forced, and says so either way.
    let e = f.fails(&["--project", "set", "effort", "low"]);
    assert!(e.contains("not trusted") && e.contains("--force"), "{e}");
    assert!(!f.project_file().exists());
    let out = f.run(&["--project", "--force", "set", "effort", "low"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("not trusted"));
    assert_eq!(Fixture::json(&f.project_file()), json!({"effort": "low"}));
    assert_eq!(Fixture::json(&f.user_file()), json!({"effort": "high"}));
    let user = f.user_file().display().to_string();
    assert_eq!(f.ok(&["path"]), format!("{user}\n"));
    assert_eq!(f.ok(&["get", "effort"]), "high\n");
    let trust = json!({"trusted": [f.root.join("work")]});
    fs::write(
        f.root.join("home/.axio/agent/trust.json"),
        trust.to_string(),
    )
    .unwrap();
    let project = f.project_file().display().to_string();
    assert_eq!(f.ok(&["path"]), format!("{user}\n{project}\n"));
    assert_eq!(f.ok(&["get", "effort"]), "low\n");
    assert_eq!(f.ok(&["--project", "get", "effort"]), "low\n");
    // Trusted: written without --force, and the trust is reported.
    let out = f.run(&["--project", "set", "effort", "medium"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("trusted"));
    assert_eq!(
        Fixture::json(&f.project_file()),
        json!({"effort": "medium"})
    );
}

#[cfg(unix)]
#[test]
fn project_writes_never_follow_a_link_out_of_the_project() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new("links");
    f.ok(&["set", "effort", "high"]);
    let user_dir = f.root.join("home/.axio/agent");
    // `.axio` itself a link, here to the user's own settings folder.
    symlink(&user_dir, f.root.join("work/.axio")).unwrap();
    let e = f.fails(&["--project", "--force", "set", "effort", "low"]);
    assert!(e.contains("link"), "{e}");
    assert_eq!(Fixture::json(&f.user_file()), json!({"effort": "high"}));
    fs::remove_file(f.root.join("work/.axio")).unwrap();
    // The settings file a link.
    fs::create_dir_all(f.root.join("work/.axio")).unwrap();
    symlink(f.user_file(), f.project_file()).unwrap();
    let e = f.fails(&["--project", "--force", "set", "effort", "low"]);
    assert!(e.contains("link"), "{e}");
    assert_eq!(Fixture::json(&f.user_file()), json!({"effort": "high"}));
    fs::remove_file(f.project_file()).unwrap();
    // Not a regular file.
    fs::create_dir_all(f.project_file()).unwrap();
    let e = f.fails(&["--project", "--force", "set", "effort", "low"]);
    assert!(e.contains("not a regular file"), "{e}");
}

#[test]
fn the_list_never_writes_the_project() {
    let f = Fixture::new("menu");
    let e = f.fails(&["--project"]);
    assert!(e.contains("--project works with get, set and list"), "{e}");
    assert!(!f.project_file().exists() && !f.user_file().exists());
}

#[test]
fn options_come_before_the_command_and_values_are_taken_as_given() {
    let f = Fixture::new("options");
    f.ok(&["set", "compactModel", "--project"]);
    assert_eq!(f.ok(&["get", "compactModel"]), "--project\n");
    assert!(!f.project_file().exists());
    f.ok(&["set", "compactModel", "--", "--help"]);
    assert_eq!(f.ok(&["get", "compactModel"]), "--help\n");
    f.ok(&["--", "set", "model", "-x"]);
    assert_eq!(f.ok(&["get", "model"]), "-x\n");
    let e = f.fails(&["--frobnicate", "get", "model"]);
    assert!(e.contains("--frobnicate"), "{e}");
}
