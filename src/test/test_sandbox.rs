use std::path::{Path, PathBuf};

use crate::{
    sandbox::{Access, Trace},
    workspace::repository_folder,
};

fn read(traces: &[&str]) -> Access {
    let mut trace = Trace::default();
    for text in traces {
        trace.read(text, Path::new("/w/start"));
    }
    trace.access
}

fn paths(paths: &[&str]) -> Vec<PathBuf> {
    paths.iter().map(PathBuf::from).collect()
}

#[test]
fn reads_the_output_of_strace() {
    let access = read(&[r#"execve("./t", ["./t", "\"arg"], 0xfff /* 7 vars */) = 0
access("early", R_OK)      = 0
openat(AT_FDCWD</w>, "../w/data/\303\244 \"q\".txt", O_RDONLY|O_CLOEXEC) = 3</w/data/x>
openat(AT_FDCWD</w>, "nope/x", O_RDONLY|O_CLOEXEC) = -1 ENOENT (No such file or directory)
openat(AT_FDCWD</w>, "secret", O_RDONLY) = -1 EACCES (Permission denied)
statx(AT_FDCWD</w>, "y", AT_STATX_SYNC_AS_STAT, STATX_ALL, {stx_mask=STATX_ALL, ...}) = 0
statx(3</w/data/x>, "", AT_EMPTY_PATH, STATX_ALL, {stx_mask=STATX_ALL, ...}) = 0
openat(5</w/dir>, "in-dir", O_RDONLY) = 3</w/dir/in-dir>
chdir("/w/d")                              = 0
stat("z", {st_mode=S_IFREG|0644, st_size=2, ...}) = 0
--- SIGCHLD {si_signo=SIGCHLD} ---
+++ exited with 0 +++
"#]);
    let used = [
        "/w/d/z",
        "/w/data/ä \"q\".txt",
        "/w/dir/in-dir",
        "/w/start/early",
        "/w/start/t",
        "/w/y",
    ];
    assert_eq!(Vec::from_iter(access.used), paths(&used));
    assert_eq!(Vec::from_iter(access.missing), paths(&["/w/nope/x"]));
}

#[test]
fn files_that_a_test_makes_itself_do_not_count() {
    let access = read(&[
        r#"openat(AT_FDCWD</w>, "out", O_RDONLY) = -1 ENOENT (No such file or directory)
openat(AT_FDCWD</w>, "dir/a", O_RDONLY) = 3</w/dir/a>
openat(AT_FDCWD</w>, "database", O_RDWR|O_CREAT|O_CLOEXEC, 0666) = 3</w/database>
openat(AT_FDCWD</w>, "golden", O_RDONLY) = 3</w/golden>
openat(AT_FDCWD</w>, "golden", O_WRONLY|O_CREAT|O_TRUNC, 0666) = 3</w/golden>
openat(AT_FDCWD</w>, "report", O_WRONLY|O_CREAT|O_TRUNC, 0666) = 3</w/report>
openat(AT_FDCWD</w>, "report", O_RDONLY) = 3</w/report>
"#,
        r#"openat(AT_FDCWD</w>, "out", O_WRONLY|O_CREAT|O_TRUNC|O_CLOEXEC, 0666) = 3</w/out>
mkdirat(AT_FDCWD</w>, "dir", 0777)     = 0
mkdir("/w", 0777) = -1 EEXIST (File exists)
openat(AT_FDCWD</w>, "list", O_RDONLY|O_DIRECTORY) = 3</w/list>
"#,
    ]);
    assert_eq!(Vec::from_iter(access.listed.clone()), paths(&["/w/list"]));
    // Only what was there before the test can have an effect on it.
    let existing = paths(&["/w/database", "/w/golden", "/w/report"]);
    let access = access.settle(&existing.into_iter().collect());
    let used = paths(&["/w/database", "/w/golden"]);
    assert_eq!(Vec::from_iter(access.used), used);
    assert_eq!(access.missing.len(), 0, "{:?}", access.missing);
}

#[test]
fn the_sandbox_watches_the_repository_but_not_the_home_folder() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("repo/src-tauri");
    std::fs::create_dir_all(&workspace).unwrap();
    assert_eq!(repository_folder(&workspace, None), workspace);
    std::fs::create_dir_all(dir.path().join("repo/.git")).unwrap();
    let repository = dir.path().join("repo");
    assert_eq!(repository_folder(&workspace, None), repository);
    assert_eq!(repository_folder(&workspace, Some(dir.path())), repository);
    assert_eq!(repository_folder(&workspace, Some(&repository)), workspace);
}
