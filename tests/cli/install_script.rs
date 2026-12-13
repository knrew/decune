use assert_cmd::Command;

use crate::{
    harness::{
        PredicateBooleanExt as _, TestUnwrap as _, fake_command_path, fake_path_with_commands, fs,
        predicate,
    },
    support::{TempWorkspace, repo_file},
};

const ARCHIVE: &str = "decune-v1.2.3-rc.1-aarch64-apple-darwin.tar.gz";
const ARCHIVE_SHA256: &str = "371e16ce98051a3ea7af3eaef8b87d69033154fb5bb33da349d611f0fae061d6";

fn installer(workspace: &TempWorkspace) -> Command {
    let template = fs::read_to_string(repo_file("scripts/install.sh").must()).must();
    let script = workspace
        .write_file(
            "install.sh",
            template.replace("__DECUNE_VERSION__", "1.2.3-rc.1"),
        )
        .must();
    let test_path = fake_path_with_commands(
        workspace,
        &[
            ("uname", "cli/install-script/uname-darwin.sh"),
            ("mktemp", "cli/install-script/mktemp-darwin.sh"),
            ("curl", "cli/install-script/curl-release.sh"),
            ("tar", "cli/install-script/tar-decune-archive.sh"),
        ],
    );
    let mut command = Command::new("sh");
    command
        .arg(script)
        .env("PATH", test_path)
        .env("HOME", workspace.path())
        .env_remove("DECUNE_INSTALL_DIR")
        .env("TMPDIR", workspace.create_dir("tmp").must())
        .env(
            "DECUNE_TEST_MKTEMP_ARGS",
            workspace.path().join("mktemp-args"),
        )
        .env("DECUNE_TEST_SUMS", format!("{ARCHIVE_SHA256}  {ARCHIVE}"));
    command
}

#[test]
fn install_script_uses_portable_mktemp_template_on_darwin() {
    let workspace = TempWorkspace::new().unwrap();
    let install_dir = workspace.path().join("custom bin");
    installer(&workspace)
        .env("DECUNE_INSTALL_DIR", workspace.path().join("other"))
        .arg("--dir")
        .arg(&install_dir)
        .assert()
        .success();

    assert!(install_dir.join("decune").is_file());
    assert!(!workspace.path().join("other").exists());
    assert_eq!(
        fs::read_to_string(workspace.path().join("mktemp-args")).unwrap(),
        format!("-d\n{}/tmp/decune.XXXXXXXXXX\n", workspace.path().display())
    );
}

#[test]
fn installs_embedded_release_under_home_and_prints_path_hint() {
    let workspace = TempWorkspace::new().unwrap();
    installer(&workspace)
        .assert()
        .success()
        .stdout(predicate::str::contains("Installed decune 1.2.3-rc.1"))
        .stdout(predicate::str::contains("PATH"));

    let binary = workspace.path().join(".local/bin/decune");
    assert!(binary.is_file());
    let base = "https://github.com/knrew/decune/releases/download/v1.2.3-rc.1";
    assert_eq!(
        fs::read_to_string(workspace.path().join("downloads")).unwrap(),
        format!("{base}/{ARCHIVE}\n{base}/SHA256SUMS\n")
    );
}

#[test]
fn uses_install_dir_from_environment_without_path_hint_when_already_on_path() {
    let workspace = TempWorkspace::new().unwrap();
    let bin = workspace.path().join("bin");
    installer(&workspace)
        .env("DECUNE_INSTALL_DIR", &bin)
        .assert()
        .success()
        .stdout(predicate::str::contains("PATH").not());
    assert!(bin.join("decune").is_file());
}

#[test]
fn rejects_bad_checksum_or_wrong_filename_before_extraction() {
    for sums in [
        format!("{}  {ARCHIVE}", "0".repeat(64)),
        format!("{ARCHIVE_SHA256}  {}", ARCHIVE.replace('.', "x")),
    ] {
        let workspace = TempWorkspace::new().unwrap();
        let binary = workspace
            .write_file(".local/bin/decune", "existing")
            .unwrap();
        installer(&workspace)
            .env("DECUNE_TEST_SUMS", sums)
            .assert()
            .failure()
            .stderr(predicate::str::contains("checksum"));
        assert!(!workspace.path().join("extracted").exists());
        assert_eq!(fs::read_to_string(binary).unwrap(), "existing");
    }
}

#[test]
fn rejects_version_override_before_downloading() {
    let workspace = TempWorkspace::new().unwrap();
    installer(&workspace)
        .args(["--version", "2.0.0"])
        .assert()
        .code(2);
    assert!(!workspace.path().join("downloads").exists());
}

#[test]
fn documented_install_command_runs_only_after_a_successful_download() {
    let usage = fs::read_to_string(repo_file("docs/usage.md").must()).must();
    let command = usage
        .lines()
        .find(|line| line.contains("releases/latest/download/install.sh"))
        .must();
    let readme = fs::read_to_string(repo_file("README.md").must()).must();
    assert!(readme.lines().any(|line| line == command));

    let workspace = TempWorkspace::new().must();
    let path = fake_command_path(&workspace, "curl", "cli/install-script/curl-installer.sh");
    for (exit, output) in [(0, "started\n"), (18, "")] {
        Command::new("sh")
            .args(["-c", command])
            .current_dir(workspace.path())
            .env("HOME", workspace.path())
            .env("PATH", &path)
            .env("DECUNE_TEST_CURL_EXIT", exit.to_string())
            .assert()
            .code(exit)
            .stdout(output);
    }
}
