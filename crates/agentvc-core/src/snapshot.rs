//! Capturing a directory as a git tree, writing a tree back out, and diffing
//! two trees.
//!
//! Capture follows git's view of the world: `.gitignore` rules apply, `.git`
//! and `.agentvc` are skipped, and empty directories are not recorded.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ignore::WalkState;

use serde::Serialize;

use crate::error::{Error, IoContext, Result};
use crate::index::{Stat, StatIndex};
use crate::objects::{Mode, ObjectStore, Oid, TreeEntry};

/// Directory names never captured in a snapshot, at any depth.
pub const ALWAYS_SKIPPED: &[&str] = &[".git", ".agentvc"];

/// Files (relative to the view root) never captured: machine-local settings
/// such as the Claude Code hook config written by `agentvc hooks`.
pub const ALWAYS_SKIPPED_FILES: &[&str] = &[".claude/settings.local.json"];

/// Capture `dir` into `store` and return the root tree id.
pub fn capture(store: &ObjectStore, dir: &Path) -> Result<Oid> {
    capture_indexed(store, dir, None)
}

/// Capture `dir`, reusing blob ids from the stat index at `index_path` for
/// files whose size, mtime, inode and mode are unchanged, and rewriting the
/// index afterwards.
pub fn capture_indexed(store: &ObjectStore, dir: &Path, index_path: Option<&Path>) -> Result<Oid> {
    capture_with_modes(store, dir, index_path, None)
}

/// [`capture_indexed`], taking file modes the filesystem can't express from
/// `modes_from` (the attempt's previous tree), as git does with
/// `core.fileMode=false` and `core.symlinks=false`: on Windows a file that
/// was executable stays executable, and a symlink checked out as a plain
/// file holding its target stays a symlink. Elsewhere the filesystem is
/// the truth and `modes_from` is not read.
pub fn capture_with_modes(
    store: &ObjectStore,
    dir: &Path,
    index_path: Option<&Path>,
    modes_from: Option<&Oid>,
) -> Result<Oid> {
    #[cfg(unix)]
    let previous: BTreeMap<String, (Mode, Oid)> = {
        let _ = modes_from;
        BTreeMap::new()
    };
    #[cfg(not(unix))]
    let previous = match modes_from {
        Some(t) => flatten(store, t).unwrap_or_default(),
        // No earlier tree (the first snapshot of the checkout): git's index
        // knows the modes the checkout can't show.
        None => git_index_modes(dir),
    };
    let mut index = index_path.map(StatIndex::load).unwrap_or_default();
    let mut files: BTreeMap<PathBuf, (Mode, Oid)> = BTreeMap::new();
    let walker = ignore::WalkBuilder::new(dir)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(false)
        .git_global(false)
        .require_git(false)
        .parents(false)
        .follow_links(false)
        .filter_entry({
            let root = dir.to_path_buf();
            move |e| {
                let is_dir = e.file_type().is_some_and(|t| t.is_dir());
                // `.git` is never content, also as the file that links a view
                // (or a submodule) to its git directory.
                if e.file_name() == ".git"
                    || (is_dir && ALWAYS_SKIPPED.iter().any(|s| e.file_name() == *s))
                {
                    return false;
                }
                let rel = e.path().strip_prefix(&root).unwrap_or(e.path());
                !ALWAYS_SKIPPED_FILES.iter().any(|f| rel == Path::new(f))
            }
        })
        .build_parallel();

    // Walk and stat in parallel; stats dominate the cost of an unchanged view.
    let found: Mutex<Vec<(PathBuf, bool, fs::Metadata)>> = Mutex::new(Vec::new());
    let failure: Mutex<Option<Error>> = Mutex::new(None);
    walker.run(|| {
        Box::new(|entry| {
            let fail = |e: Error| {
                failure.lock().expect("lock").get_or_insert(e);
                WalkState::Quit
            };
            let entry = match entry {
                Ok(e) => e,
                Err(e) => return fail(e.into()),
            };
            let Some(ft) = entry.file_type() else {
                return WalkState::Continue;
            };
            if !(ft.is_symlink() || ft.is_file()) {
                return WalkState::Continue;
            }
            let path = entry.path();
            let meta = match fs::symlink_metadata(path) {
                Ok(m) => m,
                Err(source) => {
                    return fail(Error::Io {
                        path: path.to_path_buf(),
                        source,
                    })
                }
            };
            let rel = path
                .strip_prefix(dir)
                .expect("walk stays under dir")
                .to_path_buf();
            found
                .lock()
                .expect("lock")
                .push((rel, ft.is_symlink(), meta));
            WalkState::Continue
        })
    });
    if let Some(e) = failure.into_inner().expect("lock") {
        return Err(e);
    }

    // Path, symlink, mode, stat and the blob id the stat index trusts.
    let found: Vec<(PathBuf, String, bool, Mode, Stat, Option<Oid>)> = found
        .into_inner()
        .expect("lock")
        .into_iter()
        .map(|(rel, is_symlink, meta)| {
            let key = rel.to_string_lossy().replace('\\', "/");
            let mode = if is_symlink {
                Mode::Symlink
            } else {
                match (mode_from_meta(&meta), previous.get(&key)) {
                    (Mode::File, Some((m @ (Mode::Executable | Mode::Symlink), _))) => *m,
                    (m, _) => m,
                }
            };
            let stat = Stat::of(&meta, mode);
            let cached = index.lookup(&rel, &stat);
            (rel, key, is_symlink, mode, stat, cached)
        })
        .collect();
    // Git LFS (#79): files git keeps as pointers are captured as those
    // pointers, so trees match git's and a checkout's content never looks
    // changed against its commit. Looked up only when a `.gitattributes`
    // mentions LFS, and only for files that are hashed again.
    let lfs = found
        .iter()
        .any(|(rel, _, link, ..)| {
            !link
                && rel.file_name().is_some_and(|n| n == ".gitattributes")
                && fs::read_to_string(dir.join(rel))
                    .is_ok_and(|t| crate::lfs::attributes_mention_lfs(&t))
        })
        .then(|| crate::lfs::Lfs::open(dir))
        .flatten();
    let lfs_tracked = match &lfs {
        Some(l) => l.tracked(
            &found
                .iter()
                .filter(|(_, _, link, _, _, cached)| !link && cached.is_none())
                .map(|(_, key, ..)| key.clone())
                .collect::<Vec<_>>(),
        ),
        None => Default::default(),
    };

    // Files to read and hash, in parallel: the first snapshot has them all.
    let oids: Vec<Result<Oid>> =
        crate::par::map(&found, 32, |(rel, key, is_symlink, _, _, cached)| {
            let path = dir.join(rel);
            Ok(match cached {
                Some(oid) => *oid,
                None if *is_symlink => {
                    let target = fs::read_link(&path).at(&path)?;
                    store.write_blob(target.to_string_lossy().as_bytes())?
                }
                None => {
                    let data = fs::read(&path).at(&path)?;
                    match &lfs {
                        Some(l) if lfs_tracked.contains(key) => {
                            store.write_blob(&l.clean(&data))?
                        }
                        _ => store.write_blob(&data)?,
                    }
                }
            })
        });
    for ((rel, _, _, mode, stat, cached), oid) in found.into_iter().zip(oids) {
        let oid = oid?;
        index.record(rel.clone(), stat, oid, cached.is_some());
        files.insert(rel, (mode, oid));
    }
    let tree = build_tree(store, &files, Path::new(""))?;
    if let Some(p) = index_path.filter(|_| index.is_dirty()) {
        index.save(p)?;
    }
    Ok(tree)
}

#[cfg(unix)]
fn mode_from_meta(meta: &fs::Metadata) -> Mode {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 != 0 {
        Mode::Executable
    } else {
        Mode::File
    }
}

#[cfg(not(unix))]
fn mode_from_meta(_meta: &fs::Metadata) -> Mode {
    Mode::File
}

/// Executable and symlink entries of the git index of `dir`, if it is a
/// git checkout (empty otherwise).
#[cfg(not(unix))]
fn git_index_modes(dir: &Path) -> BTreeMap<String, (Mode, Oid)> {
    let Ok(out) = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["ls-files", "-s", "-z"])
        .output()
    else {
        return BTreeMap::new();
    };
    out.stdout
        .split(|b| *b == 0)
        .filter_map(|rec| {
            let rec = std::str::from_utf8(rec).ok()?;
            let (info, path) = rec.split_once('\t')?;
            let mut parts = info.split_whitespace();
            let mode = match parts.next()? {
                "100755" => Mode::Executable,
                "120000" => Mode::Symlink,
                _ => return None,
            };
            let oid = Oid::from_hex(parts.next()?).ok()?;
            Some((path.to_string(), (mode, oid)))
        })
        .collect()
}

/// Build the tree for directory `prefix` from a flat, sorted map of files.
fn build_tree(
    store: &ObjectStore,
    files: &BTreeMap<PathBuf, (Mode, Oid)>,
    prefix: &Path,
) -> Result<Oid> {
    let mut entries = Vec::new();
    let mut subdirs: Vec<String> = Vec::new();
    for (path, (mode, oid)) in files.range(prefix.to_path_buf()..) {
        let Ok(rest) = path.strip_prefix(prefix) else {
            break;
        };
        let mut comps = rest.components();
        let first = comps
            .next()
            .expect("file path is non-empty")
            .as_os_str()
            .to_string_lossy()
            .into_owned();
        if comps.next().is_none() {
            entries.push(TreeEntry {
                name: first,
                mode: *mode,
                oid: *oid,
            });
        } else if subdirs.last() != Some(&first) {
            subdirs.push(first);
        }
    }
    for name in subdirs {
        let oid = build_tree(store, files, &prefix.join(&name))?;
        entries.push(TreeEntry {
            name,
            mode: Mode::Tree,
            oid,
        });
    }
    store.write_tree(&mut entries)
}

/// Write a tree from a flat map of paths (as [`flatten`] returns) and
/// return its id.
pub fn tree_from_files(store: &ObjectStore, files: &BTreeMap<String, (Mode, Oid)>) -> Result<Oid> {
    let files: BTreeMap<PathBuf, (Mode, Oid)> =
        files.iter().map(|(p, v)| (PathBuf::from(p), *v)).collect();
    build_tree(store, &files, Path::new(""))
}

/// Write the tree `oid` out into `dest`, which must not exist yet. Git LFS
/// pointers are written as their content where it can be had (#79).
pub fn materialize(store: &ObjectStore, oid: &Oid, dest: &Path) -> Result<()> {
    let lfs = crate::lfs::Smudger::new(store.root());
    materialize_into(store, oid, dest, "", &lfs)
}

fn materialize_into(
    store: &ObjectStore,
    oid: &Oid,
    dest: &Path,
    prefix: &str,
    lfs: &crate::lfs::Smudger,
) -> Result<()> {
    fs::create_dir_all(dest).at(dest)?;
    for e in store.read_tree(oid)? {
        let path = dest.join(&e.name);
        let rel = format!("{prefix}{}", e.name);
        match e.mode {
            Mode::Tree => materialize_into(store, &e.oid, &path, &format!("{rel}/"), lfs)?,
            Mode::File | Mode::Executable => {
                fs::write(&path, lfs.smudge(&rel, store.read_blob(&e.oid)?)).at(&path)?;
                #[cfg(unix)]
                if e.mode == Mode::Executable {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).at(&path)?;
                }
            }
            Mode::Symlink => {
                let target = String::from_utf8_lossy(&store.read_blob(&e.oid)?).into_owned();
                #[cfg(unix)]
                std::os::unix::fs::symlink(&target, &path).at(&path)?;
                #[cfg(not(unix))]
                fs::write(&path, target).at(&path)?;
            }
        }
    }
    Ok(())
}

/// Flatten a tree into `path -> (mode, blob id)`.
pub fn flatten(store: &ObjectStore, oid: &Oid) -> Result<BTreeMap<String, (Mode, Oid)>> {
    let mut out = BTreeMap::new();
    flatten_into(store, oid, "", &mut out)?;
    Ok(out)
}

fn flatten_into(
    store: &ObjectStore,
    oid: &Oid,
    prefix: &str,
    out: &mut BTreeMap<String, (Mode, Oid)>,
) -> Result<()> {
    for e in store.read_tree(oid)? {
        let path = format!("{prefix}{}", e.name);
        if e.mode == Mode::Tree {
            flatten_into(store, &e.oid, &format!("{path}/"), out)?;
        } else {
            out.insert(path, (e.mode, e.oid));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Added,
    Modified,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FileChange {
    pub path: String,
    pub kind: ChangeKind,
}

/// Files that differ between trees `a` and `b`, sorted by path.
pub fn diff(store: &ObjectStore, a: &Oid, b: &Oid) -> Result<Vec<FileChange>> {
    let mut out = Vec::new();
    diff_into(store, Some(a), Some(b), "", &mut out)?;
    out.sort_by(|x, y| x.path.cmp(&y.path));
    Ok(out)
}

fn subtree(e: Option<&(Mode, Oid)>) -> Option<&Oid> {
    e.filter(|(m, _)| *m == Mode::Tree).map(|(_, o)| o)
}

/// Walk two trees together, skipping subtrees with the same id, so a diff
/// costs what changed rather than the size of the tree.
fn diff_into(
    store: &ObjectStore,
    a: Option<&Oid>,
    b: Option<&Oid>,
    prefix: &str,
    out: &mut Vec<FileChange>,
) -> Result<()> {
    if a == b {
        return Ok(());
    }
    let read = |t: Option<&Oid>| -> Result<BTreeMap<String, (Mode, Oid)>> {
        Ok(match t {
            Some(t) => store
                .read_tree(t)?
                .into_iter()
                .map(|e| (e.name, (e.mode, e.oid)))
                .collect(),
            None => BTreeMap::new(),
        })
    };
    let (ea, eb) = (read(a)?, read(b)?);
    let names: std::collections::BTreeSet<&String> = ea.keys().chain(eb.keys()).collect();
    for name in names {
        let path = format!("{prefix}{name}");
        let (x, y) = (ea.get(name), eb.get(name));
        let (tx, ty) = (subtree(x), subtree(y));
        let (bx, by) = (
            x.filter(|e| e.0 != Mode::Tree),
            y.filter(|e| e.0 != Mode::Tree),
        );
        // Directories on either side recurse; a file that became a directory
        // (or back) is a removal plus additions.
        if tx.is_some() || ty.is_some() {
            diff_into(store, tx, ty, &format!("{path}/"), out)?;
        }
        let kind = match (bx, by) {
            (Some(_), None) => Some(ChangeKind::Removed),
            (None, Some(_)) => Some(ChangeKind::Added),
            (Some(p), Some(q)) if p != q => Some(ChangeKind::Modified),
            _ => None,
        };
        if let Some(kind) = kind {
            out.push(FileChange { path, kind });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rename that only changes case (`readme.md` -> `README.md`) is a
    /// rename in the tree, also on case-insensitive filesystems (macOS APFS,
    /// Windows NTFS), and the view materializes with the new name.
    #[test]
    fn case_only_rename_is_recorded() {
        let (tmp, store, work) = setup();
        fs::write(work.join("notes.md"), "n\n").unwrap();
        let before = capture(&store, &work).unwrap();
        fs::rename(work.join("notes.md"), work.join("NOTES.md")).unwrap();
        let after = capture(&store, &work).unwrap();
        let changes = diff(&store, &before, &after).unwrap();
        let paths: Vec<(&str, ChangeKind)> =
            changes.iter().map(|c| (c.path.as_str(), c.kind)).collect();
        assert!(
            paths.contains(&("NOTES.md", ChangeKind::Added)),
            "{paths:?}"
        );
        assert!(
            paths.contains(&("notes.md", ChangeKind::Removed)),
            "{paths:?}"
        );
        let out = tmp.path().join("out");
        materialize(&store, &after, &out).unwrap();
        let names: Vec<String> = fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.contains(&"NOTES.md".to_string()), "{names:?}");
        assert!(!names.contains(&"notes.md".to_string()), "{names:?}");
    }

    /// On Windows the filesystem has no executable bit or (by default)
    /// symlinks; modes come from the previous tree, as git keeps them with
    /// `core.fileMode=false` and `core.symlinks=false`.
    #[test]
    fn modes_the_filesystem_cant_show_come_from_the_previous_tree() {
        let (_tmp, store, work) = setup();
        let base = capture(&store, &work).unwrap();
        // Pretend README.md was executable in the previous tree.
        let mut files = flatten(&store, &base).unwrap();
        files.get_mut("README.md").unwrap().0 = Mode::Executable;
        let prev = tree_from_files(&store, &files).unwrap();
        let now = capture_with_modes(&store, &work, None, Some(&prev)).unwrap();
        let mode = flatten(&store, &now).unwrap()["README.md"].0;
        if cfg!(unix) {
            assert_eq!(mode, Mode::File, "the filesystem is the truth here");
        } else {
            assert_eq!(mode, Mode::Executable);
        }
    }

    fn setup() -> (tempfile::TempDir, ObjectStore, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let store = ObjectStore::new(tmp.path().join("objects"));
        let work = tmp.path().join("work");
        fs::create_dir_all(work.join("src/nested")).unwrap();
        fs::write(work.join("README.md"), "hi\n").unwrap();
        fs::write(work.join("src/lib.rs"), "fn a() {}\n").unwrap();
        fs::write(work.join("src/nested/x.txt"), "x\n").unwrap();
        fs::write(work.join(".gitignore"), "target/\n").unwrap();
        fs::create_dir_all(work.join(".claude")).unwrap();
        fs::write(work.join(".claude/settings.local.json"), "{}").unwrap();
        fs::create_dir_all(work.join("target")).unwrap();
        fs::write(work.join("target/big.bin"), "ignored").unwrap();
        fs::create_dir_all(work.join(".git")).unwrap();
        fs::write(work.join(".git/HEAD"), "ref").unwrap();
        (tmp, store, work)
    }

    #[test]
    fn capture_skips_ignored_and_round_trips() {
        let (tmp, store, work) = setup();
        let tree = capture(&store, &work).unwrap();
        let files = flatten(&store, &tree).unwrap();
        let names: Vec<_> = files.keys().cloned().collect();
        assert_eq!(
            names,
            vec![".gitignore", "README.md", "src/lib.rs", "src/nested/x.txt"]
        );

        let out = tmp.path().join("out");
        materialize(&store, &tree, &out).unwrap();
        assert_eq!(
            fs::read_to_string(out.join("src/lib.rs")).unwrap(),
            "fn a() {}\n"
        );
        assert_eq!(capture(&store, &out).unwrap(), tree);
    }

    #[test]
    fn index_skips_unchanged_files_and_sees_edits() {
        let (tmp, store, work) = setup();
        let idx = tmp.path().join("index");
        let plain = capture(&store, &work).unwrap();
        // First indexed capture: everything is a miss, same tree as unindexed.
        assert_eq!(capture_indexed(&store, &work, Some(&idx)).unwrap(), plain);

        // Age the index so entries are not racy, then capture again.
        let mut text = fs::read_to_string(&idx).unwrap();
        let header_end = text.find('\n').unwrap();
        text.replace_range(..header_end, "agentvc-index v2 99999999999999999999");
        fs::write(&idx, &text).unwrap();
        let mut loaded = StatIndex::load(&idx);
        let rel = Path::new("src/lib.rs");
        let meta = fs::symlink_metadata(work.join(rel)).unwrap();
        assert!(loaded.lookup(rel, &Stat::of(&meta, Mode::File)).is_some());

        // An edit that keeps the size is still seen (mtime/inode change).
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(work.join("src/lib.rs"), "fn z() {}\n").unwrap();
        fs::write(&idx, &text).unwrap();
        let t2 = capture_indexed(&store, &work, Some(&idx)).unwrap();
        assert_ne!(t2, plain);
        assert_eq!(t2, capture(&store, &work).unwrap());
    }

    #[test]
    fn racy_entries_are_rehashed() {
        let (tmp, store, work) = setup();
        let idx = tmp.path().join("index");
        capture_indexed(&store, &work, Some(&idx)).unwrap();
        // Files were written just now, inside the racy window: no hits.
        let mut loaded = StatIndex::load(&idx);
        let rel = Path::new("README.md");
        let meta = fs::symlink_metadata(work.join(rel)).unwrap();
        assert!(loaded.lookup(rel, &Stat::of(&meta, Mode::File)).is_none());
    }

    #[test]
    fn capture_is_deterministic_and_diff_reports_changes() {
        let (_tmp, store, work) = setup();
        let t1 = capture(&store, &work).unwrap();
        assert_eq!(capture(&store, &work).unwrap(), t1);

        fs::write(work.join("src/lib.rs"), "fn b() {}\n").unwrap();
        fs::remove_file(work.join("README.md")).unwrap();
        fs::write(work.join("NEW.md"), "new\n").unwrap();
        let t2 = capture(&store, &work).unwrap();
        let d = diff(&store, &t1, &t2).unwrap();
        assert_eq!(
            d,
            vec![
                FileChange {
                    path: "NEW.md".into(),
                    kind: ChangeKind::Added
                },
                FileChange {
                    path: "README.md".into(),
                    kind: ChangeKind::Removed
                },
                FileChange {
                    path: "src/lib.rs".into(),
                    kind: ChangeKind::Modified
                },
            ]
        );
    }
}
