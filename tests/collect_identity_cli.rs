use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const SHA: &str = "1111111111111111111111111111111111111111";
const OTHER_SHA: &str = "2222222222222222222222222222222222222222";

#[test]
fn current_directory_collection_selects_head_and_publishes_partial_manifest() {
    let fixture = Fixture::new(status_snapshot(SHA, true));

    let output = fixture.command(&[]).output().unwrap();

    assert_eq!(
        output.status.code(),
        Some(3),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["schema_version"], 2);
    assert_eq!(result["ok"], false);
    assert_eq!(result["pr"]["number"], 7990);
    assert_eq!(result["commit"], SHA);
    assert_eq!(result["suites"]["test_medium"]["state"], "running");
    assert_eq!(result["suites"]["test_medium"]["execution"]["run_id"], 123);
    assert_eq!(result["suites"]["test_medium"]["execution"]["attempt"], 2);
    assert_eq!(result["suites"]["test_sql"]["state"], "not_observed");
    assert_eq!(result["suites"]["test_shell"]["state"], "not_observed");

    let manifest = fixture.manifest();
    assert_eq!(manifest, result);
}

#[test]
fn a_non_actions_check_without_a_detail_url_does_not_block_collection() {
    let mut snapshot = status_snapshot(SHA, true);
    snapshot["checks"].as_array_mut().unwrap().push(json!({
        "name": "continuous-integration/appveyor/pr",
        "provider": "Other checks",
        "expected": false,
        "freshness": "current",
        "current": {
            "state": "FAILURE",
            "reported_for_sha": SHA,
            "detail_url": null,
            "reported_at": "2026-09-21T18:10:04Z"
        },
        "previous": null
    }));
    let fixture = Fixture::new(snapshot);

    let output = fixture.command(&[]).output().unwrap();

    assert_eq!(
        output.status.code(),
        Some(3),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["suites"]["test_medium"]["state"], "running");
    assert_eq!(result["suites"]["test_medium"]["execution"]["run_id"], 123);
}

#[test]
fn terminal_collection_publishes_an_append_only_observation() {
    let fixture = Fixture::new(status_snapshot(SHA, true));

    let output = fixture.command(&[]).output().unwrap();

    assert_eq!(output.status.code(), Some(3));
    let command_result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let observations = fixture
        .manifest_path(SHA)
        .parent()
        .unwrap()
        .join("observations");
    let entries = fs::read_dir(observations)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(entries.len(), 1);
    let request: Value =
        serde_json::from_slice(&fs::read(entries[0].path().join("request.json")).unwrap()).unwrap();
    let result: Value =
        serde_json::from_slice(&fs::read(entries[0].path().join("result.json")).unwrap()).unwrap();
    validate_schema_file("collection-observation-request-v1.schema.json", &request);
    validate_schema_file("collection-observation-result-v1.schema.json", &result);
    assert_eq!(request["schema_version"], 1);
    assert_eq!(request["observation_id"], result["observation_id"]);
    assert_eq!(request["repository"], "CUBRID/cubrid");
    assert_eq!(request["pr"]["number"], 7990);
    assert_eq!(request["commit"], SHA);
    assert_eq!(
        request["requested_suites"],
        json!(["test_medium", "test_sql", "test_shell"])
    );
    assert_eq!(request["fetch_concurrency"]["value"], 40);
    assert_eq!(request["fetch_concurrency"]["source"], "default");
    assert_eq!(request["binary_budget"]["include"], false);
    assert_eq!(request["binary_budget"]["per_file_bytes"], 268_435_456_u64);
    assert_eq!(request["binary_budget"]["total_bytes"], 536_870_912_u64);
    assert_eq!(result["schema_version"], 1);
    assert_eq!(result["outcome"], "incomplete");
    assert_eq!(result["command"], command_result);
}

#[test]
fn interrupted_collection_leaves_a_request_without_a_terminal_result() {
    let fixture = Fixture::new(status_snapshot(SHA, true));
    write_command(
        fixture.commands.path(),
        "gh",
        r#"parent=$PPID
while kill -0 "$parent" 2>/dev/null
do
  sleep 0.01
done
exit 1"#,
    );
    let observation_root = fixture
        .manifest_path(SHA)
        .parent()
        .unwrap()
        .join("observations");
    let mut child = fixture
        .command(&[])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let observation = (0..200).find_map(|_| {
        let request = fs::read_dir(&observation_root).ok().and_then(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .find(|path| path.join("request.json").is_file())
        });
        if request.is_none() {
            std::thread::sleep(Duration::from_millis(10));
        }
        request
    });
    let observation = observation.expect("collector did not publish its request");
    child.kill().unwrap();
    let _ = child.wait_with_output().unwrap();

    let request: Value =
        serde_json::from_slice(&fs::read(observation.join("request.json")).unwrap()).unwrap();
    validate_schema_file("collection-observation-request-v1.schema.json", &request);
    assert!(!observation.join("result.json").exists());
    assert!(!fixture.manifest_path(SHA).exists());
}

#[test]
fn retained_abnormal_job_log_is_not_downloaded_again() {
    let mut snapshot = status_snapshot(SHA, true);
    snapshot["checks"][0]["current"]["state"] = json!("FAILURE");
    let fixture = Fixture::new(snapshot);
    let raw = fixture
        .manifest_path(SHA)
        .parent()
        .unwrap()
        .join("providers/github-actions/runs/123/attempts/2/test_medium/raw/github");
    fs::create_dir_all(&raw).unwrap();
    fs::write(raw.join("job-100.log"), "retained cancelled-job log\n").unwrap();
    let calls = fixture.commands.path().join("gh-calls");
    write_command(
        fixture.commands.path(),
        "gh",
        &format!(
            r#"printf '%s\n' "$*" >> '{}'
case "$*" in
  *pulls/7990*) printf '%s\n' '{{"number":7990,"head":{{"sha":"{SHA}"}}}}' ;;
  *actions/runs/123/jobs*) printf '%s\n' '{{"jobs":[{{"id":100,"name":"shard medium 00","run_attempt":2,"conclusion":"cancelled"}}]}}' ;;
  *actions/runs/123*) printf '%s\n' '{{"id":123,"run_attempt":2}}' ;;
  *actions/jobs/100/logs*) printf '%s\n' 'retained cancelled-job log' ;;
  *) exit 64 ;;
esac"#,
            calls.display()
        ),
    );

    let output = fixture
        .command(&["--suite", "test_medium"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));
    let calls = fs::read_to_string(calls).unwrap();
    assert!(
        !calls.contains("actions/jobs/100/logs"),
        "retained abnormal job log was requested again:\n{calls}"
    );
}

#[test]
fn hanging_job_log_records_incomplete_acquisition_and_verifies_offline() {
    for mode in ["open", "closed", "inherited", "streaming"] {
        let mut snapshot = status_snapshot(SHA, true);
        snapshot["checks"][0]["current"]["state"] = json!("FAILURE");
        let fixture = Fixture::new(snapshot);
        let descendant_pid = fixture.commands.path().join("descendant-pid");
        let hang = match mode {
            "closed" => "exec /bin/sleep 2 >/dev/null".to_owned(),
            "inherited" => format!(
                "/bin/sleep 2 & printf '%s' \"$!\" > '{}'; exit 0",
                descendant_pid.display()
            ),
            "streaming" => {
                "i=0; while [ \"$i\" -lt 500000 ]; do printf 'still running\\n'; i=$((i+1)); done"
                    .to_owned()
            }
            _ => "exec /bin/sleep 2".to_owned(),
        };
        write_command(
            fixture.commands.path(),
            "gh",
            &format!(
                r#"case "$*" in
  *pulls/7990*) printf '%s\n' '{{"number":7990,"head":{{"sha":"{SHA}"}}}}' ;;
  *actions/runs/123/jobs*) printf '%s\n' '{{"jobs":[{{"id":100,"name":"collect","run_attempt":2,"conclusion":"success"}}]}}' ;;
  *actions/runs/123*) printf '%s\n' '{{"id":123,"run_attempt":2}}' ;;
  *actions/jobs/100/logs*) {hang} ;;
  *) exit 64 ;;
esac"#
            ),
        );

        let start = Instant::now();
        let output = fixture
            .command(&["--suite", "test_medium"])
            .env("CUBRID_CI_GH_TIMEOUT", "100ms")
            .output()
            .unwrap();

        assert!(
            start.elapsed() < Duration::from_secs(2),
            "mode {mode} exceeded the deadline"
        );
        if mode == "inherited" {
            let pid = fs::read_to_string(descendant_pid).unwrap();
            let deadline = Instant::now() + Duration::from_secs(1);
            loop {
                let stat = fs::read_to_string(format!("/proc/{pid}/stat"));
                if stat.is_err() || stat.unwrap().split_whitespace().nth(2) == Some("Z") {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "descendant {pid} is still running"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(5), "{result:#}");
        assert_eq!(result["ok"], false);
        assert_eq!(
            result["suites"]["test_medium"]["state"],
            "collection_failed"
        );
        assert!(result["suites"]["test_medium"]["summary"].is_null());
        let message = result["errors"][0]["message"].as_str().unwrap();
        assert!(message.contains("timed out"), "{message}");
        assert!(message.contains("actions/jobs/100/logs"), "{message}");
        assert_eq!(fixture.manifest(), result);
        let saved = fixture.data.path().join("result.json");
        fs::write(&saved, &output.stdout).unwrap();
        let offline = fixture.data.path().join("offline-bin");
        fs::create_dir(&offline).unwrap();
        let verification = Command::new(env!("CARGO_BIN_EXE_cubrid-ci"))
            .env("PATH", offline)
            .env("CUBRID_CI_CONFIG", missing_config_path())
            .args(["verify", "--json", "--suite", "test_medium"])
            .arg(saved)
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&verification.stdout).unwrap();
        assert_eq!(verification.status.code(), Some(3), "{report:#}");
        assert_eq!(report["assessment"]["observation"], "incomplete");
        assert_eq!(
            report["suites"]["test_medium"]["state"],
            "collection_failed"
        );
        assert_eq!(report["suites"]["test_medium"]["summary"], "absent");
    }
}

#[test]
fn oversized_job_log_remains_an_acquisition_failure() {
    let mut snapshot = status_snapshot(SHA, true);
    snapshot["checks"][0]["current"]["state"] = json!("FAILURE");
    let fixture = Fixture::new(snapshot);
    write_command(
        fixture.commands.path(),
        "gh",
        &format!(
            r#"case "$*" in
  *pulls/7990*) printf '%s\n' '{{"number":7990,"head":{{"sha":"{SHA}"}}}}' ;;
  *actions/runs/123/jobs*) printf '%s\n' '{{"jobs":[{{"id":100,"name":"collect","run_attempt":2,"conclusion":"success"}}]}}' ;;
  *actions/runs/123*) printf '%s\n' '{{"id":123,"run_attempt":2}}' ;;
  *actions/jobs/100/logs*) exec /usr/bin/head -c 33554433 /dev/zero ;;
  *) exit 64 ;;
esac"#
        ),
    );
    let output = fixture
        .command(&["--suite", "test_medium"])
        .env("CUBRID_CI_GH_TIMEOUT", "5s")
        .output()
        .unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(5), "{result:#}");
    assert_eq!(
        result["suites"]["test_medium"]["state"],
        "collection_failed"
    );
    assert_eq!(result["errors"][0]["diagnostic"], "oversized");
    assert!(result["suites"]["test_medium"]["summary"].is_null());
}

#[test]
fn explicit_pr_requires_full_commit() {
    let fixture = Fixture::new(status_snapshot(SHA, false));

    let missing = fixture.command(&["7990"]).output().unwrap();
    assert_eq!(missing.status.code(), Some(2));
    let missing_json: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(missing_json["kind"], "input");

    let abbreviated = fixture
        .command(&["7990", "--commit", "1111111"])
        .output()
        .unwrap();
    assert_eq!(abbreviated.status.code(), Some(2));
    let abbreviated_json: Value = serde_json::from_slice(&abbreviated.stdout).unwrap();
    assert_eq!(abbreviated_json["kind"], "input");
}

#[test]
fn explicit_pr_url_and_commit_resolve_identity() {
    let fixture = Fixture::new(status_snapshot(SHA, false));

    let output = fixture
        .command(&[
            "https://github.com/CUBRID/cubrid/pull/7990",
            "--commit",
            SHA,
        ])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(3),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        result["pr"]["url"],
        "https://github.com/CUBRID/cubrid/pull/7990"
    );
    assert_eq!(result["commit"], SHA);
}

#[test]
fn implicit_collection_rejects_a_different_published_head() {
    let fixture = Fixture::new(status_snapshot(OTHER_SHA, false));

    let output = fixture.command(&[]).output().unwrap();

    assert_eq!(output.status.code(), Some(4));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["kind"], "integrity");
    assert!(!fixture.manifest_path(SHA).exists());
}

#[test]
fn repeatable_suite_filters_publish_only_requested_suites() {
    let fixture = Fixture::new(status_snapshot(SHA, true));

    let output = fixture
        .command(&[
            "7990",
            "--commit",
            SHA,
            "--suite",
            "test_medium",
            "--suite",
            "test_shell",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(result["suites"].get("test_medium").is_some());
    assert!(result["suites"].get("test_shell").is_some());
    assert!(result["suites"].get("test_sql").is_none());
}

#[test]
fn suite_filters_are_deduplicated_into_canonical_acquisition_order() {
    let fixture = Fixture::new(status_snapshot(SHA, true));

    let output = fixture
        .command(&[
            "--suite",
            "test_shell",
            "--suite",
            "test_medium",
            "--suite",
            "test_shell",
            "--suite",
            "test_sql",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));
    let observation = fs::read_dir(
        fixture
            .manifest_path(SHA)
            .parent()
            .unwrap()
            .join("observations"),
    )
    .unwrap()
    .next()
    .unwrap()
    .unwrap()
    .path();
    let request: Value =
        serde_json::from_slice(&fs::read(observation.join("request.json")).unwrap()).unwrap();
    assert_eq!(
        request["requested_suites"],
        json!(["test_medium", "test_sql", "test_shell"])
    );
}

#[test]
fn wrong_sha_suite_status_publishes_integrity_failure() {
    let mut snapshot = status_snapshot(SHA, true);
    snapshot["checks"][0]["current"]["reported_for_sha"] = json!(OTHER_SHA);
    let fixture = Fixture::new(snapshot);

    let output = fixture.command(&[]).output().unwrap();

    assert_eq!(output.status.code(), Some(4));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        result["suites"]["test_medium"]["state"],
        "collection_failed"
    );
    assert_eq!(result["errors"][0]["kind"], "integrity");
    assert_eq!(fixture.manifest(), result);
}

#[test]
fn actions_api_failure_publishes_remote_failure() {
    let fixture = Fixture::new(status_snapshot(SHA, true));
    write_command(
        fixture.commands.path(),
        "gh",
        &format!(
            r#"case "$*" in
  *pulls/7990*) printf '%s\n' '{{"number":7990,"head":{{"sha":"{SHA}"}}}}' ;;
  *) exit 1 ;;
esac"#
        ),
    );

    let output = fixture.command(&[]).output().unwrap();

    assert_eq!(output.status.code(), Some(5));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        result["suites"]["test_medium"]["state"],
        "collection_failed"
    );
    assert_eq!(result["errors"][0]["kind"], "remote");
    assert_eq!(fixture.manifest(), result);
}

#[test]
fn suites_from_one_actions_run_share_the_execution_lookup() {
    let mut snapshot = status_snapshot(SHA, true);
    for suite in ["test_sql", "test_shell"] {
        let mut check = snapshot["checks"][0].clone();
        check["name"] = json!(format!("gha-ci: {suite}"));
        snapshot["checks"].as_array_mut().unwrap().push(check);
    }
    let fixture = Fixture::new(snapshot);
    let calls = fixture.commands.path().join("gh-calls");
    write_command(
        fixture.commands.path(),
        "gh",
        &format!(
            r#"printf '%s\n' "$*" >> '{}'
case "$*" in
  *pulls/7990*) printf '%s\n' '{{"number":7990,"head":{{"sha":"{SHA}"}}}}' ;;
  *actions/runs/123*) printf '%s\n' '{{"id":123,"run_attempt":2}}' ;;
  *) exit 64 ;;
esac"#,
            calls.display()
        ),
    );

    let output = fixture.command(&[]).output().unwrap();

    assert_eq!(output.status.code(), Some(3));
    let actions_run_calls = fs::read_to_string(calls)
        .unwrap()
        .lines()
        .filter(|call| *call == "api repos/CUBRID/cubrid/actions/runs/123")
        .count();
    assert_eq!(actions_run_calls, 1);
}

#[test]
fn suites_from_one_actions_run_share_the_execution_lookup_failure() {
    let mut snapshot = status_snapshot(SHA, true);
    for suite in ["test_sql", "test_shell"] {
        let mut check = snapshot["checks"][0].clone();
        check["name"] = json!(format!("gha-ci: {suite}"));
        snapshot["checks"].as_array_mut().unwrap().push(check);
    }
    let fixture = Fixture::new(snapshot);
    let calls = fixture.commands.path().join("gh-calls");
    write_command(
        fixture.commands.path(),
        "gh",
        &format!(
            r#"printf '%s\n' "$*" >> '{}'
case "$*" in
  *pulls/7990*) printf '%s\n' '{{"number":7990,"head":{{"sha":"{SHA}"}}}}' ;;
  *actions/runs/123*) exit 1 ;;
  *) exit 64 ;;
esac"#,
            calls.display()
        ),
    );

    let output = fixture.command(&[]).output().unwrap();

    assert_eq!(output.status.code(), Some(5));
    let actions_run_calls = fs::read_to_string(calls)
        .unwrap()
        .lines()
        .filter(|call| *call == "api repos/CUBRID/cubrid/actions/runs/123")
        .count();
    assert_eq!(actions_run_calls, 1);
}

#[test]
fn suites_from_one_actions_run_share_the_context_lookup_failure() {
    let mut snapshot = status_snapshot(SHA, true);
    snapshot["checks"][0]["current"]["state"] = json!("FAILURE");
    for suite in ["test_sql", "test_shell"] {
        let mut check = snapshot["checks"][0].clone();
        check["name"] = json!(format!("gha-ci: {suite}"));
        snapshot["checks"].as_array_mut().unwrap().push(check);
    }
    let fixture = Fixture::new(snapshot);
    let calls = fixture.commands.path().join("gh-calls");
    write_command(
        fixture.commands.path(),
        "gh",
        &format!(
            r#"printf '%s\n' "$*" >> '{}'
case "$*" in
  *pulls/7990*) printf '%s\n' '{{"number":7990,"head":{{"sha":"{SHA}"}}}}' ;;
  *actions/runs/123/jobs*) exit 1 ;;
  *actions/runs/123*) printf '%s\n' '{{"id":123,"run_attempt":2}}' ;;
  *) exit 64 ;;
esac"#,
            calls.display()
        ),
    );

    let output = fixture.command(&[]).output().unwrap();

    assert_eq!(output.status.code(), Some(5));
    let context_calls = fs::read_to_string(calls)
        .unwrap()
        .lines()
        .filter(|call| call.contains("actions/runs/123/jobs"))
        .count();
    // One shared listing, tried once per page size (100, 50, 25) before failing.
    assert_eq!(context_calls, 3);
}

#[test]
fn wait_timeout_is_nonzero_and_preserves_the_running_execution() {
    let fixture = Fixture::new(status_snapshot(SHA, true));

    let output = fixture
        .command(&[
            "--suite",
            "test_medium",
            "--wait",
            "--timeout",
            "2ms",
            "--poll-interval",
            "1ms",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["suites"]["test_medium"]["state"], "running");
    assert_eq!(result["suites"]["test_medium"]["execution"]["run_id"], 123);
    assert_eq!(fixture.manifest(), result);
}

#[test]
fn interactive_collection_reports_progress_on_one_stderr_line() {
    let fixture = Fixture::new(status_snapshot(SHA, true));
    write_command(
        fixture.commands.path(),
        "cubrid-pr-status",
        &format!(
            "/bin/sleep 0.1\n/bin/cat <<'JSON'\n{}\nJSON",
            serde_json::to_string(&status_snapshot(SHA, true)).unwrap()
        ),
    );
    write_command(
        fixture.commands.path(),
        "gh",
        &format!(
            r#"case "$*" in
  *pulls/7990*) printf '%s\n' '{{"number":7990,"head":{{"sha":"{SHA}"}}}}' ;;
  *actions/runs/123*) printf '%s\n' '{{"id":123,"run_attempt":2}}' ;;
  *) exit 64 ;;
esac"#
        ),
    );
    let stdout = fixture.data.path().join("stdout.json");
    let command = format!(
        "env -u CUBRID_CI_DATA_DIR -u CUBRID_CI_ARTIFACT_BASE PATH={} CUBRID_CI_CONFIG={} {} collect --json --data-dir {} > {}",
        fixture.commands.path().display(),
        missing_config_path().display(),
        env!("CARGO_BIN_EXE_cubrid-ci"),
        fixture.data.path().display(),
        stdout.display(),
    );
    let command = format!("/bin/sh -c '{command}'");

    let output = Command::new("script")
        .current_dir(fixture.worktree.path())
        .args(["-qefc", &command, "/dev/null"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(3),
        "terminal output: {}\nscript stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let progress = String::from_utf8_lossy(&output.stdout);
    assert!(
        progress.contains("Collecting ["),
        "terminal stderr did not contain collection progress: {progress:?}"
    );
    assert!(
        !progress.contains('\n'),
        "terminal progress used multiple lines: {progress:?}"
    );
    let result: Value = serde_json::from_slice(&fs::read(stdout).unwrap()).unwrap();
    assert_eq!(result["suites"]["test_medium"]["state"], "running");
}

#[test]
fn interactive_error_clears_progress_before_terminal_message() {
    let fixture = Fixture::new(status_snapshot(OTHER_SHA, false));
    let command = format!(
        "env -u CUBRID_CI_DATA_DIR -u CUBRID_CI_ARTIFACT_BASE PATH={} CUBRID_CI_CONFIG={} {} collect --data-dir {}",
        fixture.commands.path().display(),
        missing_config_path().display(),
        env!("CARGO_BIN_EXE_cubrid-ci"),
        fixture.data.path().display(),
    );
    let command = format!("/bin/sh -c '{command}'");

    let output = Command::new("script")
        .current_dir(fixture.worktree.path())
        .args(["-qefc", &command, "/dev/null"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(4));
    let terminal = String::from_utf8_lossy(&output.stdout);
    assert!(
        terminal.contains("Collecting ["),
        "terminal output: {terminal:?}"
    );
    assert!(
        terminal.contains("\r\x1b[2Kerror: result identity mismatch:"),
        "progress was not cleared before the terminal error: {terminal:?}"
    );
}

#[test]
fn oversized_status_snapshot_is_rejected_before_json_parsing() {
    let fixture = Fixture::new(status_snapshot(SHA, true));
    write_command(
        fixture.commands.path(),
        "cubrid-pr-status",
        "/usr/bin/head -c 8388609 /dev/zero | /usr/bin/tr '\\000' x",
    );

    let output = fixture.command(&[]).output().unwrap();

    assert_eq!(output.status.code(), Some(5));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["diagnostic"], "oversized");
}

struct Fixture {
    commands: tempfile::TempDir,
    worktree: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl Fixture {
    fn new(snapshot: Value) -> Self {
        let commands = tempfile::tempdir().unwrap();
        let worktree = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        write_command(commands.path(), "git", &format!("printf '%s\\n' '{SHA}'"));
        write_command(
            commands.path(),
            "cubrid-pr-status",
            &format!(
                "/bin/cat <<'JSON'\n{}\nJSON",
                serde_json::to_string(&snapshot).unwrap()
            ),
        );
        write_command(
            commands.path(),
            "gh",
            r#"case "$*" in
  *pulls/7990*) printf '%s\n' '{"number":7990,"head":{"sha":"1111111111111111111111111111111111111111"}}' ;;
  *actions/runs/123*) printf '%s\n' '{"id":123,"run_attempt":2}' ;;
  *) exit 64 ;;
esac"#,
        );
        Self {
            commands,
            worktree,
            data,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cubrid-ci"));
        command
            .current_dir(self.worktree.path())
            .env("PATH", self.commands.path())
            .env("CUBRID_CI_CONFIG", missing_config_path())
            .env_remove("CUBRID_CI_DATA_DIR")
            .env_remove("CUBRID_CI_ARTIFACT_BASE")
            .args(["collect", "--json", "--data-dir"])
            .arg(self.data.path())
            .args(args);
        command
    }

    fn manifest_path(&self, commit: &str) -> PathBuf {
        self.data
            .path()
            .join("github-actions/CUBRID-cubrid/pr-7990")
            .join(commit)
            .join("manifest.json")
    }

    fn manifest(&self) -> Value {
        serde_json::from_slice(&fs::read(self.manifest_path(SHA)).unwrap()).unwrap()
    }
}

fn status_snapshot(head_sha: &str, medium_running: bool) -> Value {
    let mut checks = Vec::new();
    if medium_running {
        checks.push(json!({
            "name": "gha-ci: test_medium",
            "provider": "GitHub Actions",
            "expected": true,
            "freshness": "current",
            "current": {
                "state": "PENDING",
                "reported_for_sha": head_sha,
                "detail_url": "https://github.com/CUBRID/cubrid/actions/runs/123",
                "reported_at": "2026-09-21T18:10:04Z"
            },
            "previous": null
        }));
    }
    json!({
        "schema_version": 1,
        "repository": "CUBRID/cubrid",
        "fetched_at": "2026-09-21T18:19:03Z",
        "complete": true,
        "pr": {
            "number": 7990,
            "title": "[CBRD-26357] Add out-of-row overflow storage",
            "url": "https://github.com/CUBRID/cubrid/pull/7990",
            "head_sha": head_sha,
            "state": "OPEN"
        },
        "checks": checks,
        "history": { "status": "disabled", "limit": 0, "searched": 0 },
        "errors": []
    })
}

fn missing_config_path() -> PathBuf {
    std::env::temp_dir().join("cubrid-ci-collect-no-config.toml")
}

fn write_command(directory: &Path, name: &str, behavior: &str) {
    // Write via an external process so no writable fd on the script exists in this
    // multi-threaded test runner when another thread forks (preventing ETXTBSY).
    let path = directory.join(name);
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            "cat > \"$1\" && chmod 755 \"$1\"",
            "_",
            &path.to_string_lossy(),
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        child.stdin.as_mut().unwrap(),
        format!("#!/bin/sh\n{behavior}\n").as_bytes(),
    )
    .unwrap();
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

fn validate_schema_file(name: &str, instance: &Value) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("schema")
        .join(name);
    let schema: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    if let Err(error) = validator.validate(instance) {
        panic!("schema validation failed: {error}");
    }
}
