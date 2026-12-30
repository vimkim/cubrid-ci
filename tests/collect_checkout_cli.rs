//! Evidence from workflow runs that record their revisions in `plan/checkout`
//! and test a temporary merge of a PR head with its base tip.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HEAD: &str = "548d0700b71838d5c6a39462f701c6040b9581c5";
const BASE: &str = "5ec2446b1cd5f042a22b5f7e7607c6dfed1d9d5c";
const MERGE: &str = "5e64f26e4897bb93e1670807c7a6cc41fbd2a371";
const TESTCASES: &str = "3d7c479f7805b1f063fc83b0468b9d5c1e8ecc0e";
const SOURCE: u64 = 49782146853;
const RERUN: u64 = 49801000057;
const NIGHTLY: u64 = 49831927827;
const NIGHTLY_COMMIT: &str = "bcd8e54448be160528850060edc971b031c31267";
const BUNDLE: &str = "merge/cubrid.bundle";

#[tokio::test(flavor = "multi_thread")]
async fn merged_run_is_tied_to_the_pr_head_by_its_retained_merge_commit() {
    let fixture = Fixture::start(Files::load()).await;

    let result = fixture.collect_ok(SOURCE);

    assert_valid("command-result-v2", &result);
    assert_eq!(result["commit"], HEAD);
    let expected = json!({
        "engine": {"sha": MERGE, "merge": {"head": HEAD, "base": BASE}},
        "testcases": {
            "repository": "cubrid-testcases",
            "source": "tc/pr-9287",
            "sha": TESTCASES,
            "merge": {
                "head": "c735b0c5504bba199b4436e47518821472dfb380",
                "base": "02e50a8d664dfec96198a74467b1b44083c94c3c",
                "base_source": format!("pin {BASE} follow")
            }
        },
        "testtools": {
            "repository": "cubrid-testtools",
            "source": "develop",
            "sha": "01c8d8f6136f69d01e26aaec0e69962235f02efc"
        }
    });
    assert_eq!(result["suites"]["test_medium"]["tested"], expected);
    let summary = read_json(&fixture.suite_dir(&result).join("summary.json"));
    assert_valid("suite-summary-v4", &summary);
    assert_eq!(summary["schema_version"], 4);
    assert_eq!(summary["commit"], HEAD);
    assert_eq!(summary["tested"], expected);
    assert_eq!(summary["shards"][0]["build"]["sha"], MERGE);
    assert_eq!(summary["shards"][0]["testcases"]["sha"], TESTCASES);
    assert_eq!(
        fs::read(fixture.suite_dir(&result).join("raw").join(BUNDLE)).unwrap(),
        fixture.files.0[&format!("runs/{SOURCE}/{BUNDLE}")]
    );
    assert_verified(&fixture.verify(&result));

    let human = fixture.pr_command(SOURCE).output().unwrap();
    let human = String::from_utf8(human.stdout).unwrap();
    assert!(
        human.contains("tested merge 5e64f26 of head 548d070 with base 5ec2446, testcases 3d7c479"),
        "{human}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn merged_run_without_its_merge_bundle_is_unavailable() {
    let mut files = Files::load();
    files.0.remove(&format!("runs/{SOURCE}/{BUNDLE}"));
    let fixture = Fixture::start(files).await;

    let (code, result) = fixture.collect(SOURCE);

    assert_eq!(code, Some(3), "{result:#}");
    assert_rejected(&result, "merge/cubrid.bundle returned 404");
}

#[tokio::test(flavor = "multi_thread")]
async fn shard_built_from_another_commit_than_the_proven_merge_is_rejected() {
    for other in [HEAD, BASE] {
        let mut files = Files::load();
        files.edit(SOURCE, "medium/shard/00/build.read", MERGE, other);
        let fixture = Fixture::start(files).await;

        let (code, result) = fixture.collect(SOURCE);

        assert_eq!(code, Some(4), "{result:#}");
        assert_rejected(&result, "does not match tested Engine");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_of_another_head_is_not_evidence_for_the_selected_commit() {
    let fixture = Fixture::start(Files::load()).await;

    // The base is a parent of the tested merge too, but the run did not select it.
    let (code, result) = fixture.collect_commit(BASE, SOURCE);

    assert_eq!(code, Some(4), "{result:#}");
    assert_rejected(&result, "not the selected commit");
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_without_any_testcase_record_is_unavailable() {
    let mut files = Files::load();
    files
        .0
        .remove(&format!("runs/{SOURCE}/medium/plan/checkout"));
    let fixture = Fixture::start(files).await;

    let (code, result) = fixture.collect(SOURCE);

    assert_eq!(code, Some(3), "{result:#}");
    assert_rejected(&result, "plan/checkout returned 404");
}

#[tokio::test(flavor = "multi_thread")]
async fn run_without_a_pr_tests_the_selected_commit_itself() {
    let fixture = Fixture::start(Files::load()).await;

    let (code, result) = fixture.collect_commit(NIGHTLY_COMMIT, NIGHTLY);

    assert_eq!(code, Some(0), "{result:#}");
    assert_valid("command-result-v3", &result);
    let tested = &result["suites"]["test_medium"]["tested"];
    assert_eq!(tested["engine"], json!({"sha": NIGHTLY_COMMIT}));
    assert_eq!(
        tested["testcases"]["source"],
        format!("pin {NIGHTLY_COMMIT} final")
    );
    assert!(!fixture.suite_dir(&result).join("raw").join(BUNDLE).exists());
    assert_verified(&fixture.verify(&result));
}

#[tokio::test(flavor = "multi_thread")]
async fn carried_rerun_proves_its_own_merge_and_its_source() {
    let fixture = Fixture::start(Files::load()).await;

    let result = fixture.collect_ok(RERUN);

    let summary = read_json(&fixture.suite_dir(&result).join("summary.json"));
    assert_valid("suite-summary-v4", &summary);
    assert_eq!(summary["rerun"]["mode"], "carried_forward");
    assert_eq!(summary["rerun"]["run_id"], SOURCE);
    assert_eq!(summary["tested"]["engine"]["merge"]["head"], HEAD);
    let report = fixture.verify(&result);
    assert_verified(&report);
    assert_eq!(
        report.1["suites"]["test_medium"]["rerun_sources"][0]["run_id"],
        SOURCE
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn rerun_selects_changes_since_the_revision_its_source_tested() {
    let mut files = Files::load();
    files.rerun_one_changed_case();
    let moved = "4444444444444444444444444444444444444444";
    files.edit(
        RERUN,
        "medium/plan/checkout",
        &format!("-> {TESTCASES}"),
        &format!("-> {moved}"),
    );
    let fixture = Fixture::start(files.clone()).await;
    let result = fixture.collect_ok(RERUN);
    let summary = read_json(&fixture.suite_dir(&result).join("summary.json"));
    assert_valid("suite-summary-v4", &summary);
    assert_eq!(summary["rerun"]["mode"], "partial");
    assert_eq!(summary["tested"]["testcases"]["sha"], moved);
    assert_verified(&fixture.verify(&result));

    files.edit(RERUN, "medium/plan/split.meta", TESTCASES, moved);
    let fixture = Fixture::start(files).await;
    let (code, result) = fixture.collect(RERUN);
    assert_eq!(code, Some(4), "{result:#}");
    assert_rejected(&result, "source testcase revision disagrees");
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_verify_proves_the_merge_again() {
    let fixture = Fixture::start(Files::load()).await;
    let result = fixture.collect_ok(SOURCE);
    let suite = fixture.suite_dir(&result);
    let summary = fs::read(suite.join("summary.json")).unwrap();
    let bundle = fs::read(suite.join("raw").join(BUNDLE)).unwrap();

    let mut altered: Value = serde_json::from_slice(&summary).unwrap();
    altered["tested"]["engine"]["merge"]["base"] = json!(NIGHTLY_COMMIT);
    fs::write(suite.join("summary.json"), altered.to_string()).unwrap();
    reindex(&suite);
    assert_invalid(&fixture.verify(&result), "revisions disagree");

    fs::write(suite.join("summary.json"), &summary).unwrap();
    let header_end = bundle.windows(4).position(|part| part == b"PACK").unwrap();
    fs::write(suite.join("raw").join(BUNDLE), &bundle[..header_end]).unwrap();
    reindex(&suite);
    assert_invalid(&fixture.verify(&result), "no readable commit");

    fs::remove_file(suite.join("raw").join(BUNDLE)).unwrap();
    reindex(&suite);
    assert_invalid(&fixture.verify(&result), "missing");

    fs::write(suite.join("raw").join(BUNDLE), &bundle).unwrap();
    reindex(&suite);
    assert_verified(&fixture.verify(&result));
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_of_the_merge_base_is_no_exact_baseline() {
    let repository = tempfile::tempdir().unwrap();
    let cache = repository.path().join("cache.git");
    git(&cache, &["init", "--bare"]);
    git(&cache, &["config", "user.name", "CI test"]);
    git(&cache, &["config", "user.email", "ci@example.invalid"]);
    let tree = git(&cache, &["mktree"]);
    let commit = |name: &str, parents: &[&str]| {
        let mut args = vec!["commit-tree", &tree, "-m", name];
        for parent in parents {
            args.extend(["-p", parent]);
        }
        git(&cache, &args)
    };
    let merge_base = commit("merge base", &[]);
    let target = commit("target", &[&merge_base]);
    let head = commit("head", &[&merge_base]);
    let merge = commit("merge", &[&merge_base, &target]);
    git(&cache, &["update-ref", "refs/gha-ci/merge", &merge]);
    let bundle = repository.path().join("cubrid.bundle");
    git(
        &cache,
        &[
            "bundle",
            "create",
            "-q",
            bundle.to_str().unwrap(),
            "refs/gha-ci/merge",
            &format!("^{merge_base}"),
            &format!("^{target}"),
        ],
    );
    let mut files = Files::load();
    for file in [
        "medium/plan/split.meta",
        "medium/plan/checkout",
        "medium/shard/00/build.read",
    ] {
        files.edit(SOURCE, file, MERGE, &merge);
        files.edit(SOURCE, file, BASE, &target);
    }
    files
        .0
        .insert(format!("runs/{SOURCE}/{BUNDLE}"), fs::read(bundle).unwrap());
    let fixture = Fixture::start(files).await;
    let pull = json!({"number":42,"head":{"sha":head,"ref":"stacked"},"base":{"sha":target,"ref":"develop","repo":{"full_name":"CUBRID/cubrid"}}});
    fixture.write_gh(SOURCE, &format!("*pulls/42*) printf '%s\\n' '{pull}' ;;"));

    let (code, result) = fixture.collect_commit(&merge_base, SOURCE);
    assert_eq!(code, Some(0), "{result:#}");

    let output = fixture
        .command(&["collect-base", "42", "--run-id", &SOURCE.to_string()])
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", fixture.commands.path().display()),
        )
        .args(["--json", "--git-cache"])
        .arg(&cache)
        .output()
        .unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(3), "{result:#}");
    assert_rejected(&result, "no exact merge-base baseline");
}

/// Evidence-server responses by path, so a test can change one before serving.
#[derive(Clone)]
struct Files(BTreeMap<String, Vec<u8>>);

impl Files {
    fn load() -> Self {
        let mut files = BTreeMap::new();
        for (name, run) in [("source", SOURCE), ("rerun", RERUN), ("nightly", NIGHTLY)] {
            let root = fixture_root().join(name);
            for entry in WalkDir::new(&root).into_iter().map(Result::unwrap) {
                if entry.file_type().is_file() {
                    let relative = entry.path().strip_prefix(&root).unwrap().to_str().unwrap();
                    let relative = relative.trim_end_matches("index.html");
                    files.insert(
                        format!("runs/{run}/{relative}"),
                        fs::read(entry.path()).unwrap(),
                    );
                }
            }
        }
        Self(files)
    }

    fn edit(&mut self, run: u64, file: &str, from: &str, to: &str) {
        let body = self.0.get_mut(&format!("runs/{run}/{file}")).unwrap();
        *body = String::from_utf8_lossy(body).replace(from, to).into_bytes();
    }

    /// Turns the zero-case rerun into one that reran the source's only case.
    fn rerun_one_changed_case(&mut self) {
        for file in [
            "plan/plan.tsv",
            "plan/shards/",
            "shard/",
            "shard/00/build.read",
            "shard/00/shard.done",
            "shard/00/summary_info",
            "shard/00/test-results/",
            "shard/00/test-results/linux_medium_64bit_optdebug.xml",
        ] {
            let body = self.0[&format!("runs/{SOURCE}/medium/{file}")].clone();
            self.0.insert(format!("runs/{RERUN}/medium/{file}"), body);
        }
        for (from, to) in [
            ("total=0", "total=1"),
            ("par=0", "par=1"),
            ("rerun_changed=0", "rerun_changed=1"),
        ] {
            self.edit(RERUN, "medium/plan/split.meta", from, to);
        }
    }
}

struct Fixture {
    files: Files,
    server: MockServer,
    commands: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl Fixture {
    async fn start(files: Files) -> Self {
        let server = MockServer::start().await;
        for (file, body) in &files.0 {
            Mock::given(method("GET"))
                .and(path(format!("/{file}")))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(body.clone()))
                .mount(&server)
                .await;
        }
        Self {
            files,
            server,
            commands: tempfile::tempdir().unwrap(),
            data: tempfile::tempdir().unwrap(),
        }
    }

    fn write_gh(&self, selected: u64, extra: &str) {
        let runs = [("source", SOURCE), ("rerun", RERUN), ("nightly", NIGHTLY)]
            .map(|(name, run)| {
                let source = if run == RERUN { SOURCE.to_string() } else { String::new() };
                format!(
                    r#"*actions/runs/{run}/jobs*) printf '%s\n' '{{"jobs":[{{"id":{run},"name":"medium / collect","run_attempt":1}}]}}' ;;
*actions/jobs/{run}/logs*) printf '%s\n' 'ARTIFACT_URL_BASE: {uri}' 'RERUN_FROM: {source}' ;;
*actions/runs/{run}*) /bin/cat '{json}' ;;"#,
                    uri = self.server.uri(),
                    json = fixture_root().join(name).join("run.json").display(),
                )
            })
            .join("\n");
        write_command(
            self.commands.path(),
            "gh",
            &format!(
                r#"case "$*" in
{extra}
*pulls/9287*) printf '%s\n' '{{"number":9287,"head":{{"sha":"{HEAD}"}}}}' ;;
*/commits/*) for endpoint; do :; done; printf '{{"sha":"%s"}}\n' "${{endpoint##*/}}" ;;
{runs}
*) exit 64 ;;
esac"#
            ),
        );
        let status = json!({
            "repository": "CUBRID/cubrid",
            "pr": {"number": 9287, "title": "Sync data volumes", "head_sha": HEAD,
                   "url": "https://github.com/CUBRID/cubrid/pull/9287"},
            "checks": [{
                "name": "gha-ci: test_medium", "provider": "GitHub Actions", "freshness": "current",
                "current": {
                    "state": "SUCCESS", "reported_for_sha": HEAD,
                    "detail_url": format!("https://github.com/CUBRID/cubrid/actions/runs/{selected}"),
                    "reported_at": "2026-12-16T12:55:50Z"
                }
            }]
        });
        write_command(
            self.commands.path(),
            "cubrid-pr-status",
            &format!("printf '%s\\n' '{status}'"),
        );
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cubrid-ci"));
        command
            .env("PATH", self.commands.path())
            .env("CUBRID_CI_CONFIG", self.data.path().join("missing.toml"))
            .env_remove("CUBRID_CI_DATA_DIR")
            .env_remove("CUBRID_CI_ARTIFACT_BASE")
            .args(args)
            .args(["--suite", "test_medium", "--data-dir"])
            .arg(self.data.path());
        command
    }

    fn pr_command(&self, run: u64) -> Command {
        self.write_gh(run, "");
        self.command(&["collect", "9287", "--commit", HEAD])
    }

    fn collect(&self, run: u64) -> (Option<i32>, Value) {
        parse(&self.pr_command(run).arg("--json").output().unwrap())
    }

    fn collect_ok(&self, run: u64) -> Value {
        let (code, result) = self.collect(run);
        assert_eq!(code, Some(0), "{result:#}");
        result
    }

    fn collect_commit(&self, commit: &str, run: u64) -> (Option<i32>, Value) {
        if !self.commands.path().join("gh").exists() {
            self.write_gh(run, "");
        }
        let run = run.to_string();
        parse(
            &self
                .command(&["collect-commit", commit, "--run-id", &run, "--json"])
                .output()
                .unwrap(),
        )
    }

    fn verify(&self, result: &Value) -> (Option<i32>, Value) {
        let offline = tempfile::tempdir().unwrap();
        let saved = offline.path().join("result.json");
        fs::write(&saved, serde_json::to_vec_pretty(result).unwrap()).unwrap();
        parse(
            &self
                .command(&["verify", saved.to_str().unwrap(), "--json"])
                .env("PATH", offline.path())
                .output()
                .unwrap(),
        )
    }

    fn suite_dir(&self, result: &Value) -> PathBuf {
        let summary = result["suites"]["test_medium"]["summary"].as_str().unwrap();
        Path::new(result["output_dir"].as_str().unwrap())
            .join(summary)
            .parent()
            .unwrap()
            .to_owned()
    }
}

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/checkout-layout")
}

fn parse(output: &Output) -> (Option<i32>, Value) {
    let value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    (output.status.code(), value)
}

fn assert_rejected(result: &Value, fragment: &str) {
    let suite = &result["suites"]["test_medium"];
    assert_eq!(suite["state"], "collection_failed", "{result:#}");
    assert!(suite["summary"].is_null());
    assert!(suite["tested"].is_null());
    let message = result["errors"][0]["message"].as_str().unwrap();
    assert!(message.contains(fragment), "{message}");
}

fn assert_verified((code, report): &(Option<i32>, Value)) {
    assert_eq!(*code, Some(0), "{report:#}");
    assert_eq!(report["suites"]["test_medium"]["summary"], "validated");
}

fn assert_invalid((code, report): &(Option<i32>, Value), fragment: &str) {
    assert_eq!(*code, Some(4), "{report:#}");
    assert_eq!(report["suites"]["test_medium"]["summary"], "invalid");
    let found = report["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| issue["message"].as_str().unwrap().contains(fragment));
    assert!(found, "no issue contains {fragment:?}: {report:#}");
}

fn assert_valid(schema: &str, instance: &Value) {
    let schema = read_json(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("schema/{schema}.schema.json")),
    );
    if let Err(error) = jsonschema::validator_for(&schema)
        .unwrap()
        .validate(instance)
    {
        panic!("{error}\n{instance:#}");
    }
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// Makes the raw index agree with the files on disk, as a rewritten bundle would.
fn reindex(suite: &Path) {
    let digest = |path: &Path| hex::encode(Sha256::digest(fs::read(path).unwrap()));
    let path = suite.join("raw/index.json");
    let mut index = read_json(&path);
    index["summary_sha256"] = json!(digest(&suite.join("summary.json")));
    index["files"] = WalkDir::new(suite.join("raw"))
        .sort_by_file_name()
        .into_iter()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().is_file() && entry.path() != path)
        .map(|entry| {
            json!({
                "path": entry.path().strip_prefix(suite.join("raw")).unwrap(),
                "size_bytes": entry.metadata().unwrap().len(),
                "sha256": digest(entry.path()),
            })
        })
        .collect();
    fs::write(path, index.to_string()).unwrap();
}

fn git(repository: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(repository)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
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
        .stdin(std::process::Stdio::piped())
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
