# Shard completion fixtures

These unchanged markers come from CUBRID PR7925, Engine commit
`6a487cdb6cbda36ac94ad9b22009cea6cb58aa2f`,
[workflow run 38938588691](https://github.com/CUBRID/cubrid/actions/runs/38938588691), attempt 1.
The medium marker identifies shard `00`. The shell marker identifies shard `30`.

The producer at workflow revision `f8ae0f47b729aa27043a4c421d200c4c7403262c`
writes `test_rc` from the test command's exit status.
See `.github/workflows/gha-ci.yml`, steps `Run CTP` and `Publish results for collect`.
The shell shard reports one failed testcase and accounts for all 66 assigned cases.
The marker alone does not establish a testcase verdict.

## PR7990 rerun

`pr7990-rerun/` reproduces run `40334404336` (attempt 1), Engine commit
`52987c654b6f04734cad01c11c80c7f30358b33c`, from source run `40323508581`
(attempt 1). The zero-case SQL/medium plans and the three-case passing shell
payloads are retained producer responses. Run/job JSON keeps only fields used
by collection and source-attempt validation; the status snapshot is retained.
The test supplies a local evidence-server URL and the concrete `RERUN_FROM`
step-environment value in place of the full collect log.

Source fixtures are minimized: SQL and medium retain one passing testcase each;
shell retains the three original failed cases from shards 21, 40, and 43.
Plans, completion records, and workflow counts are reduced to those cases.
Build/testcase provenance and selected JUnit cases retain their original values.
This fixture establishes rerun behavior against a consistent source, rather than
claiming that every full source shard reconciles.

Live verification found a separate source SQL contradiction: shard 01 reports
3533 successful cases in `summary_info`, but its JUnit contains 3531. The absent
JUnit paths are `sql/_05_plcsql/_01_testspec/_05_bug_fix/cbrd-27556/cases/33_static_sql_group_by_having_alias.sql`
and `sql/_05_plcsql/_01_testspec/_05_bug_fix/cbrd-27556/cases/33_static_sql_group_by_having_alias_error.sql`.
The collector must continue to reject this source evidence.

## Checkout layout

`checkout-layout/` holds medium evidence from the workflow after CUBRID/cubrid#9144:

- `source/`: run `49782146853`, PR9287 head `548d0700b71838d5c6a39462f701c6040b9581c5`
  merged with `5ec2446b1cd5f042a22b5f7e7607c6dfed1d9d5c`.
- `rerun/`: run `49801000057`, a zero-case rerun of that run.
- `nightly/`: run `49831927827`, a dispatch without a PR that tests
  `bcd8e54448be160528850060edc971b031c31267` itself.

`plan/checkout`, `build.read`, verdicts, the merge bundles, and the rerun's
files are unchanged producer responses. The source and nightly suites are reduced
from 975 cases to one passing case, in the plan, completion record,
`summary_info`, and JUnit. Run JSON keeps only fields used by collection.
