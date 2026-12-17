# Prove the tested merge of a PR head

Extends [ADR-0006](0006-prove-evidence-identity-from-consumer-visible-records.md),
[ADR-0012](0012-collect-historical-commits-with-shared-validation.md), and
[ADR-0013](0013-preserve-rerun-executions-and-validated-source-links.md).

Since CUBRID/cubrid#9144, a PR run of `gha-ci` tests a temporary merge of the PR
head with the tip of its base branch. `split.meta` and every `build.read` name
that merge commit, which is never pushed. Testcase revisions moved from
`split.meta` and the shards' `tc.read` to `[checkout]` lines in `plan/checkout`.

A suite is evidence for the selected commit only if it tested that commit itself,
or a merge commit whose first parent is that commit. The run's
`merge/cubrid.bundle` contains the merge commit object. Its SHA-1 object ID must
equal the Engine that the plan and every shard name, so the parents it lists
cannot be changed without changing the tested commit. This needs no GitHub
request and no Git history. The bundle is retained as raw evidence, and `verify`
repeats the proof offline. A missing bundle, another object ID, another first
parent, or a testcase record that contradicts the Engine (merged on one side
only, or pinned for another Engine) fails the suite. The build log's `[checkout]`
line is not used: it is absent when a build is reused, and it is a statement
where the bundle is a proof.

The merge does not replace the selected commit. Suite summary v4 keeps `commit`
and adds `tested` with the Engine, its merge parents, and the testcase and
testtools revisions. It serves ordinary and rerun suites alike. The command,
manifest, and observation envelopes keep their versions and gain the same optional
`tested` object per suite. A merge of the merge base with a later commit is not an
exact baseline, so `collect-base` reports such a suite as unavailable.

Following [ADR-0010](0010-target-the-current-workflow-layout-directly.md), the
collector targets the new layout. A `split.meta` that still has `tc_sha` selects
the earlier rules: the tested Engine must equal the selected commit, `tc.read` is
required, and summaries stay v2 or v3. That branch can be removed when no
earlier run is left on the evidence server (30 days). The v2 and v3 checks in
`verify` stay for retained bundles.
