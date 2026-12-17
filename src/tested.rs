//! Proves which revisions a suite tested, and how the tested Engine relates to
//! the selected commit, from the workflow's `[checkout]` record and the merge
//! bundle of its run (ADR-0016).
use std::io::Read;

use flate2::read::ZlibDecoder;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::error::AppError;

const TESTTOOLS_REPOSITORY: &str = "cubrid-testtools";
const MAX_COMMIT_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TestedRevisions {
    pub engine: TestedEngine,
    pub testcases: Checkout,
    pub testtools: Checkout,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TestedEngine {
    pub sha: String,
    /// Present when the run tested a temporary merge instead of the selected commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<EngineMerge>,
}

/// The parents named by the tested merge commit, in order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineMerge {
    pub head: String,
    pub base: String,
}

/// One `[checkout]` line: the revision of a testcase or tool repository.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Checkout {
    pub repository: String,
    /// The branch, or the pin-table row, that named the revision.
    pub source: String,
    pub sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<CheckoutMerge>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckoutMerge {
    pub head: String,
    pub base: String,
    pub base_source: String,
}

impl TestedRevisions {
    /// Requires `engine` to be the selected commit itself, or a merge commit
    /// that names the selected commit as its first parent.
    pub(crate) fn establish(
        commit: &str,
        engine: &str,
        testcase_repository: &str,
        checkout_record: &str,
        engine_bundle: Option<&[u8]>,
    ) -> Result<Self, AppError> {
        let testcases = parse_checkout(checkout_record, testcase_repository)?;
        let testtools = parse_checkout(checkout_record, TESTTOOLS_REPOSITORY)?;
        let merge = if engine == commit {
            None
        } else {
            let bundle = engine_bundle.ok_or_else(|| {
                AppError::Integrity(format!(
                    "tested Engine {engine} is not the selected commit {commit} and no merge bundle links them"
                ))
            })?;
            let merge = parse_engine_merge(bundle, engine)?;
            if merge.head != commit {
                return Err(AppError::Integrity(format!(
                    "tested Engine {engine} merges {} with {}, not the selected commit {commit}",
                    merge.head, merge.base
                )));
            }
            Some(merge)
        };
        // The workflow merges the Engine and the testcases of a run together,
        // and pins the testcase base to the Engine base.
        if merge.is_some() != testcases.merge.is_some() {
            return Err(AppError::Integrity(format!(
                "tested Engine {engine} and the {testcase_repository} checkout disagree on whether the run tested a merge"
            )));
        }
        let engine_base = merge.as_ref().map_or(engine, |merge| &merge.base);
        let testcase_base = testcases
            .merge
            .as_ref()
            .map_or(&testcases.source, |merge| &merge.base_source);
        if let Some(pinned) = pinned_engine(testcase_base)
            && pinned != engine_base
        {
            return Err(AppError::Integrity(format!(
                "{testcase_repository} was pinned for Engine {pinned}, not {engine_base}"
            )));
        }
        Ok(Self {
            engine: TestedEngine {
                sha: engine.to_owned(),
                merge,
            },
            testcases,
            testtools,
        })
    }

    pub(crate) fn human_summary(&self) -> String {
        let short = |sha: &str| sha.chars().take(7).collect::<String>();
        let engine = match &self.engine.merge {
            Some(merge) => format!(
                "merge {} of head {} with base {}",
                short(&self.engine.sha),
                short(&merge.head),
                short(&merge.base)
            ),
            None => short(&self.engine.sha),
        };
        format!(
            "tested {engine}, testcases {} ({})",
            short(&self.testcases.sha),
            self.testcases.source
        )
    }
}

/// Mirrors `ck_parse` and `ck_line` in the workflow's `CHECKOUT_LIB`.
fn parse_checkout(record: &str, repository: &str) -> Result<Checkout, AppError> {
    let whole = Regex::new(r"^\[checkout\] ([^ ]+) @ (.+) -> ([0-9a-f]{40})( .*)?$")
        .expect("valid checkout line regex");
    let merged = Regex::new(r"^([^ ]+) ([0-9a-f]{40}) \+ (.+) ([0-9a-f]{40})$")
        .expect("valid merged checkout regex");
    let prefix = format!("[checkout] {repository} @ ");
    let mut lines = record.lines().filter(|line| line.starts_with(&prefix));
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return Err(AppError::Malformed(format!(
            "plan/checkout does not have exactly one {repository} line"
        )));
    };
    let fields = whole.captures(line).ok_or_else(|| {
        AppError::Malformed(format!("plan/checkout has a malformed {repository} line"))
    })?;
    let (source, merge) = match merged.captures(&fields[2]) {
        Some(parts) => (
            parts[1].to_owned(),
            Some(CheckoutMerge {
                head: parts[2].to_owned(),
                base: parts[4].to_owned(),
                base_source: parts[3].to_owned(),
            }),
        ),
        None => (fields[2].to_owned(), None),
    };
    Ok(Checkout {
        repository: repository.to_owned(),
        source,
        sha: fields[3].to_owned(),
        merge,
    })
}

fn pinned_engine(source: &str) -> Option<&str> {
    source.strip_prefix("pin ")?.split(' ').next()
}

/// Reads the parents from the merge commit itself. Its Git object ID covers
/// them, so a bundle cannot claim other parents for the tested commit.
fn parse_engine_merge(bundle: &[u8], engine: &str) -> Result<EngineMerge, AppError> {
    let commit = bundled_commit(bundle).ok_or_else(|| {
        AppError::Malformed("Engine merge bundle has no readable commit".to_owned())
    })?;
    let object_id = Sha1::new()
        .chain_update(format!("commit {}\0", commit.len()))
        .chain_update(&commit)
        .finalize();
    let object_id = hex::encode(object_id);
    if object_id != engine {
        return Err(AppError::Integrity(format!(
            "Engine merge bundle holds {object_id}, not the tested Engine {engine}"
        )));
    }
    let commit = String::from_utf8_lossy(&commit);
    let parents = commit
        .lines()
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.strip_prefix("parent "))
        .collect::<Vec<_>>();
    let [head, base] = parents[..] else {
        return Err(AppError::Integrity(format!(
            "tested Engine {engine} has {} parents, not the two of a merge",
            parents.len()
        )));
    };
    Ok(EngineMerge {
        head: head.to_owned(),
        base: base.to_owned(),
    })
}

/// The first object of the bundle's pack. Git writes commits before trees and
/// blobs, and the workflow bundles exactly one commit.
fn bundled_commit(bundle: &[u8]) -> Option<Vec<u8>> {
    const COMMIT_TYPE: u8 = 1;
    let header_end = bundle.windows(2).position(|bytes| bytes == b"\n\n")? + 2;
    let objects = bundle[header_end..].strip_prefix(b"PACK")?.get(8..)?;
    if (objects.first()? >> 4) & 7 != COMMIT_TYPE {
        return None;
    }
    // The type and size header continues while the high bit is set.
    let data = objects.iter().position(|byte| byte & 0x80 == 0)? + 1;
    let mut commit = Vec::new();
    ZlibDecoder::new(&objects[data..])
        .take(MAX_COMMIT_BYTES)
        .read_to_end(&mut commit)
        .ok()?;
    Some(commit)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    const REPOSITORY: &str = "cubrid-testcases";
    const HEAD: &str = "49789683692bf12d783ee7b4d977bc3e102f51a2";
    const BASE: &str = "ca98c9122e1ef2a3044d94eb1bd16d1c4b4f0176";
    const TOOLS: &str =
        "[checkout] cubrid-testtools @ develop -> 01c8d8f6136f69d01e26aaec0e69962235f02efc\n";

    fn merged_record(pinned: &str) -> String {
        format!(
            "[checkout] cubrid-testcases @ tc/pr-9299 d38461a80d17c2e3fe881bff69c38e0b2d1e2543 + pin {pinned} follow 18319b33425b1c2e6a11dbb24804408f71fca7d3 -> a9dd17152fe9b8497f7d1fb3235ad22ce99ae16f\n{TOOLS}"
        )
    }

    fn plain_record(source: &str) -> String {
        format!(
            "[checkout] cubrid-testcases @ {source} -> 778d1baef754c9d2e3452808ef0d3ceb194a5ccf\n{TOOLS}"
        )
    }

    /// A bundle whose pack starts with one commit of these parents, and its object ID.
    fn bundle(parents: &[&str]) -> (String, Vec<u8>) {
        let parents = parents
            .iter()
            .map(|parent| format!("parent {parent}\n"))
            .collect::<String>();
        let commit = format!(
            "tree 7428cbbe40a17583e3e31855e435946291edaf20\n{parents}author a <a@b> 0 +0000\ncommitter a <a@b> 0 +0000\n\nparent of nothing\n"
        );
        let id = hex::encode(Sha1::digest(format!("commit {}\0{commit}", commit.len())));
        let size = commit.len();
        let mut bytes = format!("# v2 git bundle\n{id} refs/gha-ci/merge\n\nPACK").into_bytes();
        bytes.extend([0, 0, 0, 2, 0, 0, 0, 1]);
        bytes.extend([
            0x90 | (size & 15) as u8,
            0x80 | (size >> 4 & 127) as u8,
            (size >> 11) as u8,
        ]);
        let mut encoder = flate2::write::ZlibEncoder::new(bytes, flate2::Compression::default());
        encoder.write_all(commit.as_bytes()).unwrap();
        (id, encoder.finish().unwrap())
    }

    fn establish(
        engine: &str,
        record: &str,
        bundle: Option<&[u8]>,
    ) -> Result<TestedRevisions, AppError> {
        TestedRevisions::establish(HEAD, engine, REPOSITORY, record, bundle)
    }

    fn rejection(engine: &str, record: &str, bundle: Option<&[u8]>) -> String {
        establish(engine, record, bundle).unwrap_err().to_string()
    }

    #[test]
    fn links_a_merge_to_its_first_parent_only() {
        let (engine, good) = bundle(&[HEAD, BASE]);
        let tested = establish(&engine, &merged_record(BASE), Some(&good)).unwrap();
        assert_eq!(
            tested.engine.merge,
            Some(EngineMerge {
                head: HEAD.to_owned(),
                base: BASE.to_owned()
            })
        );
        for (parents, message) in [
            (&[BASE, HEAD][..], "not the selected commit"),
            (&[HEAD][..], "1 parents"),
            (&[HEAD, BASE, BASE][..], "3 parents"),
        ] {
            let (engine, bundle) = bundle(parents);
            let error = rejection(&engine, &merged_record(BASE), Some(&bundle));
            assert!(error.contains(message), "{error}");
        }
    }

    #[test]
    fn rejects_missing_foreign_and_unreadable_bundles() {
        let record = merged_record(BASE);
        let (engine, good) = bundle(&[HEAD, BASE]);
        let (other, _) = bundle(&[HEAD, HEAD]);
        assert!(rejection(&engine, &record, None).contains("no merge bundle"));
        assert!(rejection(&other, &record, Some(&good)).contains("not the tested Engine"));
        let pack = good.windows(4).position(|part| part == b"PACK").unwrap();
        let mut tree_first = good.clone();
        tree_first[pack + 12] = 0xa0 | (tree_first[pack + 12] & 15);
        for broken in [&b""[..], &good[..pack], &good[..pack + 20], &tree_first] {
            assert!(rejection(&engine, &record, Some(broken)).contains("no readable commit"));
        }
    }

    #[test]
    fn engine_and_testcases_must_tell_one_story() {
        let (engine, bundle) = bundle(&[HEAD, BASE]);
        for (engine, record, bundle) in [
            (&engine[..], plain_record("tc/pr-9299"), Some(&bundle[..])),
            (HEAD, merged_record(BASE), None),
        ] {
            assert!(rejection(engine, &record, bundle).contains("whether the run tested a merge"));
        }
        let error = rejection(&engine, &merged_record(HEAD), Some(&bundle));
        assert!(error.contains("was pinned for Engine"), "{error}");
        let error = rejection(HEAD, &plain_record(&format!("pin {BASE} final")), None);
        assert!(error.contains("was pinned for Engine"), "{error}");
    }

    #[test]
    fn unmerged_runs_test_the_selected_commit() {
        for source in ["develop", "tc/pr-9299", &format!("pin {HEAD} follow")] {
            let tested = establish(HEAD, &plain_record(source), None).unwrap();
            assert_eq!(tested.engine.merge, None);
            assert_eq!(tested.testcases.source, source);
            assert_eq!(tested.testcases.merge, None);
        }
    }

    #[test]
    fn reads_a_merged_testtools_branch() {
        let record = plain_record("develop").replace(
            "@ develop -> 01c8",
            "@ fix-ctp 1111111111111111111111111111111111111111 + develop 2222222222222222222222222222222222222222 -> 01c8",
        );
        let testtools = establish(HEAD, &record, None).unwrap().testtools;
        assert_eq!(testtools.source, "fix-ctp");
        assert_eq!(testtools.merge.unwrap().base_source, "develop");
    }

    #[test]
    fn rejects_missing_repeated_and_malformed_lines() {
        let plain = plain_record("develop");
        let (testcases, _) = plain.split_once('\n').unwrap();
        for record in [
            String::new(),
            TOOLS.to_owned(),
            format!("{testcases}\n"),
            format!("{testcases}\n{plain}"),
            plain.replace("cubrid-testcases @", "cubrid-testcases-private-ex @"),
            plain.replace("778d1b", "778D1B"),
        ] {
            assert!(
                matches!(establish(HEAD, &record, None), Err(AppError::Malformed(_))),
                "{record}"
            );
        }
    }
}
