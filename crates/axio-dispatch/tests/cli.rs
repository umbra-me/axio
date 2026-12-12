use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let id = axio_core::crypto::base64url(&axio_core::crypto::random(12).unwrap());
        let path = std::env::temp_dir().join(format!("axio-dispatch-cli-{id}"));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_axio-dispatch"))
            .env("AXIO_HOME", &self.0)
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn resume_refuses_noninteractive_approval() {
    let f = Fixture::new();
    let id = f.ok(&["add", "--prompt", "fixture", "--every", "15"]);
    let out = f.run(&["resume", id.trim()]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("terminal"));
    let list = f.ok(&["list", "--json"]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&list).unwrap()[0]["enabled"],
        false
    );
}

#[test]
fn help_status_and_empty_lists_leave_a_fresh_home_alone() {
    let f = Fixture::new();
    assert!(f.ok(&["schedule", "--help"]).contains("schedule"));
    assert!(f.ok(&["dispatch", "status"]).contains("off"));
    assert_eq!(f.ok(&["runs", "--json"]).trim(), "[]");
    assert_eq!(f.ok(&["list", "--json"]).trim(), "[]");
    assert!(!f.0.join("dispatch").exists());
}

#[test]
fn add_pause_resume_remove_and_run_stays_gated() {
    let f = Fixture::new();
    let id = f.ok(&["schedule", "add", "--prompt", "fixture", "--every", "15"]);
    let id = id.trim();
    let jobs = || serde_json::from_str::<serde_json::Value>(&f.ok(&["list", "--json"])).unwrap();
    assert_eq!(jobs()[0]["enabled"], false);
    assert!(jobs()[0]["approvedHash"].is_null());
    let out = f.run(&["run", id]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("model firing is disabled"));
    f.ok(&["tick"]);
    assert_eq!(f.ok(&["runs", "--json"]).trim(), "[]");
    f.ok(&["pause", id]);
    assert_eq!(jobs()[0]["paused"], true);
    f.ok(&["rm", id]);
    assert_eq!(jobs(), serde_json::json!([]));
}

#[test]
fn add_rejects_conflicting_times_and_continue_without_a_thread() {
    let f = Fixture::new();
    assert!(
        !f.run(&[
            "add", "--prompt", "fixture", "--every", "15", "--daily", "09:10"
        ])
        .status
        .success()
    );
    assert!(
        !f.run(&["add", "--prompt", "fixture", "--every", "14"])
            .status
            .success()
    );
    assert!(
        !f.run(&[
            "add",
            "--prompt",
            "fixture",
            "--daily",
            "09:10",
            "--session",
            "continue"
        ])
        .status
        .success()
    );
    assert!(!f.0.join("dispatch").exists());
}

#[test]
fn install_stages_only_explicit_files_and_uninstall_preserves_jobs() {
    let f = Fixture::new();
    assert!(!f.run(&["install"]).status.success());
    let stage = f.0.join("timer files");
    fs::create_dir(&stage).unwrap();
    let dest = stage.to_str().unwrap();
    let id = f.ok(&["add", "--prompt", "fixture", "--every", "15"]);
    let notice = f.ok(&["dispatch", "install", "--directory", dest]);
    assert!(notice.contains("starts due jobs you have enabled"));
    assert!(notice.contains("call a model and run tools under your current permissions"));
    assert!(f.ok(&["status"]).lines().any(|line| line == "Dispatch on"));
    let (filename, markers): (&str, &[&str]) = if cfg!(target_os = "macos") {
        (
            "sh.axio.dispatch.plist",
            &[
                "ProgramArguments",
                "<string>tick</string>",
                "StartInterval",
                "<false/>",
            ],
        )
    } else if cfg!(windows) {
        (
            "AxioDispatch.xml",
            &["InteractiveToken", "PT1M", "IgnoreNew", "tick"],
        )
    } else {
        (
            "axio-dispatch.service",
            &["Type=oneshot", "ExecStart=", "tick"],
        )
    };
    let artifact = fs::read_to_string(stage.join(filename)).unwrap();
    assert!(artifact.contains("axio-dispatch"));
    for marker in markers {
        assert!(artifact.contains(marker), "{marker}");
    }
    fs::write(stage.join("unrelated"), b"keep").unwrap();
    f.ok(&["dispatch", "uninstall", "--directory", dest]);
    assert!(!stage.join(filename).exists());
    assert_eq!(fs::read(stage.join("unrelated")).unwrap(), b"keep");
    assert!(f.ok(&["status"]).lines().any(|line| line == "Dispatch off"));
    assert!(f.ok(&["list"]).contains(id.trim()));
    assert_eq!(f.ok(&["runs", "--json"]).trim(), "[]");
}
