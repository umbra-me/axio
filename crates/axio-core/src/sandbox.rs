//! The `sandbox` module: Bash commands may write only inside the project and
//! temporary folders, and reach the network only when allowed. macOS uses
//! Seatbelt (`sandbox-exec`), Linux uses bubblewrap (`bwrap`). Write and Edit
//! follow the same write limits.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

#[derive(Clone, Debug, PartialEq)]
pub struct Sandbox {
    /// Folders commands may write in, fully resolved.
    pub writable: Vec<PathBuf>,
    pub network: bool,
    /// Folders kept unwritable even inside a writable one: a read-only
    /// sub-agent's project when it sits in a temporary folder.
    pub protected: Vec<PathBuf>,
}

static ACTIVE: OnceLock<Sandbox> = OnceLock::new();

/// Where `path` really leads: its nearest existing ancestor with symlinks
/// resolved, then the part that does not exist yet. `None` when that part
/// has a `..`, since the filesystem resolves it only once the folders exist,
/// possibly somewhere else.
pub fn resolve(path: &Path) -> Option<PathBuf> {
    let mut probe = path.to_path_buf();
    loop {
        if let Ok(mut out) = probe.canonicalize() {
            for c in path.strip_prefix(&probe).ok()?.components() {
                match c {
                    std::path::Component::Normal(n) => out.push(n),
                    std::path::Component::CurDir => {}
                    _ => return None,
                }
            }
            return Some(out);
        }
        if !probe.pop() {
            return None;
        }
    }
}

/// Whether the sandbox can actually run here: Seatbelt is present on macOS;
/// on Linux bubblewrap must be installed and allowed to make namespaces,
/// which some distributions (Ubuntu 24.04) refuse by default.
pub fn available() -> bool {
    if cfg!(target_os = "macos") {
        Path::new("/usr/bin/sandbox-exec").exists()
    } else if cfg!(target_os = "linux") {
        Command::new("bwrap")
            .args(["--ro-bind", "/", "/", "--dev", "/dev", "true"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    } else {
        false
    }
}

/// Turns the sandbox on for this process; called once at startup.
pub fn activate(s: Sandbox) -> Result<(), String> {
    if cfg!(target_os = "macos") {
        if !Path::new("/usr/bin/sandbox-exec").exists() {
            return Err("the sandbox module needs /usr/bin/sandbox-exec".into());
        }
    } else if cfg!(target_os = "linux") {
        let found = Command::new("bwrap")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !found {
            return Err("the sandbox module needs bubblewrap (bwrap) on Linux".into());
        }
    } else {
        return Err("the sandbox module runs on macOS and Linux only".into());
    }
    let _ = ACTIVE.set(s);
    Ok(())
}

pub fn active() -> Option<&'static Sandbox> {
    ACTIVE.get()
}

fn real(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

impl Sandbox {
    /// The project root plus the temporary folders.
    pub fn for_project(root: &Path, network: bool) -> Sandbox {
        let mut s = Sandbox::read_only(root);
        s.protected.clear();
        s.writable.insert(0, real(root));
        s.writable.dedup();
        s.network = network;
        s
    }

    /// Only the temporary folders, never the project at `root`, and no
    /// network.
    pub fn read_only(root: &Path) -> Sandbox {
        let mut writable = vec![real(&std::env::temp_dir())];
        if cfg!(target_os = "macos") {
            writable.push(PathBuf::from("/private/tmp"));
            writable.push(PathBuf::from("/private/var/folders"));
        } else {
            writable.push(PathBuf::from("/tmp"));
        }
        writable.dedup();
        Sandbox {
            writable,
            network: false,
            protected: vec![real(root)],
        }
    }

    /// Whether Write or Edit may change `path`. A file that does not exist
    /// yet is judged by its nearest existing parent.
    pub fn allows_write(&self, path: &Path) -> bool {
        let Some(resolved) = resolve(path) else {
            return false;
        };
        self.writable.iter().any(|w| resolved.starts_with(w))
            && !self.protected.iter().any(|p| resolved.starts_with(p))
    }

    pub fn seatbelt_profile(&self) -> String {
        let quote = |p: &Path| {
            p.display()
                .to_string()
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
        };
        let roots: Vec<String> = self
            .writable
            .iter()
            .map(|p| format!("(subpath \"{}\")", quote(p)))
            .collect();
        let mut p = format!(
            "(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write* {} (literal \"/dev/null\") (literal \"/dev/tty\") (literal \"/dev/dtracehelper\") (regex #\"^/dev/fd/\"))\n",
            roots.join(" ")
        );
        // Later rules win, so these override the writable folders above.
        for k in &self.protected {
            p.push_str(&format!("(deny file-write* (subpath \"{}\"))\n", quote(k)));
        }
        if !self.network {
            p.push_str("(deny network-outbound (remote ip))\n");
        }
        p
    }

    /// `bash -c script`, wrapped for this platform.
    pub fn command(&self, script: &str) -> Command {
        if cfg!(target_os = "macos") {
            let mut c = Command::new("/usr/bin/sandbox-exec");
            c.arg("-p")
                .arg(self.seatbelt_profile())
                .args(["bash", "-c", script]);
            c
        } else {
            let mut c = Command::new("bwrap");
            c.args([
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--die-with-parent",
            ]);
            for w in &self.writable {
                c.arg("--bind").arg(w).arg(w);
            }
            // Mounted after the writable folders, so it covers them.
            for k in &self.protected {
                c.arg("--ro-bind").arg(k).arg(k);
            }
            if !self.network {
                c.arg("--unshare-net");
            }
            c.args(["bash", "-c", script]);
            c
        }
    }
}

/// The bash to run: `AXIO_BASH` when set. On Windows, Git Bash, never the
/// `bash.exe` in System32, which runs commands inside WSL instead of on
/// Windows.
pub fn bash_program() -> PathBuf {
    if let Some(p) = std::env::var_os("AXIO_BASH") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    {
        let mut roots: Vec<PathBuf> = ["ProgramFiles", "ProgramW6432", "LOCALAPPDATA"]
            .iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect();
        roots.push(PathBuf::from(r"C:\Program Files"));
        for root in roots {
            for rel in [r"Git\bin\bash.exe", r"Programs\Git\bin\bash.exe"] {
                let p = root.join(rel);
                if p.is_file() {
                    return p;
                }
            }
        }
        // Git for Windows' bash anywhere on PATH, before WSL's launcher.
        if let Some(path) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path) {
                let p = dir.join("bash.exe");
                let wsl = dir
                    .to_string_lossy()
                    .to_lowercase()
                    .contains(r"\windows\system32");
                if p.is_file() && !wsl && !dir.to_string_lossy().contains("WindowsApps") {
                    return p;
                }
            }
        }
    }
    PathBuf::from("bash")
}

/// The command Bash runs: sandboxed when the module is on.
pub fn bash(script: &str, cwd: &Path) -> Result<Command, String> {
    crate::permissions::check_dispatch_bash(script, cwd)?;
    Ok(match active() {
        Some(s) => s.dispatch_command(&crate::context::home().join("dispatch"), script)?,
        None => {
            let mut c = Command::new(bash_program());
            c.args(["-c", script]);
            c
        }
    })
}

impl Sandbox {
    fn dispatch_command(&self, dispatch: &Path, script: &str) -> Result<Command, String> {
        #[cfg(target_os = "linux")]
        let protected = prepare_dispatch_mount(dispatch).map_err(|err| {
            format!(
                "cannot protect dispatch directory {}: {err}",
                dispatch.display()
            )
        })?;
        #[cfg(not(target_os = "linux"))]
        let protected = {
            let absolute = std::path::absolute(dispatch).unwrap_or_else(|_| dispatch.to_path_buf());
            resolve(&absolute).unwrap_or(absolute)
        };

        if cfg!(target_os = "linux")
            || self
                .writable
                .iter()
                .any(|dir| starts_with_path(&protected, dir) || starts_with_path(dir, &protected))
        {
            let mut sandbox = self.clone();
            sandbox.protected.push(protected);
            Ok(sandbox.command(script))
        } else {
            Ok(self.command(script))
        }
    }
}

#[cfg(target_os = "linux")]
fn prepare_dispatch_mount(dispatch: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;

    let dispatch = std::path::absolute(dispatch)?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dispatch)?;

    // Resolve the parent without following a dispatch symlink into an
    // ancestor. Only the store directory is a valid mount target.
    let invalid = || std::io::Error::other("expected a real dispatch directory");
    let parent = dispatch.parent().ok_or_else(invalid)?.canonicalize()?;
    let path = parent.join(dispatch.file_name().ok_or_else(invalid)?);
    if !path.symlink_metadata()?.is_dir() {
        return Err(invalid());
    }
    Ok(path)
}

pub(crate) fn dispatch_protected(path: &Path) -> bool {
    is_dispatch_path(path, &crate::context::home().join("dispatch"))
}

pub(crate) fn is_dispatch_path(path: &Path, root: &Path) -> bool {
    let normalized = crate::permissions::normalize_path(path);
    let normalized_root = crate::permissions::normalize_path(root);
    starts_with_path(&normalized, &normalized_root)
        || resolve(path)
            .or_else(|| resolve(&normalized))
            .zip(resolve(root).or_else(|| resolve(&normalized_root)))
            .is_some_and(|(path, root)| starts_with_path(&path, &root))
}

fn starts_with_path(path: &Path, root: &Path) -> bool {
    if cfg!(any(target_os = "macos", windows)) {
        let mut path = path.components();
        root.components().all(|part| {
            path.next().is_some_and(|found| {
                let found = found.as_os_str();
                let part = part.as_os_str();
                found.eq_ignore_ascii_case(part)
                    || found
                        .to_str()
                        .zip(part.to_str())
                        .is_some_and(|(found, part)| {
                            (!found.is_ascii() || !part.is_ascii())
                                && found.to_lowercase() == part.to_lowercase()
                        })
            })
        })
    } else {
        path.starts_with(root)
    }
}

/// Refuses a Write or Edit outside the writable folders.
pub fn check_write(path: &Path) -> Result<(), String> {
    if dispatch_protected(path) {
        return Err(crate::permissions::DISPATCH_DENIED.into());
    }
    match active() {
        Some(s) if !s.allows_write(path) => Err(format!(
            "{} is outside the sandbox's writable folders ({})",
            path.display(),
            s.writable
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("axio-sandbox-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src")).unwrap();
        real(&d)
    }

    #[cfg(target_os = "linux")]
    fn readonly_overrides(command: &Command) -> Vec<PathBuf> {
        let args: Vec<_> = command.get_args().collect();
        // The first mount is the sandbox's base filesystem. Only later
        // read-only mounts can override the writable project bind.
        args.windows(3)
            .filter(|args| args[0] == "--ro-bind")
            .skip(1)
            .map(|args| {
                assert_eq!(args[1], args[2]);
                PathBuf::from(args[2])
            })
            .collect()
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn full_sandbox_protects_dispatch_before_the_directory_exists() {
        let project = project("dispatch-before-install");
        let home = project.join("agent");
        std::fs::create_dir(&home).unwrap();
        let dispatch = home.join("dispatch");
        let command = Sandbox::for_project(&project, true)
            .dispatch_command(&dispatch, "true")
            .unwrap();
        #[cfg(target_os = "macos")]
        {
            let rule = format!("(deny file-write* (subpath \"{}\"))", dispatch.display());
            assert!(
                command
                    .get_args()
                    .any(|arg| arg.to_string_lossy().contains(&rule))
            );
            assert!(!dispatch.exists());
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;

            assert_eq!(
                readonly_overrides(&command).as_slice(),
                std::slice::from_ref(&dispatch)
            );
            let mode = std::fs::metadata(&dispatch).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        std::fs::remove_dir_all(project).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dispatch_setup_leaves_a_writable_agent_home_inside_the_project() {
        let project = project("dispatch-writable-home");
        let home = project.join("agent");
        let dispatch = home.join("dispatch");
        let command = Sandbox::for_project(&project, true)
            .dispatch_command(&dispatch, "true")
            .unwrap();
        let args: Vec<_> = command.get_args().collect();
        assert!(args.windows(3).any(|args| {
            args[0] == "--bind" && args[1] == project.as_os_str() && args[2] == project.as_os_str()
        }));
        assert_eq!(
            readonly_overrides(&command).as_slice(),
            std::slice::from_ref(&dispatch)
        );
        assert!(home.is_dir());
        assert!(dispatch.is_dir());
        std::fs::remove_dir_all(project).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dispatch_setup_refuses_bash_when_the_directory_cannot_be_created() {
        let project = project("dispatch-setup-error");
        let home = project.join("agent");
        std::fs::write(&home, b"not a directory").unwrap();
        let result =
            Sandbox::for_project(&project, true).dispatch_command(&home.join("dispatch"), "true");
        std::fs::remove_dir_all(project).unwrap();
        let error = result.unwrap_err();
        assert!(error.contains("dispatch"), "{error}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dispatch_setup_refuses_a_symlink_to_an_ancestor() {
        let project = project("dispatch-symlink");
        let dispatch = project.join("dispatch");
        std::os::unix::fs::symlink(&project, &dispatch).unwrap();
        let result = Sandbox::for_project(&project, true).dispatch_command(&dispatch, "true");
        std::fs::remove_dir_all(project).unwrap();
        assert!(
            result
                .unwrap_err()
                .contains("expected a real dispatch directory")
        );
    }

    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn dispatch_paths_match_case_insensitively_before_creation() {
        let project = project("dispatch-case");
        let result = [
            ("DISPATCH/jobs.json", "dispatch"),
            ("ÉQUIPE/DISPATCH/jobs.json", "équipe/dispatch"),
        ]
        .into_iter()
        .all(|(path, root)| is_dispatch_path(&project.join(path), &project.join(root)));
        std::fs::remove_dir_all(project).unwrap();
        assert!(result);
    }

    #[test]
    fn dispatch_paths_normalize_dotdot_before_the_write_check() {
        let home = crate::context::home();
        assert!(check_write(&home.join("missing-for-test/../dispatch/jobs.json")).is_err());
    }

    #[test]
    fn tool_write_boundary_refuses_dispatch_path() {
        let path = crate::context::home().join("dispatch").join("jobs.json");
        assert!(check_write(&path).is_err());
    }

    #[test]
    fn judges_writes_by_resolved_path() {
        let root = project("paths");
        let s = Sandbox {
            writable: vec![root.clone()],
            network: false,
            protected: Vec::new(),
        };
        assert!(
            s.allows_write(&root.join("src/new/file.rs")),
            "new files under the root"
        );
        assert!(!s.allows_write(&root.join("../escape.txt")));
        assert!(!s.allows_write(Path::new("/etc/hosts")));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", root.join("link")).unwrap();
            assert!(
                !s.allows_write(&root.join("link/hosts")),
                "symlinks out are caught"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_folder_then_dotdot_cannot_leave_the_project() {
        let d = project("dotdot");
        let proj = d.join("project");
        std::fs::create_dir_all(&proj).unwrap();
        let s = Sandbox {
            writable: vec![real(&proj)],
            network: false,
            protected: vec![],
        };
        assert!(s.allows_write(&proj.join("new/file.txt")));
        assert!(!s.allows_write(&proj.join("new/../../escaped.txt")));
        // Unix resolves `..` only through folders that exist, so this is
        // refused; Windows resolves it by name, where it stays inside.
        assert_eq!(
            s.allows_write(&proj.join("new/../file.txt")),
            cfg!(windows),
            "fails closed"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn seatbelt_limits_writes_and_network() {
        let root = project("seatbelt");
        let s = Sandbox::for_project(&root, false);
        let outside = std::env::var("HOME").unwrap() + "/axio-sandbox-test-escape";
        let out = s
            .command(&format!(
                "echo in > inside.txt && echo inside-ok; echo x > '{outside}' 2>/dev/null || echo outside-denied; curl -s -m 5 -o /dev/null https://example.com && echo net-open || echo net-blocked"
            ))
            .current_dir(&root)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            text.lines().collect::<Vec<_>>(),
            ["inside-ok", "outside-denied", "net-blocked"]
        );
        assert!(!Path::new(&outside).exists());
        assert!(
            !Sandbox::for_project(&root, true)
                .seatbelt_profile()
                .contains("network")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Commands for a read-only sub-agent, run in `root`: a write in the
    /// project, then one in another temporary folder.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn read_only_probe(root: &Path) -> Vec<String> {
        let other = std::env::temp_dir().join(format!("axio-ro-other-{}", std::process::id()));
        let out = Sandbox::read_only(root)
            .command(&format!(
                "echo x > inside.txt 2>/dev/null && echo inside-written || echo inside-denied; echo t > '{}' && echo tmp-ok",
                other.display()
            ))
            .current_dir(root)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(other);
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(String::from)
            .collect()
    }

    #[test]
    fn read_only_protects_a_project_inside_a_temporary_folder() {
        let root = project("ro");
        let s = Sandbox::read_only(&root);
        assert!(!s.allows_write(&root.join("src/main.rs")));
        assert!(s.allows_write(&std::env::temp_dir().join("elsewhere.txt")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn seatbelt_read_only_keeps_the_project_unchanged() {
        let root = project("ro-seatbelt");
        assert_eq!(read_only_probe(&root), ["inside-denied", "tmp-ok"]);
        assert!(!root.join("inside.txt").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bwrap_read_only_keeps_the_project_unchanged() {
        if Command::new("bwrap").arg("--version").output().is_err() {
            return;
        }
        let root = project("ro-bwrap");
        assert_eq!(read_only_probe(&root), ["inside-denied", "tmp-ok"]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
