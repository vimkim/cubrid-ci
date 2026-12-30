use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{StreamExt, TryStreamExt, stream};
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::sync::Semaphore;
use tokio_util::io::StreamReader;
use url::Url;
use walkdir::WalkDir;

use crate::diff::{extract_diff, is_retained_excerpt, is_safe_stable_id, stable_test_id};
use crate::error::AppError;
use crate::model::Suite;
use crate::observation::{AcquisitionLedger, AcquisitionStage};
use crate::storage::{write_json_immutable, write_string_if_absent, write_string_immutable};
use crate::tested::TestedRevisions;

const MAX_INDEX_BYTES: usize = 1024 * 1024;
const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;
const MAX_JUNIT_BYTES: usize = 32 * 1024 * 1024;
const MAX_GITHUB_JSON_BYTES: usize = 8 * 1024 * 1024;
const MAX_GITHUB_LOG_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
struct SuiteLayout {
    remote_name: &'static str,
    testcase_repository: &'static str,
    shard_result: ShardResult,
}

/// Where a shard's workflow publishes its passed, failed, and skipped counts.
#[derive(Debug, Clone, Copy)]
enum ShardResult {
    SummaryInfo,
    TestStatus,
    /// The workflow counts these shards from their JUnit XML alone.
    Junit,
}

impl ShardResult {
    const fn file(self) -> Option<&'static str> {
        match self {
            Self::SummaryInfo => Some("summary_info"),
            Self::TestStatus => Some("test_status.data"),
            Self::Junit => None,
        }
    }
}

impl SuiteLayout {
    const fn for_suite(suite: Suite) -> Self {
        match suite {
            Suite::Medium => Self {
                remote_name: "medium",
                testcase_repository: "cubrid-testcases",
                shard_result: ShardResult::SummaryInfo,
            },
            Suite::Sql => Self {
                remote_name: "sql",
                testcase_repository: "cubrid-testcases",
                shard_result: ShardResult::SummaryInfo,
            },
            Suite::Shell => Self {
                remote_name: "shell",
                testcase_repository: "cubrid-testcases-private-ex",
                shard_result: ShardResult::TestStatus,
            },
            Suite::SqlByCci => Self {
                remote_name: "sql_by_cci",
                testcase_repository: "cubrid-testcases",
                shard_result: ShardResult::Junit,
            },
        }
    }
}

pub(crate) struct SuiteRequest<'a> {
    pub suite: Suite,
    pub run_id: u64,
    pub attempt: u64,
    pub commit: &'a str,
    pub ci_state: &'a str,
    pub artifact_base: Option<&'a Url>,
    pub evidence_dir: &'a Path,
    pub status_snapshot_json: &'a [u8],
    pub run_json: &'a [u8],
    pub run_context: &'a RunContextCache,
    pub lineage: &'a [u64],
    pub fetch_permits: &'a Semaphore,
    pub fetch_concurrency: usize,
    pub acquisition: &'a AcquisitionLedger,
    pub include_binaries: bool,
    pub max_binary_bytes: u64,
    pub binary_bytes_remaining: &'a mut u64,
    pub binary_consumption: &'a mut Vec<BinaryConsumption>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteSummary {
    pub schema_version: u32,
    pub suite: String,
    pub ci_state: String,
    pub collection_state: String,
    pub run_id: u64,
    pub attempt: u64,
    pub artifact_base: String,
    pub verdict: String,
    pub counts: TestCounts,
    pub shards: Vec<ShardSummary>,
    pub failures: Vec<FailureRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Present from schema v4 on. Earlier layouts tested the selected commit itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested: Option<TestedRevisions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerun: Option<RerunSource>,
}

impl SuiteSummary {
    fn tested_engine<'a>(&'a self, commit: &'a str) -> &'a str {
        self.tested
            .as_ref()
            .map_or(commit, |tested| tested.engine.sha.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RerunSource {
    pub mode: RerunMode,
    pub run_id: u64,
    pub attempt: u64,
    pub summary: PathBuf,
    pub summary_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RerunMode {
    Partial,
    CarriedForward,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCounts {
    pub planned: u64,
    pub run: u64,
    pub unrun: u64,
    pub tests: u64,
    pub passed: u64,
    pub failures: u64,
    pub errors: u64,
    pub skipped: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShardSummary {
    pub index: String,
    pub build: BuildProvenance,
    pub testcases: TestcaseProvenance,
    pub junit_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuildProvenance {
    pub sha: String,
    pub mode: Option<String>,
    pub namespace: Option<String>,
    pub run_id: u64,
    pub run_attempt: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TestcaseProvenance {
    pub sha: String,
    pub branch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailureRecord {
    pub stable_id: String,
    pub name: String,
    pub shard: String,
    pub class_name: Option<String>,
    pub duration_seconds: Option<f64>,
    pub result: String,
    pub diff_extraction: String,
    pub message_path: PathBuf,
    pub diff_path: Option<PathBuf>,
}

#[derive(Debug, Serialize, Deserialize)]
struct BinaryInventory {
    schema_version: u32,
    files: Vec<BinaryRecord>,
}

#[derive(Debug, Serialize, Deserialize)]
struct BinaryRecord {
    shard: String,
    name: String,
    state: String,
    reason: Option<String>,
    size_bytes: Option<u64>,
    sha256: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct BinaryConsumption {
    pub suite: String,
    pub shard: String,
    pub name: String,
    pub consumed_bytes: u64,
}

#[derive(Debug, Serialize)]
struct FailureMetadata<'a> {
    schema_version: u32,
    stable_id: &'a str,
    name: &'a str,
    shard: &'a str,
    class_name: &'a Option<String>,
    duration_seconds: Option<f64>,
    result: &'a str,
    diff_extraction: &'a str,
    message_path: &'a Path,
    diff_path: &'a Option<PathBuf>,
}

#[derive(Debug)]
struct JunitCase {
    name: String,
    class_name: Option<String>,
    duration_seconds: Option<f64>,
    failure: Option<String>,
    error: Option<String>,
    skipped: bool,
}

struct FetchedShard {
    name: String,
    root: Url,
    junit_files: Vec<String>,
}

struct ShardFetchError {
    stage: AcquisitionStage,
    endpoint: Option<String>,
    consumed_bytes: u64,
    error: AppError,
}

struct FetchFailure {
    endpoint: String,
    consumed_bytes: u64,
    error: AppError,
}

impl FetchFailure {
    fn new(endpoint: &Url, consumed_bytes: u64, error: AppError) -> Self {
        Self {
            endpoint: endpoint.to_string(),
            consumed_bytes,
            error,
        }
    }
}

impl From<FetchFailure> for AppError {
    fn from(failure: FetchFailure) -> Self {
        failure.error
    }
}

fn at_stage<T>(stage: AcquisitionStage, result: Result<T, AppError>) -> Result<T, ShardFetchError> {
    result.map_err(|error| ShardFetchError {
        stage,
        endpoint: None,
        consumed_bytes: 0,
        error,
    })
}

fn at_fetch_stage<T>(
    stage: AcquisitionStage,
    result: Result<T, FetchFailure>,
) -> Result<T, ShardFetchError> {
    result.map_err(|failure| ShardFetchError {
        stage,
        endpoint: Some(failure.endpoint),
        consumed_bytes: failure.consumed_bytes,
        error: failure.error,
    })
}

fn record_suite_fetch<T>(
    result: Result<T, FetchFailure>,
    acquisition: &AcquisitionLedger,
    suite: Suite,
    stage: AcquisitionStage,
) -> Result<T, AppError> {
    match result {
        Ok(value) => Ok(value),
        Err(failure) => {
            acquisition.suite_failed(
                suite,
                stage,
                &failure.endpoint,
                failure.consumed_bytes,
                &failure.error,
            )?;
            Err(failure.error)
        }
    }
}

pub(crate) async fn collect_suite(request: SuiteRequest<'_>) -> Result<SuiteSummary, AppError> {
    if request.lineage.contains(&request.run_id) || request.lineage.len() >= 32 {
        return Err(AppError::Integrity(
            "rerun source lineage is cyclic or exceeds 32 runs".to_owned(),
        ));
    }
    let layout = SuiteLayout::for_suite(request.suite);
    let execution = execution_path(request.run_id, request.attempt, request.suite);
    let suite_dir = request.evidence_dir.join(&execution);
    let provider_raw = suite_dir.join("raw");
    let summary_path = suite_dir.join("summary.json");
    if summary_path.exists()
        && (!request.include_binaries || suite_dir.join("binary-inventory.json").exists())
    {
        let summary = validate_retained_summary(
            request.evidence_dir,
            request.suite,
            request.run_id,
            request.attempt,
            request.commit,
            request.include_binaries,
        )?
        .summary;
        // Collection may refetch a missing source; `verify` walks the same
        // lineage offline through `verify_retained_suite`.
        if let Some(source) = &summary.rerun {
            validate_rerun_source(&request, source).await?;
        }
        let shard_names = summary
            .shards
            .iter()
            .map(|shard| shard.index.clone())
            .collect::<Vec<_>>();
        request.acquisition.register(request.suite, &shard_names)?;
        for shard in &shard_names {
            request.acquisition.retained(request.suite, shard)?;
        }
        return Ok(summary);
    }
    if provider_raw.join("index.json").exists() {
        validate_raw_index(
            request.evidence_dir,
            &execution.join("raw"),
            request.run_id,
            request.attempt,
            request.suite.job_name(),
        )?;
    } else if summary_path.exists() {
        return Err(AppError::Integrity(format!(
            "stored summary has no raw evidence index: {}",
            summary_path.display()
        )));
    }
    write_string_if_absent(
        &provider_raw.join("github/status-snapshot.json"),
        &String::from_utf8_lossy(request.status_snapshot_json),
    )?;
    let run_endpoint = format!("repos/CUBRID/cubrid/actions/runs/{}", request.run_id);
    let run_json = request.run_json;
    let run: ActionRun = serde_json::from_slice(run_json).map_err(|source| AppError::Json {
        endpoint: run_endpoint,
        source,
    })?;
    if run.id != request.run_id || run.run_attempt != request.attempt {
        return Err(AppError::Integrity(
            "Actions run metadata changed after suite selection".to_owned(),
        ));
    }
    let retained_run = provider_raw.join("github/run.json");
    if retained_run.exists() {
        let existing: serde_json::Value = serde_json::from_slice(
            &fs::read(&retained_run).map_err(|source| AppError::storage(&retained_run, source))?,
        )?;
        let selected: serde_json::Value = serde_json::from_slice(run_json)?;
        if existing != selected {
            return Err(AppError::Integrity(
                "stored Actions run metadata disagrees with the pinned execution".to_owned(),
            ));
        }
    } else {
        write_string_immutable(&retained_run, &String::from_utf8_lossy(run_json))?;
    }
    let run_context = {
        let mut cached = request
            .run_context
            .lock()
            .map_err(|_| AppError::Remote("shared Actions run context lock poisoned".to_owned()))?;
        let context = if let Some(context) = cached.as_ref() {
            context.clone()
        } else {
            let context = load_run_context(
                request.run_id,
                request.attempt,
                layout.remote_name,
                request.artifact_base,
                &provider_raw,
            )
            .map(Arc::new)
            .map_err(Arc::new);
            *cached = Some(context.clone());
            context
        };
        context.map_err(AppError::Shared)?
    };
    let resolution = resolve_artifact_base(&run_context, layout.remote_name, &provider_raw)?;
    let artifact_base = resolution.base;
    validate_artifact_base(&artifact_base)?;
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| AppError::Remote(format!("create evidence-server client: {error}")))?;
    let run_root = artifact_base
        .join(&format!("runs/{}/{}/", request.run_id, layout.remote_name))
        .map_err(|error| AppError::Remote(format!("construct evidence URL: {error}")))?;

    let split_meta = record_suite_fetch(
        classify_pipeline_fetch(
            fetch_text(
                &client,
                request.fetch_permits,
                run_root.join("plan/split.meta").unwrap(),
                MAX_INDEX_BYTES,
                &provider_raw.join("plan/split.meta"),
            )
            .await,
            &resolution.jobs,
            &provider_raw,
            "plan metadata",
            false,
            &run_context.diagnostic_logs,
        ),
        request.acquisition,
        request.suite,
        AcquisitionStage::PlanMetadata,
    )?;
    let plan = parse_split_meta(&split_meta)?;
    let tested = if plan.testcases.is_some() {
        None
    } else {
        Some(
            fetch_tested_revisions(
                &request,
                &client,
                &run_root,
                &plan,
                &resolution.jobs,
                &run_context.diagnostic_logs,
                &provider_raw,
            )
            .await?,
        )
    };
    let tested_engine = tested
        .as_ref()
        .map_or(request.commit, |tested| tested.engine.sha.as_str());
    let shard_records_testcases = plan.testcases.is_some();
    let planned_testcases = plan
        .testcases
        .clone()
        .or_else(|| tested.as_ref().map(TestcaseProvenance::planned))
        .expect("a plan without testcases has a checkout record");
    let source_run = rerun_source_run(&run_context, &plan, &provider_raw, layout.remote_name)?;
    let source = if let Some(source_run) = source_run {
        Some(collect_rerun_source(&request, source_run, &provider_raw).await?)
    } else {
        None
    };
    let planned_index = record_suite_fetch(
        classify_pipeline_fetch(
            fetch_text(
                &client,
                request.fetch_permits,
                run_root.join("plan/shards/").unwrap(),
                MAX_INDEX_BYTES,
                &provider_raw.join("indexes/planned-shards.html"),
            )
            .await,
            &resolution.jobs,
            &provider_raw,
            "planned-shard index",
            false,
            &run_context.diagnostic_logs,
        ),
        request.acquisition,
        request.suite,
        AcquisitionStage::PlannedShardIndex,
    )?;
    let planned_shards = directory_entries(&planned_index, false)?
        .into_iter()
        .filter_map(|name| name.strip_suffix(".list").map(ToOwned::to_owned))
        .collect::<Vec<_>>();
    let suite = request.suite;
    request.acquisition.register(suite, &planned_shards)?;
    let plan_table_text = record_suite_fetch(
        classify_pipeline_fetch(
            fetch_text(
                &client,
                request.fetch_permits,
                run_root.join("plan/plan.tsv").unwrap(),
                MAX_TEXT_BYTES,
                &provider_raw.join("plan/plan.tsv"),
            )
            .await,
            &resolution.jobs,
            &provider_raw,
            "plan table",
            false,
            &run_context.diagnostic_logs,
        ),
        request.acquisition,
        request.suite,
        AcquisitionStage::PlanTable,
    )?;
    let plan_table = if source.is_some() && plan.total == 0 && plan_table_text.trim().is_empty() {
        BTreeMap::new()
    } else {
        parse_plan_table(&plan_table_text)?
    };
    if plan_table.values().sum::<u64>() != plan.total {
        return Err(AppError::Integrity(
            "plan.tsv assigned counts do not add up to split.meta total".to_owned(),
        ));
    }

    let failed_list = record_suite_fetch(
        classify_pipeline_fetch(
            fetch_text(
                &client,
                request.fetch_permits,
                run_root.join("collect/failed.list").unwrap(),
                MAX_TEXT_BYTES,
                &provider_raw.join("collect/failed.list"),
            )
            .await,
            &resolution.jobs,
            &provider_raw,
            "collector failure inventory",
            true,
            &run_context.diagnostic_logs,
        ),
        request.acquisition,
        request.suite,
        AcquisitionStage::FailureInventory,
    )?;
    let verdict = record_suite_fetch(
        classify_pipeline_fetch(
            fetch_text(
                &client,
                request.fetch_permits,
                run_root.join("collect/verdict").unwrap(),
                MAX_INDEX_BYTES,
                &provider_raw.join("collect/verdict"),
            )
            .await,
            &resolution.jobs,
            &provider_raw,
            "collector verdict",
            true,
            &run_context.diagnostic_logs,
        ),
        request.acquisition,
        request.suite,
        AcquisitionStage::Verdict,
    )?;

    let shard_index = record_suite_fetch(
        classify_pipeline_fetch(
            fetch_text(
                &client,
                request.fetch_permits,
                run_root.join("shard/").unwrap(),
                MAX_INDEX_BYTES,
                &provider_raw.join("indexes/shards.html"),
            )
            .await,
            &resolution.jobs,
            &provider_raw,
            "published-shard index",
            true,
            &run_context.diagnostic_logs,
        ),
        request.acquisition,
        request.suite,
        AcquisitionStage::PublishedShardIndex,
    )?;
    let shard_names = directory_entries(&shard_index, true)?;
    if let Some((source_summary, source_link)) = &source
        && plan.total == 0
    {
        check_carried_forward(
            &ZeroCaseRerun {
                plan: &plan,
                planned_shards: &planned_shards,
                published_shards: &shard_names,
                plan_table: &plan_table,
                failed_list: &failed_list,
                verdict: &verdict,
            },
            request.ci_state,
            source_summary,
        )?;
        let verdict = verdict.trim();
        let summary = SuiteSummary {
            schema_version: summary_version(tested.is_some(), true),
            suite: request.suite.job_name().to_owned(),
            ci_state: source_summary.ci_state.clone(),
            collection_state: "complete".to_owned(),
            run_id: request.run_id,
            attempt: request.attempt,
            artifact_base: artifact_base.to_string(),
            verdict: verdict.to_owned(),
            counts: TestCounts::default(),
            shards: Vec::new(),
            failures: Vec::new(),
            commit: Some(request.commit.to_owned()),
            tested,
            rerun: Some(RerunSource {
                mode: RerunMode::CarriedForward,
                ..source_link.clone()
            }),
        };
        return publish_summary(&request, &provider_raw, &suite_dir, summary, Vec::new());
    }
    if shard_names.is_empty() {
        return job_level_failure(
            format!("terminal {} suite has no shard directories", request.suite),
            &resolution.jobs,
            &provider_raw,
            &run_context.diagnostic_logs,
        );
    }
    if shard_names != planned_shards || shard_names.len() as u64 != plan.parallelism {
        return job_level_failure(
            format!(
                "planned {} shards ({}) do not match published shards ({})",
                request.suite,
                planned_shards.len(),
                shard_names.len()
            ),
            &resolution.jobs,
            &provider_raw,
            &run_context.diagnostic_logs,
        );
    }
    if plan_table.keys().cloned().collect::<Vec<_>>() != planned_shards {
        return Err(AppError::Integrity(
            "plan.tsv shard identities disagree with planned shard files".to_owned(),
        ));
    }

    let make_fetch = |shard: String| {
        let shard_root = run_root.join(&format!("shard/{shard}/")).unwrap();
        let client = &client;
        let fetch_permits = request.fetch_permits;
        let jobs = &resolution.jobs;
        let diagnostic_logs = &run_context.diagnostic_logs;
        let provider_raw = &provider_raw;
        async move {
            let shard_name = shard.clone();
            let result = async {
                at_fetch_stage(
                    AcquisitionStage::BuildProvenance,
                    classify_pipeline_fetch(
                        fetch_text(
                            client,
                            fetch_permits,
                            shard_root.join("build.read").unwrap(),
                            MAX_INDEX_BYTES,
                            &provider_raw.join(format!("shards/{shard}/build.read")),
                        )
                        .await,
                        jobs,
                        provider_raw,
                        &format!("shard {shard} build provenance"),
                        false,
                        diagnostic_logs,
                    ),
                )?;
                if shard_records_testcases {
                    at_fetch_stage(
                        AcquisitionStage::TestcaseProvenance,
                        classify_pipeline_fetch(
                            fetch_text(
                                client,
                                fetch_permits,
                                shard_root.join("tc.read").unwrap(),
                                MAX_INDEX_BYTES,
                                &provider_raw.join(format!("shards/{shard}/tc.read")),
                            )
                            .await,
                            jobs,
                            provider_raw,
                            &format!("shard {shard} testcase provenance"),
                            false,
                            diagnostic_logs,
                        ),
                    )?;
                }
                if let Some(result_file) = layout.shard_result.file() {
                    at_fetch_stage(
                        AcquisitionStage::WorkflowResult,
                        classify_pipeline_fetch(
                            fetch_text(
                                client,
                                fetch_permits,
                                shard_root.join(result_file).unwrap(),
                                MAX_TEXT_BYTES,
                                &provider_raw.join(format!("shards/{shard}/{result_file}")),
                            )
                            .await,
                            jobs,
                            provider_raw,
                            &format!("shard {shard} workflow result"),
                            true,
                            diagnostic_logs,
                        ),
                    )?;
                }
                at_fetch_stage(
                    AcquisitionStage::ShardCompletion,
                    classify_pipeline_fetch(
                        fetch_text(
                            client,
                            fetch_permits,
                            shard_root.join("shard.done").unwrap(),
                            MAX_INDEX_BYTES,
                            &provider_raw.join(format!("shards/{shard}/shard.done")),
                        )
                        .await,
                        jobs,
                        provider_raw,
                        &format!("shard {shard} completion record"),
                        true,
                        diagnostic_logs,
                    ),
                )?;
                let results_index = at_fetch_stage(
                    AcquisitionStage::TestResultIndex,
                    classify_pipeline_fetch(
                        fetch_text(
                            client,
                            fetch_permits,
                            shard_root.join("test-results/").unwrap(),
                            MAX_INDEX_BYTES,
                            &provider_raw.join(format!("indexes/shard-{shard}-results.html")),
                        )
                        .await,
                        jobs,
                        provider_raw,
                        &format!("shard {shard} test-result index"),
                        true,
                        diagnostic_logs,
                    ),
                )?;
                let junit_names = at_stage(
                    AcquisitionStage::TestResultIndex,
                    directory_entries(&results_index, false),
                )?
                .into_iter()
                .filter(|name| name.ends_with(".xml"))
                .collect::<Vec<_>>();
                if junit_names.is_empty() {
                    return at_stage(
                        AcquisitionStage::Junit,
                        job_level_failure(
                            format!("shard {shard} has no {suite} JUnit XML"),
                            jobs,
                            provider_raw,
                            diagnostic_logs,
                        ),
                    );
                }
                let junit_files = stream::iter(junit_names.into_iter().map(|file| {
                    let url = shard_root.join(&format!("test-results/{file}")).unwrap();
                    let destination = provider_raw.join(format!("shards/{shard}/{file}"));
                    async move {
                        at_fetch_stage(
                            AcquisitionStage::Junit,
                            fetch_text(client, fetch_permits, url, MAX_JUNIT_BYTES, &destination)
                                .await,
                        )?;
                        Ok::<_, ShardFetchError>(file)
                    }
                }))
                .buffered(4)
                .try_collect()
                .await?;
                Ok::<_, ShardFetchError>(FetchedShard {
                    name: shard,
                    root: shard_root,
                    junit_files,
                })
            }
            .await;
            (shard_name, result)
        }
    };
    let mut remaining = shard_names.into_iter();
    let mut in_flight = futures_util::stream::FuturesUnordered::new();
    for _ in 0..request.fetch_concurrency {
        if !request.acquisition.schedule_if_running(suite, || {
            let Some(shard) = remaining.next() else {
                return false;
            };
            in_flight.push(make_fetch(shard));
            true
        })? {
            break;
        }
    }
    let mut fetched_shards = Vec::new();
    let mut fetch_errors = Vec::new();
    while let Some((shard, result)) = in_flight.next().await {
        match result {
            Ok(fetched) => {
                request.acquisition.retained(suite, &shard)?;
                fetched_shards.push(fetched);
            }
            Err(error) => {
                request.acquisition.failed(
                    suite,
                    &shard,
                    error.stage,
                    error.endpoint.as_deref(),
                    error.consumed_bytes,
                    &error.error,
                )?;
                fetch_errors.push((shard, error));
            }
        }
        request.acquisition.schedule_if_running(suite, || {
            let Some(shard) = remaining.next() else {
                return false;
            };
            in_flight.push(make_fetch(shard));
            true
        })?;
    }
    if !fetch_errors.is_empty() {
        fetch_errors.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| left.1.stage.order().cmp(&right.1.stage.order()))
        });
        return Err(fetch_errors.remove(0).1.error);
    }
    if remaining.len() > 0 {
        return Err(AppError::Unavailable(
            "shard acquisition stopped after a mandatory shard in this suite failed".to_owned(),
        ));
    }
    fetched_shards.sort_by(|left, right| left.name.cmp(&right.name));

    let failed_inventory = parse_failed_list(&failed_list)?;
    let failed_inventory_count = failed_inventory.len() as u64;
    let mut inventory_by_shard: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (shard, name) in &failed_inventory {
        if !inventory_by_shard
            .entry(shard.clone())
            .or_default()
            .insert(name.clone())
        {
            return Err(AppError::Integrity(format!(
                "failed-case inventory repeats {shard}/{name}"
            )));
        }
    }
    let mut shards = Vec::new();
    let mut counts = TestCounts::default();
    let mut junit_failures: BTreeMap<(String, String), JunitCase> = BTreeMap::new();
    let mut selected_build: Option<BuildProvenance> = None;
    let mut workflow_passed = 0_u64;
    let mut workflow_failed = 0_u64;
    let mut workflow_skipped = 0_u64;
    let mut binary_records = Vec::new();

    for fetched in fetched_shards {
        let FetchedShard {
            name: shard,
            root: shard_root,
            junit_files,
        } = fetched;
        let build_text = read_bounded_text(
            &provider_raw.join(format!("shards/{shard}/build.read")),
            MAX_INDEX_BYTES,
        )?;
        let build = parse_build_provenance(&build_text)?;
        if !build.sha.eq_ignore_ascii_case(tested_engine) {
            return Err(AppError::Integrity(format!(
                "shard {shard} build SHA {} does not match tested Engine {tested_engine}",
                build.sha
            )));
        }
        if build.run_attempt.is_none() {
            return Err(AppError::Integrity(format!(
                "shard {shard} build provenance has no producing attempt"
            )));
        }
        if selected_build
            .as_ref()
            .is_some_and(|selected| selected != &build)
        {
            return Err(AppError::Integrity(format!(
                "{} shards do not identify one reused build execution",
                request.suite
            )));
        }
        selected_build.get_or_insert_with(|| build.clone());
        // Since the `[checkout]` record, a shard job stops unless its tree is at
        // the plan's revision, and publishes no record of its own.
        if shard_records_testcases {
            let testcases = parse_testcase_provenance(&read_bounded_text(
                &provider_raw.join(format!("shards/{shard}/tc.read")),
                MAX_INDEX_BYTES,
            )?)?;
            if testcases != planned_testcases {
                return Err(AppError::Integrity(format!(
                    "shard {shard} testcase provenance disagrees with the {} plan",
                    request.suite
                )));
            }
        }

        let _results_index = read_bounded_text(
            &provider_raw.join(format!("indexes/shard-{shard}-results.html")),
            MAX_INDEX_BYTES,
        )?;

        let mut junit_shard_counts = WorkflowCounts::default();
        for file in &junit_files {
            let xml = read_bounded_text(
                &provider_raw.join(format!("shards/{shard}/{file}")),
                MAX_JUNIT_BYTES,
            )?;
            for case in parse_junit(&xml)? {
                counts.tests += 1;
                junit_shard_counts.names.insert(case.name.clone());
                if case.failure.is_some() {
                    counts.failures += 1;
                    junit_shard_counts.failed += 1;
                    junit_shard_counts.failed_names.insert(case.name.clone());
                    if junit_failures
                        .insert((shard.clone(), case.name.clone()), case)
                        .is_some()
                    {
                        return Err(AppError::Integrity(format!(
                            "JUnit repeats a failed testcase in shard {shard}"
                        )));
                    }
                } else if case.error.is_some() {
                    counts.errors += 1;
                    junit_shard_counts.failed += 1;
                    junit_shard_counts.failed_names.insert(case.name.clone());
                    if junit_failures
                        .insert((shard.clone(), case.name.clone()), case)
                        .is_some()
                    {
                        return Err(AppError::Integrity(format!(
                            "JUnit repeats an errored testcase in shard {shard}"
                        )));
                    }
                } else if case.skipped {
                    counts.skipped += 1;
                    junit_shard_counts.skipped += 1;
                } else {
                    junit_shard_counts.passed += 1;
                }
            }
        }
        let shard_done = read_bounded_text(
            &provider_raw.join(format!("shards/{shard}/shard.done")),
            MAX_INDEX_BYTES,
        )?;
        let read_workflow_result = |file: &str| {
            read_bounded_text(
                &provider_raw.join(format!("shards/{shard}/{file}")),
                MAX_TEXT_BYTES,
            )
        };
        let shard_counts = match layout.shard_result {
            ShardResult::SummaryInfo => parse_summary_info(&read_workflow_result("summary_info")?)?,
            ShardResult::TestStatus => {
                parse_test_status(&read_workflow_result("test_status.data")?)?
            }
            ShardResult::Junit => WorkflowCounts {
                passed: junit_shard_counts.passed,
                failed: junit_shard_counts.failed,
                skipped: junit_shard_counts.skipped,
                failed_names: BTreeSet::new(),
                names: BTreeSet::new(),
            },
        };
        let assigned =
            match validate_shard_done(&shard_done, &shard, layout.remote_name, shard_counts.failed)
            {
                Ok(assigned) => assigned,
                Err(AppError::JobLevel(message)) => {
                    return job_level_failure(
                        message,
                        &resolution.jobs,
                        &provider_raw,
                        &run_context.diagnostic_logs,
                    );
                }
                Err(error) => return Err(error),
            };
        let planned = plan_table
            .get(&shard)
            .copied()
            .ok_or_else(|| AppError::Integrity(format!("shard {shard} is absent from plan.tsv")))?;
        if assigned != planned {
            return Err(AppError::Integrity(format!(
                "shard {shard} completion says {assigned} assigned but plan.tsv says {planned}"
            )));
        }
        if shard_counts.passed + shard_counts.failed + shard_counts.skipped != planned {
            return job_level_failure(
                format!(
                    "shard {shard} handled {} cases but was assigned {planned}",
                    shard_counts.passed + shard_counts.failed + shard_counts.skipped
                ),
                &resolution.jobs,
                &provider_raw,
                &run_context.diagnostic_logs,
            );
        }
        workflow_passed += shard_counts.passed;
        workflow_failed += shard_counts.failed;
        workflow_skipped += shard_counts.skipped;

        if request.include_binaries && shard_counts.failed > 0 {
            collect_abnormal_shard_binaries(
                &client,
                &shard_root,
                &suite_dir,
                &shard,
                BinaryCollection {
                    per_file_limit: request.max_binary_bytes,
                    total_remaining: request.binary_bytes_remaining,
                    fetch_permits: request.fetch_permits,
                    suite: request.suite.job_name(),
                    consumption: request.binary_consumption,
                    records: &mut binary_records,
                },
            )
            .await?;
        }

        if junit_shard_counts.passed != shard_counts.passed
            || junit_shard_counts.failed != shard_counts.failed
            || junit_shard_counts.skipped != shard_counts.skipped
        {
            return Err(AppError::Integrity(count_disagreement(
                &shard,
                layout.shard_result,
                &shard_counts,
                &junit_shard_counts,
            )));
        }
        let inventory_names = inventory_by_shard.get(&shard).cloned().unwrap_or_default();
        if junit_shard_counts.failed_names != inventory_names {
            return Err(AppError::Integrity(format!(
                "shard {shard} failed-list and JUnit testcase identities disagree"
            )));
        }
        if matches!(layout.shard_result, ShardResult::SummaryInfo)
            && shard_counts.failed_names != inventory_names
        {
            return Err(AppError::Integrity(format!(
                "shard {shard} summary_info and failed-list testcase identities disagree"
            )));
        }
        shards.push(ShardSummary {
            index: shard,
            build,
            testcases: planned_testcases.clone(),
            junit_files,
        });
    }

    let mut failures = Vec::new();
    for (shard, name) in failed_inventory {
        let case = junit_failures
            .remove(&(shard.clone(), name.clone()))
            .ok_or_else(|| {
                AppError::Integrity(format!(
                    "failed-case inventory entry {shard}/{name} has no matching JUnit failure"
                ))
            })?;
        let (result, message) = match (case.failure, case.error) {
            (Some(message), _) => ("failure", message),
            (_, Some(message)) => ("error", message),
            _ => unreachable!("failure map contains only failed or errored cases"),
        };
        let stable_id = stable_test_id(&name);
        if !is_safe_stable_id(&stable_id) {
            return Err(AppError::Integrity(format!(
                "stable id {stable_id:?} for {name} is not a safe path segment"
            )));
        }
        let failure_dir = suite_dir.join("failures").join(&stable_id);
        let message_path = PathBuf::from(format!("failures/{stable_id}/message.txt"));
        let diff = extract_diff(&message).map(|diff| format!("{diff}\n"));
        if diff
            .as_ref()
            .is_some_and(|diff| !is_retained_excerpt(&message, diff.as_bytes()))
        {
            return Err(AppError::Integrity(format!(
                "diff extracted for {name} is not an excerpt of its JUnit message"
            )));
        }
        write_string_immutable(&failure_dir.join("message.txt"), &message)?;
        let diff_path = diff
            .as_ref()
            .map(|_| PathBuf::from(format!("failures/{stable_id}/diff.txt")));
        if let Some(diff) = &diff {
            write_string_immutable(&failure_dir.join("diff.txt"), diff)?;
        }
        let record = FailureRecord {
            stable_id: stable_id.clone(),
            name,
            shard,
            class_name: case.class_name,
            duration_seconds: case.duration_seconds,
            result: result.to_owned(),
            diff_extraction: if diff.is_some() {
                "extracted".to_owned()
            } else {
                "not_available".to_owned()
            },
            message_path,
            diff_path,
        };
        write_json_immutable(
            &failure_dir.join("metadata.json"),
            &FailureMetadata {
                schema_version: 2,
                stable_id: &record.stable_id,
                name: &record.name,
                shard: &record.shard,
                class_name: &record.class_name,
                duration_seconds: record.duration_seconds,
                result: &record.result,
                diff_extraction: &record.diff_extraction,
                message_path: &record.message_path,
                diff_path: &record.diff_path,
            },
        )?;
        failures.push(record);
    }
    if !junit_failures.is_empty() {
        return Err(AppError::Integrity(
            "JUnit reports failures absent from collect/failed.list".to_owned(),
        ));
    }

    let junit_failure_count = counts.failures + counts.errors;
    if junit_failure_count != failed_inventory_count {
        return Err(AppError::Integrity(format!(
            "failed-case inventory has {failed_inventory_count} entries but JUnit has {junit_failure_count} failures"
        )));
    }
    counts.planned = plan.total;
    counts.run = workflow_passed + workflow_failed;
    counts.unrun = plan
        .total
        .saturating_sub(workflow_passed + workflow_failed + workflow_skipped);
    counts.passed = counts
        .tests
        .saturating_sub(counts.failures + counts.errors + counts.skipped);
    if workflow_passed != counts.passed
        || workflow_failed != junit_failure_count
        || workflow_skipped != counts.skipped
        || plan.total != workflow_passed + workflow_failed + workflow_skipped
    {
        return Err(AppError::Integrity(format!(
            "plan, workflow result, and JUnit counts disagree (planned {}, workflow {}/{}/{}, JUnit {}/{}/{})",
            plan.total,
            workflow_passed,
            workflow_failed,
            workflow_skipped,
            counts.passed,
            junit_failure_count,
            counts.skipped
        )));
    }
    let verdict = verdict.trim();
    let status_success = request.ci_state.eq_ignore_ascii_case("success");
    let status_failure = request.ci_state.eq_ignore_ascii_case("failure");
    // Explicit run selection has no attached suite status. The producer verdict
    // and independently reconciled testcase records establish the outcome.
    let unreported = request.ci_state.eq_ignore_ascii_case("unreported");
    let records_agree = (status_success && verdict == "pass" && junit_failure_count == 0)
        || (status_failure && verdict == "fail" && junit_failure_count > 0)
        || (unreported
            && ((verdict == "pass" && junit_failure_count == 0)
                || (verdict == "fail" && junit_failure_count > 0)));
    if !records_agree {
        return Err(AppError::Integrity(format!(
            "suite status {}, verdict {verdict}, and JUnit failure count {junit_failure_count} disagree",
            request.ci_state
        )));
    }

    let summary = SuiteSummary {
        schema_version: summary_version(tested.is_some(), source.is_some()),
        suite: request.suite.job_name().to_owned(),
        ci_state: if unreported {
            if verdict == "pass" {
                "success"
            } else {
                "failure"
            }
            .to_owned()
        } else {
            request.ci_state.to_ascii_lowercase()
        },
        collection_state: "complete".to_owned(),
        run_id: request.run_id,
        attempt: request.attempt,
        artifact_base: artifact_base.to_string(),
        verdict: verdict.to_owned(),
        counts,
        shards,
        failures,
        commit: (tested.is_some() || source.is_some()).then(|| request.commit.to_owned()),
        tested,
        rerun: source.map(|(_, link)| link),
    };
    publish_summary(&request, &provider_raw, &suite_dir, summary, binary_records)
}

/// Acquires the checkout record, and the merge bundle when the plan names
/// another Engine than the selected commit.
async fn fetch_tested_revisions(
    request: &SuiteRequest<'_>,
    client: &Client,
    run_root: &Url,
    plan: &SplitPlan,
    jobs: &[ActionJob],
    diagnostic_logs: &DiagnosticLogs,
    provider_raw: &Path,
) -> Result<TestedRevisions, AppError> {
    let checkout = record_suite_fetch(
        classify_pipeline_fetch(
            fetch_text(
                client,
                request.fetch_permits,
                run_root.join("plan/checkout").unwrap(),
                MAX_INDEX_BYTES,
                &provider_raw.join(CHECKOUT_RECORD),
            )
            .await,
            jobs,
            provider_raw,
            "checkout record",
            false,
            diagnostic_logs,
        ),
        request.acquisition,
        request.suite,
        AcquisitionStage::TestcaseProvenance,
    )?;
    let engine = plan.recorded_engine()?;
    let bundle = if engine == request.commit {
        None
    } else {
        Some(record_suite_fetch(
            fetch_bytes(
                client,
                request.fetch_permits,
                run_root.join("../merge/cubrid.bundle").unwrap(),
                MAX_TEXT_BYTES,
                &provider_raw.join(ENGINE_BUNDLE),
                false,
            )
            .await,
            request.acquisition,
            request.suite,
            AcquisitionStage::BuildProvenance,
        )?)
    };
    TestedRevisions::establish(
        request.commit,
        engine,
        SuiteLayout::for_suite(request.suite).testcase_repository,
        &checkout,
        bundle.as_deref(),
    )
}

const fn summary_version(has_checkout_record: bool, is_rerun: bool) -> u32 {
    match (has_checkout_record, is_rerun) {
        (true, _) => 4,
        (false, true) => 3,
        (false, false) => 2,
    }
}

fn publish_summary(
    request: &SuiteRequest<'_>,
    provider_raw: &Path,
    suite_dir: &Path,
    summary: SuiteSummary,
    binary_records: Vec<BinaryRecord>,
) -> Result<SuiteSummary, AppError> {
    if !request.lineage.is_empty() {
        let current: ActionRun = serde_json::from_slice(&gh_output(&format!(
            "repos/CUBRID/cubrid/actions/runs/{}",
            request.run_id
        ))?)?;
        let pinned: ActionRun = serde_json::from_slice(request.run_json)?;
        if current.id != request.run_id
            || current.run_attempt != request.attempt
            || current.status.as_deref() != Some("completed")
            || current.updated_at != pinned.updated_at
        {
            return Err(AppError::Unavailable(
                "source execution changed while its evidence was being collected".to_owned(),
            ));
        }
    }
    let summary_bytes = serde_json::to_vec_pretty(&summary)?;
    validate_summary_schema(&summary_bytes)?;
    write_raw_index(
        provider_raw,
        request.run_id,
        request.attempt,
        request.suite.job_name(),
        &hex::encode(Sha256::digest(&summary_bytes)),
    )?;
    if request.include_binaries {
        write_json_immutable(
            &suite_dir.join("binary-inventory.json"),
            &BinaryInventory {
                schema_version: 2,
                files: binary_records,
            },
        )?;
    }
    write_json_immutable(&suite_dir.join("summary.json"), &summary)?;
    Ok(summary)
}

fn validate_summary_schema(bytes: &[u8]) -> Result<(), AppError> {
    let value: serde_json::Value = serde_json::from_slice(bytes)?;
    let (name, schema) = match value["schema_version"].as_u64() {
        Some(4) => (
            "suite-summary-v4",
            include_str!("../schema/suite-summary-v4.schema.json"),
        ),
        Some(3) => (
            "suite-summary-v3",
            include_str!("../schema/suite-summary-v3.schema.json"),
        ),
        _ => (
            "suite-summary-v2",
            include_str!("../schema/suite-summary-v2.schema.json"),
        ),
    };
    validate_json_schema(name, schema, bytes)
}

fn rerun_source_run(
    context: &RunContext,
    plan: &SplitPlan,
    raw: &Path,
    suite: &str,
) -> Result<Option<u64>, AppError> {
    let cached_log = collect_job_for_suite(&context.jobs, suite).and_then(|job| {
        context
            .collect_logs
            .lock()
            .ok()
            .and_then(|logs| logs.get(&job.id).cloned())
    });
    let log = if let Some(log) = cached_log {
        String::from_utf8_lossy(&log).into_owned()
    } else if plan.rerun_since.is_some() {
        let job = collect_job_for_suite(&context.jobs, suite).ok_or_else(|| {
            AppError::Unavailable("rerun source requires a collect-job log".to_owned())
        })?;
        let retained = raw.join("github/collect.log");
        if retained.exists() {
            read_bounded_text(&retained, MAX_GITHUB_LOG_BYTES)?
        } else {
            let output = gh_job_log(&format!("repos/CUBRID/cubrid/actions/jobs/{}/logs", job.id))?;
            if let Ok(mut logs) = context.collect_logs.lock() {
                logs.entry(job.id).or_insert_with(|| output.clone());
            }
            let log = sanitize_log(&String::from_utf8_lossy(&output));
            write_string_immutable(&retained, &log)?;
            log
        }
    } else {
        return Ok(None);
    };
    // Read the concrete step environment, not shell commands or rendered Markdown.
    let pattern =
        Regex::new(r"(?m)^(?:[0-9T:.\-]+Z[ \t]+)?[ \t]*RERUN_FROM:[ \t]*([0-9]*)[ \t]*\r?$")
            .expect("valid rerun source regex");
    let mut sources = BTreeSet::new();
    for capture in pattern.captures_iter(&log) {
        if !capture[1].is_empty() {
            let source: u64 = capture[1]
                .parse()
                .map_err(|_| AppError::Malformed("invalid RERUN_FROM run ID".to_owned()))?;
            if source == 0 {
                return Err(AppError::Malformed(
                    "RERUN_FROM must identify a positive run ID".to_owned(),
                ));
            }
            sources.insert(source);
        }
    }
    if sources.len() > 1 {
        return Err(AppError::Integrity(
            "collect-job log has conflicting RERUN_FROM values".to_owned(),
        ));
    }
    let source = sources.into_iter().next();
    if plan.rerun_since.is_some() && source.is_none() {
        return Err(AppError::Unavailable(
            "rerun plan has no concrete RERUN_FROM in the collect-job environment".to_owned(),
        ));
    }
    Ok(source)
}

async fn collect_rerun_source(
    request: &SuiteRequest<'_>,
    source_run: u64,
    raw: &Path,
) -> Result<(SuiteSummary, RerunSource), AppError> {
    if source_run == request.run_id || request.lineage.contains(&source_run) {
        return Err(AppError::Integrity(
            "rerun source lineage is cyclic".to_owned(),
        ));
    }
    let metadata = raw.join("github/rerun-source.json");
    let bytes = if metadata.exists() {
        fs::read(&metadata).map_err(|source| AppError::storage(&metadata, source))?
    } else {
        let bytes = gh_output(&format!("repos/CUBRID/cubrid/actions/runs/{source_run}"))?;
        write_string_immutable(&metadata, &String::from_utf8_lossy(&bytes))?;
        bytes
    };
    // `request.run_json` names the run's live attempt, which is newer than a
    // historical attempt being reused; its own retained metadata is pinned.
    let child_run = read_retained(
        request.evidence_dir,
        &execution_path(request.run_id, request.attempt, request.suite).join("raw/github/run.json"),
    )?;
    let source_attempt = check_rerun_source_run(
        &bytes,
        &child_run,
        source_run,
        (request.run_id, request.attempt),
    )?;
    let mut lineage = request.lineage.to_vec();
    lineage.push(request.run_id);
    let source_context = Mutex::new(None);
    let acquisition = AcquisitionLedger::default();
    let mut binary_bytes_remaining = 0;
    let mut binary_consumption = Vec::new();
    let summary = Box::pin(collect_suite(SuiteRequest {
        suite: request.suite,
        run_id: source_run,
        attempt: source_attempt,
        commit: request.commit,
        ci_state: "unreported",
        artifact_base: request.artifact_base,
        evidence_dir: request.evidence_dir,
        status_snapshot_json: request.status_snapshot_json,
        run_json: &bytes,
        run_context: &source_context,
        lineage: &lineage,
        fetch_permits: request.fetch_permits,
        fetch_concurrency: request.fetch_concurrency,
        acquisition: &acquisition,
        include_binaries: false,
        max_binary_bytes: request.max_binary_bytes,
        binary_bytes_remaining: &mut binary_bytes_remaining,
        binary_consumption: &mut binary_consumption,
    }))
    .await
    .map_err(|error| AppError::RerunSource {
        run_id: source_run,
        attempt: source_attempt,
        source: Box::new(error),
    })?;
    let relative = execution_path(source_run, source_attempt, request.suite).join("summary.json");
    let summary_bytes = fs::read(request.evidence_dir.join(&relative))
        .map_err(|source| AppError::storage(&relative, source))?;
    let plan = parse_split_meta(&read_bounded_text(
        &raw.join("plan/split.meta"),
        MAX_INDEX_BYTES,
    )?)?;
    check_rerun_plan(
        &plan,
        request.evidence_dir,
        &relative,
        &summary,
        request.commit,
    )?;
    Ok((
        summary,
        RerunSource {
            mode: RerunMode::Partial,
            run_id: source_run,
            attempt: source_attempt,
            summary: relative,
            summary_sha256: hex::encode(Sha256::digest(&summary_bytes)),
        },
    ))
}

async fn validate_rerun_source(
    request: &SuiteRequest<'_>,
    source: &RerunSource,
) -> Result<(), AppError> {
    let raw = request
        .evidence_dir
        .join(execution_path(
            request.run_id,
            request.attempt,
            request.suite,
        ))
        .join("raw");
    let (_, expected) = collect_rerun_source(request, source.run_id, &raw).await?;
    if source.attempt != expected.attempt
        || source.summary != expected.summary
        || source.summary_sha256 != expected.summary_sha256
    {
        return Err(AppError::Integrity(
            "stored rerun source reference disagrees with its validated source summary".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn execution_path(run_id: u64, attempt: u64, suite: Suite) -> PathBuf {
    PathBuf::from(format!(
        "providers/github-actions/runs/{run_id}/attempts/{attempt}/{}",
        suite.job_name()
    ))
}

pub(crate) struct RetainedSummary {
    pub summary: SuiteSummary,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct VerifiedRerunSource {
    pub run_id: u64,
    pub attempt: u64,
    pub mode: RerunMode,
    pub path: PathBuf,
}

/// Validates one published suite execution and its rerun lineage from retained
/// files only, applying the same checks that acquisition applies to a source.
pub(crate) fn verify_retained_suite(
    evidence_dir: &Path,
    suite: Suite,
    run_id: u64,
    attempt: u64,
    commit: &str,
    include_binaries: bool,
) -> Result<(SuiteSummary, Vec<VerifiedRerunSource>), AppError> {
    let retained = validate_retained_summary(
        evidence_dir,
        suite,
        run_id,
        attempt,
        commit,
        include_binaries,
    )?;
    let mut sources = Vec::new();
    let mut lineage = vec![run_id];
    let mut child = (run_id, attempt, retained.summary.clone());
    while let Some(link) = child.2.rerun.clone() {
        if lineage.contains(&link.run_id) || lineage.len() >= 32 {
            return Err(AppError::Integrity(
                "rerun source lineage is cyclic or exceeds 32 runs".to_owned(),
            ));
        }
        let source = verify_rerun_link(
            evidence_dir,
            suite,
            (child.0, child.1, &child.2),
            &link,
            commit,
        )
        .map_err(|error| AppError::RerunSource {
            run_id: link.run_id,
            attempt: link.attempt,
            source: Box::new(error),
        })?;
        sources.push(VerifiedRerunSource {
            run_id: link.run_id,
            attempt: link.attempt,
            mode: link.mode.clone(),
            path: link.summary.clone(),
        });
        lineage.push(link.run_id);
        child = (link.run_id, link.attempt, source);
    }
    Ok((retained.summary, sources))
}

fn verify_rerun_link(
    evidence_dir: &Path,
    suite: Suite,
    (child_run, child_attempt, child): (u64, u64, &SuiteSummary),
    link: &RerunSource,
    commit: &str,
) -> Result<SuiteSummary, AppError> {
    if child.commit.as_deref() != Some(commit) {
        return Err(AppError::Integrity(
            "rerun summary does not name the selected Engine commit".to_owned(),
        ));
    }
    let source_execution = execution_path(link.run_id, link.attempt, suite);
    if link.summary != source_execution.join("summary.json") {
        return Err(AppError::Integrity(format!(
            "rerun source path {} is not the derived path for its run, attempt, and suite",
            link.summary.display()
        )));
    }
    let source = validate_retained_summary(
        evidence_dir,
        suite,
        link.run_id,
        link.attempt,
        commit,
        false,
    )?;
    let child_raw = execution_path(child_run, child_attempt, suite).join("raw");
    let source_attempt = check_rerun_source_run(
        &read_retained(evidence_dir, &child_raw.join("github/rerun-source.json"))?,
        &read_retained(evidence_dir, &child_raw.join("github/run.json"))?,
        link.run_id,
        (child_run, child_attempt),
    )?;
    if source.sha256 != link.summary_sha256 || source_attempt != link.attempt {
        return Err(AppError::Integrity(
            "stored rerun source reference disagrees with its validated source summary".to_owned(),
        ));
    }
    let text = |name: &str| retained_text(evidence_dir, &child_raw.join(name));
    let plan = parse_split_meta(&text("plan/split.meta")?)?;
    check_rerun_plan(&plan, evidence_dir, &link.summary, &source.summary, commit)?;
    match link.mode {
        RerunMode::Partial if plan.total > 0 => {}
        RerunMode::CarriedForward if plan.total == 0 => {
            let planned_shards = directory_entries(&text("indexes/planned-shards.html")?, false)?
                .into_iter()
                .filter_map(|name| name.strip_suffix(".list").map(ToOwned::to_owned))
                .collect::<Vec<_>>();
            let plan_table_text = text("plan/plan.tsv")?;
            let plan_table = if plan_table_text.trim().is_empty() {
                BTreeMap::new()
            } else {
                parse_plan_table(&plan_table_text)?
            };
            let verdict = text("collect/verdict")?;
            check_carried_forward(
                &ZeroCaseRerun {
                    plan: &plan,
                    planned_shards: &planned_shards,
                    published_shards: &directory_entries(&text("indexes/shards.html")?, true)?,
                    plan_table: &plan_table,
                    failed_list: &text("collect/failed.list")?,
                    verdict: &verdict,
                },
                &child.ci_state,
                &source.summary,
            )?;
            if child.verdict != verdict.trim()
                || child.ci_state != source.summary.ci_state
                || child.counts != TestCounts::default()
                || !child.shards.is_empty()
                || !child.failures.is_empty()
            {
                return Err(AppError::Integrity(
                    "carried-forward summary disagrees with its zero-case plan or validated source"
                        .to_owned(),
                ));
            }
        }
        _ => {
            return Err(AppError::Integrity(
                "rerun mode disagrees with the retained plan total".to_owned(),
            ));
        }
    }
    Ok(source.summary)
}

/// Requires the source run to have finished before the rerun started, which
/// bounds the source attempt the producer could have read.
fn check_rerun_source_run(
    source_metadata: &[u8],
    child_run: &[u8],
    source_run: u64,
    (child_run_id, child_attempt): (u64, u64),
) -> Result<u64, AppError> {
    let source: ActionRun = serde_json::from_slice(source_metadata)?;
    let current: ActionRun = serde_json::from_slice(child_run)?;
    if current.id != child_run_id || current.run_attempt != child_attempt {
        return Err(AppError::Integrity(
            "rerun execution metadata disagrees with its execution identity".to_owned(),
        ));
    }
    if source.id != source_run || source.run_attempt == 0 {
        return Err(AppError::Integrity(
            "rerun source metadata has inconsistent execution identity".to_owned(),
        ));
    }
    match (source.updated_at, current.created_at) {
        (Some(finished), Some(started))
            if source.status.as_deref() == Some("completed") && finished <= started =>
        {
            Ok(source.run_attempt)
        }
        _ => Err(AppError::Unavailable(format!(
            "source run {source_run} attempt {} is unfinished, was updated after rerun {child_run_id} started, or lacks timestamps; its source attempt cannot be established",
            source.run_attempt
        ))),
    }
}

/// Requires the rerun to test the source's Engine, and to select changed cases
/// since the testcase revision the source tested.
fn check_rerun_plan(
    plan: &SplitPlan,
    evidence_dir: &Path,
    source_path: &Path,
    source: &SuiteSummary,
    commit: &str,
) -> Result<(), AppError> {
    let source_testcases = match &source.tested {
        Some(tested) => Some(tested.testcases.sha.clone()),
        None => parse_split_meta(&retained_text(
            evidence_dir,
            &source_path.with_file_name("raw/plan/split.meta"),
        )?)?
        .testcases
        .map(|testcases| testcases.sha),
    };
    if plan.engine_sha.as_deref() != Some(source.tested_engine(commit))
        || plan.rerun_since.is_none()
        || plan.rerun_since != source_testcases
    {
        return Err(AppError::Integrity(
            "rerun plan Engine SHA or source testcase revision disagrees with the validated source"
                .to_owned(),
        ));
    }
    Ok(())
}

struct ZeroCaseRerun<'a> {
    plan: &'a SplitPlan,
    planned_shards: &'a [String],
    published_shards: &'a [String],
    plan_table: &'a BTreeMap<String, u64>,
    failed_list: &'a str,
    verdict: &'a str,
}

fn check_carried_forward(
    rerun: &ZeroCaseRerun<'_>,
    ci_state: &str,
    source: &SuiteSummary,
) -> Result<(), AppError> {
    if rerun.plan.parallelism != 0
        || !rerun.planned_shards.is_empty()
        || !rerun.published_shards.is_empty()
        || !rerun.plan_table.is_empty()
        || !rerun.failed_list.trim().is_empty()
    {
        return Err(AppError::Integrity(
            "zero-case rerun has shard or failure evidence".to_owned(),
        ));
    }
    if !rerun.plan.carry_forward {
        return Err(AppError::Unavailable("zero-case rerun changed or removed source cases; no carried-forward verdict can be established".to_owned()));
    }
    if rerun.verdict.trim() != source.verdict
        || !(ci_state.eq_ignore_ascii_case("unreported")
            || ci_state.eq_ignore_ascii_case(&source.ci_state))
    {
        return Err(AppError::Integrity(
            "carried-forward status and verdict disagree with the validated source suite"
                .to_owned(),
        ));
    }
    Ok(())
}

async fn collect_abnormal_shard_binaries(
    client: &Client,
    shard_root: &Url,
    suite_dir: &Path,
    shard: &str,
    options: BinaryCollection<'_>,
) -> Result<(), AppError> {
    let BinaryCollection {
        per_file_limit,
        total_remaining,
        fetch_permits,
        suite,
        consumption,
        records,
    } = options;
    let artifacts_root = shard_root.join("artifacts/").map_err(|error| {
        AppError::Malformed(format!("construct abnormal-shard artifact URL: {error}"))
    })?;
    let index = match fetch_text(
        client,
        fetch_permits,
        artifacts_root.clone(),
        MAX_INDEX_BYTES,
        &suite_dir.join(format!("raw/indexes/shard-{shard}-artifacts.html")),
    )
    .await
    {
        Ok(index) => index,
        Err(error) => {
            records.push(BinaryRecord {
                shard: shard.to_owned(),
                name: "*".to_owned(),
                state: "excluded".to_owned(),
                reason: Some(error.error.diagnostic_kind().to_owned()),
                size_bytes: None,
                sha256: None,
            });
            return Ok(());
        }
    };
    for name in directory_entries(&index, false)? {
        let url = artifacts_root
            .join(&name)
            .map_err(|error| AppError::Malformed(format!("construct artifact URL: {error}")))?;
        let _permit = fetch_permits
            .acquire()
            .await
            .map_err(|_| AppError::Remote("fetch concurrency limiter closed".to_owned()))?;
        let response = match client.get(url.clone()).send().await {
            Ok(response) if response.status().is_success() => response,
            Ok(response) => {
                consumption.push(BinaryConsumption {
                    suite: suite.to_owned(),
                    shard: shard.to_owned(),
                    name: name.clone(),
                    consumed_bytes: 0,
                });
                records.push(BinaryRecord {
                    shard: shard.to_owned(),
                    name,
                    state: "excluded".to_owned(),
                    reason: Some(format!("http_{}", response.status().as_u16())),
                    size_bytes: response.content_length(),
                    sha256: None,
                });
                continue;
            }
            Err(_) => {
                consumption.push(BinaryConsumption {
                    suite: suite.to_owned(),
                    shard: shard.to_owned(),
                    name: name.clone(),
                    consumed_bytes: 0,
                });
                records.push(BinaryRecord {
                    shard: shard.to_owned(),
                    name,
                    state: "excluded".to_owned(),
                    reason: Some("remote".to_owned()),
                    size_bytes: None,
                    sha256: None,
                });
                continue;
            }
        };
        let declared = response.content_length();
        let total_is_limiting = *total_remaining <= per_file_limit;
        let allowed = per_file_limit.min(*total_remaining);
        if declared.is_some_and(|size| size > allowed) || allowed == 0 {
            consumption.push(BinaryConsumption {
                suite: suite.to_owned(),
                shard: shard.to_owned(),
                name: name.clone(),
                consumed_bytes: 0,
            });
            records.push(BinaryRecord {
                shard: shard.to_owned(),
                name,
                state: "excluded".to_owned(),
                reason: Some(if allowed == 0 || total_is_limiting {
                    "total_limit".to_owned()
                } else {
                    "per_file_limit".to_owned()
                }),
                size_bytes: declared,
                sha256: None,
            });
            continue;
        }
        let destination = suite_dir.join("binaries").join(shard).join(&name);
        let parent = destination.parent().expect("binary destination has parent");
        fs::create_dir_all(parent).map_err(|source| AppError::storage(parent, source))?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)
            .map_err(|source| AppError::storage(parent, source))?;
        let stream = response.bytes_stream().map_err(std::io::Error::other);
        let mut reader = StreamReader::new(stream).take(allowed);
        let mut size = 0_u64;
        let mut hasher = Sha256::new();
        let mut excluded = None;
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let consumed = match reader.read(&mut buffer).await {
                Ok(consumed) => consumed,
                Err(error) => {
                    consumption.push(BinaryConsumption {
                        suite: suite.to_owned(),
                        shard: shard.to_owned(),
                        name: name.clone(),
                        consumed_bytes: size,
                    });
                    return Err(AppError::Remote(format!("read {url}: {error}")));
                }
            };
            if consumed == 0 {
                break;
            }
            size += consumed as u64;
            *total_remaining -= consumed as u64;
            if let Err(source) = temporary.write_all(&buffer[..consumed]) {
                consumption.push(BinaryConsumption {
                    suite: suite.to_owned(),
                    shard: shard.to_owned(),
                    name: name.clone(),
                    consumed_bytes: size,
                });
                return Err(AppError::storage(temporary.path(), source));
            }
            hasher.update(&buffer[..consumed]);
            if declared.is_none() && size == allowed {
                excluded = Some(if total_is_limiting {
                    "total_limit"
                } else {
                    "per_file_limit"
                });
                break;
            }
        }
        consumption.push(BinaryConsumption {
            suite: suite.to_owned(),
            shard: shard.to_owned(),
            name: name.clone(),
            consumed_bytes: size,
        });
        if let Some(reason) = excluded {
            records.push(BinaryRecord {
                shard: shard.to_owned(),
                name,
                state: "excluded".to_owned(),
                reason: Some(reason.to_owned()),
                size_bytes: declared,
                sha256: None,
            });
            continue;
        }
        temporary
            .as_file()
            .sync_all()
            .map_err(|source| AppError::storage(temporary.path(), source))?;
        let digest = hex::encode(hasher.finalize());
        match temporary.persist_noclobber(&destination) {
            Ok(_) => sync_directory(parent)?,
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                let (existing_size, existing_digest) = file_size_and_sha256(&destination)?;
                if existing_size != size || existing_digest != digest {
                    return Err(AppError::Integrity(format!(
                        "immutable binary already exists with different content: {}",
                        destination.display()
                    )));
                }
            }
            Err(error) => return Err(AppError::storage(&destination, error.error)),
        }
        records.push(BinaryRecord {
            shard: shard.to_owned(),
            name,
            state: "downloaded".to_owned(),
            reason: None,
            size_bytes: Some(size),
            sha256: Some(digest),
        });
    }
    Ok(())
}

struct BinaryCollection<'a> {
    per_file_limit: u64,
    total_remaining: &'a mut u64,
    fetch_permits: &'a Semaphore,
    suite: &'a str,
    consumption: &'a mut Vec<BinaryConsumption>,
    records: &'a mut Vec<BinaryRecord>,
}

struct EvidenceResolution {
    base: Url,
    jobs: Vec<ActionJob>,
}

pub(crate) struct RunContext {
    base: Url,
    jobs: Vec<ActionJob>,
    job_pages: Vec<(String, Vec<u8>)>,
    retain_collect_logs: bool,
    collect_logs: Mutex<BTreeMap<u64, Vec<u8>>>,
    diagnostic_logs: DiagnosticLogs,
}

pub(crate) type RunContextCache = Mutex<Option<Result<Arc<RunContext>, Arc<AppError>>>>;

struct LoadedJobs {
    jobs: Vec<ActionJob>,
    pages: Vec<(String, Vec<u8>)>,
}

fn collect_job_for_suite<'a>(jobs: &'a [ActionJob], suite: &str) -> Option<&'a ActionJob> {
    let prefixed = format!("{suite} / collect");
    jobs.iter().find(|job| job.name == prefixed).or_else(|| {
        jobs.iter()
            .find(|job| suite_job_name(&job.name, suite) == "collect")
    })
}

fn fetch_collect_job_log(
    collect_job: &ActionJob,
    provider_raw: &Path,
) -> Result<Vec<u8>, AppError> {
    let collect_job_id = collect_job.id;
    let logs_endpoint = format!("repos/CUBRID/cubrid/actions/jobs/{collect_job_id}/logs");
    match gh_job_log(&logs_endpoint) {
        Ok(output) => Ok(output),
        Err(error @ AppError::Input(_)) => Err(error),
        Err(error) if job_is_abnormal(collect_job) => {
            write_string_if_absent(
                &provider_raw.join(format!("github/job-{collect_job_id}-log-error.txt")),
                &error.to_string(),
            )?;
            Err(AppError::JobLevel(format!(
                "collect job ended {} and its log is unavailable: {error}",
                collect_job.conclusion.as_deref().unwrap_or("abnormally")
            )))
        }
        Err(error) => Err(error),
    }
}

fn resolve_artifact_base(
    context: &RunContext,
    suite: &str,
    provider_raw: &Path,
) -> Result<EvidenceResolution, AppError> {
    retain_run_context(context, suite, provider_raw)?;
    let diagnostic_jobs = context
        .jobs
        .iter()
        .filter(|job| job_is_relevant_to_suite(job, suite))
        .cloned()
        .collect::<Vec<_>>();
    Ok(EvidenceResolution {
        base: context.base.clone(),
        jobs: diagnostic_jobs,
    })
}

fn load_run_context(
    run_id: u64,
    attempt: u64,
    suite: &str,
    configured: Option<&Url>,
    provider_raw: &Path,
) -> Result<RunContext, AppError> {
    let LoadedJobs {
        jobs,
        pages: job_pages,
    } = load_jobs(run_id)?;
    retain_job_pages(&job_pages, provider_raw)?;
    let selected_jobs = jobs
        .into_iter()
        .filter(|job| job.run_attempt == attempt)
        .collect::<Vec<_>>();
    let diagnostic_jobs = selected_jobs
        .iter()
        .filter(|job| job_is_relevant_to_suite(job, suite))
        .cloned()
        .collect::<Vec<_>>();
    let collect_job = collect_job_for_suite(&selected_jobs, suite)
        .map(Ok)
        .unwrap_or_else(|| {
            retain_abnormal_job_logs(&diagnostic_jobs, provider_raw, &DiagnosticLogs::default())?;
            Err(AppError::JobLevel(format!(
                "Actions run {run_id} attempt {attempt} has no collect job"
            )))
        })?;
    if let Some(configured) = configured {
        return Ok(RunContext {
            base: configured.clone(),
            jobs: selected_jobs,
            job_pages,
            retain_collect_logs: false,
            collect_logs: Mutex::new(BTreeMap::new()),
            diagnostic_logs: DiagnosticLogs::default(),
        });
    }
    let collect_job_id = collect_job.id;
    let output = fetch_collect_job_log(collect_job, provider_raw)?;
    write_string_immutable(
        &provider_raw.join("github/collect.log"),
        &sanitize_log(&String::from_utf8_lossy(&output)),
    )?;
    let log = String::from_utf8(output.clone())
        .map_err(|_| AppError::Remote("collect-job log is not UTF-8".to_owned()))?;
    let capture = Regex::new(r"(?m)ARTIFACT_URL_BASE(?::|=)\s*(https?://[^\s]+)")
        .expect("valid artifact URL regex")
        .captures(&log)
        .and_then(|capture| capture.get(1));
    let Some(capture) = capture else {
        if job_is_abnormal(collect_job) {
            return Err(AppError::JobLevel(format!(
                "collect job ended {} without publishing an evidence-server URL",
                collect_job.conclusion.as_deref().unwrap_or("abnormally")
            )));
        }
        return Err(AppError::Unavailable(
            "collect-job log contains no evidence-server URL".to_owned(),
        ));
    };
    let value = capture.as_str().trim_end_matches([')', ']', ',', ';']);
    let mut url = Url::parse(value).map_err(|error| {
        AppError::Remote(format!("invalid evidence-server URL in log: {error}"))
    })?;
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    let mut collect_logs = BTreeMap::new();
    collect_logs.insert(collect_job_id, output);
    Ok(RunContext {
        base: url,
        jobs: selected_jobs,
        job_pages,
        retain_collect_logs: true,
        collect_logs: Mutex::new(collect_logs),
        diagnostic_logs: DiagnosticLogs::default(),
    })
}

fn retain_run_context(
    context: &RunContext,
    suite: &str,
    provider_raw: &Path,
) -> Result<(), AppError> {
    retain_job_pages(&context.job_pages, provider_raw)?;
    if !context.retain_collect_logs {
        return Ok(());
    }
    let Some(collect_job) = collect_job_for_suite(&context.jobs, suite) else {
        return Ok(());
    };
    let cached = {
        let logs = context
            .collect_logs
            .lock()
            .map_err(|_| AppError::Remote("shared collect log cache lock poisoned".to_owned()))?;
        logs.get(&collect_job.id).cloned()
    };
    let log = match cached {
        Some(log) => log,
        None => {
            let output = fetch_collect_job_log(collect_job, provider_raw)?;
            let mut logs = context.collect_logs.lock().map_err(|_| {
                AppError::Remote("shared collect log cache lock poisoned".to_owned())
            })?;
            logs.entry(collect_job.id)
                .or_insert_with(|| output.clone())
                .clone()
        }
    };
    write_string_immutable(
        &provider_raw.join("github/collect.log"),
        &sanitize_log(&String::from_utf8_lossy(&log)),
    )?;
    Ok(())
}

fn retain_job_pages(job_pages: &[(String, Vec<u8>)], provider_raw: &Path) -> Result<(), AppError> {
    for (name, json) in job_pages {
        write_string_immutable(
            &provider_raw.join("github").join(name),
            &String::from_utf8_lossy(json),
        )?;
    }
    Ok(())
}

/// Page sizes tried, in order, when listing a run's jobs. GitHub's jobs API can
/// persistently return HTTP 502 for large pages of big rerun runs, while smaller
/// pages of the same listing succeed.
const JOB_PAGE_SIZES: [u64; 3] = [100, 50, 25];
const MAX_JOB_RECORDS: u64 = 10_000;

fn load_jobs(run_id: u64) -> Result<LoadedJobs, AppError> {
    load_jobs_with(run_id, gh_output)
}

fn load_jobs_with(
    run_id: u64,
    mut fetch: impl FnMut(&str) -> Result<Vec<u8>, AppError>,
) -> Result<LoadedJobs, AppError> {
    let mut failures = Vec::new();
    for (index, &per_page) in JOB_PAGE_SIZES.iter().enumerate() {
        match load_jobs_paged(run_id, per_page, &mut fetch) {
            Ok(loaded) => return Ok(loaded),
            Err(error @ (AppError::Remote(_) | AppError::Oversized(_)))
                if index + 1 < JOB_PAGE_SIZES.len() =>
            {
                failures.push(format!("per_page={per_page}: {error}"));
            }
            Err(AppError::Remote(message)) if !failures.is_empty() => {
                failures.push(format!("per_page={per_page}: {message}"));
                return Err(AppError::Remote(format!(
                    "Actions job listing for run {run_id} failed at every page size ({})",
                    failures.join("; ")
                )));
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("the last page size always returns")
}

/// Lists every job of a run with one page size, restarting from page 1 so a
/// fallback never mixes page boundaries. Jobs are deduplicated by ID because
/// a listing that changes between page requests can repeat a job.
fn load_jobs_paged(
    run_id: u64,
    per_page: u64,
    fetch: &mut impl FnMut(&str) -> Result<Vec<u8>, AppError>,
) -> Result<LoadedJobs, AppError> {
    let mut all_jobs = Vec::new();
    let mut seen = BTreeSet::new();
    let mut pages = Vec::new();
    let mut page = 1_u64;
    loop {
        let endpoint = format!(
            "repos/CUBRID/cubrid/actions/runs/{run_id}/jobs?filter=all&per_page={per_page}&page={page}"
        );
        let json = fetch(&endpoint)?;
        let name = if page == 1 {
            "jobs.json".to_owned()
        } else {
            format!("jobs-page-{page}.json")
        };
        let response: JobsResponse =
            serde_json::from_slice(&json).map_err(|source| AppError::Json { endpoint, source })?;
        let page_count = response.jobs.len();
        all_jobs.extend(response.jobs.into_iter().filter(|job| seen.insert(job.id)));
        pages.push((name, json));
        let complete = response
            .total_count
            .is_none_or(|total| all_jobs.len() as u64 >= total);
        if complete || page_count == 0 {
            break;
        }
        page += 1;
        if page > MAX_JOB_RECORDS / per_page {
            return Err(AppError::Remote(format!(
                "Actions job listing exceeds {MAX_JOB_RECORDS} records"
            )));
        }
    }
    Ok(LoadedJobs {
        jobs: all_jobs,
        pages,
    })
}

fn classify_pipeline_fetch(
    result: Result<String, FetchFailure>,
    jobs: &[ActionJob],
    provider_raw: &Path,
    stage: &str,
    terminal_required: bool,
    diagnostic_logs: &DiagnosticLogs,
) -> Result<String, FetchFailure> {
    match result {
        Ok(value) => Ok(value),
        Err(mut failure)
            if jobs.iter().any(job_is_abnormal)
                || (terminal_required && matches!(&failure.error, AppError::Unavailable(_))) =>
        {
            if let Err(error) = retain_abnormal_job_logs(jobs, provider_raw, diagnostic_logs) {
                failure.error = error;
                return Err(failure);
            }
            let failed = jobs
                .iter()
                .filter(|job| job_is_abnormal(job))
                .map(|job| {
                    format!(
                        "{} ({})",
                        job.name,
                        job.conclusion.as_deref().unwrap_or("unknown")
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            let context = if failed.is_empty() {
                "the terminal suite published no trustworthy collector output".to_owned()
            } else {
                format!("abnormal Actions jobs: {failed}")
            };
            failure.error = AppError::JobLevel(format!(
                "{stage} is unavailable after {context}; {}",
                failure.error
            ));
            Err(failure)
        }
        Err(failure) => Err(failure),
    }
}

fn job_level_failure<T>(
    message: String,
    jobs: &[ActionJob],
    provider_raw: &Path,
    diagnostic_logs: &DiagnosticLogs,
) -> Result<T, AppError> {
    retain_abnormal_job_logs(jobs, provider_raw, diagnostic_logs)?;
    Err(AppError::JobLevel(message))
}

fn job_is_abnormal(job: &ActionJob) -> bool {
    matches!(
        job.conclusion.as_deref(),
        Some("failure" | "cancelled" | "timed_out" | "action_required" | "startup_failure")
    )
}

fn suite_job_name<'a>(name: &'a str, suite: &str) -> &'a str {
    name.strip_prefix(suite)
        .and_then(|name| name.strip_prefix(" / "))
        .unwrap_or(name)
}

fn job_is_relevant_to_suite(job: &ActionJob, suite: &str) -> bool {
    let name = suite_job_name(&job.name, suite).to_ascii_lowercase();
    let suite = suite.to_ascii_lowercase();
    if name.starts_with(&format!("shard {suite} ")) || name == format!("status {suite}") {
        return true;
    }
    if name == "gate"
        || name == "plan"
        || name.starts_with("plan ")
        || name == "merge"
        || name == "build status"
        || name.starts_with("build (")
    {
        return true;
    }
    name == "collect" && job.conclusion.as_deref() != Some("failure")
}

#[derive(Default)]
struct DiagnosticLogs(Mutex<BTreeMap<u64, DiagnosticLog>>);

enum DiagnosticLog {
    Available(PathBuf),
    Unavailable(String),
}

fn retain_abnormal_job_logs(
    jobs: &[ActionJob],
    provider_raw: &Path,
    diagnostic_logs: &DiagnosticLogs,
) -> Result<(), AppError> {
    let mut cached = diagnostic_logs
        .0
        .lock()
        .map_err(|_| AppError::Remote("shared diagnostic log cache lock poisoned".to_owned()))?;
    for job in jobs.iter().filter(|job| job_is_abnormal(job)) {
        let log_path = provider_raw.join(format!("github/job-{}.log", job.id));
        if log_path.exists() {
            read_bounded_text(&log_path, MAX_GITHUB_LOG_BYTES)?;
            cached
                .entry(job.id)
                .or_insert(DiagnosticLog::Available(log_path));
            continue;
        }
        match cached.get(&job.id) {
            Some(DiagnosticLog::Available(path)) => {
                let log = read_bounded_text(path, MAX_GITHUB_LOG_BYTES)?;
                write_string_immutable(&log_path, &log)?;
            }
            Some(DiagnosticLog::Unavailable(error)) => write_string_if_absent(
                &provider_raw.join(format!("github/job-{}-log-error.txt", job.id)),
                error,
            )?,
            None => {
                let endpoint = format!("repos/CUBRID/cubrid/actions/jobs/{}/logs", job.id);
                match gh_job_log(&endpoint) {
                    Ok(log) => {
                        let log = sanitize_log(&String::from_utf8_lossy(&log));
                        write_string_immutable(&log_path, &log)?;
                        cached.insert(job.id, DiagnosticLog::Available(log_path));
                    }
                    Err(error @ AppError::Input(_)) => return Err(error),
                    Err(error) => {
                        let error = error.to_string();
                        write_string_if_absent(
                            &provider_raw.join(format!("github/job-{}-log-error.txt", job.id)),
                            &error,
                        )?;
                        cached.insert(job.id, DiagnosticLog::Unavailable(error));
                    }
                }
            }
        }
    }
    Ok(())
}

fn sanitize_log(value: &str) -> String {
    let signed_url =
        Regex::new(r"(?i)(https?://[^\s?]+)\?[^\s]+").expect("valid signed URL redaction regex");
    let header = Regex::new(r"(?im)^(\s*(?:authorization|cookie|set-cookie)\s*:\s*).*$")
        .expect("valid credential header redaction regex");
    let assignment = Regex::new(r"(?im)^(\s*[A-Za-z0-9_]*(?:token|secret)[A-Za-z0-9_]*\s*=\s*).*$")
        .expect("valid credential assignment redaction regex");
    let value = signed_url.replace_all(value, "$1?[REDACTED]");
    let value = header.replace_all(&value, "$1[REDACTED]");
    assignment.replace_all(&value, "$1[REDACTED]").into_owned()
}

fn file_size_and_sha256(path: &Path) -> Result<(u64, String), AppError> {
    let mut file = fs::File::open(path).map_err(|source| AppError::storage(path, source))?;
    let mut size = 0_u64;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|source| AppError::storage(path, source))?;
        if read == 0 {
            break;
        }
        size += read as u64;
        hasher.update(&buffer[..read]);
    }
    Ok((size, hex::encode(hasher.finalize())))
}

fn sync_directory(path: &Path) -> Result<(), AppError> {
    fs::File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|source| AppError::storage(path, source))
}

fn validate_artifact_base(url: &Url) -> Result<(), AppError> {
    if !matches!(url.scheme(), "http" | "https")
        || url.cannot_be_a_base()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(AppError::Integrity(
            "evidence-server URL is not a credential-free HTTP base URL".to_owned(),
        ));
    }
    Ok(())
}

fn gh_output(endpoint: &str) -> Result<Vec<u8>, AppError> {
    bounded_gh_output(&["api", endpoint], endpoint, MAX_GITHUB_JSON_BYTES)
}

fn gh_job_log(endpoint: &str) -> Result<Vec<u8>, AppError> {
    bounded_gh_output(
        &["api", "--allow-escape-sequences", endpoint],
        endpoint,
        MAX_GITHUB_LOG_BYTES,
    )
}

fn bounded_gh_output(args: &[&str], endpoint: &str, limit: usize) -> Result<Vec<u8>, AppError> {
    let timeout_text = match std::env::var("CUBRID_CI_GH_TIMEOUT") {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => "120s".to_owned(),
        Err(error) => {
            return Err(AppError::Input(format!(
                "invalid CUBRID_CI_GH_TIMEOUT: {error}"
            )));
        }
    };
    let timeout = humantime::parse_duration(&timeout_text)
        .map_err(|error| AppError::Input(format!("invalid CUBRID_CI_GH_TIMEOUT: {error}")))?;
    let deadline = Instant::now()
        .checked_add(timeout)
        .filter(|_| !timeout.is_zero())
        .ok_or_else(|| {
            AppError::Input(
                "CUBRID_CI_GH_TIMEOUT must be a positive, representable duration".to_owned(),
            )
        })?;
    let mut child = Command::new("gh")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|error| AppError::Remote(format!("failed to execute gh: {error}")))?;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let result = (|| {
        let flags = unsafe { libc::fcntl(stdout.as_raw_fd(), libc::F_GETFL) };
        if flags == -1
            || unsafe { libc::fcntl(stdout.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) }
                == -1
        {
            return Err(AppError::Remote(format!(
                "configure gh output for {endpoint}: {}",
                std::io::Error::last_os_error()
            )));
        }
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 64 * 1024];
        let mut eof = false;
        let mut status = None;
        loop {
            if Instant::now() >= deadline {
                return Err(AppError::Remote(format!(
                    "gh output for {endpoint} timed out after {timeout_text}"
                )));
            }
            let mut read_progress = false;
            if !eof {
                let count = buffer.len().min(limit + 1 - bytes.len());
                match stdout.read(&mut buffer[..count]) {
                    Ok(0) => eof = true,
                    Ok(n) => {
                        read_progress = true;
                        bytes.extend_from_slice(&buffer[..n]);
                        if bytes.len() > limit {
                            return Err(AppError::Oversized(format!(
                                "gh output for {endpoint} exceeds the {limit}-byte limit"
                            )));
                        }
                    }
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            || error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        return Err(AppError::Remote(format!(
                            "read gh output for {endpoint}: {error}"
                        )));
                    }
                }
            }
            if status.is_none() {
                status = child
                    .try_wait()
                    .map_err(|error| AppError::Remote(format!("wait for gh: {error}")))?;
            }
            if let Some(status) = status {
                if !status.success() {
                    return Err(AppError::Remote(format!(
                        "gh api failed for {endpoint} with {status}"
                    )));
                }
                if eof {
                    return Ok(bytes);
                }
            }
            if !read_progress {
                std::thread::sleep(
                    Duration::from_millis(10)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
        }
    })();
    drop(stdout);
    if let Err(original) = result {
        // gh is the leader of a new process group, so descendants holding stdout are stopped too.
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
        let _ = child.kill();
        let cleanup_deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return Err(original),
                Err(error) => {
                    return Err(AppError::Remote(format!(
                        "{original}; failed to reap gh process {}: {error}",
                        child.id()
                    )));
                }
                Ok(None) if Instant::now() >= cleanup_deadline => {
                    return Err(AppError::Remote(format!(
                        "{original}; failed to reap gh process {} within 1s",
                        child.id()
                    )));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    result
}

async fn fetch_text(
    client: &Client,
    fetch_permits: &Semaphore,
    url: Url,
    limit: usize,
    destination: &Path,
) -> Result<String, FetchFailure> {
    let bytes = fetch_bytes(client, fetch_permits, url.clone(), limit, destination, true).await?;
    String::from_utf8(bytes).map_err(|_| {
        FetchFailure::new(
            &url,
            0,
            AppError::Malformed(format!("GET {url} is not UTF-8 text")),
        )
    })
}

/// Retains one response body with its receipt, or rereads a retained one.
/// `text` refuses a body that is not UTF-8 before it is retained.
async fn fetch_bytes(
    client: &Client,
    fetch_permits: &Semaphore,
    url: Url,
    limit: usize,
    destination: &Path,
    text: bool,
) -> Result<Vec<u8>, FetchFailure> {
    if destination.exists() {
        return read_verified(destination, limit)
            .map_err(|error| FetchFailure::new(&url, 0, error));
    }
    let _permit = fetch_permits.acquire().await.map_err(|_| {
        FetchFailure::new(
            &url,
            0,
            AppError::Remote("fetch concurrency limiter closed".to_owned()),
        )
    })?;
    let response = client.get(url.clone()).send().await.map_err(|error| {
        FetchFailure::new(&url, 0, AppError::Remote(format!("GET {url}: {error}")))
    })?;
    if !response.status().is_success() {
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(FetchFailure::new(
                &url,
                0,
                AppError::Unavailable(format!("GET {url} returned 404")),
            ));
        }
        if response.status() == reqwest::StatusCode::GONE {
            return Err(FetchFailure::new(
                &url,
                0,
                AppError::Expired(format!("GET {url} returned 410")),
            ));
        }
        return Err(FetchFailure::new(
            &url,
            0,
            AppError::Remote(format!("GET {url} returned {}", response.status())),
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(FetchFailure::new(
            &url,
            0,
            AppError::Oversized(format!("GET {url} exceeds the {limit}-byte text limit")),
        ));
    }
    let parent = destination.parent().ok_or_else(|| {
        FetchFailure::new(
            &url,
            0,
            AppError::Input(format!(
                "output path has no parent: {}",
                destination.display()
            )),
        )
    })?;
    fs::create_dir_all(parent)
        .map_err(|source| FetchFailure::new(&url, 0, AppError::storage(parent, source)))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|source| FetchFailure::new(&url, 0, AppError::storage(parent, source)))?;
    let mut size = 0_usize;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            FetchFailure::new(
                &url,
                size as u64,
                AppError::Remote(format!("read {url}: {error}")),
            )
        })?;
        let consumed = size.saturating_add(chunk.len());
        if size.saturating_add(chunk.len()) > limit {
            return Err(FetchFailure::new(
                &url,
                consumed as u64,
                AppError::Oversized(format!("GET {url} exceeds the {limit}-byte text limit")),
            ));
        }
        temporary.write_all(&chunk).map_err(|source| {
            FetchFailure::new(
                &url,
                consumed as u64,
                AppError::storage(temporary.path(), source),
            )
        })?;
        size = consumed;
    }
    temporary.as_file().sync_all().map_err(|source| {
        FetchFailure::new(
            &url,
            size as u64,
            AppError::storage(temporary.path(), source),
        )
    })?;
    let bytes = fs::read(temporary.path()).map_err(|source| {
        FetchFailure::new(
            &url,
            size as u64,
            AppError::storage(temporary.path(), source),
        )
    })?;
    if text && std::str::from_utf8(&bytes).is_err() {
        return Err(FetchFailure::new(
            &url,
            size as u64,
            AppError::Malformed(format!("GET {url} is not UTF-8 text")),
        ));
    }
    write_text_receipt(destination, &bytes)
        .map_err(|error| FetchFailure::new(&url, size as u64, error))?;
    match temporary.persist_noclobber(destination) {
        Ok(_) => {
            sync_directory(parent).map_err(|error| FetchFailure::new(&url, size as u64, error))?
        }
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = read_bounded(destination, limit)
                .map_err(|error| FetchFailure::new(&url, size as u64, error))?;
            if existing != bytes {
                return Err(FetchFailure::new(
                    &url,
                    size as u64,
                    AppError::Integrity(format!(
                        "immutable evidence already exists with different content: {}",
                        destination.display()
                    )),
                ));
            }
        }
        Err(error) => {
            return Err(FetchFailure::new(
                &url,
                size as u64,
                AppError::storage(destination, error.error),
            ));
        }
    }
    Ok(bytes)
}

fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, AppError> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take((limit + 1) as u64).read_to_end(&mut bytes))
        .map_err(|source| AppError::storage(path, source))?;
    if bytes.len() > limit {
        return Err(AppError::Integrity(format!(
            "retained evidence exceeds its {limit}-byte limit: {}",
            path.display()
        )));
    }
    Ok(bytes)
}

fn read_bounded_text(path: &Path, limit: usize) -> Result<String, AppError> {
    String::from_utf8(read_bounded(path, limit)?).map_err(|_| {
        AppError::Integrity(format!(
            "retained evidence is not UTF-8 text: {}",
            path.display()
        ))
    })
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TextEvidenceReceipt {
    schema_version: u32,
    file_name: String,
    size_bytes: u64,
    sha256: String,
}

fn text_receipt_path(destination: &Path) -> Result<PathBuf, AppError> {
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            AppError::Input(format!(
                "raw evidence path has no UTF-8 file name: {}",
                destination.display()
            ))
        })?;
    let receipt_name = format!("{}.json", hex::encode(Sha256::digest(file_name.as_bytes())));
    Ok(destination
        .parent()
        .expect("raw evidence destination has a parent")
        .join(".cubrid-ci-receipts")
        .join(receipt_name))
}

fn write_text_receipt(destination: &Path, bytes: &[u8]) -> Result<(), AppError> {
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            AppError::Input(format!(
                "raw evidence path has no UTF-8 file name: {}",
                destination.display()
            ))
        })?;
    write_json_immutable(
        &text_receipt_path(destination)?,
        &TextEvidenceReceipt {
            schema_version: 1,
            file_name: file_name.to_owned(),
            size_bytes: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(bytes)),
        },
    )
}

fn read_verified(path: &Path, limit: usize) -> Result<Vec<u8>, AppError> {
    let bytes = read_bounded(path, limit)?;
    let receipt_path = text_receipt_path(path)?;
    let receipt_bytes = fs::read(&receipt_path).map_err(|error| {
        AppError::Integrity(format!(
            "read retained raw evidence receipt {}: {error}",
            receipt_path.display()
        ))
    })?;
    let receipt: TextEvidenceReceipt = serde_json::from_slice(&receipt_bytes).map_err(|error| {
        AppError::Integrity(format!(
            "parse retained raw evidence receipt {}: {error}",
            receipt_path.display()
        ))
    })?;
    let file_name = path.file_name().and_then(|name| name.to_str());
    if receipt.schema_version != 1
        || Some(receipt.file_name.as_str()) != file_name
        || receipt.size_bytes != bytes.len() as u64
        || receipt.sha256 != hex::encode(Sha256::digest(&bytes))
    {
        return Err(AppError::Integrity(format!(
            "retained raw evidence disagrees with its receipt: {}",
            path.display()
        )));
    }
    Ok(bytes)
}

fn directory_entries(html: &str, directories: bool) -> Result<Vec<String>, AppError> {
    let href = Regex::new(r#"(?i)href\s*=\s*["']([^"']+)["']"#).expect("valid href regex");
    let mut entries = Vec::new();
    for value in href
        .captures_iter(html)
        .filter_map(|capture| capture.get(1).map(|value| value.as_str()))
    {
        if matches!(value, "../" | ".." | "./" | ".") {
            continue;
        }
        let value = value.trim_end_matches('/');
        if value.is_empty() {
            continue;
        }
        if value.contains(['/', '\\', '%', '?', '#']) {
            return Err(AppError::Malformed(format!(
                "directory index contains unsafe entry {value:?}"
            )));
        }
        if directories && !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(AppError::Malformed(format!(
                "directory index contains non-shard entry {value:?}"
            )));
        }
        if !directories
            && !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        {
            return Err(AppError::Malformed(format!(
                "directory index contains unsafe filename {value:?}"
            )));
        }
        entries.push(value.to_owned());
    }
    entries.sort();
    entries.dedup();
    if entries.len() > 10_000 {
        return Err(AppError::Malformed(
            "evidence-server directory index has too many entries".to_owned(),
        ));
    }
    Ok(entries)
}

fn parse_key_values(value: &str) -> Result<BTreeMap<&str, &str>, AppError> {
    let mut fields = BTreeMap::new();
    for (index, line) in value.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let (name, field_value) = line
            .split_once('=')
            .ok_or_else(|| AppError::Malformed(format!("malformed key-value row {}", index + 1)))?;
        if name.is_empty() || fields.insert(name, field_value).is_some() {
            return Err(AppError::Malformed(format!(
                "duplicate or empty key on row {}",
                index + 1
            )));
        }
    }
    Ok(fields)
}

fn parse_build_provenance(value: &str) -> Result<BuildProvenance, AppError> {
    let fields = parse_key_values(value)?;
    let required = |name| {
        fields.get(name).copied().ok_or_else(|| {
            AppError::Malformed(format!("build.read is missing required field {name}"))
        })
    };
    Ok(BuildProvenance {
        sha: required("sha")?.to_owned(),
        mode: fields.get("mode").map(|value| (*value).to_owned()),
        namespace: fields.get("ns").map(|value| (*value).to_owned()),
        run_id: required("run_id")?
            .parse()
            .map_err(|_| AppError::Malformed("build.read has invalid run_id".to_owned()))?,
        run_attempt: fields
            .get("run_attempt")
            .map(|value| value.parse())
            .transpose()
            .map_err(|_| AppError::Malformed("build.read has invalid run_attempt".to_owned()))?,
    })
}

fn parse_testcase_provenance(value: &str) -> Result<TestcaseProvenance, AppError> {
    let fields = parse_key_values(value)?;
    let sha = fields
        .get("tc_sha")
        .filter(|value| is_object_id(value))
        .ok_or_else(|| AppError::Malformed("tc.read has no valid tc_sha".to_owned()))?;
    let branch = fields
        .get("tc_branch")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AppError::Malformed("tc.read has no tc_branch".to_owned()))?;
    Ok(TestcaseProvenance {
        sha: (*sha).to_owned(),
        branch: (*branch).to_owned(),
    })
}

fn parse_failed_list(value: &str) -> Result<Vec<(String, String)>, AppError> {
    value
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let (shard, name) = line.split_once('\t').ok_or_else(|| {
                AppError::Malformed("collect/failed.list has a malformed row".to_owned())
            })?;
            if shard.bytes().all(|byte| byte.is_ascii_digit()) && !name.is_empty() {
                Ok((shard.to_owned(), name.to_owned()))
            } else {
                Err(AppError::Malformed(
                    "collect/failed.list has an invalid shard or testcase".to_owned(),
                ))
            }
        })
        .collect()
}

const CHECKOUT_RECORD: &str = "plan/checkout";
const ENGINE_BUNDLE: &str = "merge/cubrid.bundle";

#[derive(Debug)]
struct SplitPlan {
    total: u64,
    parallelism: u64,
    /// Recorded here until the workflow moved it to `plan/checkout`.
    testcases: Option<TestcaseProvenance>,
    engine_sha: Option<String>,
    rerun_since: Option<String>,
    carry_forward: bool,
}

impl SplitPlan {
    /// The Engine commit that a plan with a checkout record must name.
    fn recorded_engine(&self) -> Result<&str, AppError> {
        self.engine_sha
            .as_deref()
            .filter(|sha| is_object_id(sha))
            .ok_or_else(|| AppError::Malformed("split.meta has no valid sha".to_owned()))
    }
}

impl TestcaseProvenance {
    fn planned(tested: &TestedRevisions) -> Self {
        Self {
            sha: tested.testcases.sha.clone(),
            branch: tested.testcases.source.clone(),
        }
    }
}

fn is_object_id(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn parse_split_meta(value: &str) -> Result<SplitPlan, AppError> {
    let fields = parse_key_values(value)?;
    let field = |name| {
        fields
            .get(name)
            .map(|value| value.trim_matches('\''))
            .ok_or_else(|| AppError::Malformed(format!("split.meta is missing {name}")))
    };
    let total = field("total")?
        .parse()
        .map_err(|_| AppError::Malformed("split.meta has invalid total".to_owned()))?;
    let parallelism = field("par")?
        .parse()
        .map_err(|_| AppError::Malformed("split.meta has invalid par".to_owned()))?;
    let testcases = if fields.contains_key("tc_sha") || fields.contains_key("tc_branch") {
        let (sha, branch) = (field("tc_sha")?, field("tc_branch")?);
        if !is_object_id(sha) {
            return Err(AppError::Malformed(
                "split.meta has invalid tc_sha".to_owned(),
            ));
        }
        if branch.is_empty() {
            return Err(AppError::Malformed(
                "split.meta has empty tc_branch".to_owned(),
            ));
        }
        Some(TestcaseProvenance {
            sha: sha.to_owned(),
            branch: branch.to_owned(),
        })
    } else {
        None
    };
    Ok(SplitPlan {
        total,
        parallelism,
        testcases,
        engine_sha: fields
            .get("sha")
            .map(|value| value.trim_matches('\'').to_owned()),
        rerun_since: fields
            .get("rerun_since")
            .map(|value| value.trim_matches('\''))
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned),
        carry_forward: [
            "rerun_unrun",
            "rerun_short",
            "rerun_gone",
            "rerun_failed",
            "rerun_changed",
        ]
        .iter()
        .all(|name| fields.get(name).is_some_and(|value| *value == "0")),
    })
}

#[derive(Debug, Default)]
struct WorkflowCounts {
    passed: u64,
    failed: u64,
    skipped: u64,
    failed_names: BTreeSet<String>,
    names: BTreeSet<String>,
}

impl WorkflowCounts {
    fn triple(&self) -> String {
        format!("{}/{}/{}", self.passed, self.failed, self.skipped)
    }
}

fn count_disagreement(
    shard: &str,
    source: ShardResult,
    workflow: &WorkflowCounts,
    junit: &WorkflowCounts,
) -> String {
    let source = source.file().unwrap_or("workflow result");
    let counts = format!(
        "({source} {}, JUnit {} passed/failed/skipped)",
        workflow.triple(),
        junit.triple()
    );
    if workflow.names.is_empty() {
        return format!("shard {shard} {source} and JUnit counts disagree {counts}");
    }
    let omitted = workflow.names.difference(&junit.names).collect::<Vec<_>>();
    let unexpected = junit.names.difference(&workflow.names).collect::<Vec<_>>();
    let mut claims = Vec::new();
    let mut listings = Vec::new();
    if !omitted.is_empty() {
        claims.push(format!(
            "JUnit omits {} that {source} reports",
            testcase_count(omitted.len())
        ));
        listings.push(testcase_list(&omitted));
    }
    if !unexpected.is_empty() {
        claims.push(format!(
            "{source} omits {} that JUnit reports",
            testcase_count(unexpected.len())
        ));
        listings.push(testcase_list(&unexpected));
    }
    if claims.is_empty() {
        return format!("shard {shard} {source} and JUnit verdicts disagree {counts}");
    }
    format!(
        "shard {shard} {} {counts}: {}",
        claims.join("; "),
        listings.join("; ")
    )
}

fn testcase_count(count: usize) -> String {
    if count == 1 {
        "1 testcase".to_owned()
    } else {
        format!("{count} testcases")
    }
}

fn testcase_list(names: &[&String]) -> String {
    const SHOWN: usize = 20;
    let mut listed = names
        .iter()
        .take(SHOWN)
        .map(|name| name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > SHOWN {
        listed.push_str(&format!(", and {} more", names.len() - SHOWN));
    }
    listed
}

fn parse_plan_table(value: &str) -> Result<BTreeMap<String, u64>, AppError> {
    let mut plan = BTreeMap::new();
    for (index, line) in value.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let fields = line.split('\t').collect::<Vec<_>>();
        if fields.len() < 2
            || fields[0].is_empty()
            || !fields[0].bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(AppError::Malformed(format!(
                "plan.tsv has a malformed row {}",
                index + 1
            )));
        }
        let count = fields[1].parse().map_err(|_| {
            AppError::Malformed(format!(
                "plan.tsv has an invalid count on row {}",
                index + 1
            ))
        })?;
        if plan.insert(fields[0].to_owned(), count).is_some() {
            return Err(AppError::Malformed(format!(
                "plan.tsv repeats shard {}",
                fields[0]
            )));
        }
    }
    if plan.is_empty() {
        return Err(AppError::Malformed("plan.tsv is empty".to_owned()));
    }
    Ok(plan)
}

fn parse_summary_info(value: &str) -> Result<WorkflowCounts, AppError> {
    let verdict = Regex::new(r":(ok|nok)?[[:space:]]+[0-9]+ms$").expect("valid verdict regex");
    let mut counts = WorkflowCounts::default();
    for line in value.lines().filter(|line| !line.trim().is_empty()) {
        let Some(capture) = verdict.captures(line) else {
            continue;
        };
        let raw_name = &line[..capture.get(0).expect("whole regex capture").start()];
        let name = raw_name
            .split_once("/cubrid-testcases/")
            .map_or(raw_name, |(_, relative)| relative);
        counts.names.insert(name.to_owned());
        match capture.get(1).map(|value| value.as_str()) {
            Some("ok") => counts.passed += 1,
            Some("nok") => {
                counts.failed += 1;
                if !counts.failed_names.insert(name.to_owned()) {
                    return Err(AppError::Integrity(format!(
                        "summary_info repeats failed testcase {name}"
                    )));
                }
            }
            None => counts.skipped += 1,
            _ => unreachable!("verdict regex has only ok and nok alternatives"),
        }
    }
    if counts.passed + counts.failed + counts.skipped == 0 {
        return Err(AppError::Malformed(
            "summary_info contains no testcase verdict rows".to_owned(),
        ));
    }
    Ok(counts)
}

fn parse_test_status(value: &str) -> Result<WorkflowCounts, AppError> {
    let properties = value
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            !line.starts_with('#') && !line.starts_with('!')
        })
        .collect::<Vec<_>>()
        .join("\n");
    let fields = parse_key_values(&properties)?;
    let count = |name| {
        fields
            .get(name)
            .ok_or_else(|| AppError::Malformed(format!("test_status.data is missing {name}")))?
            .parse::<u64>()
            .map_err(|_| AppError::Malformed(format!("test_status.data has invalid {name}")))
    };
    let executed = count("total_executed_case_count")?;
    let counts = WorkflowCounts {
        passed: count("total_success_case_count")?,
        failed: count("total_fail_case_count")?,
        skipped: count("total_skip_case_count")?,
        failed_names: BTreeSet::new(),
        names: BTreeSet::new(),
    };
    if executed != counts.passed + counts.failed {
        return Err(AppError::Integrity(
            "test_status.data executed count disagrees with success and failure counts".to_owned(),
        ));
    }
    Ok(counts)
}

fn validate_shard_done(
    value: &str,
    expected_index: &str,
    expected_suite: &str,
    failed_cases: u64,
) -> Result<u64, AppError> {
    let fields = parse_key_values(value)?;
    if fields.get("suite") != Some(&expected_suite) || fields.get("idx") != Some(&expected_index) {
        return Err(AppError::Integrity(format!(
            "shard {expected_index} completion record has inconsistent identity"
        )));
    }
    let (status_field, status) = match (fields.get("test_rc"), fields.get("ctp_rc")) {
        (Some(test_rc), Some(ctp_rc)) if test_rc != ctp_rc => {
            return Err(AppError::Integrity(format!(
                "shard {expected_index} has conflicting test_rc and ctp_rc"
            )));
        }
        (Some(status), _) => ("test_rc", *status),
        (None, Some(status)) => ("ctp_rc", *status),
        (None, None) => {
            return Err(AppError::JobLevel(format!(
                "shard {expected_index} has no test_rc or ctp_rc"
            )));
        }
    };
    let exit_code = status.parse::<u8>().map_err(|_| {
        AppError::Malformed(format!("shard {expected_index} has invalid {status_field}"))
    })?;
    // The workflow records the test command's exit, including 1 for failed cases.
    // Counts, JUnit, and the failed-case inventory must still reconcile below.
    if exit_code > 1 || (exit_code == 1 && failed_cases == 0) {
        return Err(AppError::JobLevel(format!(
            "shard {expected_index} exited abnormally with {status_field}={status}"
        )));
    }
    fields
        .get("assigned")
        .ok_or_else(|| AppError::Malformed("shard.done is missing assigned".to_owned()))?
        .parse()
        .map_err(|_| AppError::Malformed("shard.done has invalid assigned".to_owned()))
}

#[derive(Debug, Serialize, Deserialize)]
struct RawEvidenceIndex {
    schema_version: u32,
    run_id: u64,
    attempt: u64,
    suite: String,
    summary_sha256: String,
    files: Vec<RawFileRecord>,
}

#[derive(Debug, Serialize, Deserialize)]
struct RawFileRecord {
    path: PathBuf,
    size_bytes: u64,
    sha256: String,
}

fn write_raw_index(
    raw_dir: &Path,
    run_id: u64,
    attempt: u64,
    suite: &str,
    summary_sha256: &str,
) -> Result<(), AppError> {
    let mut files = Vec::new();
    for entry in WalkDir::new(raw_dir) {
        let entry = entry.map_err(|error| {
            AppError::Remote(format!(
                "enumerate raw evidence {}: {error}",
                raw_dir.display()
            ))
        })?;
        if !entry.file_type().is_file() || entry.path() == raw_dir.join("index.json") {
            continue;
        }
        let bytes =
            fs::read(entry.path()).map_err(|source| AppError::storage(entry.path(), source))?;
        let path = entry
            .path()
            .strip_prefix(raw_dir)
            .map_err(|error| AppError::Integrity(format!("derive raw evidence path: {error}")))?
            .to_owned();
        files.push(RawFileRecord {
            path,
            size_bytes: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(&bytes)),
        });
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    write_json_immutable(
        &raw_dir.join("index.json"),
        &RawEvidenceIndex {
            schema_version: 2,
            run_id,
            attempt,
            suite: suite.to_owned(),
            summary_sha256: summary_sha256.to_owned(),
            files,
        },
    )
}

pub(crate) fn validate_retained_summary(
    evidence_dir: &Path,
    suite: Suite,
    run_id: u64,
    attempt: u64,
    commit: &str,
    include_binaries: bool,
) -> Result<RetainedSummary, AppError> {
    let execution = execution_path(run_id, attempt, suite);
    let summary_path = evidence_dir.join(&execution).join("summary.json");
    if !evidence_dir
        .join(&execution)
        .join("raw/index.json")
        .exists()
    {
        return Err(AppError::Integrity(format!(
            "stored summary has no raw evidence index: {}",
            summary_path.display()
        )));
    }
    let indexed_digest = validate_raw_index(
        evidence_dir,
        &execution.join("raw"),
        run_id,
        attempt,
        suite.job_name(),
    )?;
    let bytes = read_retained(evidence_dir, &execution.join("summary.json"))?;
    validate_summary_schema(&bytes)?;
    let sha256 = hex::encode(Sha256::digest(&bytes));
    if indexed_digest != sha256 {
        return Err(AppError::Integrity(format!(
            "stored summary digest disagrees with the raw evidence index: {}",
            summary_path.display()
        )));
    }
    let summary: SuiteSummary =
        serde_json::from_slice(&bytes).map_err(|source| AppError::Json {
            endpoint: summary_path.display().to_string(),
            source,
        })?;
    if summary.run_id != run_id
        || summary.attempt != attempt
        || summary.suite != suite.job_name()
        || summary
            .commit
            .as_deref()
            .is_some_and(|summary_commit| summary_commit != commit)
        || summary.shards.iter().any(|shard| {
            !shard
                .build
                .sha
                .eq_ignore_ascii_case(summary.tested_engine(commit))
        })
    {
        return Err(AppError::Integrity(format!(
            "stored immutable summary does not match {suite} run {run_id} attempt {attempt}"
        )));
    }
    check_tested_revisions(evidence_dir, &execution, suite, commit, &summary)?;
    check_summary_counts(&summary)?;
    check_outcome(&summary)?;
    check_failure_files(evidence_dir, &execution, &summary)?;
    if include_binaries {
        validate_binary_inventory(evidence_dir, &execution)?;
    }
    Ok(RetainedSummary { summary, sha256 })
}

/// Proves the recorded revisions again from the retained checkout record and
/// merge bundle. Earlier layouts record none: their Engine is the commit itself.
fn check_tested_revisions(
    evidence_dir: &Path,
    execution: &Path,
    suite: Suite,
    commit: &str,
    summary: &SuiteSummary,
) -> Result<(), AppError> {
    let Some(recorded) = &summary.tested else {
        return Ok(());
    };
    let raw = execution.join("raw");
    let plan = parse_split_meta(&retained_text(evidence_dir, &raw.join("plan/split.meta"))?)?;
    let engine = plan.recorded_engine()?;
    let bundle = (engine != commit)
        .then(|| read_retained(evidence_dir, &raw.join(ENGINE_BUNDLE)))
        .transpose()?;
    let established = TestedRevisions::establish(
        commit,
        engine,
        SuiteLayout::for_suite(suite).testcase_repository,
        &retained_text(evidence_dir, &raw.join(CHECKOUT_RECORD))?,
        bundle.as_deref(),
    )?;
    let testcases = TestcaseProvenance::planned(&established);
    if *recorded != established
        || summary
            .shards
            .iter()
            .any(|shard| shard.testcases != testcases)
    {
        return Err(AppError::Integrity(format!(
            "stored summary revisions disagree with the retained checkout record for {suite} run {} attempt {}",
            summary.run_id, summary.attempt
        )));
    }
    Ok(())
}

fn check_summary_counts(summary: &SuiteSummary) -> Result<(), AppError> {
    let counts = &summary.counts;
    let total = |values: &[u64]| values.iter().map(|value| u128::from(*value)).sum::<u128>();
    let recorded = |result: &str| {
        summary
            .failures
            .iter()
            .filter(|failure| failure.result == result)
            .count() as u64
    };
    if u128::from(counts.tests)
        != total(&[
            counts.passed,
            counts.failures,
            counts.errors,
            counts.skipped,
        ])
        || u128::from(counts.planned) != total(&[counts.run, counts.unrun, counts.skipped])
        || recorded("failure") != counts.failures
        || recorded("error") != counts.errors
        || summary.failures.len() as u128 != total(&[counts.failures, counts.errors])
    {
        return Err(AppError::Integrity(format!(
            "stored summary counts do not reconcile for {} run {} attempt {}",
            summary.suite, summary.run_id, summary.attempt
        )));
    }
    Ok(())
}

/// Requires the recorded verdict, CI state, and failure list to tell one story.
/// A carried-forward summary copies its verdict and CI state from its source and
/// records no failures. Only `verify` checks those against the source, through
/// `verify_rerun_link`; warm reuse does not.
fn check_outcome(summary: &SuiteSummary) -> Result<(), AppError> {
    if matches!(
        summary.rerun.as_ref().map(|link| &link.mode),
        Some(RerunMode::CarriedForward)
    ) {
        return Ok(());
    }
    let failed = match (summary.verdict.as_str(), summary.ci_state.as_str()) {
        ("pass", "success") => false,
        ("fail", "failure") => true,
        _ => {
            return Err(AppError::Integrity(format!(
                "stored summary verdict {} and CI state {} disagree for {} run {} attempt {}",
                summary.verdict, summary.ci_state, summary.suite, summary.run_id, summary.attempt
            )));
        }
    };
    if failed == summary.failures.is_empty() {
        return Err(AppError::Integrity(format!(
            "stored summary verdict {} disagrees with its {} recorded failures for {} run {} attempt {}",
            summary.verdict,
            summary.failures.len(),
            summary.suite,
            summary.run_id,
            summary.attempt
        )));
    }
    Ok(())
}

fn check_failure_files(
    evidence_dir: &Path,
    execution: &Path,
    summary: &SuiteSummary,
) -> Result<(), AppError> {
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut junit = BTreeMap::new();
    for failure in &summary.failures {
        let id = &failure.stable_id;
        let message_path = PathBuf::from(format!("failures/{id}/message.txt"));
        let diff_path = PathBuf::from(format!("failures/{id}/diff.txt"));
        let extracted = failure.diff_extraction == "extracted";
        if !is_safe_stable_id(id) || !ids.insert(id.clone()) || !names.insert(failure.name.clone())
        {
            return Err(AppError::Integrity(format!(
                "stored failure record has an unsafe or repeated stable id or name: {id:?}"
            )));
        }
        if failure.message_path != message_path
            || failure.diff_path.as_ref() != extracted.then_some(&diff_path)
        {
            return Err(AppError::Integrity(format!(
                "stored failure record has a non-canonical path: {id}"
            )));
        }
        let metadata = read_retained(
            evidence_dir,
            &execution.join(format!("failures/{id}/metadata.json")),
        )?;
        validate_json_schema(
            "failure-v2",
            include_str!("../schema/failure-v2.schema.json"),
            &metadata,
        )?;
        let expected = serde_json::to_value(FailureMetadata {
            schema_version: 2,
            stable_id: &failure.stable_id,
            name: &failure.name,
            shard: &failure.shard,
            class_name: &failure.class_name,
            duration_seconds: failure.duration_seconds,
            result: &failure.result,
            diff_extraction: &failure.diff_extraction,
            message_path: &failure.message_path,
            diff_path: &failure.diff_path,
        })?;
        if serde_json::from_slice::<serde_json::Value>(&metadata)? != expected {
            return Err(AppError::Integrity(format!(
                "stored failure metadata disagrees with its summary record: {id}"
            )));
        }
        if !junit.contains_key(&failure.shard) {
            let cases = retained_junit_failures(evidence_dir, execution, summary, &failure.shard)?;
            junit.insert(failure.shard.clone(), cases);
        }
        let Some((result, message)) = junit[&failure.shard].get(&failure.name) else {
            return Err(AppError::Integrity(format!(
                "stored failure has no matching retained JUnit failure: {id}"
            )));
        };
        let retained_diff = extracted
            .then(|| read_retained(evidence_dir, &execution.join(&diff_path)))
            .transpose()?;
        if failure.result != *result
            || read_retained(evidence_dir, &execution.join(&message_path))? != message.as_bytes()
            || retained_diff
                .as_deref()
                .is_some_and(|diff| !is_retained_excerpt(message, diff))
        {
            return Err(AppError::Integrity(format!(
                "stored failure message or diff does not match its retained JUnit record: {id}"
            )));
        }
    }
    check_failure_sets(evidence_dir, execution, summary, junit)
}

/// Requires the failed `(shard, name)` pairs of the retained failed-case list
/// and of every shard's indexed JUnit to equal the summary's failure records.
fn check_failure_sets(
    evidence_dir: &Path,
    execution: &Path,
    summary: &SuiteSummary,
    mut junit: BTreeMap<String, BTreeMap<String, (&'static str, String)>>,
) -> Result<(), AppError> {
    let recorded: BTreeSet<(String, String)> = summary
        .failures
        .iter()
        .map(|failure| (failure.shard.clone(), failure.name.clone()))
        .collect();
    let listed: BTreeSet<(String, String)> = parse_failed_list(&retained_text(
        evidence_dir,
        &execution.join("raw/collect/failed.list"),
    )?)?
    .into_iter()
    .collect();
    if listed != recorded {
        return Err(AppError::Integrity(
            "stored summary failures disagree with the retained failed-case list".to_owned(),
        ));
    }
    for shard in &summary.shards {
        if !junit.contains_key(&shard.index) {
            let cases = retained_junit_failures(evidence_dir, execution, summary, &shard.index)?;
            junit.insert(shard.index.clone(), cases);
        }
    }
    let from_junit: BTreeSet<(String, String)> = junit
        .into_iter()
        .flat_map(|(shard, cases)| cases.into_keys().map(move |name| (shard.clone(), name)))
        .collect();
    if from_junit != recorded {
        return Err(AppError::Integrity(
            "stored summary failures disagree with the retained JUnit failures".to_owned(),
        ));
    }
    Ok(())
}

/// Failed and errored cases of one shard, re-read from its digest-indexed JUnit
/// files, so derived failure files can be checked against their source.
fn retained_junit_failures(
    evidence_dir: &Path,
    execution: &Path,
    summary: &SuiteSummary,
    shard: &str,
) -> Result<BTreeMap<String, (&'static str, String)>, AppError> {
    let record = summary
        .shards
        .iter()
        .find(|record| record.index == shard)
        .ok_or_else(|| {
            AppError::Integrity(format!("stored failure names an unknown shard: {shard}"))
        })?;
    let mut cases = BTreeMap::new();
    for file in &record.junit_files {
        let xml = retained_text(
            evidence_dir,
            &execution.join("raw/shards").join(shard).join(file),
        )?;
        for case in parse_junit(&xml)? {
            let failed = match (case.failure, case.error) {
                (Some(message), _) => Some(("failure", message)),
                (_, Some(message)) => Some(("error", message)),
                _ => None,
            };
            if let Some(failed) = failed {
                cases.insert(case.name, failed);
            }
        }
    }
    Ok(cases)
}

/// Resolves a retained file beneath `root`, rejecting unsafe relative paths
/// and any symlinked component so evidence cannot escape its directory.
fn retained_path(root: &Path, relative: &Path) -> Result<PathBuf, AppError> {
    let mut path = root.to_path_buf();
    let mut last = None;
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(AppError::Integrity(format!(
                "retained evidence path is unsafe: {}",
                relative.display()
            )));
        };
        path.push(name);
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| retained_read_error(relative, &path, error))?;
        if metadata.file_type().is_symlink() {
            return Err(AppError::Integrity(format!(
                "retained evidence path contains a symbolic link: {}",
                relative.display()
            )));
        }
        last = Some(metadata);
    }
    if !last.is_some_and(|metadata| metadata.is_file()) {
        return Err(AppError::Integrity(format!(
            "retained evidence is not a regular file: {}",
            relative.display()
        )));
    }
    Ok(path)
}

pub(crate) fn read_retained(root: &Path, relative: &Path) -> Result<Vec<u8>, AppError> {
    let path = retained_path(root, relative)?;
    fs::read(&path).map_err(|error| retained_read_error(relative, &path, error))
}

fn retained_read_error(relative: &Path, path: &Path, error: std::io::Error) -> AppError {
    if error.kind() == std::io::ErrorKind::NotFound {
        AppError::Integrity(format!(
            "declared retained evidence is missing: {}",
            relative.display()
        ))
    } else {
        AppError::storage(path, error)
    }
}

fn retained_text(root: &Path, relative: &Path) -> Result<String, AppError> {
    String::from_utf8(read_retained(root, relative)?).map_err(|_| {
        AppError::Integrity(format!(
            "retained evidence is not UTF-8 text: {}",
            relative.display()
        ))
    })
}

fn validate_raw_index(
    evidence_dir: &Path,
    raw_dir: &Path,
    run_id: u64,
    attempt: u64,
    suite: &str,
) -> Result<String, AppError> {
    let bytes = read_retained(evidence_dir, &raw_dir.join("index.json"))?;
    validate_json_schema(
        "raw-evidence-index-v2",
        include_str!("../schema/raw-evidence-index-v2.schema.json"),
        &bytes,
    )?;
    let index: RawEvidenceIndex = serde_json::from_slice(&bytes).map_err(|error| {
        AppError::Integrity(format!("parse retained raw evidence index: {error}"))
    })?;
    if index.schema_version != 2
        || index.run_id != run_id
        || index.attempt != attempt
        || index.suite != suite
    {
        return Err(AppError::Integrity(
            "retained raw evidence index has inconsistent identity".to_owned(),
        ));
    }
    let mut seen = BTreeSet::new();
    for file in index.files {
        if file.path.is_absolute()
            || file
                .path
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
            || !seen.insert(file.path.clone())
        {
            return Err(AppError::Integrity(format!(
                "retained raw evidence index has an unsafe or repeated path: {}",
                file.path.display()
            )));
        }
        let retained = read_retained(evidence_dir, &raw_dir.join(&file.path))?;
        if retained.len() as u64 != file.size_bytes
            || hex::encode(Sha256::digest(&retained)) != file.sha256
        {
            return Err(AppError::Integrity(format!(
                "retained raw evidence disagrees with its index: {}",
                file.path.display()
            )));
        }
    }
    Ok(index.summary_sha256)
}

fn validate_binary_inventory(evidence_dir: &Path, execution: &Path) -> Result<(), AppError> {
    let bytes = read_retained(evidence_dir, &execution.join("binary-inventory.json"))?;
    validate_json_schema(
        "binary-inventory-v2",
        include_str!("../schema/binary-inventory-v2.schema.json"),
        &bytes,
    )?;
    let inventory: BinaryInventory = serde_json::from_slice(&bytes).map_err(|error| {
        AppError::Integrity(format!("parse retained binary inventory: {error}"))
    })?;
    let mut seen = BTreeSet::new();
    for file in inventory.files {
        let safe_name = Path::new(&file.name)
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
            && Path::new(&file.name).components().count() == 1;
        if !safe_name || !seen.insert((file.shard.clone(), file.name.clone())) {
            return Err(AppError::Integrity(format!(
                "retained binary inventory has an unsafe or repeated path: {}/{}",
                file.shard, file.name
            )));
        }
        if file.state == "downloaded" {
            let (Some(size), Some(digest)) = (file.size_bytes, file.sha256.as_deref()) else {
                return Err(AppError::Integrity(format!(
                    "downloaded binary lacks size or digest: {}/{}",
                    file.shard, file.name
                )));
            };
            if file.reason.is_some() {
                return Err(AppError::Integrity(format!(
                    "downloaded binary has an exclusion reason: {}/{}",
                    file.shard, file.name
                )));
            }
            let destination = retained_path(
                evidence_dir,
                &execution
                    .join("binaries")
                    .join(&file.shard)
                    .join(&file.name),
            )?;
            let (actual_size, actual_digest) = file_size_and_sha256(&destination)?;
            if actual_size != size || actual_digest != digest {
                return Err(AppError::Integrity(format!(
                    "retained binary disagrees with its inventory: {}/{}",
                    file.shard, file.name
                )));
            }
        } else if file.sha256.is_some() {
            return Err(AppError::Integrity(format!(
                "excluded binary unexpectedly has a digest: {}/{}",
                file.shard, file.name
            )));
        }
    }
    Ok(())
}

pub(crate) fn validate_json_schema(
    label: &str,
    schema: &str,
    bytes: &[u8],
) -> Result<(), AppError> {
    let schema: serde_json::Value = serde_json::from_str(schema)
        .map_err(|error| AppError::Integrity(format!("parse embedded {label} schema: {error}")))?;
    let instance: serde_json::Value = serde_json::from_slice(bytes).map_err(|error| {
        AppError::Integrity(format!("parse retained {label} document: {error}"))
    })?;
    let validator = jsonschema::validator_for(&schema).map_err(|error| {
        AppError::Integrity(format!("compile embedded {label} schema: {error}"))
    })?;
    if let Err(error) = validator.validate(&instance) {
        return Err(AppError::Integrity(format!(
            "retained document violates {label} schema: {error}"
        )));
    }
    Ok(())
}

fn parse_junit(xml: &str) -> Result<Vec<JunitCase>, AppError> {
    let document = roxmltree::Document::parse(xml)
        .map_err(|error| AppError::Malformed(format!("invalid JUnit XML: {error}")))?;
    document
        .descendants()
        .filter(|node| node.has_tag_name("testcase"))
        .map(|node| {
            let name = node
                .attribute("name")
                .filter(|name| !name.is_empty())
                .ok_or_else(|| AppError::Malformed("JUnit testcase has no name".to_owned()))?;
            let failure = node
                .children()
                .find(|child| child.has_tag_name("failure"))
                .map(node_text);
            let error = node
                .children()
                .find(|child| child.has_tag_name("error"))
                .map(node_text);
            Ok(JunitCase {
                name: name.to_owned(),
                class_name: node.attribute("classname").map(ToOwned::to_owned),
                duration_seconds: node.attribute("time").and_then(|value| value.parse().ok()),
                failure,
                error,
                skipped: node.children().any(|child| child.has_tag_name("skipped")),
            })
        })
        .collect()
}

fn node_text(node: roxmltree::Node<'_, '_>) -> String {
    node.descendants()
        .filter(|child| child.is_text())
        .filter_map(|child| child.text())
        .collect::<String>()
}

#[derive(Debug, Deserialize)]
struct JobsResponse {
    #[serde(default)]
    total_count: Option<u64>,
    jobs: Vec<ActionJob>,
}

#[derive(Debug, Clone, Deserialize)]
struct ActionJob {
    id: u64,
    name: String,
    run_attempt: u64,
    #[serde(default)]
    conclusion: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ActionRun {
    id: u64,
    run_attempt: u64,
    #[serde(default)]
    created_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    updated_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    status: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jobs_page(ids: std::ops::Range<u64>, total: u64) -> Vec<u8> {
        let jobs = ids
            .map(|id| format!(r#"{{"id":{id},"name":"job {id}","run_attempt":1}}"#))
            .collect::<Vec<_>>()
            .join(",");
        format!(r#"{{"total_count":{total},"jobs":[{jobs}]}}"#).into_bytes()
    }

    fn page_query(endpoint: &str) -> (u64, u64) {
        let query = endpoint.split_once('?').unwrap().1;
        let field = |key: &str| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix(key))
                .unwrap()
                .parse::<u64>()
                .unwrap()
        };
        (field("per_page="), field("page="))
    }

    /// Serves a 174-job run like GitHub does for big rerun runs: every
    /// per_page=100 page after the first returns HTTP 502.
    fn flaky_jobs_api(calls: &mut Vec<String>, endpoint: &str) -> Result<Vec<u8>, AppError> {
        calls.push(endpoint.to_owned());
        let (per_page, page) = page_query(endpoint);
        if per_page == 100 && page >= 2 {
            return Err(AppError::Remote(format!(
                "gh api failed for {endpoint} with exit status: 1 (HTTP 502)"
            )));
        }
        let start = (page - 1) * per_page + 1;
        let end = (start + per_page).min(175);
        Ok(jobs_page(start..end, 174))
    }

    #[test]
    fn job_listing_falls_back_to_smaller_pages_after_http_502() {
        let mut calls = Vec::new();
        let loaded = load_jobs_with(42, |endpoint| flaky_jobs_api(&mut calls, endpoint)).unwrap();
        let ids = loaded.jobs.iter().map(|job| job.id).collect::<Vec<_>>();
        assert_eq!(ids, (1..=174).collect::<Vec<_>>());
        let queries = calls
            .iter()
            .map(|call| page_query(call))
            .collect::<Vec<_>>();
        assert_eq!(
            queries,
            [(100, 1), (100, 2), (50, 1), (50, 2), (50, 3), (50, 4)]
        );
        let names = loaded
            .pages
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "jobs.json",
                "jobs-page-2.json",
                "jobs-page-3.json",
                "jobs-page-4.json"
            ]
        );
    }

    #[test]
    fn job_listing_reports_every_page_size_when_all_fail() {
        let mut calls = 0;
        let error = load_jobs_with(42, |endpoint| {
            calls += 1;
            Err(AppError::Remote(format!("{endpoint} HTTP 502")))
        })
        .err()
        .unwrap();
        assert_eq!(calls, JOB_PAGE_SIZES.len());
        let AppError::Remote(message) = error else {
            panic!("expected a remote error, got {error:?}");
        };
        for per_page in JOB_PAGE_SIZES {
            assert!(
                message.contains(&format!("per_page={per_page}")),
                "{message}"
            );
        }
    }

    #[test]
    fn job_listing_does_not_fall_back_on_malformed_json() {
        let mut calls = 0;
        let result = load_jobs_with(42, |_| {
            calls += 1;
            Ok(b"not json".to_vec())
        });
        assert!(matches!(result, Err(AppError::Json { .. })));
        assert_eq!(calls, 1);
    }

    #[test]
    fn job_listing_deduplicates_jobs_repeated_across_pages() {
        let loaded = load_jobs_with(42, |endpoint| {
            let (_, page) = page_query(endpoint);
            Ok(match page {
                1 => jobs_page(1..101, 150),
                // The listing shifted by one between requests, repeating job 100.
                2 => jobs_page(100..151, 150),
                _ => jobs_page(0..0, 150),
            })
        })
        .unwrap();
        let ids = loaded.jobs.iter().map(|job| job.id).collect::<Vec<_>>();
        assert_eq!(ids, (1..=150).collect::<Vec<_>>());
    }

    #[test]
    fn rerun_source_check_binds_child_metadata_to_its_attempt() {
        let source =
            br#"{"id":1,"run_attempt":1,"status":"completed","updated_at":"2026-10-26T12:00:00Z"}"#;
        let child = |attempt: u64| {
            format!(r#"{{"id":2,"run_attempt":{attempt},"created_at":"2026-10-26T13:00:00Z"}}"#)
        };
        assert_eq!(
            check_rerun_source_run(source, child(1).as_bytes(), 1, (2, 1)).unwrap(),
            1
        );
        assert!(matches!(
            check_rerun_source_run(source, child(2).as_bytes(), 1, (2, 1)),
            Err(AppError::Integrity(_))
        ));
    }

    #[test]
    fn failed_merge_job_explains_every_suite_it_stopped() {
        let job: ActionJob = serde_json::from_str(
            r#"{"id":1,"name":"merge","run_attempt":1,"conclusion":"failure"}"#,
        )
        .unwrap();
        for suite in ["medium", "sql", "shell", "sql_by_cci"] {
            assert!(job_is_relevant_to_suite(&job, suite));
        }
    }

    #[test]
    fn accepts_retained_workflow_test_rc_completion() {
        let marker = include_str!("../tests/fixtures/pr7925-medium-shard.done");
        assert_eq!(validate_shard_done(marker, "00", "medium", 0).unwrap(), 975);
        let marker = include_str!("../tests/fixtures/pr7925-shell-shard.done");
        assert_eq!(validate_shard_done(marker, "30", "shell", 1).unwrap(), 66);
    }

    #[test]
    fn completion_status_aliases_require_consistent_testcase_evidence() {
        for field in ["test_rc", "ctp_rc"] {
            for (status, failed, accepted) in [
                (0, 0, true),
                (0, 1, true),
                (1, 1, true),
                (1, 0, false),
                (2, 1, false),
                (137, 1, false),
            ] {
                let marker = format!("suite=sql\nidx=00\nassigned=1\n{field}={status}\n");
                let result = validate_shard_done(&marker, "00", "sql", failed);
                if accepted {
                    assert_eq!(result.unwrap(), 1);
                } else {
                    assert!(matches!(result, Err(AppError::JobLevel(_))));
                }
            }
        }
        for status in ["", "invalid", "-1", "256"] {
            for field in ["test_rc", "ctp_rc"] {
                let marker = format!("suite=sql\nidx=00\nassigned=1\n{field}={status}\n");
                assert!(matches!(
                    validate_shard_done(&marker, "00", "sql", 1),
                    Err(AppError::Malformed(_))
                ));
            }
        }
    }

    #[test]
    fn completion_markers_reject_missing_or_ambiguous_statuses() {
        let marker = "suite=sql\nidx=00\nassigned=1\n";
        assert!(matches!(
            validate_shard_done(marker, "00", "sql", 1),
            Err(AppError::JobLevel(_))
        ));
        for status in ["test_rc=0\nctp_rc=1\n", "test_rc=1\nctp_rc=0\n"] {
            assert!(matches!(
                validate_shard_done(&format!("{marker}{status}"), "00", "sql", 1),
                Err(AppError::Integrity(_))
            ));
        }
        for field in ["test_rc", "ctp_rc"] {
            let duplicate = format!("{marker}{field}=0\n{field}=0\n");
            assert!(matches!(
                validate_shard_done(&duplicate, "00", "sql", 0),
                Err(AppError::Malformed(_))
            ));
        }
        assert_eq!(
            validate_shard_done(&format!("{marker}test_rc=0\nctp_rc=0\n"), "00", "sql", 0).unwrap(),
            1
        );
        assert!(matches!(
            validate_shard_done(&format!("{marker}test_rc=0\n"), "01", "sql", 0),
            Err(AppError::Integrity(_))
        ));
    }

    #[test]
    fn parses_junit_failure_body_without_losing_diff() {
        let cases = parse_junit(
            r#"<testsuite><testcase name="a"><failure><![CDATA[x
[Diff]
-a
+b]]></failure></testcase></testsuite>"#,
        )
        .unwrap();
        assert_eq!(cases[0].failure.as_deref(), Some("x\n[Diff]\n-a\n+b"));
    }

    #[test]
    fn rejects_ambiguous_duplicate_provenance_fields() {
        let error = parse_build_provenance(
            "sha=1111111111111111111111111111111111111111\nsha=2222222222222222222222222222222222222222\nrun_id=1\n",
        )
        .unwrap_err();
        assert_eq!(error.kind(), crate::error::ExitKind::Integrity);
    }

    #[test]
    fn rejects_traversal_and_redacts_durable_logs() {
        let error = directory_entries(r#"<a href="%2e%2e/secret.xml">x</a>"#, false).unwrap_err();
        assert!(matches!(error, AppError::Malformed(_)));
        let sanitized = sanitize_log(
            "Authorization: Bearer actual-secret\nurl=https://example.test/file?X-Amz-Signature=secret",
        );
        assert!(!sanitized.contains("Bearer"));
        assert!(!sanitized.contains("actual-secret"));
        assert!(!sanitized.contains("Signature=secret"));
        assert!(sanitized.contains("[REDACTED]"));
    }
}
