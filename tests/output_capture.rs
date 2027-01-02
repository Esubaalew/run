use run::engine::{LanguageEngine, PythonEngine, run_with_timeout};
use std::process::Command;
use std::time::{Duration, Instant};

fn python() -> Option<Command> {
    if PythonEngine::new().validate().is_err() {
        return None;
    }
    for name in ["python3", "python", "py"] {
        if let Ok(path) = which::which(name) {
            return Some(Command::new(path));
        }
    }
    None
}

#[test]
fn capture_returns_when_direct_child_exits_even_with_inherited_handles() {
    let Some(mut command) = python() else {
        return;
    };
    // The descendant inherits stdout/stderr and remains alive beyond the deadline.
    command.args(["-c", "import subprocess,sys; subprocess.Popen([sys.executable,'-c','import time; time.sleep(4); print(99)']); print('parent')"]);
    let started = Instant::now();
    let output = run_with_timeout(&mut command, Duration::from_secs(1), None).unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "parent");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "descendant extended capture: {:?}",
        started.elapsed()
    );
}

#[test]
fn timeout_with_descendant_does_not_wait_for_inherited_handles() {
    let Some(mut command) = python() else {
        return;
    };
    command.args(["-c", "import subprocess,sys,time; subprocess.Popen([sys.executable,'-c','import time; time.sleep(4)']); time.sleep(5)"]);
    let started = Instant::now();
    let error = run_with_timeout(&mut command, Duration::from_secs(1), None).unwrap_err();
    assert!(error.to_string().contains("Execution timed out"));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "descendant extended timeout: {:?}",
        started.elapsed()
    );
}

#[test]
fn large_source_and_both_output_streams_are_preserved() {
    let Some(mut command) = python() else {
        return;
    };
    command.arg("-");
    let source = format!(
        "# {}\nimport sys; sys.stdout.write('A'*100000); sys.stderr.write('B'*100000); sys.exit(7)",
        "x".repeat(200_000)
    );
    let output = run_with_timeout(&mut command, Duration::from_secs(5), Some(&source)).unwrap();
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(output.stdout, vec![b'A'; 100_000]);
    assert_eq!(output.stderr, vec![b'B'; 100_000]);
}

#[test]
fn invalid_program_returns_spawn_error() {
    let directory = tempfile::tempdir().unwrap();
    let mut command = Command::new(directory.path().join("not-an-executable"));
    let result = run_with_timeout(&mut command, Duration::from_secs(1), Some("ignored"));
    assert!(result.unwrap_err().to_string().contains("failed to start"));
}

#[test]
fn original_public_helper_drains_both_streams_without_stalling() {
    let Some(mut command) = python() else {
        return;
    };
    let child = command
        .args([
            "-c",
            "import sys; sys.stdout.write('A'*100000); sys.stderr.write('B'*100000)",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let output = run::engine::wait_with_timeout(child, Duration::from_secs(2)).unwrap();
    assert_eq!(output.stdout, vec![b'A'; 100_000]);
    assert_eq!(output.stderr, vec![b'B'; 100_000]);
}

#[test]
fn subsecond_timeout_kills_and_reaps_direct_child() {
    let Some(mut command) = python() else {
        return;
    };
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("should-not-exist");
    command
        .args([
            "-c",
            "import time,sys; time.sleep(2); open(sys.argv[1], 'w').close()",
        ])
        .arg(&marker);
    let started = Instant::now();
    let result = run_with_timeout(&mut command, Duration::from_millis(200), None);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Execution timed out")
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    std::thread::sleep(Duration::from_secs(2));
    assert!(!marker.exists(), "timed-out child continued executing");
}

#[test]
fn descendant_writes_fail_after_capture_closes() {
    let Some(mut command) = python() else {
        return;
    };
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("closed-pipe");
    let descendant = "import os,time,sys; time.sleep(1);\ntry:\n os.write(1,b'late')\nexcept OSError:\n open(sys.argv[1],'w').close()";
    let parent = "import subprocess,sys; subprocess.Popen([sys.executable,'-c',sys.argv[1],sys.argv[2]]); print('parent')";
    command.args(["-c", parent, descendant]).arg(&marker);
    let output = run_with_timeout(&mut command, Duration::from_secs(3), None).unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "parent");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        marker.exists(),
        "descendant could still write to capture after Run returned"
    );
}

#[allow(deprecated)]
#[test]
fn unlimited_cli_capture_preserves_both_large_streams() {
    if python().is_none() {
        return;
    }
    let mut command = assert_cmd::Command::cargo_bin("run").unwrap();
    let result = command
        .env_remove("RUN_TIMEOUT_SECS")
        .args([
            "--timeout",
            "0",
            "--json",
            "-l",
            "python",
            "-c",
            "import sys; sys.stdout.write('A'*100000); sys.stderr.write('B'*100000)",
        ])
        .timeout(Duration::from_secs(5))
        .assert()
        .success();
    let envelope: serde_json::Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(envelope["stdout"], "A".repeat(100_000));
    assert_eq!(envelope["stderr"], "B".repeat(100_000));
}

#[test]
fn descendant_writes_fail_after_timeout() {
    let Some(mut command) = python() else {
        return;
    };
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("closed-after-timeout");
    let descendant = "import os,time,sys; time.sleep(2);\ntry:\n os.write(1,b'late')\nexcept OSError:\n open(sys.argv[1],'w').close()";
    let parent = "import subprocess,sys,time; subprocess.Popen([sys.executable,'-c',sys.argv[1],sys.argv[2]]); time.sleep(5)";
    command.args(["-c", parent, descendant]).arg(&marker);
    let result = run_with_timeout(&mut command, Duration::from_millis(500), None);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Execution timed out")
    );
    let deadline = Instant::now() + Duration::from_secs(4);
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        marker.exists(),
        "descendant could still write to capture after timeout"
    );
}
