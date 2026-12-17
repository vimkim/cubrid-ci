# Evidence schemas

The schemas use JSON Schema draft 2020-12. Schema v2 describes active GitHub
Actions command results, manifests, suite summaries, raw indexes, failures, and
bounded binary inventories. The collection-observation v1 schemas describe each
append-only collection request and its terminal result; their version is
independent of the evidence-bundle schema version. Raw indexes bind the digest
of their validated suite summary, and acquisition failures record structured
stage, endpoint, and consumed-response-byte evidence.

The command-result and manifest v1 schemas remain only to identify historical
CircleCI bundles. Those bundles are retained unchanged and are not produced or
rewritten by version 0.2.0.

Command-result/manifest v3 describe commit-centric collection by `collect-commit`
and `collect-base`. They contain `selection` with discovery coverage, candidates,
pinned run metadata, and an optional PR-to-merge-base relationship; there is no
PR-head identity field. Observation v2 embeds that selection in its request and
the v3 command in its result. Existing PR commands continue to produce the v2
command/v1 observation pair. Ordinary suite summaries, raw indexes, and failure schemas
remain v2, while `/run rerun` suite summaries use `suite-summary-v3.schema.json`
(ADR-0013); both versions retain their original digest/identity guarantees.

Suite summary v4 describes every suite, ordinary or rerun, whose run has a
checkout record (ADR-0016). `commit` is the selected commit. `tested.engine.sha`
is the commit that was built, and `shards[].build.sha` equals it, not `commit`.
`tested.engine.merge` is present when that commit is a temporary merge and names
its parents: `head` (equal to `commit`) and `base`. `tested.testcases` and
`tested.testtools` name the revisions and their branch or pin.
`shards[].testcases` repeats the planned testcase revision, which each shard job
checks before it runs. `rerun` is present only for reruns and means the same as
in v3. Command-result v2/v3, manifest v3, and observation-result v2 define the
same `tested` object as an optional suite field; documents without it stay valid.

The verification v1 schema describes the offline `verify` report. Its
`assessment` states whether one observation and its retained bundle are
established, complete, and unmodified. The report is derived data; it is not
stored in the evidence root.
