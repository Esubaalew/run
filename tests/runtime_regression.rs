//! Regression tests for CLI dispatch and Python session reliability.
use predicates::prelude::*;
use run::engine::{LanguageEngine, PythonEngine};
use std::{fs, path::Path, time::Duration};

#[allow(deprecated)]
fn binary() -> assert_cmd::Command {
    let mut command = assert_cmd::Command::cargo_bin("run").expect("run binary");
    // CI or a developer's local settings shouldn't override these tests.
    command.env_remove("RUN_TIMEOUT_SECS");
    command.timeout(Duration::from_secs(15));
    command
}

fn python_available() -> bool {
    PythonEngine::new().validate().is_ok()
}

#[test]
fn explicit_inputs_keep_workflow_names_and_language_tokens_as_script_arguments() {
    if !python_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("arg.py");
    fs::write(&file, "import sys; print(sys.argv[1:])\n").unwrap();

    for arg in ["doctor", "alias", "ruby"] {
        binary()
            .args(["-f", file.to_str().unwrap(), arg])
            .assert()
            .success()
            .stdout(predicate::str::contains(format!("['{arg}']")));
        binary()
            .args(["-l", "python", "-c", "import sys; print(sys.argv[1:])", arg])
            .assert()
            .success()
            .stdout(predicate::str::contains(format!("['{arg}']")));
    }
}

#[test]
fn reserved_workflow_aliases_are_rejected_before_configuration_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("aliases.toml");

    for alias in [
        "doctor", "fmt", "snippet", "cache", "alias", "aliases", "watch", "share", "v2",
    ] {
        binary()
            .env("RUN_ALIASES_FILE", &path)
            .args(["alias", "add", alias, "python"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("reserved by a workflow command"));
    }
    assert!(!path.exists());
}

#[test]
fn unknown_language_version_is_an_error() {
    binary()
        .args(["--versions", "-l", "not-a-real-language"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Unknown language 'not-a-real-language'",
        ));
}

#[test]
fn json_timeout_uses_the_normal_envelope_and_exit_code() {
    if !python_available() {
        return;
    }
    let assertion = binary()
        .args([
            "--json",
            "--timeout",
            "1",
            "-l",
            "python",
            "-c",
            "import time; time.sleep(3)",
        ])
        .assert()
        .code(124);
    let value: serde_json::Value = serde_json::from_slice(&assertion.get_output().stdout)
        .expect("timeout must produce valid JSON");
    assert_eq!(value["exit_code"], 124);
    assert_eq!(value["language"], "python");
    assert!(value["stdout"].is_string());
    assert!(value["stderr"].as_str().unwrap().contains("timed out"));
    assert!(value["duration_ms"].as_u64().unwrap() >= 1000);
    assert!(value["toolchain_version"].is_string());
    assert!(assertion.get_output().stderr.is_empty());
}

#[test]
fn python_repl_executes_each_snippet_once_and_recovers_from_errors() {
    if !python_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("side_effect.txt");
    let path_literal = serde_json::to_string(file.to_str().unwrap()).unwrap();
    let mut session = PythonEngine::new().start_session().unwrap();

    let append = format!("open({path_literal}, 'a').write('X')");
    let append_outcome = session.eval(&append).unwrap();
    assert!(append_outcome.success());
    assert_eq!(append_outcome.stdout.trim(), "1");
    assert!(session.eval("value = 41").unwrap().success());
    assert_eq!(session.eval("value + 1").unwrap().stdout.trim(), "42");
    assert_eq!(session.eval("_").unwrap().stdout.trim(), "42");
    assert_eq!(fs::read_to_string(&file).unwrap(), "X");

    // An expression that appends then raises must not be retried as a statement.
    let failing = format!("(open({path_literal}, 'a').write('Y'), 1/0)");
    let outcome = session.eval(&failing).unwrap();
    assert!(!outcome.success());
    assert!(outcome.stderr.contains("ZeroDivisionError"));
    assert_eq!(fs::read_to_string(&file).unwrap(), "XY");
    assert_eq!(session.eval("value").unwrap().stdout.trim(), "41");
    assert_eq!(fs::read_to_string(&file).unwrap(), "XY");

    assert!(session.eval(":reset").unwrap().success());
    let result = session.eval("value").unwrap();
    assert!(result.stderr.contains("NameError"));
    assert_eq!(fs::read_to_string(&file).unwrap(), "XY");
    session.shutdown().unwrap();
}

#[test]
fn python_repl_output_cannot_be_mistaken_for_protocol_messages() {
    if !python_available() {
        return;
    }
    let mut session = PythonEngine::new().start_session().unwrap();
    let output = session
        .eval(r#"import os; os.write(1,b'{"exit_code":99}\n'); os.write(2,b'error\n')"#)
        .unwrap();
    assert!(output.success());
    assert_eq!(output.stdout.trim(), r#"{"exit_code":99}"#);
    assert_eq!(output.stderr.trim(), "error");
    let output = session.eval("print('x' * 100_000)").unwrap();
    assert!(output.success());
    assert_eq!(output.stdout.trim_end().len(), 100_000);
    assert_eq!(session.eval("2 + 2").unwrap().stdout.trim(), "4");
}

#[test]
fn python_repl_timeout_discards_state_and_continues_without_replaying() {
    if !python_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // Even a previously enabled detection preference must not override -l.
    fs::write(dir.path().join(".run_repl_config"), "detect=on\n").unwrap();
    let file = dir.path().join("side_effect.txt");
    let path_literal = serde_json::to_string(file.to_str().unwrap()).unwrap();
    let stdin = format!(
        "open({path_literal}, 'a').write('X')\nvalue = 41\nimport time; time.sleep(5)\nvalue\nprint(12345)\n20 + 22\n:quit\n"
    );

    let assertion = binary()
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("USERPROFILE", dir.path())
        .args(["--timeout", "1", "-i", "-l", "python"])
        .write_stdin(stdin)
        .timeout(Duration::from_secs(4))
        .assert()
        .success();

    let output = assertion.get_output();
    let diagnostics = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(diagnostics.contains("timed out after 1s"), "{diagnostics}");
    assert!(diagnostics.contains("session state was cleared"));
    assert!(diagnostics.contains("NameError"));
    assert!(diagnostics.contains("42"));
    assert!(diagnostics.contains("12345"));
    assert!(!diagnostics.contains("[auto-detect]"));
    assert_eq!(fs::read_to_string(Path::new(&file)).unwrap(), "X");
}
