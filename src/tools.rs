//! Resolution of external helper programs that cubrid-ci delegates to.

use std::env;
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub const CUBRID_PR_STATUS: &str = "cubrid-pr-status";

/// Home-relative directory searched for helpers when they are missing from
/// `PATH`. Agent shells often start with a minimal `PATH` that omits it.
const HOME_FALLBACK_DIR: &str = "my-cubrid/bin";

/// Returns the program to execute for `cubrid-pr-status`: the bare name when
/// it is on `PATH`, otherwise `$HOME/my-cubrid/bin/cubrid-pr-status` when that
/// is an executable file, otherwise the bare name so the spawn error stays
/// the usual "not found".
pub fn cubrid_pr_status() -> OsString {
    resolve_program(
        CUBRID_PR_STATUS,
        env::var_os("PATH").as_deref(),
        env::var_os("HOME").as_deref().map(Path::new),
    )
}

/// Error hint for a failed `cubrid-pr-status` spawn.
pub fn cubrid_pr_status_hint() -> String {
    format!("install it on PATH or at $HOME/{HOME_FALLBACK_DIR}/{CUBRID_PR_STATUS}")
}

fn resolve_program(name: &str, path: Option<&OsStr>, home: Option<&Path>) -> OsString {
    let on_path = path.is_some_and(|path| {
        env::split_paths(path)
            .filter(|directory| !directory.as_os_str().is_empty())
            .any(|directory| is_executable_file(&directory.join(name)))
    });
    if !on_path
        && let Some(candidate) = home.map(|home| home.join(HOME_FALLBACK_DIR).join(name))
        && is_executable_file(&candidate)
    {
        return candidate.into_os_string();
    }
    OsString::from(name)
}

fn is_executable_file(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    fn write_executable(directory: &Path, name: &str, mode: u32) -> PathBuf {
        fs::create_dir_all(directory).unwrap();
        let path = directory.join(name);
        fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn falls_back_to_home_bin_under_minimal_path() {
        let home = tempfile::tempdir().unwrap();
        let expected =
            write_executable(&home.path().join("my-cubrid/bin"), CUBRID_PR_STATUS, 0o755);
        let resolved = resolve_program(
            CUBRID_PR_STATUS,
            Some(OsStr::new("/usr/bin:/bin")),
            Some(home.path()),
        );
        assert_eq!(resolved, expected.into_os_string());
    }

    #[test]
    fn prefers_path_over_home_bin() {
        let home = tempfile::tempdir().unwrap();
        write_executable(&home.path().join("my-cubrid/bin"), CUBRID_PR_STATUS, 0o755);
        let commands = tempfile::tempdir().unwrap();
        write_executable(commands.path(), CUBRID_PR_STATUS, 0o755);
        let path = env::join_paths([commands.path(), Path::new("/usr/bin")]).unwrap();
        let resolved = resolve_program(CUBRID_PR_STATUS, Some(&path), Some(home.path()));
        assert_eq!(resolved, OsString::from(CUBRID_PR_STATUS));
    }

    #[test]
    fn ignores_non_executable_home_bin_entry() {
        let home = tempfile::tempdir().unwrap();
        write_executable(&home.path().join("my-cubrid/bin"), CUBRID_PR_STATUS, 0o644);
        let resolved = resolve_program(
            CUBRID_PR_STATUS,
            Some(OsStr::new("/usr/bin:/bin")),
            Some(home.path()),
        );
        assert_eq!(resolved, OsString::from(CUBRID_PR_STATUS));
    }

    #[test]
    fn keeps_bare_name_without_home() {
        let resolved = resolve_program(CUBRID_PR_STATUS, Some(OsStr::new("/usr/bin:/bin")), None);
        assert_eq!(resolved, OsString::from(CUBRID_PR_STATUS));
    }
}
