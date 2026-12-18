use crate::harness::*;

#[test]
fn root_help_is_displayed() {
    decune()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Run dev containers from the command line.",
        ))
        .stdout(predicate::str::contains("up"))
        .stdout(predicate::str::contains("down"))
        .stdout(predicate::str::contains("status"))
        .stdout(predicate::str::contains("ports"))
        .stdout(predicate::str::contains("remove"))
        .stdout(predicate::str::contains("clean"))
        .stdout(predicate::str::contains("rebuild"))
        .stdout(predicate::str::contains("exec"))
        .stdout(predicate::str::contains("--skill"))
        .stderr(predicate::str::is_empty());
}

#[test]
fn skill_prints_the_bundled_document_verbatim() -> std::io::Result<()> {
    let skill =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/decune/SKILL.md"))?;
    decune()
        .arg("--skill")
        .assert()
        .code(0)
        .stdout(skill)
        .stderr(predicate::str::is_empty());
    Ok(())
}

#[test]
fn missing_action_displays_help_on_stderr() {
    decune()
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("Usage: decune"))
        .stderr(predicate::str::contains("--skill"));
}

#[test]
fn conflicting_skill_arguments_and_lone_separator_are_usage_errors() {
    for args in [
        &["--skill", "up"][..],
        &["up", "--skill"],
        &["--skill", "--skill"],
        &["--skill", "--unknown"],
        &["--skill", "--help"],
        &["--skill", "--version"],
        &["--help", "--skill"],
        &["--version", "--skill"],
        &["--skill", "--"],
        &["--"],
    ] {
        decune()
            .args(args)
            .assert()
            .code(2)
            .stdout(predicate::str::is_empty());
    }
}

#[test]
fn version_is_displayed() {
    let output = decune()
        .arg("--version")
        .assert()
        .success()
        .stderr(predicate::str::is_empty())
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8(output).unwrap();
    let base = format!("decune {}", env!("CARGO_PKG_VERSION"));

    assert!(
        output == format!("{base}\n") || output.starts_with(&format!("{base}+")),
        "unexpected version output: {output:?}"
    );
}

#[test]
fn short_version_is_displayed() {
    decune()
        .arg("-V")
        .assert()
        .success()
        .stdout(predicate::str::starts_with("decune "))
        .stderr(predicate::str::is_empty());
}

#[test]
fn command_help_is_displayed() {
    for command in ["up", "down", "status", "ports", "remove", "rm", "rebuild"] {
        decune()
            .args([command, "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("Workspace directory"))
            .stdout(predicate::str::contains("WORKSPACE"))
            .stderr(predicate::str::is_empty());
    }
}

#[test]
fn down_and_remove_help_explain_the_default_workspace() {
    for command in ["down", "remove", "rm"] {
        decune()
            .args([command, "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("--workspace-id <ID>"))
            .stdout(predicate::str::contains(
                "Defaults to the current directory if no other target is specified",
            ))
            .stdout(predicate::str::contains("[default: .]").not());
    }
}

#[test]
fn status_help_lists_workspace_and_no_unimplemented_options() {
    decune()
        .args(["status", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("WORKSPACE"))
        .stdout(predicate::str::contains("--json").not())
        .stdout(predicate::str::contains("--ports").not())
        .stdout(predicate::str::contains("--resources").not())
        .stderr(predicate::str::is_empty());
}

#[test]
fn ports_help_lists_json_all_and_workspace() {
    decune()
        .args(["ports", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--json"))
        .stdout(predicate::str::contains("--all"))
        .stdout(predicate::str::contains("WORKSPACE"))
        .stderr(predicate::str::is_empty());
}

#[test]
fn clean_help_lists_cleanup_options_and_not_force_or_all() {
    decune()
        .args(["clean", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--dry-run"))
        .stdout(predicate::str::contains("--no-confirm"))
        .stdout(predicate::str::contains("--json"))
        .stdout(predicate::str::contains("--include-feature-cache"))
        .stdout(predicate::str::contains("--force").not())
        .stdout(predicate::str::contains("--all").not())
        .stderr(predicate::str::is_empty());
}

#[test]
fn remove_help_warns_about_data_loss_and_lists_options() {
    for command in ["remove", "rm"] {
        decune()
            .args([command, "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "Removing a managed named volume deletes all its data.",
            ))
            .stdout(predicate::str::contains("--no-confirm"))
            .stdout(predicate::str::contains("--images"))
            .stdout(predicate::str::contains("--all-workspaces"))
            .stdout(predicate::str::contains("--force").not())
            .stderr(predicate::str::is_empty());
    }
}

#[test]
fn up_and_rebuild_help_list_no_global_config() {
    for command in ["up", "rebuild"] {
        decune()
            .args([command, "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("--no-global-config"))
            .stdout(predicate::str::contains("host integration permissions"))
            .stdout(predicate::str::contains("forward.manual"))
            .stdout(predicate::str::contains("forward.auto.mode"))
            .stdout(predicate::str::contains("compose.relocate_ports"))
            .stdout(predicate::str::contains(
                "--automatic-published-port-relocation",
            ))
            .stdout(predicate::str::contains(
                "--no-automatic-published-port-relocation",
            ))
            .stdout(predicate::str::contains("--published-port-relocation").not())
            .stdout(predicate::str::contains("--no-published-port-relocation").not())
            .stderr(predicate::str::is_empty());
    }
}

// `decune exec --help` shows that the command goes after `--`.
#[test]
fn exec_help_shows_the_command_after_the_separator() {
    decune()
        .args(["exec", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "decune exec [WORKSPACE] -- <COMMAND>...",
        ))
        .stdout(predicate::str::contains("Workspace directory"))
        .stderr(predicate::str::is_empty());
}

// Malformed `decune exec` arguments are usage errors that exit with 2, and forms without `--`
// point the user to it.
#[test]
fn exec_with_malformed_arguments_is_a_usage_error() {
    for args in [
        vec!["exec"],
        vec!["exec", "ls"],
        vec!["exec", "npm", "test"],
    ] {
        decune()
            .args(&args)
            .assert()
            .code(2)
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("after `--`"));
    }
    for args in [
        vec!["exec", "--"],
        vec!["exec", ".", "--"],
        vec!["exec", "ls", "-la"],
        vec!["exec", "workspace", "extra", "--", "ls"],
    ] {
        decune()
            .args(&args)
            .assert()
            .code(2)
            .stdout(predicate::str::is_empty());
    }
}
