<p align="center"><a href="./ARCHITECTURE.md">English</a> · <strong>한국어</strong> · <a href="./README.ko.md">README</a></p>

# cubrid-ci 아키텍처

`cubrid-ci`는 `CUBRID/cubrid`의 단일 커밋에 해당하는 GitHub Actions 테스트 증거를 발견·검증·저장하고, 보관된 번들을 네트워크 없이 오프라인으로 감사하는 Rust CLI다.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./assets/readme/how-it-works-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="./assets/readme/how-it-works-light.svg">
    <img src="./assets/readme/how-it-works-light.svg" width="100%" alt="cubrid-ci 컴포넌트 아키텍처와 신뢰 경계">
  </picture>
</p>

## 1. 범위와 생태계 내 위치

`cubrid-ci`는 증거 수집의 무결성과 실패 원인 분석을 분리한다([ADR-0002](docs/adr/0002-separate-evidence-collection-from-analysis.md)). GitHub Actions 로그, 샤드 기록, JUnit XML이 40자리 Engine 커밋 하나에 속하고 디스크에서 변조되지 않았음을 증명하는 데 집중하며, 회귀 원인 판정이나 여러 실행에 걸친 이력 인덱싱은 맡지 않는다.

| 구성 요소 | 언어 및 저장소 | 업스트림 CI 입력 | 경계 계약 |
|---|---|---|---|
| `cubrid-ci` | Rust CLI (`0.2.0`); 불변 SHA-256 커밋 번들 | GitHub Actions(`gha-ci.yml`) 및 내부 HTTP 증거 서버 | 단일 커밋(`pr-<N>/<sha>` 또는 `commits/<sha>`) 증거를 수집하고 오프라인 검증 |
| `cubrid-tc-chronicle` (`cubrid-tcc`) | Python CLI 및 읽기 전용 웹 UI; SQLite WAL(`history.sqlite3`, Layout v5) + gzip `objects/` | GitHub Actions와 `TCC_STORE_URL`을 독립 동기화 | 다중 실행 실패 이력을 인덱싱; `cubrid-ci` 번들을 읽지 않음 |
| `cubrid-tc-registry` (`cubrid-tcr`) | Python CLI; 큐레이션 규칙 및 블로커 상태 | `cubrid-tcc` JSON과 `cubrid-ci` 시도 번들(`check --ci-attempt`)을 함께 소비 | 이력, 시도 증거, JIRA, GitHub, `cubrid-xref`, `git`을 합쳐 7가지 판정과 `unblock --pr` 계획 산출 |
| `cubrid-pr-status` | 외부 CLI 도우미 | GitHub PR 체크 및 상태 | `status` 출력과 `collect` 초기 PR 헤드 스냅샷 제공 |
| `cubrid-ci-analyze`, `cubrid-ci-trigger`, `cubrid-ci-watch` | 에이전트 워크플로우 스킬 | `cubrid-ci verify`의 `Assessment` 키를 읽거나 실행을 트리거·감시 | `cubrid-ci-analyze`가 보고 모드를 결정; `cubrid-ci`는 CI를 실행하거나 취소하지 않음 |

## 2. 모듈 구성

`src/` 아래 18개 Rust 소스 파일은 각각 단일 책임을 맡는다.

| 모듈 | 주요 타입 및 함수 | 역할 |
|---|---|---|
| `src/main.rs` | `main`, `emit_error`, `init_tracing` | CLI 하위 명령 분기, JSON/텍스트 출력, `stderr` 트레이싱 초기화 |
| `src/lib.rs` | 공개 모듈 재내보내기 | 통합 테스트가 `Cli`, `AppError`, `ExitKind`와 내부 모듈에 접근하도록 노출 |
| `src/cli.rs` | `Cli`, `Commands`, `CollectArgs`, `CommitArgs`, `BaseArgs`, `VerifyArgs`, `StatusArgs`, `DoctorArgs` | clap 하위 명령, 플래그, 기간/RFC 3339 파서, 바이너리 예산 기본값 정의 |
| `src/config.rs` | `ResolvedConfig`, `ConfigOverride`, `ConfigSource` | CLI 인자, 환경 변수, TOML 파일, 기본값 순으로 `data_dir`, `artifact_base`, `fetch_concurrency` 결정 |
| `src/error.rs` | `AppError`, `ExitKind` | 수집, 원격, 무결성, 저장소, 입력 오류를 종료 코드 `2`~`6`으로 매핑 |
| `src/build_info.rs` | `GIT_COMMIT`, `BUILD_PROFILE`, `VERSION` | `build.rs`가 주입한 컴파일 시점 커밋 해시와 빌드 프로필 노출 |
| `src/model.rs` | `Suite` | `test_medium`, `test_sql`, `test_shell`, `test_sql_by_cci` 및 기본 3개 스위트 `DEFAULT` 정의 |
| `src/status.rs` | `execute`, `delegated_args`, `canonical_pr` | `cubrid-ci status` 실행 시 `Command::exec`로 `cubrid-pr-status` 프로세스로 대체 |
| `src/tools.rs` | `cubrid_pr_status`, `cubrid_pr_status_hint` | `PATH`에서 먼저 찾고 없으면 실행 가능한 `$HOME/my-cubrid/bin/cubrid-pr-status`로 폴백 |
| `src/doctor.rs` | `DoctorResult`, `DoctorCheck`, `CheckState` | `cubrid-pr-status`, `gh`, `gh auth`, 쓰기 가능한 증거 루트, 선택적 `artifact_base` 점검 |
| `src/progress.rs` | `TerminalProgress` | TTY `stderr`에만 한 줄 진행 표시를 그려 리다이렉트된 `stderr`와 `stdout`을 오염시키지 않음 |
| `src/gha_collect.rs` | `run_with_progress`, `collect_selected`, `CollectResult`, `SuiteResult`, `SuiteState` | PR 헤드 `collect`, `--wait` 폴링, 스위트 스케줄링, PR 헤드 재검증, `manifest.json` 기록 총괄 |
| `src/commit_collect.rs` | `run`, `run_base`, `CommitSelection`, `BaselineIdentity`, `resolve_base` | 커밋 링크 탐색(`collect-commit`), 베어 Git 캐시 머지 베이스 계산(`collect-base`), `collect_selected` 공유 |
| `src/gha_evidence.rs` | `collect_suite`, `SuiteSummary`, `verify_retained_suite`, `validate_retained_summary` | `ARTIFACT_URL_BASE` 탐지, 샤드·JUnit·재실행 동시 수집, 카운트 교차 검증, `raw/index.json`·`summary.json` 발행 및 로컬 검증 |
| `src/diff.rs` | `stable_test_id`, `is_safe_stable_id`, `extract_diff`, `is_retained_excerpt`, `node_index` | 결정적 실패 ID 생성, diff 추출, 하위 호환 발췌 검증 |
| `src/storage.rs` | `write_json_atomic`, `write_json_immutable`, `write_string_if_absent` | `NamedTempFile` + `sync_all` + 원자적 `persist` / `persist_noclobber` + 상위 디렉터리 `fsync` |
| `src/observation.rs` | `CollectionObservation`, `AcquisitionLedger`, `AcquisitionStage` | 추가 전용 `request.json` / `result.json` 기록, 샤드 상태 추적, 스위트 단위 중단 플래그 관리 |
| `src/tested.rs` | `TestedRevisions`, `EngineMerge`, `Checkout` | `plan/checkout`을 해석하고 선택한 커밋과 테스트한 Engine의 연결을 증명 |
| `src/verify.rs` | `run`, `VerificationReport`, `Assessment`, `BaselineState`, `IssueKind` | 네트워크와 디스크 쓰기 없이 관측, 매니페스트, 요약, 재실행, 핀을 감사 |

## 3. 외부 경계와 방어적 I/O

### `cubrid-pr-status` 탐색과 실행

- `src/tools.rs`는 `PATH`에서 `cubrid-pr-status`를 먼저 찾고, 최소 `PATH` 환경의 에이전트 셸을 대비해 `$HOME/my-cubrid/bin/cubrid-pr-status` 실행 파일로 폴백한다.
- `cubrid-ci status`는 `Command::exec`(`src/status.rs`)로 현재 프로세스를 대체하며 `--history`, `--config`, `--watch`, `--interval`, `--human`, `--json` 플래그를 그대로 전달하고 숫자 PR 인자를 `https://github.com/CUBRID/cubrid/pull/<N>` 형태로 정규화한다.
- `cubrid-ci collect`는 `bounded_status_output`(`src/gha_collect.rs`)으로 `cubrid-pr-status --json --history 0`을 실행한다. 파이프 교착을 막기 위해 `stdout`(`8 MiB` 상한, `MAX_STATUS_SNAPSHOT_BYTES`)과 `stderr`(`1 MiB` 상한)를 별도 스레드 `read_capped`로 읽는다.

### `gh` CLI를 통한 GitHub API 호출

- `src/gha_evidence.rs`의 `bounded_gh_output`은 새 프로세스 그룹(`process_group(0)`)에서 `gh api`를 실행하고 논블로킹 `O_NONBLOCK` 루프로 응답을 읽는다. JSON 응답은 `8 MiB`(`MAX_GITHUB_JSON_BYTES`), 작업 로그는 `32 MiB`(`MAX_GITHUB_LOG_BYTES`)로 제한한다. 오류나 시간 초과(`CUBRID_CI_GH_TIMEOUT`, 기본 `120s`) 시 프로세스 그룹 전체(`-(pid)`)에 `SIGKILL`을 보내고 `1s` 안에 회수한다.
- `load_jobs_with`는 대규모 재실행 목록에서 GitHub API가 HTTP 502를 반환할 때 `JOB_PAGE_SIZES = [100, 50, 25]` 순으로 1페이지부터 다시 시도하며, ID 기준 중복을 제거해 최대 `MAX_JOB_RECORDS = 10_000`개까지 수집한다.
- `sanitize_log`는 `collect.log`나 비정상 작업 로그를 저장하기 전에 쿼리 문자열(`$1?[REDACTED]`), `Authorization` / `Cookie` / `Set-Cookie` 헤더, `*token*=` / `*secret*=` 할당문을 마스킹한다.
- `src/commit_collect.rs`의 `api`는 페이지네이션된 `--slurp` 응답을 `16 MiB`(`MAX_API_BYTES`)로 제한하고 `https://github.com/CUBRID/cubrid/actions/runs/<id>` 밖의 `detail_url`을 거부한다.

### 내부 HTTP 증거 서버

- `CUBRID_CI_ARTIFACT_BASE`나 `--artifact-base`가 없으면 `load_run_context`가 `collect` 작업 로그에서 `ARTIFACT_URL_BASE`를 파싱한다([ADR-0007](docs/adr/0007-discover-the-evidence-server-from-the-run-log.md)). `validate_artifact_base`는 자격 증명, 쿼리, 프래그먼트, 비-HTTP(S) 스킴을 차단한다.
- `reqwest::Client`는 리다이렉트를 비활성화(`Policy::none()`)한다. 모든 텍스트·JUnit·바이너리 요청은 공유 `Arc<Semaphore>`(기본 `40`개, `docs/benchmarks/collection-fetch-concurrency-2026-09-23.md` 기준) 아래에서 실행된다.
- `fetch_bytes`는 스트리밍 중 바이트 상한(`MAX_INDEX_BYTES = 1 MiB`, `MAX_TEXT_BYTES = 16 MiB`, `MAX_JUNIT_BYTES = 32 MiB`)을 검사한다. HTTP `404`는 `AppError::Unavailable`, `410`은 `AppError::Expired`로 분류하며 `directory_entries`는 디렉터리 항목을 `10_000`개로 제한하고 `/`, `\`, `%`, `?`, `#` 문자를 거부한다.

### 베어 Git 캐시(`collect-base`)

`resolve_base`(`src/commit_collect.rs`)는 `<data-dir>/git-cache/CUBRID-cubrid.git`(또는 `--git-cache`)에 베어 저장소를 유지하며 `GIT_TERMINAL_PROMPT=0`을 설정한다. `git cat-file -e`로 객체 존재를 확인하고, 누락된 경우 브랜치나 `FETCH_HEAD`를 만들지 않고 `git fetch --no-tags --no-write-fetch-head`(얕은 저장소면 `--unshallow` 추가)로 대상 SHA만 가져온다. 이후 `git merge-base --all <target> <head>`가 정확히 1개의 베이스를 반환하지 않으면 `Unavailable`로 실패하되 `baseline-resolutions/resolution-XXXXXX/{request.json,result.json}` 영수증은 남긴다.

## 4. 커밋 식별자 고정, 교차 검증 및 재실행 계보

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./assets/architecture/collection-pipeline-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="./assets/architecture/collection-pipeline-light.svg">
    <img src="./assets/architecture/collection-pipeline-light.svg" width="100%" alt="GitHub 및 HTTP 증거 서버에서 재실행 게이트, 다중 출처 검증기, 원시 인덱스, 오프라인 verify로 이어지는 데이터 흐름">
  </picture>
</p>

### Actions `head_sha`를 신뢰하지 않는 이유

`CUBRID/cubrid`에서 `/run rerun` 같은 `issue_comment` 트리거 워크플로우는 테스트 대상 PR 커밋이 아니라 기본 브랜치 워크플로우 리비전의 `head_sha`로 기록된다([ADR-0006](docs/adr/0006-prove-evidence-identity-from-consumer-visible-records.md), [ADR-0012](docs/adr/0012-collect-historical-commits-with-shared-validation.md)). 따라서 `cubrid-ci`는 소비자가 볼 수 있는 샤드 출처 기록에서 커밋 정체성을 증명한다.

1. 모든 샤드의 `build.read`는 테스트한 Engine과 일치하는 `sha` 및 비어 있지 않은 `run_attempt`를 가져야 하며, 한 스위트 안의 모든 샤드는 동일한 `BuildProvenance`(`sha`, `mode`, `ns`, `run_id`, `run_attempt`)를 가리켜야 한다(이전 빌드 실행 재사용 허용).
2. 테스트한 Engine은 `split.meta`의 `sha`이다. `TestedRevisions::establish`(`src/tested.rs`)는 이 값이 선택한 커밋이거나, `merge/cubrid.bundle` 안의 커밋 객체 해시가 이 SHA와 같고 첫 번째 부모가 선택한 커밋인 머지 커밋일 것을 요구한다([ADR-0016](docs/adr/0016-prove-the-tested-merge-of-a-pr-head.md)). 테스트케이스와 testtools 리비전은 `plan/checkout`에서 읽으며, 머지 여부와 pin이 Engine과 맞아야 한다. `split.meta`에 `tc_sha`가 남아 있는 실행은 선택한 커밋 자체를 테스트했어야 하고, 모든 샤드의 `tc.read`가 계획과 일치해야 한다.
3. PR `collect`는 스위트 수집 후 `verify_pr_head`로 PR 헤드가 수집 도중 바뀌지 않았는지 재확인하고, `collect-commit` / `collect-base`는 `CommitSelection::verify_runs`로 고정된 `run_attempt`와 `status`의 변동을 차단한다.

### 다중 출처 샤드 교차 검증과 스위트 격리

`SuiteLayout::for_suite`(`src/gha_evidence.rs`)는 각 스위트의 카운트 출처를 지정한다.

- `test_medium` (`medium`) -> `summary_info`
- `test_sql` (`sql`) -> `summary_info`
- `test_shell` (`shell`) -> `test_status.data`
- `test_sql_by_cci` (`sql_by_cci`) -> JUnit XML만 사용(`ShardResult::Junit`)

`collect_suite`는 `plan/plan.tsv`와 `plan/shards/`에 계획된 모든 샤드에 대해 다음 항목을 교차 검증한다.

- `shard.done`: `suite`와 `idx` 일치, `assigned == planned`, `test_rc` / `ctp_rc` 검사(상충 시 `Integrity`; 종료 코드 `1`은 `failed_cases > 0`일 때만 허용하며 그 외 0이 아닌 종료 코드는 `JobLevelFailure`로 처리하고 비정상 작업 로그를 보존).
- 카운트: 워크플로우 결과(`summary_info` 또는 `test_status.data`)의 `passed + failed + skipped == planned` 및 JUnit XML 집계(`tests == passed + failures + errors + skipped`)와의 완전 일치.
- 실패 목록: `collect/failed.list`의 `(shard, name)` 집합과 JUnit 실패/오류 집합(및 `test_medium` / `test_sql`의 `summary_info` `:nok` 목록) 일치.
- 판정: 스위트 상태(`success` / `failure` / `unreported`), `collect/verdict`(`pass` / `fail`), JUnit 실패 수 일치.

[ADR-0014](docs/adr/0014-isolate-acquisition-failures-by-suite.md)에 따라 `AcquisitionLedger::failed`와 `suite_failed`는 실패가 발생한 스위트에서만 새 샤드 스케줄링을 멈추고 실행 중인 샤드를 정리하며, 독립된 다른 스위트는 공유 세마포어 아래에서 계속 수집을 마친다.

### 재귀 `/run rerun` 계보와 선택적 `test_sql_by_cci`

`plan/split.meta`에 `rerun_since`가 있으면 `rerun_source_run`이 `raw/github/collect.log`에서 `RERUN_FROM`을 추출한다([ADR-0013](docs/adr/0013-preserve-rerun-executions-and-validated-source-links.md)). `collect_rerun_source`는 순환 참조와 최대 깊이 `32`를 제한하고, `check_rerun_source_run`으로 원본 실행이 `completed` 상태이며 `updated_at <= child.created_at`임을 확인해 시도를 고정한 뒤 재귀 수집·검증과 `check_rerun_plan`(원본과 같은 테스트 Engine, 원본이 테스트한 테스트케이스 리비전과 같은 `rerun_since`)을 수행한다.

- 선택 케이스가 있는 재실행(`plan.total > 0`)은 `rerun.mode = "partial"`인 `suite-summary-v3` 또는 `v4`에 실제 재실행 카운트만 기록한다.
- 선택 케이스가 0건인 재실행(`plan.total == 0`)은 `rerun_unrun/short/gone/failed/changed`가 모두 `0`일 때 원본 `ci_state`와 `verdict`를 실행 카운트 0으로 이월(`rerun.mode = "carried_forward"`)하며, 원본 케이스가 변경·삭제된 경우 `Unavailable`로 실패한다.
- `test_sql_by_cci`는 `develop` 커밋에 상태가 없어 기본 포함 시 모든 `collect-base`가 미완료가 되므로 `Suite::DEFAULT`에서 제외된 선택(`opt-in`) 스위트다.

### 바이너리 전송 예산과 순차 실행

`--include-binaries`가 꺼져 있으면(기본값) `collect_selected`가 `FuturesUnordered`로 스위트를 병렬 수집한다. 반면 `--include-binaries`가 켜지면 비정상 샤드(`failed > 0`)의 `artifacts/` 다운로드가 단일 `total_remaining` 예산(기본 총 `536,870,912`바이트, 파일당 `268,435,456`바이트)을 경합 없이 차감하도록 스위트를 **순차** 실행해 `binary-inventory.json`과 `observation.binary_budget`에 기록한다.

## 5. 디스크 번들 구조, 내구성 및 스키마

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

- **크래시 안전 쓰기(`src/storage.rs`)**: 모든 JSON과 원시 파일은 대상 디렉터리 내 `NamedTempFile`에 기록한 뒤 `sync_all`을 호출하고, `persist`(`manifest.json`용 `write_json_atomic`) 또는 `persist_noclobber`(원시·요약·실패 파일용 `write_bytes_immutable`, 바이트가 같으면 멱등 허용, 다르면 `Integrity` 오류)로 확정하고 상위 디렉터리까지 `sync_parent`한다.
- **원시 파일 영수증(`.cubrid-ci-receipts/`)**: `fetch_bytes`는 인접한 `.cubrid-ci-receipts/<sha256(file_name)>.json`에 `TextEvidenceReceipt`를 남기며, 재사용 시 `read_verified`가 크기와 SHA-256을 대조한다.
- **발행 경계(publication seam)**: `publish_summary`는 내장 JSON 스키마로 `SuiteSummary`를 검증한 뒤 `raw/` 전체를 순회해 `summary_sha256`과 모든 원시 파일의 크기·SHA-256을 담은 `raw/index.json`을 먼저 쓰고, 필요 시 `binary-inventory.json`을 쓴 다음 불변 `summary.json`을 기록한다. 따뜻한(warm) 캐시 재사용 시에도 `raw/index.json` 다이제스트가 일치하지 않으면 `summary.json`을 신뢰하지 않는다.
- **추가 전용 관측**: `CollectionObservation::begin`은 네트워크 수집 전에 `request.json`(PR `collect`는 `v1`, `collect-commit`/`collect-base`는 `v2`)을 쓰고 종료 시 `result.json`을 쓴다. `result.json`이 없는 관측 디렉터리는 중단된 로컬 수집을 뜻한다.
- **스키마(`schema/`)**: JSON Schema draft 2020-12 계약이 `command-result-{v2,v3}`, `manifest-{v1,v2,v3}`, `collection-observation-{request,result}-{v1,v2}`, `suite-summary-{v1,v2,v3,v4}`, `raw-evidence-index-v2`, `failure-v2`, `binary-inventory-v2`, `verification-v1`을 정의한다(`v1` 명령·매니페스트는 과거 CircleCI 번들 식별용).

## 6. 오프라인 검증 모델

`cubrid-ci verify`(`src/verify.rs`)는 네트워크 호출이나 디스크 쓰기를 전혀 하지 않는다.

1. **관측 선택**: 저장된 `result.json`의 `command`와 일치하는 유일한 `observations/<id>/result.json`을 고르거나, `result.json`이 비어 있거나 오류 JSON일 때는 `--pr`, `--pr-head`, `--since`로 일치하는 `request.json`을 찾는다. 일치 항목이 없거나 2개 이상이면 `Unavailable`(`exit 3`)을 반환한다.
2. **심볼릭 링크 차단**: `retained_path`가 모든 상대 경로 컴포넌트를 `fs::symlink_metadata`로 순회하며 `..`, 절대 경로, 심볼릭 링크가 포함된 경로를 내용이 같더라도 거부한다.
3. **매니페스트 일치 및 대체 판정**: 이후 수집이 루트 `manifest.json`을 덮어썼더라도 `manifest_agrees`가 `/schema_version`, `/repository`, `/pr/number`, `/pr/url`, `/commit`, `/output_dir`, `/errors` 및 스위트별 `state` 일치를 확인하면 수용하고, 상태가 달라졌으면 대체됨(`Unavailable`, `exit 3`)으로 보고한다.
4. **스위트, 실패 파일 및 하위 호환 검사**: `verify_retained_suite`가 오프라인에서 `raw/index.json`, 모든 원시 파일 해시, `summary.json` 해시와 스키마, 카운트 불변식, `binary-inventory.json`, 재귀 재실행 계보를 검증한다. 실패 케이스의 `message.txt`는 JUnit 메시지와 바이트 단위로 일치해야 하며, `is_safe_stable_id`와 `is_retained_excerpt`(`src/diff.rs`)는 추출기를 재실행하지 않고 안전한 세그먼트와 순서 있는 줄 발췌만 검사해 추후 추출 규칙이 바뀌어도 기존 번들이 유효하게 유지된다.
5. **예산 및 베이스라인 상태**: `check_binary_budget`이 `configured_bytes == consumed_bytes + remaining_bytes`와 아티팩트별 `consumed_bytes` 합계를 검사한다. `collect-base` 번들은 `--pr`과 `--pr-head` 핀이 있어야 `baseline`을 `validated_exact`, `partial_exact`, `unavailable`, `invalid` 중 하나로 확정할 수 있다.

## 7. 종료 코드 우선순위, 재현 가능한 빌드 및 ADR 목록

### 종료 코드 우선순위

`CollectResult::exit_code`(`src/gha_collect.rs`)와 `VerificationReport::exit_code`(`src/verify.rs`)는 여러 오류가 겹칠 때 아래 우선순위로 종료 코드를 정한다(`ok: true`이면 `0`).

| 우선순위 | 종료 코드 | `ExitKind` / `IssueKind` | 발생 조건 |
|---:|---:|---|---|
| 1 | `6` | `Storage` | 로컬 파일 읽기·쓰기, 디렉터리 동기화, JSON 직렬화 실패 |
| 2 | `4` | `Integrity` | 다이제스트 불일치, 카운트/판정 모순, 심볼릭 링크 경로, 핀 불일치, 스키마 위반 |
| 3 | `5` | `Remote` | `gh` 시간 초과·실패, HTTP 오류(`404`/`410` 제외), 응답 크기 초과 |
| 4 | `2` | `Input` | 잘못된 인자, SHA, PR 형식, 설정 문법, `cubrid-pr-status` 부재 |
| 5 | `3` | `Unavailable` | `running`, `not_observed`, `404`/`410`, `job_level_failure`, `verify`의 중단·대체·미고정 상태 |

### 재현 가능한 릴리스 빌드

- `rust-toolchain.toml`은 `1.89.0`(`x86_64-unknown-linux-gnu`)을 고정한다(`Cargo.toml`의 최소 지원 버전은 Rust `1.85`, edition `2024`).
- `build.rs`는 12자리 `CUBRID_CI_BUILD_GIT_SHA`와 `CUBRID_CI_BUILD_PROFILE`을 컴파일 타임에 주입하며, `release` 빌드에서 워크트리가 수정되었거나 추적되지 않은 파일이 있으면 빌드를 중단한다.
- `scripts/build-release.sh`는 `scripts/check-release-source.sh`로 깨끗한 작업 트리를 확인한 뒤 HEAD 커밋 타임스탬프를 `SOURCE_DATE_EPOCH`에 넣고 `CARGO_INCREMENTAL=0`, `--remap-path-prefix=$repo_root=/usr/src/cubrid-ci`, 고정 Cargo 프로필 환경 변수로 빌드해 `.build-info` 영수증을 생성한다. `scripts/verify-release-reproducibility.sh`는 독립된 두 클론에서 빌드한 바이너리의 SHA-256 일치를 검증한다.

### 아키텍처 결정 기록 (`docs/adr/`)

| ADR | 결정 |
|---|---|
| [0001](docs/adr/0001-collect-github-actions-evidence.md) | 새 CI 증거는 GitHub Actions에서만 수집한다 |
| [0002](docs/adr/0002-separate-evidence-collection-from-analysis.md) | 증거 수집과 실패 원인 분석을 분리한다 |
| [0003](docs/adr/0003-make-the-selected-commit-explicit.md) | 선택한 커밋을 명시적으로 고정한다 |
| [0004](docs/adr/0004-preserve-suite-execution-history.md) | 스위트별 실행 이력을 덮어쓰지 않고 보존한다 |
| [0005](docs/adr/0005-retain-partial-evidence-on-collection-failure.md) | 수집 일부 실패 시에도 완료된 스위트 증거를 보존한다 |
| [0006](docs/adr/0006-prove-evidence-identity-from-consumer-visible-records.md) | 소비자 가시 기록에서 커밋 정체성을 증명한다 |
| [0007](docs/adr/0007-discover-the-evidence-server-from-the-run-log.md) | 실행 로그에서 내부 증거 서버 주소를 탐지한다 |
| [0008](docs/adr/0008-replace-suite-commands-with-collect.md) | 스위트별 명령을 단일 `collect` 명령으로 통합한다 |
| [0009](docs/adr/0009-store-evidence-outside-the-source-checkout.md) | 증거 저장소를 소스 체크아웃 외부에 둔다 |
| [0010](docs/adr/0010-target-the-current-workflow-layout-directly.md) | 현재 워크플로우 레이아웃을 직접 대상으로 한다 |
| [0011](docs/adr/0011-separate-source-authorization-from-evidence-validation.md) | 출처 인가와 증거 검증을 분리한다 |
| [0012](docs/adr/0012-collect-historical-commits-with-shared-validation.md) | 공유 검증 파이프라인으로 과거 Engine 커밋을 수집한다 |
| [0013](docs/adr/0013-preserve-rerun-executions-and-validated-source-links.md) | 재실행 결과와 검증된 원본 링크를 보존한다 |
| [0014](docs/adr/0014-isolate-acquisition-failures-by-suite.md) | 수집 실패 격리를 스위트 단위로 적용한다 |
| [0015](docs/adr/0015-verify-retained-evidence-offline.md) | 보관된 증거를 오프라인으로 검증한다 |
| [0016](docs/adr/0016-prove-the-tested-merge-of-a-pr-head.md) | PR head의 테스트 머지를 증명한다 |
