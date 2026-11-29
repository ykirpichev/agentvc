//! Git LFS end to end (#79): captures match git's trees, stored trees are
//! written back as content, and stack restacks merge LFS files by content.
//! Skipped when `git lfs` is not installed.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use agentvc_core::objects::ObjectStore;
use agentvc_core::snapshot;
use agentvc_core::stack::Window;

/// Git configured for LFS in this test process only (filters and hooks
/// come from `git lfs install` into a private global config).
fn lfs_env() -> Option<()> {
    static OK: OnceLock<bool> = OnceLock::new();
    let ok = *OK.get_or_init(|| {
        let ok = Command::new("git")
            .args(["lfs", "version"])
            .output()
            .is_ok_and(|o| o.status.success());
        if ok {
            let dir = std::env::temp_dir().join(format!("agentvc-lfs-test-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let cfg = dir.join("gitconfig");
            fs::write(
                &cfg,
                "[user]\n\tname = t\n\temail = t@t\n[init]\n\tdefaultBranch = main\n\
                 [filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n\tsmudge = git-lfs smudge -- %f\n\
                 \tprocess = git-lfs filter-process\n\trequired = true\n",
            )
            .unwrap();
            // Set once, before any test of this binary runs git.
            std::env::set_var("GIT_CONFIG_GLOBAL", &cfg);
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        }
        ok
    });
    ok.then_some(())
}

/// `file:///C:/...` on Windows, `file:///tmp/...` elsewhere.
fn file_url(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

const TEXT: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";

struct Fx {
    _t: tempfile::TempDir,
    root: PathBuf,
    origin: PathBuf,
    w1: PathBuf,
}

/// A bare origin (reached by file:// so LFS can push to it) with `*.dat`
/// in LFS: `data.dat` (text) and `blob.dat` (binary), and a clone `w1`.
fn setup() -> Option<Fx> {
    lfs_env()?;
    let t = tempfile::tempdir().unwrap();
    let root = t.path().to_path_buf();
    let origin = root.join("origin.git");
    git(&root, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    let url = file_url(&origin);
    let seed = root.join("seed");
    git(&root, &["clone", "-q", &url, seed.to_str().unwrap()]);
    git(&seed, &["lfs", "install", "--local"]);
    fs::write(
        seed.join(".gitattributes"),
        "*.dat filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();
    fs::write(seed.join("data.dat"), TEXT).unwrap();
    fs::write(seed.join("blob.dat"), [0u8, 1, 2, 3, 255]).unwrap();
    fs::write(seed.join("plain.txt"), "plain\n").unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-q", "-m", "init"]);
    git(&seed, &["push", "-q", "origin", "main"]);
    let w1 = root.join("w1");
    git(&root, &["clone", "-q", &url, w1.to_str().unwrap()]);
    git(&w1, &["lfs", "install", "--local"]);
    Some(Fx {
        _t: t,
        root,
        origin,
        w1,
    })
}

fn is_pointer(dir: &Path, rev: &str) -> bool {
    git(dir, &["cat-file", "blob", rev]).starts_with(agentvc_core::lfs::POINTER_VERSION)
}

/// Push a change of `file` to origin from a scratch clone.
fn advance_origin(f: &Fx, file: &str, data: &[u8]) {
    let tmp = f.root.join("scratch");
    let _ = fs::remove_dir_all(&tmp);
    let url = file_url(&f.origin);
    git(&f.root, &["clone", "-q", &url, tmp.to_str().unwrap()]);
    fs::write(tmp.join(file), data).unwrap();
    git(&tmp, &["commit", "-q", "-am", "upstream"]);
    git(&tmp, &["push", "-q", "origin", "main"]);
}

/// The working tree as agentvc captures it is git's tree, LFS pointers
/// included, so nothing looks changed; writing it out gives content back.
#[test]
fn capture_matches_git_and_materialize_smudges() {
    let Some(f) = setup() else { return };
    assert_eq!(fs::read_to_string(f.w1.join("data.dat")).unwrap(), TEXT);
    let store = ObjectStore::new(f.w1.join(".git").join("agentvc-test-objects"));
    let tree = snapshot::capture(&store, &f.w1).unwrap();
    assert_eq!(tree.to_hex(), git(&f.w1, &["rev-parse", "HEAD^{tree}"]));

    // A new LFS file: a pointer, with its content in the LFS store.
    fs::write(f.w1.join("new.dat"), "fresh\n").unwrap();
    let tree = snapshot::capture(&store, &f.w1).unwrap();
    let out = f.root.join("out");
    snapshot::materialize(&store, &tree, &out).unwrap();
    assert_eq!(fs::read_to_string(out.join("new.dat")).unwrap(), "fresh\n");
    assert_eq!(fs::read_to_string(out.join("data.dat")).unwrap(), TEXT);
    assert_eq!(fs::read(out.join("blob.dat")).unwrap(), [0u8, 1, 2, 3, 255]);
    git(&f.w1, &["add", "new.dat"]);
    assert_eq!(
        git(&f.w1, &["ls-files", "-s", "new.dat"])
            .split(' ')
            .nth(1)
            .unwrap(),
        {
            let files = snapshot::flatten(&store, &tree).unwrap();
            files["new.dat"].1.to_hex()
        }
    );
}

/// Both sides changed different lines of an LFS text file: the restack
/// merges the content and stores a valid pointer.
#[test]
fn restack_merges_lfs_text_content() {
    let Some(f) = setup() else { return };
    let mut w = Window::open(&f.w1).unwrap();
    fs::write(f.w1.join("data.dat"), TEXT.replace("9\n", "nine\n")).unwrap();
    w.create(Some("mine"), Some("edit data"), true).unwrap();
    advance_origin(&f, "data.dat", TEXT.replace("1\n", "one\n").as_bytes());

    let mut w = Window::open(&f.w1).unwrap();
    let r = w.sync(true, false, false).unwrap();
    assert!(r.restack.conflict.is_none());
    assert!(is_pointer(&f.w1, "mine:data.dat"));
    let content = fs::read_to_string(f.w1.join("data.dat")).unwrap();
    assert_eq!(content, "one\n2\n3\n4\n5\n6\n7\n8\nnine\n");
    git(&f.w1, &["lfs", "fsck"]);
    assert_eq!(git(&f.w1, &["status", "--porcelain"]), "");
}

/// A real clash in an LFS text file stops in the checkout with markers
/// around content, not around pointer lines; a binary one keeps our side.
#[test]
fn kept_conflicts_show_lfs_content() {
    let Some(f) = setup() else { return };
    let mut w = Window::open(&f.w1).unwrap();
    fs::write(f.w1.join("data.dat"), TEXT.replace("5\n", "mine\n")).unwrap();
    w.create(Some("mine"), Some("edit data"), true).unwrap();
    advance_origin(&f, "data.dat", TEXT.replace("5\n", "theirs\n").as_bytes());

    let mut w = Window::open(&f.w1).unwrap();
    let e = w.sync(true, false, false).unwrap_err();
    assert_eq!(e.code(), "conflict");
    let mut w = Window::open(&f.w1).unwrap();
    let r = w.sync(true, false, true).unwrap();
    assert!(r.restack.kept_conflicts);
    let text = fs::read_to_string(f.w1.join("data.dat")).unwrap();
    assert!(text.contains("<<<<<<< "), "{text}");
    assert!(
        text.contains("mine\n") && text.contains("theirs\n"),
        "{text}"
    );
    assert!(!text.contains("oid sha256:"), "{text}");
}

#[test]
fn binary_lfs_clash_stays_a_conflict() {
    let Some(f) = setup() else { return };
    let mut w = Window::open(&f.w1).unwrap();
    fs::write(f.w1.join("blob.dat"), [9u8, 0, 9]).unwrap();
    w.create(Some("mine"), Some("edit blob"), true).unwrap();
    advance_origin(&f, "blob.dat", &[7u8, 0, 7]);

    let mut w = Window::open(&f.w1).unwrap();
    let e = w.sync(true, false, false).unwrap_err();
    assert_eq!(e.code(), "conflict");
    let mut w = Window::open(&f.w1).unwrap();
    w.sync(true, false, true).unwrap();
    // Our side (the trunk's) as content, as git leaves binary conflicts.
    assert_eq!(fs::read(f.w1.join("blob.dat")).unwrap(), [7u8, 0, 7]);
}
