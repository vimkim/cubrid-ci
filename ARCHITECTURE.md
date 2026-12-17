<p align="center"><strong>English</strong> · <a href="./ARCHITECTURE.ko.md">한국어</a> · <a href="./README.md">README</a></p>

# cubrid-ci Architecture

`cubrid-ci` is a Rust CLI that discovers, validates, and persists exact-commit GitHub Actions test evidence for `CUBRID/cubrid` and audits retained bundles offline.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./assets/readme/how-it-works-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="./assets/readme/how-it-works-light.svg">
    <img src="./assets/readme/how-it-works-light.svg" width="100%" alt="cubrid-ci component architecture and trust boundaries">
  </picture>
</p>

## 1. Scope and ecosystem placement

`cubrid-ci` separates collection integrity from failure diagnosis ([ADR-0002](docs/adr/0002-separate-evidence-collection-from-analysis.md)). It proves that a set of GitHub Actions logs, shard records, and JUnit XML files belongs to one 40-character Engine commit and remained unmodified on disk, without attributing regressions or indexing history across runs.

| Component | Language & persistence | Upstream CI intake | Boundary contract |
|---|---|---|---|
| `cubrid-ci` | Rust CLI (`0.2.0`); immutable SHA-256 commit bundles | GitHub Actions (`gha-ci.yml`) and internal HTTP evidence server | Collects and offline-verifies one commit (`pr-<N>/<sha>` or `commits/<sha>`) |
| `cubrid-tc-chronicle` (`cubrid-tcc`) | Python CLI and read-only Web UI; SQLite WAL (`history.sqlite3`, Layout v5) and gzip `objects/` | Independently syncs GitHub Actions and `TCC_STORE_URL` | Indexes multi-run failure history; does not ingest `cubrid-ci` bundles |
| `cubrid-tc-registry` (`cubrid-tcr`) | Python CLI; curated testcase rules and PR blockers | Consumes `cubrid-tcc` JSON and `cubrid-ci` attempt bundles (`check --ci-attempt`) | Combines history, attempt evidence, JIRA, GitHub, `cubrid-xref`, and `git` into 7 verdicts and `unblock --pr` plans |
| `cubrid-pr-status` | External CLI helper | GitHub PR checks and statuses | Provides `status` output and initial PR-head snapshots for `collect` |
| `cubrid-ci-analyze`, `cubrid-ci-trigger`, `cubrid-ci-watch` | Agent workflow skills | Reads `cubrid-ci verify` `Assessment` keys or triggers/watches runs | `cubrid-ci-analyze` gates report mode on `verify` output; `cubrid-ci` never triggers or cancels CI |

## 2. Module map

All 18 Rust source files under `src/` have focused roles:

| Module | Key types & functions | Responsibility |
|---|---|---|
| `src/main.rs` | `main`, `emit_error`, `init_tracing` | Dispatches CLI subcommands, formats JSON/human output, sets stderr tracing |
| `src/lib.rs` | Public module exports | Re-exports `Cli`, `AppError`, `ExitKind`, and library modules for integration tests |
| `src/cli.rs` | `Cli`, `Commands`, `CollectArgs`, `CommitArgs`, `BaseArgs`, `VerifyArgs`, `StatusArgs`, `DoctorArgs` | Defines clap subcommands, flags, duration/RFC 3339 parsers, and binary budget defaults |
| `src/config.rs` | `ResolvedConfig`, `ConfigOverride`, `ConfigSource` | Resolves `data_dir`, `artifact_base`, and `fetch_concurrency` across CLI, env, TOML, and defaults |
| `src/error.rs` | `AppError`, `ExitKind` | Maps collection, remote, integrity, storage, and input failures to exit codes `2` to `6` |
| `src/build_info.rs` | `GIT_COMMIT`, `BUILD_PROFILE`, `VERSION` | Exposes compile-time commit and profile variables injected by `build.rs` |
| `src/model.rs` | `Suite` | Defines `test_medium`, `test_sql`, `test_shell`, `test_sql_by_cci`, and the 3-suite `DEFAULT` |
| `src/status.rs` | `execute`, `delegated_args`, `canonical_pr` | Replaces the process (`Command::exec`) with `cubrid-pr-status` for `cubrid-ci status` |
| `src/tools.rs` | `cubrid_pr_status`, `cubrid_pr_status_hint` | Searches `PATH` first, then falls back to executable `$HOME/my-cubrid/bin/cubrid-pr-status` |
| `src/doctor.rs` | `DoctorResult`, `DoctorCheck`, `CheckState` | Probes `cubrid-pr-status`, `gh`, `gh auth`, writable evidence root, and optional `artifact_base` |
| `src/progress.rs` | `TerminalProgress` | Renders one-line in-place progress on TTY `stderr`, leaving redirected `stderr` and `stdout` clean |
| `src/gha_collect.rs` | `run_with_progress`, `collect_selected`, `CollectResult`, `SuiteResult`, `SuiteState` | Orchestrates PR-head `collect`, optional `--wait` polling, suite scheduling, PR head re-check, and `manifest.json` |
| `src/commit_collect.rs` | `run`, `run_base`, `CommitSelection`, `BaselineIdentity`, `resolve_base` | Discovers exact-commit status/check links (`collect-commit`), resolves merge bases in bare Git cache (`collect-base`), and shares `collect_selected` |
| `src/gha_evidence.rs` | `collect_suite`, `SuiteSummary`, `verify_retained_suite`, `validate_retained_summary` | Discovers `ARTIFACT_URL_BASE`, fetches shard/JUnit/rerun evidence concurrently, reconciles counts, writes `raw/index.json` + `summary.json`, and validates retained suites |
| `src/diff.rs` | `stable_test_id`, `is_safe_stable_id`, `extract_diff`, `is_retained_excerpt`, `node_index` | Computes deterministic failure IDs, extracts textual diffs, and validates forward-compatible retained excerpts |
| `src/storage.rs` | `write_json_atomic`, `write_json_immutable`, `write_string_if_absent` | Provides crash-safe `NamedTempFile` + `sync_all` + atomic `persist` / `persist_noclobber` + parent dir sync |
| `src/observation.rs` | `CollectionObservation`, `AcquisitionLedger`, `AcquisitionStage` | Writes append-only `request.json` / `result.json`, tracks per-shard states, and enforces suite-isolated stop flags |
| `src/tested.rs` | `TestedRevisions`, `EngineMerge`, `Checkout` | Parses `plan/checkout` and proves the link from the selected commit to the tested Engine |
| `src/verify.rs` | `run`, `VerificationReport`, `Assessment`, `BaselineState`, `IssueKind` | Performs zero-network, read-only offline audits of observations, manifests, summaries, reruns, and pins |

## 3. External boundaries and defensive I/O

### `cubrid-pr-status` and binary discovery

- `src/tools.rs` resolves `cubrid-pr-status` on `PATH` first and falls back to `$HOME/my-cubrid/bin/cubrid-pr-status` when an executable file exists there, covering minimal agent shells.
- `cubrid-ci status` replaces the current process via `Command::exec` (`src/status.rs`), preserving delegated flags (`--history`, `--config`, `--watch`, `--interval`, `--human`, `--json`) and canonicalizing numeric PR arguments to `https://github.com/CUBRID/cubrid/pull/<N>`.
- `cubrid-ci collect` invokes `cubrid-pr-status --json --history 0` via `bounded_status_output` (`src/gha_collect.rs`), reading `stdout` and `stderr` on separate threads capped at `8 MiB` (`MAX_STATUS_SNAPSHOT_BYTES`) and `1 MiB` so pipe buffers cannot deadlock.

### GitHub API via `gh`

- `src/gha_evidence.rs` runs `gh api` inside its own process group (`process_group(0)`) with non-blocking `O_NONBLOCK` reads (`bounded_gh_output`), capped at `8 MiB` for JSON (`MAX_GITHUB_JSON_BYTES`) and `32 MiB` for job logs (`MAX_GITHUB_LOG_BYTES`). On error or timeout (`CUBRID_CI_GH_TIMEOUT`, default `120s`), it sends `SIGKILL` to the entire process group (`-(pid)`) and reaps within `1s`.
- `load_jobs_with` tries `JOB_PAGE_SIZES = [100, 50, 25]` from page 1 whenever GitHub returns HTTP 502 on large rerun job listings, deduplicating jobs by ID up to `MAX_JOB_RECORDS = 10_000`.
- `sanitize_log` strips query parameters (`$1?[REDACTED]`), redacts `Authorization` / `Cookie` / `Set-Cookie` headers, and redacts `*token*=` / `*secret*=` lines before persisting `collect.log` or abnormal job logs.
- `src/commit_collect.rs` caps paginated `--slurp` API output at `16 MiB` (`MAX_API_BYTES`) and rejects `detail_url` links outside `https://github.com/CUBRID/cubrid/actions/runs/<id>`.

### Internal HTTP evidence server

- Unless `CUBRID_CI_ARTIFACT_BASE` or `--artifact-base` is configured, `load_run_context` parses `ARTIFACT_URL_BASE` from the `collect` job log ([ADR-0007](docs/adr/0007-discover-the-evidence-server-from-the-run-log.md)) and `validate_artifact_base` rejects credentials, queries, fragments, or non-HTTP(S) schemes.
- `reqwest::Client` disables HTTP redirects (`Policy::none()`). A shared `Arc<Semaphore>` (default `40` permits, measured in `docs/benchmarks/collection-fetch-concurrency-2026-09-23.md`) bounds all text, JUnit, and binary requests.
- `fetch_text` enforces streaming byte caps: `1 MiB` (`MAX_INDEX_BYTES`), `16 MiB` (`MAX_TEXT_BYTES`), and `32 MiB` (`MAX_JUNIT_BYTES`). HTTP `404` maps to `AppError::Unavailable`, `410` maps to `AppError::Expired`, and `directory_entries` caps directory listings at `10_000` entries while rejecting `/`, `\`, `%`, `?`, and `#`.

### Bare Git cache (`collect-base`)

`resolve_base` (`src/commit_collect.rs`) initializes and maintains a bare cache at `<data-dir>/git-cache/CUBRID-cubrid.git` (or `--git-cache`) with `GIT_TERMINAL_PROMPT=0`. It checks object presence with `git cat-file -e`, fetches missing target/head SHAs via `git fetch --no-tags --no-write-fetch-head` (adding `--unshallow` if shallow) without writing refs or `FETCH_HEAD`, runs `git merge-base --all <target> <head>`, and fails as `Unavailable` if zero or more than one base exists while retaining `baseline-resolutions/resolution-XXXXXX/{request.json,result.json}`.

## 4. Exact-commit identity, reconciliation, and rerun lineage

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./assets/architecture/collection-pipeline-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="./assets/architecture/collection-pipeline-light.svg">
    <img src="./assets/architecture/collection-pipeline-light.svg" width="100%" alt="cubrid-ci dataflow from GitHub and HTTP evidence server through rerun gate, multi-source reconciler, raw index, and offline verify">
  </picture>
</p>

### Why Actions `head_sha` is untrusted

In `CUBRID/cubrid`, `issue_comment` triggers (such as `/run rerun`) execute under the workflow's default-branch `head_sha`, not the PR commit under test ([ADR-0006](docs/adr/0006-prove-evidence-identity-from-consumer-visible-records.md), [ADR-0012](docs/adr/0012-collect-historical-commits-with-shared-validation.md)). `cubrid-ci` therefore proves commit identity from consumer-visible shard provenance:

1. Every shard's `build.read` must report `sha` equal to the tested Engine and a non-null `run_attempt`, and all shards within a suite must agree on one `BuildProvenance` (`sha`, `mode`, `ns`, `run_id`, `run_attempt`), allowing reused builds from an earlier build run.
2. The tested Engine is `split.meta` `sha`. `TestedRevisions::establish` (`src/tested.rs`) requires it to be the selected commit, or a merge commit whose object in `merge/cubrid.bundle` hashes to that SHA and names the selected commit as its first parent ([ADR-0016](docs/adr/0016-prove-the-tested-merge-of-a-pr-head.md)). Testcase and testtools revisions come from `plan/checkout` and must agree with the Engine on the merge and the pinned base. Runs whose `split.meta` still has `tc_sha` must test the selected commit itself, and every shard's `tc.read` must match the plan.
3. For PR `collect`, `verify_pr_head` re-queries GitHub after suite collection to confirm the PR head did not move during collection. For `collect-commit` and `collect-base`, `CommitSelection::verify_runs` verifies that pinned `run_attempt` and `status` did not change mid-run.

### Multi-source shard reconciliation and suite isolation

`SuiteLayout::for_suite` (`src/gha_evidence.rs`) maps each suite to its workflow count file:

- `test_medium` (`medium`) -> `summary_info`
- `test_sql` (`sql`) -> `summary_info`
- `test_shell` (`shell`) -> `test_status.data`
- `test_sql_by_cci` (`sql_by_cci`) -> JUnit XML only (`ShardResult::Junit`)

For every planned shard in `plan/plan.tsv` and `plan/shards/`, `collect_suite` reconciles:

- `shard.done`: `suite` and `idx` identity, `assigned == planned`, and `test_rc` / `ctp_rc` (conflicting fields fail as `Integrity`; exit `1` is accepted only when `failed_cases > 0`, otherwise nonzero exits become `JobLevelFailure` and retain abnormal job logs).
- Counts: `passed + failed + skipped == planned` in the workflow result (`summary_info` or `test_status.data`) and exact equality with JUnit XML counts (`tests == passed + failures + errors + skipped`).
- Failure inventory: `(shard, name)` pairs in `collect/failed.list` must equal JUnit failures/errors (and `summary_info` `:nok` names for `test_medium` / `test_sql`).
- Verdict: suite status (`success` / `failure` / `unreported`), `collect/verdict` (`pass` / `fail`), and JUnit failure count must agree.

Under [ADR-0014](docs/adr/0014-isolate-acquisition-failures-by-suite.md), `AcquisitionLedger::failed` and `suite_failed` stop scheduling new shards only for the affected suite, drain in-flight shards, and record `retained`, `failed`, or `not_attempted` states in the observation while independent suites finish under the shared semaphore.

### Recursive `/run rerun` lineage and opt-in `test_sql_by_cci`

When `plan/split.meta` declares `rerun_since`, `rerun_source_run` parses `RERUN_FROM` from `raw/github/collect.log` ([ADR-0013](docs/adr/0013-preserve-rerun-executions-and-validated-source-links.md)). `collect_rerun_source` enforces a cycle check and max lineage depth of `32`, verifies via `check_rerun_source_run` that the source run was `completed` with `updated_at <= child.created_at` (bounding its attempt), recursively collects/validates the source run, and checks `check_rerun_plan` (the same tested Engine as the source, and `rerun_since` equal to the testcase revision the source tested).

- Non-empty reruns (`plan.total > 0`) emit `suite-summary-v3` or `v4` with `rerun.mode = "partial"` and only the rerun counts.
- Zero-case reruns (`plan.total == 0`) require all `rerun_unrun/short/gone/failed/changed` flags to be `0`, carry forward the source `ci_state` and `verdict` with zero executed counts (`rerun.mode = "carried_forward"`), or fail as `Unavailable` if source cases changed or disappeared.
- `test_sql_by_cci` is opt-in (`Suite::DEFAULT` omits it) because `develop` commits carry no `test_sql_by_cci` check, so including it by default would make every `collect-base` run incomplete.

### Binary transfer budget and execution order

When `--include-binaries` is false (default), `collect_selected` runs requested suites concurrently via `FuturesUnordered`. When `--include-binaries` is true, `collect_selected` executes suites sequentially so abnormal-shard artifact downloads (`artifacts/` for shards with `failed > 0`) share and decrement the single `total_remaining` budget (default `536,870,912` bytes total, `268,435,456` bytes per file) deterministically without budget races, recording downloaded and excluded entries in `binary-inventory.json` and `observation.binary_budget`.

## 5. On-disk bundle layout, durability, and schemas

```text
<data-dir>/
├── git-cache/CUBRID-cubrid.git/
├── baseline-resolutions/resolution-XXXXXX/{request.json,result.json}
└── github-actions/CUBRID-cubrid/<pr-N | commits>/<40-hex-sha>/
    ├── manifest.json
    ├── observations/<UTC-pid-seq>/
    │   ├── request.json
    │   └── result.json
    └── providers/github-actions/runs/<run-id>/attempts/<attempt>/<suite>/
        ├── summary.json
        ├── binary-inventory.json
        ├── raw/
        │   ├── index.json
        │   ├── github/{status-snapshot.json,run.json,jobs.json,collect.log,rerun-source.json,...}
        │   ├── indexes/{planned-shards.html,shards.html,shard-<n>-results.html,...}
        │   ├── plan/{split.meta,plan.tsv}
        │   ├── collect/{failed.list,verdict}
        │   ├── shards/<n>/{build.read,tc.read,shard.done,summary_info|test_status.data,*.xml,.cubrid-ci-receipts/*.json}
        │   └── .cubrid-ci-receipts/*.json
        ├── failures/<stable-id>/{metadata.json,message.txt,diff.txt}
        └── binaries/<shard>/<artifact>
```

- **Crash-safe writes (`src/storage.rs`)**: Every JSON and raw file is written to a `NamedTempFile` in the destination directory, flushed and `sync_all`'d, persisted via `persist` (`write_json_atomic` for `manifest.json`) or `persist_noclobber` (`write_bytes_immutable` for raw/summary/failure files, accepting byte-identical replays and rejecting mismatches as `Integrity`), followed by `sync_parent`.
- **Raw receipts (`.cubrid-ci-receipts/`)**: `fetch_bytes` writes a `TextEvidenceReceipt` JSON named `<sha256(file_name)>.json` in the sibling `.cubrid-ci-receipts/` directory. Subsequent warm hits verify size and SHA-256 against the receipt (`read_verified`).
- **Publication seam**: `publish_summary` validates `SuiteSummary` against the embedded JSON Schema, walks `raw/` to write `raw/index.json` binding `summary_sha256` and every raw file's byte length and SHA-256, optionally writes `binary-inventory.json`, and finally publishes immutable `summary.json`. Warm reuse never trusts `summary.json` unless `raw/index.json` exists and matches its SHA-256.
- **Append-only observations**: `CollectionObservation::begin` writes `request.json` before network acquisition (`v1` for PR `collect`, `v2` for `collect-commit` / `collect-base`). On completion or error, `finish` / `finish_error` writes `result.json`. A directory containing `request.json` without `result.json` identifies an interrupted collection.
- **Schemas (`schema/`)**: JSON Schema draft 2020-12 contracts cover `command-result-{v2,v3}`, `manifest-{v1,v2,v3}`, `collection-observation-{request,result}-{v1,v2}`, `suite-summary-{v1,v2,v3,v4}`, `raw-evidence-index-v2`, `failure-v2`, `binary-inventory-v2`, and `verification-v1` (`v1` command/manifest remain read-compatible for legacy CircleCI bundles).

## 6. Offline verification model

`cubrid-ci verify` (`src/verify.rs`) makes zero network calls and writes nothing to disk:

1. **Observation selection**: Matches the unique `observations/<id>/result.json` whose `command` equals the saved `result.json`, or when `result.json` is empty or an error, uses `--pr`, `--pr-head`, and `--since` to select the unique matching `request.json`. Ambiguous matches (`> 1`) or absent matches fail with `Unavailable` (`exit 3`).
2. **Symlink-safe reads**: `retained_path` walks every relative path component with `fs::symlink_metadata`, rejecting `..`, absolute paths, and any symlinked component even if the target bytes match.
3. **Manifest agreement vs supersession**: If a newer collection overwrote root `manifest.json`, `manifest_agrees` accepts it when `/schema_version`, `/repository`, `/pr/number`, `/pr/url`, `/commit`, `/output_dir`, `/errors`, and per-suite `state` values match; otherwise `verify` reports the observation as superseded (`Unavailable`, `exit 3`).
4. **Suite, failure, and forward-compatible checks**: `verify_retained_suite` validates `raw/index.json`, every raw file digest, `summary.json` digest and schema, the tested revisions of v4 summaries, count invariants, `binary-inventory.json`, and recursive rerun lineage offline. Each failure's `message.txt` must match its indexed JUnit message byte for byte, while `is_safe_stable_id` and `is_retained_excerpt` (`src/diff.rs`) verify safe directory naming and ordered line-excerpt matching for `diff.txt` without re-running `extract_diff` or `stable_test_id`, preserving compatibility across future extractor updates.
5. **Budget and baseline states**: `check_binary_budget` verifies `configured_bytes == consumed_bytes + remaining_bytes` and sums per-artifact `consumed_bytes`. For `collect-base` bundles, `--pr` and `--pr-head` are required to classify `baseline` as `validated_exact`, `partial_exact`, `unavailable`, or `invalid`.

## 7. Exit-code precedence, reproducible builds, and ADRs

### Exit-code precedence

Both `CollectResult::exit_code` (`src/gha_collect.rs`) and `VerificationReport::exit_code` (`src/verify.rs`) resolve multiple issues using strict precedence (`0` when `ok: true`):

| Priority | Exit code | `ExitKind` / `IssueKind` | Triggers |
|---:|---:|---|---|
| 1 | `6` | `Storage` | Local file read/write, directory sync, or JSON serialization failures |
| 2 | `4` | `Integrity` | Digest mismatches, count/verdict contradictions, symlinked paths, pin mismatches, malformed schemas |
| 3 | `5` | `Remote` | `gh` timeouts/failures, HTTP errors (`!= 404/410`), oversized responses |
| 4 | `2` | `Input` | Invalid flags, SHAs, PR arguments, config syntax, missing `cubrid-pr-status` |
| 5 | `3` | `Unavailable` | `running`, `not_observed`, `404`/`410`, `job_level_failure`, interrupted/superseded/unpinned in `verify` |

### Reproducible release builds

- `rust-toolchain.toml` pins `1.89.0` with `x86_64-unknown-linux-gnu` for release verification (`Cargo.toml` sets `rust-version = "1.85"` and edition `2024`).
- `build.rs` embeds `CUBRID_CI_BUILD_GIT_SHA` (12-char prefix) and `CUBRID_CI_BUILD_PROFILE`; for `release` builds it aborts if the Git worktree is dirty or has untracked files.
- `scripts/build-release.sh` runs `scripts/check-release-source.sh`, sets `SOURCE_DATE_EPOCH` from the HEAD commit timestamp, sets `CARGO_INCREMENTAL=0`, remaps the source root via `--remap-path-prefix=$repo_root=/usr/src/cubrid-ci`, locks release Cargo profile flags, and writes a `.build-info` receipt. `scripts/verify-release-reproducibility.sh` builds in two independent temporary clones and checks SHA-256 equality.

### Architecture Decision Records (`docs/adr/`)

| ADR | Decision |
|---|---|
| [0001](docs/adr/0001-collect-github-actions-evidence.md) | Collect new evidence from GitHub Actions only |
| [0002](docs/adr/0002-separate-evidence-collection-from-analysis.md) | Separate evidence collection from failure analysis |
| [0003](docs/adr/0003-make-the-selected-commit-explicit.md) | Make the selected commit explicit |
| [0004](docs/adr/0004-preserve-suite-execution-history.md) | Preserve suite execution history |
| [0005](docs/adr/0005-retain-partial-evidence-on-collection-failure.md) | Retain partial evidence on collection failure |
| [0006](docs/adr/0006-prove-evidence-identity-from-consumer-visible-records.md) | Prove evidence identity from consumer-visible records |
| [0007](docs/adr/0007-discover-the-evidence-server-from-the-run-log.md) | Discover the evidence server from the run log |
| [0008](docs/adr/0008-replace-suite-commands-with-collect.md) | Replace suite commands with one `collect` command |
| [0009](docs/adr/0009-store-evidence-outside-the-source-checkout.md) | Store evidence outside the source checkout |
| [0010](docs/adr/0010-target-the-current-workflow-layout-directly.md) | Target the current workflow layout directly |
| [0011](docs/adr/0011-separate-source-authorization-from-evidence-validation.md) | Separate source authorization from evidence validation |
| [0012](docs/adr/0012-collect-historical-commits-with-shared-validation.md) | Collect historical Engine commits with shared validation |
| [0013](docs/adr/0013-preserve-rerun-executions-and-validated-source-links.md) | Preserve rerun executions and validated source links |
| [0014](docs/adr/0014-isolate-acquisition-failures-by-suite.md) | Isolate acquisition failures by suite |
| [0015](docs/adr/0015-verify-retained-evidence-offline.md) | Verify retained evidence offline |
| [0016](docs/adr/0016-prove-the-tested-merge-of-a-pr-head.md) | Prove the tested merge of a PR head |
