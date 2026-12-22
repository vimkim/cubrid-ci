<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./assets/readme/hero-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="./assets/readme/hero-light.svg">
    <img src="./assets/readme/hero-light.svg" width="100%" alt="cubrid-ci exact-commit GitHub Actions evidence collection and offline verification pipeline">
  </picture>
</p>

<p align="center"><strong>English</strong> · <a href="./README.ko.md">한국어</a></p>

`cubrid-ci` collects crash-safe, SHA-256-indexed GitHub Actions evidence bundles for a single exact CUBRID commit and verifies them offline from disk. It separates collection integrity from failure diagnosis so callers know whether local test evidence is complete and trustworthy before analyzing a failure.

## How it works

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./assets/readme/how-it-works-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="./assets/readme/how-it-works-light.svg">
    <img src="./assets/readme/how-it-works-light.svg" width="100%" alt="cubrid-ci component architecture across CLI, GitHub boundaries, evidence server, suite reconciler, local store, and offline verifier">
  </picture>
</p>

The CLI pins one exact 40-character commit SHA from a PR head (`collect`), an explicit commit (`collect-commit`), or a resolved PR merge base (`collect-base`). For each suite, it finds the internal HTTP evidence server in the `collect` job log and downloads shard provenance, counts, JUnit XML, and completion markers concurrently under `Semaphore(40)`. It reconciles every shard before it writes `summary.json` atomically. Later, `verify` audits the retained tree offline.

| Tool | Language & storage | Upstream CI intake | Role in ecosystem |
|---|---|---|---|
| `cubrid-ci` | Rust CLI; immutable SHA-256 commit bundles | GitHub Actions (`gha-ci.yml`) + HTTP evidence server | Collects and offline-verifies exact-commit bundles; performs no causal analysis or multi-run indexing |
| `cubrid-tc-chronicle` (`cubrid-tcc`) | Python CLI + Web UI; SQLite WAL (`history.sqlite3`, Layout v5) + gzip `objects/` | Independently syncs GitHub Actions + `TCC_STORE_URL` | Indexes multi-run testcase history; does not ingest `cubrid-ci` bundles |
| `cubrid-tc-registry` (`cubrid-tcr`) | Python CLI; curated rules & blocker state | Consumes `cubrid-tcc` JSON and `cubrid-ci` attempt bundles (`--ci-attempt`) | Combines history, attempt evidence, JIRA, GitHub, `cubrid-xref`, and `git` into 7 verdicts and PR unblock plans |

Read [ARCHITECTURE.md](./ARCHITECTURE.md) for the full module map, defensive I/O bounds, rerun lineage rules, storage layout, and verification model.

## Quickstart

Install `cubrid-ci` from the repository checkout, check local dependencies, and collect the default suites for the current worktree `HEAD`:

```sh
cargo install --path . --locked
cubrid-ci doctor
cubrid-ci collect
```

Building and running it requires Rust 1.85+ (release builds pin Rust 1.89.0), authenticated `gh`, `cubrid-pr-status`, `git` for `collect-base`, and network access to CUBRID's internal evidence server. Run `just --choose` in the checkout to pick a build, test, lint, or install recipe from a menu.

## Proof

A completed red suite exits `0` because CI outcome is reported as data on `stdout`, while process exit codes (`0`, `2` to `6`) report collection completeness and evidence trust:

```text
$ cubrid-ci collect 7990 --commit <40-hex-sha>
collected evidence snapshot for CUBRID/cubrid#7990 at <sha7> -> ~/.local/share/cubrid-ci-data/github-actions/CUBRID-cubrid/pr-7990/<40-hex-sha>
test_medium: SUCCESS (0 failed / 1170 executed)
test_sql: SUCCESS (0 failed / 8142 executed)
test_shell: FAILURE (3 failed / 3256 executed)
```

Offline verification audits the saved result and pins without network access or disk writes (`verification-v1`):

```json
{
  "schema_version": 1,
  "ok": true,
  "output_dir": "~/.local/share/cubrid-ci-data/github-actions/CUBRID-cubrid/pr-7990/<40-hex-sha>",
  "observation_dir": "~/.local/share/cubrid-ci-data/github-actions/CUBRID-cubrid/pr-7990/<40-hex-sha>/observations/<observation-id>",
  "assessment": {
    "identity": "established",
    "observation": "complete",
    "manifest": "validated",
    "requested_summaries": "validated",
    "result_matches_observation": true,
    "requested_suites_reconciled": true
  },
  "baseline": null,
  "suites": {
    "test_shell": {
      "state": "completed",
      "summary": "validated",
      "path": "providers/github-actions/runs/<run-id>/attempts/1/test_shell/summary.json",
      "rerun_sources": []
    }
  },
  "issues": []
}
```

| Exit code | Meaning |
|---:|---|
| `0` | Requested terminal evidence was validated and collected, or verified by `verify` |
| `2` | Invalid input or configuration |
| `3` | Unfinished, expired, or job-level failure (or interrupted, unselected, partial, unpinned, or superseded in `verify`) |
| `4` | Identity, integrity, or malformed-evidence failure, or contradiction with pins in `verify` |
| `5` | Remote access or configured-size failure |
| `6` | Local storage, serialization, or local read failure |

## Usage and configuration

### Subcommands

| Subcommand | Purpose | Network | Mutates evidence root |
|---|---|---|---|
| `status [PR]` | Delegate PR status snapshot to `cubrid-pr-status` (`--history`, `--config`, `--watch`, `--interval`, `--human`) | GitHub | No |
| `collect [PR] --commit <sha>` | Collect exact-commit GitHub Actions evidence for a PR head (`--wait`, `--timeout`, `--poll-interval`, `--include-binaries`) | GitHub + evidence server | Yes |
| `collect-commit <sha>` | Collect existing CI evidence for any 40-char Engine SHA (`--run-id`, `--attempt`) | GitHub + evidence server | Yes |
| `collect-base <PR>` | Resolve PR merge base via `git merge-base --all` and collect its existing CI (`--git-cache`) | GitHub + `git` + evidence server | Yes |
| `verify <result.json>` | Audit a saved result and retained bundle offline (`--pr`, `--pr-head`, `--suite`, `--since`, `--data-dir`) | None | No |
| `doctor` | Validate `cubrid-pr-status`, `gh`, `gh auth`, evidence root, and optional `artifact_base` | Optional HTTP check | No |

### Suites

| Suite | Default selection | Count source | Notes |
|---|---|---|---|
| `test_medium` | Included | `summary_info` | Reconciled with JUnit XML and `collect/failed.list` |
| `test_sql` | Included | `summary_info` | Reconciled with JUnit XML and `collect/failed.list` |
| `test_shell` | Included | `test_status.data` | Reconciled with JUnit XML and `collect/failed.list` |
| `test_sql_by_cci` | Opt-in (`--suite test_sql_by_cci`) | JUnit XML | Publishes no workflow count file; `develop` commits lack this status |

Passing `--suite` replaces the default 3-suite list, so repeat `--suite` for every suite you want.

### Common commands

```sh
# Inspect PR status for the current worktree or PR #7990
cubrid-ci status
cubrid-ci status 7990 --history 3 --watch --interval 30

# Collect explicit PR head, wait up to 26h, and include bounded abnormal-shard binaries
cubrid-ci collect 7990 --commit <40-hex-sha> --wait --timeout 26h --include-binaries

# Collect a historical Engine commit or resolve and collect a PR merge-base baseline
cubrid-ci collect-commit <40-hex-sha> --json
cubrid-ci collect-base 7990 --json

# Verify a saved collection result or locate an interrupted run since a timestamp
cubrid-ci verify result.json --pr 7990 --pr-head <40-hex-sha> --json
cubrid-ci verify empty.json --pr 7990 --pr-head <40-hex-sha> --since 2026-11-03T08:00:00Z --json
```

### Storage layout, reruns, and baselines

Evidence defaults to `~/.local/share/cubrid-ci-data` (overridden by `--data-dir`, `CUBRID_CI_DATA_DIR`, `XDG_DATA_HOME`, or `data_dir` in config):

```text
<data-dir>/
├── git-cache/CUBRID-cubrid.git/
├── baseline-resolutions/resolution-XXXXXX/{request.json,result.json}
└── github-actions/CUBRID-cubrid/<pr-N | commits>/<40-hex-sha>/
    ├── manifest.json                                  # v2 (PR) or v3 (commit/baseline)
    ├── observations/<observation-id>/{request,result}.json
    └── providers/github-actions/runs/<run-id>/attempts/<attempt>/<suite>/
        ├── summary.json                               # v4; v2/v3 (rerun) for runs without plan/checkout
        ├── binary-inventory.json                      # when --include-binaries is set
        ├── raw/                                       # index.json + raw GitHub & server files
        ├── failures/<stable-id>/{metadata.json,message.txt,diff.txt}
        └── binaries/<shard>/
```

- **Rerun lineage.** `/run rerun` executions read `RERUN_FROM` from the `collect` job log, recursively validate the source summary up to depth 32, and record `partial` or zero-case `carried_forward` verdicts in `suite-summary-v3` or `v4`.
- **PR merges (`v4`).** A PR run tests a temporary merge of the PR head with its base tip. `cubrid-ci` proves from the retained `merge/cubrid.bundle` that the tested commit's first parent is the selected head, and reports the head, merge, base, and testcase revisions separately (`tested`).
- **Baselines (`collect-base`).** `collect-base` resolves `git merge-base --all` inside the dedicated bare cache without mutating working branches. Zero or multiple bases fail as unresolved (`exit 3`), and `collect-base` keeps the resolution receipt.
- **Explicit `--attempt`.** `--attempt` requires `--run-id` and reuses an already validated local `summary.json` for older attempts because remote evidence-server paths are not attempt-addressable.

### Configuration and environment variables

| Variable / setting | Default | Purpose |
|---|---|---|
| `CUBRID_CI_CONFIG` | `$XDG_CONFIG_HOME/cubrid-ci/config.toml` or `~/.config/cubrid-ci/config.toml` | TOML config file path (`data_dir`, `artifact_base`, `fetch_concurrency`) |
| `CUBRID_CI_DATA_DIR` / `XDG_DATA_HOME` | `~/.local/share/cubrid-ci-data` | Durable evidence root override (`--data-dir` wins) |
| `CUBRID_CI_ARTIFACT_BASE` | Discovered from `collect` job log (`ARTIFACT_URL_BASE`) | Credential-free HTTP/HTTPS base URL override (`--artifact-base` wins) |
| `CUBRID_CI_FETCH_CONCURRENCY` | `40` | Shared HTTP semaphore ceiling across suites and shards (`--fetch-concurrency` wins) |
| `CUBRID_CI_GH_TIMEOUT` | `120s` | Per-call timeout for `gh api` jobs and logs (process-group `SIGKILL` on expiry) |
| `cubrid-pr-status` lookup | `PATH`, then `$HOME/my-cubrid/bin/cubrid-pr-status` | Fallback path when minimal agent shells omit `~/my-cubrid/bin` |

## Development and license

Detailed design documentation lives in [ARCHITECTURE.md](./ARCHITECTURE.md) ([한국어](./ARCHITECTURE.ko.md)) and [`docs/`](./docs/), including Architecture Decision Records (`docs/adr/0001` through `0016`) and the fetch-concurrency benchmark (`docs/benchmarks/collection-fetch-concurrency-2026-09-23.md`).

```sh
just verify                          # cargo fmt --check, check, cargo test --all-targets, clippy -D warnings
just readme-diagrams                 # regenerate Archify light/dark SVGs via scripts/build-readme-diagrams.sh
just install                         # cargo install --path . --locked, link into ~/.local/bin, install bundled skills
just release                         # reproducible release build with pinned rustc 1.89.0
just verify-release-reproducible     # build twice in independent clones and compare hashes
```

`just install-skills` copies bundled skills into `~/.agents/skills` and symlinks them into `~/.claude/skills`, `~/.codex/skills`, and `~/.gemini/config/skills`.

`Cargo.toml` declares `license = "Apache-2.0"`; there is no standalone `LICENSE` file in the repository yet.
