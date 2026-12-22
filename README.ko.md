<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./assets/readme/hero-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="./assets/readme/hero-light.svg">
    <img src="./assets/readme/hero-light.svg" width="100%" alt="cubrid-ci 정확한 커밋 기준 GitHub Actions 증거 수집 및 오프라인 검증 파이프라인">
  </picture>
</p>

<p align="center"><a href="./README.md">English</a> · <strong>한국어</strong></p>

`cubrid-ci`는 CUBRID 커밋 하나를 정확히 지정해 그 커밋의 GitHub Actions 증거 번들을 SHA-256 인덱스와 함께 수집하고 네트워크 없이 디스크에서 검증하는 Rust CLI다. 수집 무결성 검증과 실패 원인 분석을 분리하므로, 실패를 분석하기 전에 로컬 테스트 증거가 빠짐없고 믿을 만한지 먼저 확인할 수 있다.

## 동작 방식

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./assets/readme/how-it-works-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="./assets/readme/how-it-works-light.svg">
    <img src="./assets/readme/how-it-works-light.svg" width="100%" alt="CLI, GitHub API, 내부 증거 서버, 스위트 검증기, 로컬 저장소, 오프라인 검증기로 구성된 cubrid-ci 아키텍처">
  </picture>
</p>

CLI는 PR 헤드(`collect`), 임의 커밋(`collect-commit`), 또는 PR 머지 베이스(`collect-base`)에서 40자리 커밋 SHA를 고정한다. 스위트마다 `collect` 작업 로그에서 내부 HTTP 증거 서버 주소를 찾고, `Semaphore(40)` 제한 안에서 샤드 출처, 카운트, JUnit XML, 완료 마커를 병렬로 내려받는다. 모든 샤드를 교차 검증한 다음에야 `summary.json`을 원자적으로 기록한다. 나중에 `verify`가 보존된 트리를 오프라인으로 감사한다.

| 도구 | 언어 및 저장소 | 업스트림 CI 입력 | 생태계 내 역할 |
|---|---|---|---|
| `cubrid-ci` | Rust CLI; 불변 SHA-256 커밋 번들 | GitHub Actions(`gha-ci.yml`) + HTTP 증거 서버 | 단일 커밋 증거를 수집하고 오프라인 검증한다. 원인 분석이나 다중 실행 인덱싱은 하지 않는다 |
| `cubrid-tc-chronicle` (`cubrid-tcc`) | Python CLI + 웹 UI; SQLite WAL(`history.sqlite3`, Layout v5) + gzip `objects/` | GitHub Actions + `TCC_STORE_URL`을 독립 동기화 | 여러 실행의 테스트케이스 실패 이력을 인덱싱한다. `cubrid-ci` 번들을 읽지 않는다 |
| `cubrid-tc-registry` (`cubrid-tcr`) | Python CLI; 큐레이션 규칙 및 블로커 상태 | `cubrid-tcc` JSON과 `cubrid-ci` 시도 번들(`--ci-attempt`)을 함께 소비 | 이력, 시도 증거, JIRA, GitHub, `cubrid-xref`, `git`을 합쳐 7가지 판정과 PR 언블록 계획을 낸다 |

모듈 전체 구조, 방어적 I/O 상한, 재실행 계보 규칙, 저장소 레이아웃, 검증 모델은 [ARCHITECTURE.ko.md](./ARCHITECTURE.ko.md)에서 확인할 수 있다.

## 빠른 시작

저장소 체크아웃에서 바이너리를 설치하고 로컬 도구를 점검한 뒤 현재 워크트리 `HEAD`의 기본 스위트를 수집한다.

```sh
cargo install --path . --locked
cubrid-ci doctor
cubrid-ci collect
```

빌드하고 실행하려면 Rust 1.85 이상(릴리스 빌드는 Rust 1.89.0 고정), 인증된 `gh`, `cubrid-pr-status`, `collect-base`용 `git`, 그리고 CUBRID 내부 증거 서버 접근 권한이 필요하다. 체크아웃에서 `just --choose`를 실행하면 빌드, 테스트, 린트, 설치 레시피를 메뉴에서 골라 실행할 수 있다.

## 실행 결과 예시

모든 샤드 검증을 마친 실패(red) 스위트는 종료 코드 `0`을 반환한다. CI 통과·실패 여부는 `stdout` 데이터로 출력하고 프로세스 종료 코드(`0`, `2`~`6`)는 증거 수집의 완결성과 신뢰성만 나타낸다.

```text
$ cubrid-ci collect 7990 --commit <40-hex-sha>
collected evidence snapshot for CUBRID/cubrid#7990 at <sha7> -> ~/.local/share/cubrid-ci-data/github-actions/CUBRID-cubrid/pr-7990/<40-hex-sha>
test_medium: SUCCESS (0 failed / 1170 executed)
test_sql: SUCCESS (0 failed / 8142 executed)
test_shell: FAILURE (3 failed / 3256 executed)
```

오프라인 검증은 네트워크 호출이나 디스크 쓰기 없이 저장된 결과와 핀을 감사해 `verification-v1` 보고서를 출력한다.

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

| 종료 코드 | 의미 |
|---:|---|
| `0` | 요청한 종료 상태 증거를 검증·수집했거나 `verify`가 무결성을 확인함 |
| `2` | 잘못된 입력 또는 설정 |
| `3` | 실행 미완료, 만료, 작업 수준 실패(`verify`에서는 중단, 미선택, 부분, 미고정, 대체 상태) |
| `4` | 커밋 식별자, 무결성, 증거 형식 오류(`verify`에서는 핀과 모순) |
| `5` | 원격 요청 실패 또는 크기 제한 초과 |
| `6` | 로컬 저장소 쓰기, 직렬화 또는 읽기 오류 |

## 사용법과 설정

### 하위 명령

| 명령 | 용도 | 네트워크 | 증거 루트 변경 |
|---|---|---|---|
| `status [PR]` | `cubrid-pr-status`로 PR 상태 조회(`--history`, `--config`, `--watch`, `--interval`, `--human`) | GitHub | 아니오 |
| `collect [PR] --commit <sha>` | PR 헤드 커밋의 GitHub Actions 증거 수집(`--wait`, `--timeout`, `--poll-interval`, `--include-binaries`) | GitHub + 증거 서버 | 예 |
| `collect-commit <sha>` | 임의 40자리 Engine SHA의 기존 CI 증거 수집(`--run-id`, `--attempt`) | GitHub + 증거 서버 | 예 |
| `collect-base <PR>` | `git merge-base --all`로 PR 머지 베이스를 찾아 기존 CI 수집(`--git-cache`) | GitHub + `git` + 증거 서버 | 예 |
| `verify <result.json>` | 저장된 결과와 로컬 번들을 오프라인 감사(`--pr`, `--pr-head`, `--suite`, `--since`, `--data-dir`) | 없음 | 아니오 |
| `doctor` | `cubrid-pr-status`, `gh`, `gh auth`, 증거 루트 및 선택적 `artifact_base` 점검 | 선택적 HTTP 확인 | 아니오 |

### 스위트

| 스위트 | 기본 선택 | 카운트 출처 | 비고 |
|---|---|---|---|
| `test_medium` | 포함 | `summary_info` | JUnit XML 및 `collect/failed.list`와 교차 검증 |
| `test_sql` | 포함 | `summary_info` | JUnit XML 및 `collect/failed.list`와 교차 검증 |
| `test_shell` | 포함 | `test_status.data` | JUnit XML 및 `collect/failed.list`와 교차 검증 |
| `test_sql_by_cci` | 선택(`--suite test_sql_by_cci`) | JUnit XML | 워크플로우 카운트 파일 없음; `develop` 커밋에는 상태가 없음 |

`--suite`를 지정하면 기본 3개 스위트 목록을 대체하므로 필요한 스위트마다 `--suite`를 반복해서 넘긴다.

### 주요 실행 예시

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

### 저장소 구조, 재실행 및 베이스라인 규칙

증거 루트 기본 경로는 `~/.local/share/cubrid-ci-data`이며 `--data-dir`, `CUBRID_CI_DATA_DIR`, `XDG_DATA_HOME`, 설정 파일의 `data_dir` 순으로 재정의한다.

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

- **재실행 계보.** `/run rerun` 실행은 `collect` 작업 로그에서 `RERUN_FROM`을 읽어 최대 깊이 32까지 원본 요약을 재귀 검증하고 `partial` 또는 선택 케이스가 0건인 `carried_forward` 판정을 `suite-summary-v3` 또는 `v4`에 기록한다.
- **PR 머지(`v4`).** PR 실행은 PR head와 base 브랜치 끝을 임시로 머지한 커밋을 테스트한다. `cubrid-ci`는 보관한 `merge/cubrid.bundle`로 테스트한 커밋의 첫 번째 부모가 선택한 head임을 증명하고, head, 머지, base, 테스트케이스 리비전을 `tested`에 따로 기록한다.
- **베이스라인(`collect-base`).** 전용 베어 Git 캐시에서 `git merge-base --all`을 실행해 작업 브랜치를 건드리지 않는다. 머지 베이스가 0개이거나 2개 이상이면 미해결(`exit 3`)로 실패하며 결정 영수증을 보존한다.
- **이전 시도(`--attempt`).** `--run-id`가 필수다. 원격 증거 서버 URL은 시도 번호로 구분되지 않으므로 이전 시도는 이미 로컬에 검증 저장된 `summary.json`만 재사용한다.

### 설정 및 환경 변수

| 변수 / 설정 | 기본값 | 설명 |
|---|---|---|
| `CUBRID_CI_CONFIG` | `$XDG_CONFIG_HOME/cubrid-ci/config.toml` 또는 `~/.config/cubrid-ci/config.toml` | TOML 설정 파일 경로(`data_dir`, `artifact_base`, `fetch_concurrency`) |
| `CUBRID_CI_DATA_DIR` / `XDG_DATA_HOME` | `~/.local/share/cubrid-ci-data` | 영구 증거 루트 재정의(`--data-dir` 우선) |
| `CUBRID_CI_ARTIFACT_BASE` | `collect` 작업 로그(`ARTIFACT_URL_BASE`)에서 자동 탐지 | 인증 정보 없는 HTTP/HTTPS 기본 URL 재정의(`--artifact-base` 우선) |
| `CUBRID_CI_FETCH_CONCURRENCY` | `40` | 모든 스위트와 샤드가 공유하는 HTTP 동시성 상한(`--fetch-concurrency` 우선) |
| `CUBRID_CI_GH_TIMEOUT` | `120s` | `gh api` 작업·로그 호출 제한 시간(만료 시 프로세스 그룹 `SIGKILL`) |
| `cubrid-pr-status` 탐색 | `PATH`, 그다음 `$HOME/my-cubrid/bin/cubrid-pr-status` | 최소 `PATH`를 쓰는 에이전트 셸을 위한 폴백 경로 |

## 개발과 라이선스

상세 설계 문서는 [ARCHITECTURE.ko.md](./ARCHITECTURE.ko.md)([English](./ARCHITECTURE.md))와 [`docs/`](./docs/)에 있다. `docs/`에는 아키텍처 결정 기록(`docs/adr/0001`~`0016`)과 동시성 벤치마크(`docs/benchmarks/collection-fetch-concurrency-2026-09-23.md`)가 있다.

```sh
just verify                          # cargo fmt --check, check, cargo test --all-targets, clippy -D warnings
just readme-diagrams                 # regenerate Archify light/dark SVGs via scripts/build-readme-diagrams.sh
just install                         # cargo install --path . --locked, link into ~/.local/bin, install bundled skills
just release                         # reproducible release build with pinned rustc 1.89.0
just verify-release-reproducible     # build twice in independent clones and compare hashes
```

`just install-skills`는 번들 스킬을 `~/.agents/skills`에 복사하고 `~/.claude/skills`, `~/.codex/skills`, `~/.gemini/config/skills`에 심볼릭 링크를 만든다.

`Cargo.toml`은 `license = "Apache-2.0"`을 선언하지만 저장소 루트에 별도 `LICENSE` 파일은 아직 없다.
