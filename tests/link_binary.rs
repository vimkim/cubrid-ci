use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

#[test]
fn installed_binary_is_linked_into_local_bin() {
    let home = home_with_installed_binary();
    let output = link_binary(home.path());

    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read_link(link(&home)).unwrap(), installed(&home));
}

#[test]
fn stale_link_is_replaced() {
    let home = home_with_installed_binary();
    fs::create_dir_all(home.path().join(".local/bin")).unwrap();
    symlink("/nonexistent/cubrid-ci", link(&home)).unwrap();

    assert!(link_binary(home.path()).status.success());
    assert_eq!(fs::read_link(link(&home)).unwrap(), installed(&home));
}

#[test]
fn regular_file_is_not_overwritten() {
    let home = home_with_installed_binary();
    fs::create_dir_all(home.path().join(".local/bin")).unwrap();
    fs::write(link(&home), "mine").unwrap();

    assert!(!link_binary(home.path()).status.success());
    assert_eq!(fs::read_to_string(link(&home)).unwrap(), "mine");
}

#[test]
fn missing_binary_leaves_no_link() {
    let home = tempfile::tempdir().unwrap();

    assert!(!link_binary(home.path()).status.success());
    assert!(fs::symlink_metadata(link(&home)).is_err());
}

fn home_with_installed_binary() -> TempDir {
    let home = tempfile::tempdir().unwrap();
    let binary = installed(&home);
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    // A link, not a script written here: running a file just written can fail
    // with ETXTBSY while another test thread forks.
    symlink("/bin/true", &binary).unwrap();
    home
}

fn installed(home: &TempDir) -> PathBuf {
    home.path().join(".cargo/bin/cubrid-ci")
}

fn link(home: &TempDir) -> PathBuf {
    home.path().join(".local/bin/cubrid-ci")
}

fn link_binary(home: &Path) -> Output {
    Command::new("bash")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/link-binary.sh"))
        .env("HOME", home)
        .env_remove("CARGO_HOME")
        .env_remove("CARGO_INSTALL_ROOT")
        .output()
        .unwrap()
}
