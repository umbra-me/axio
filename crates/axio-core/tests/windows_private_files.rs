#![cfg(windows)]

use axio_core::{auth, settings};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("axio-private-{name}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let home = Self(dir);
        let result = Command::new("icacls")
            .arg(&home.0)
            .args(["/grant", "*S-1-1-0:(OI)(CI)RX"])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "could not give the synthetic parent an inheritable read grant: {:?}",
            result.stderr
        );
        home
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn check_dacl(path: &Path, expected: &str) {
    // Compare the SID and rights directly. Printed SDDL can use account aliases.
    let result = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(
            r#"
            $ErrorActionPreference = 'Stop'
            $acl = [System.IO.File]::GetAccessControl($env:AXIO_TEST_ACL_PATH)
            $rules = $acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])
            $user = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
            if (!$acl.AreAccessRulesProtected) { 'unprotected' }
            elseif ($rules.Count -ne 1) { 'wrong rule count' }
            elseif ($rules[0].IsInherited -or $rules[0].InheritanceFlags -ne 'None' -or $rules[0].PropagationFlags -ne 'None') { 'inheritance' }
            elseif (!$rules[0].IdentityReference.Equals($user)) { 'wrong principal' }
            elseif ($rules[0].AccessControlType -ne 'Allow') { 'wrong rule type' }
            elseif ($rules[0].FileSystemRights -ne 'FullControl') { 'wrong rights' }
            else { 'private' }
            "#,
        )
        .env("AXIO_TEST_ACL_PATH", path)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "could not inspect fixture permissions: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&result.stdout).trim(),
        expected,
        "permissions on {}",
        path.file_name().unwrap().to_string_lossy()
    );
}

#[test]
fn auth_writes_a_private_dacl_under_a_permissive_parent() {
    let home = Fixture::new("auth");
    let path = home.0.join("auth.json");
    auth::save(&path, "fixture", "apiKey", "fixture-value").unwrap();
    check_dacl(&path, "private");
    auth::save(&path, "fixture", "baseUrl", "http://127.0.0.1:9").unwrap();
    check_dacl(&path, "private");
    assert_eq!(auth::read(&path)["fixture"]["apiKey"], "fixture-value");
}

#[test]
fn settings_replace_a_permissive_dacl() {
    let home = Fixture::new("settings");
    let path = home.0.join("settings.json");
    std::fs::write(&path, r#"{"model":"stub/model"}"#).unwrap();
    check_dacl(&path, "unprotected");
    settings::set(&home.0, "effort", serde_json::json!("low")).unwrap();
    check_dacl(&path, "private");
    let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(doc["model"], "stub/model");
    assert_eq!(doc["effort"], "low");
}
