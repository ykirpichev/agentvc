//! Git LFS (#79): files git stores as small pointer blobs while the
//! checkout holds the real content.
//!
//! agentvc's stores hold what git holds, so a captured working tree turns
//! LFS-tracked files into the same pointers `git lfs clean` writes (and
//! copies the content into `.git/lfs/objects`, as git does on `git add`).
//! Writing a stored tree back into a folder turns pointers into content
//! again, from the local LFS store or, failing that, `git lfs smudge`.
//! Merges of LFS files merge their content, not their pointers.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

/// First line of every LFS pointer.
pub const POINTER_VERSION: &str = "version https://git-lfs.github.com/spec/v1";

/// Pointers are tiny; anything bigger is content.
const MAX_POINTER_BYTES: usize = 1024;

/// An LFS pointer: the content's sha256 and size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pointer {
    /// Hex sha256 of the content.
    pub oid: String,
    pub size: u64,
}

impl Pointer {
    /// The pointer of `content`, as `git lfs clean` writes it.
    pub fn of(content: &[u8]) -> Pointer {
        Pointer {
            oid: hex::encode(Sha256::digest(content)),
            size: content.len() as u64,
        }
    }

    /// The pointer file's text.
    pub fn text(&self) -> String {
        format!(
            "{POINTER_VERSION}\noid sha256:{}\nsize {}\n",
            self.oid, self.size
        )
    }
}

/// Parse an LFS pointer (spec v1: `version` first, then keys in order,
/// `oid sha256:<64 hex>` and `size <n>` required). `None` for anything else.
pub fn parse_pointer(data: &[u8]) -> Option<Pointer> {
    if data.len() > MAX_POINTER_BYTES || !data.starts_with(POINTER_VERSION.as_bytes()) {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?;
    let mut lines = text.lines();
    if lines.next()? != POINTER_VERSION {
        return None;
    }
    let (mut oid, mut size) = (None, None);
    for l in lines {
        if l.is_empty() {
            continue;
        }
        let (k, v) = l.split_once(' ')?;
        match k {
            "oid" => {
                let h = v.strip_prefix("sha256:")?;
                if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                oid = Some(h.to_ascii_lowercase());
            }
            "size" => size = Some(v.parse::<u64>().ok()?),
            // Extensions and future keys: lowercase words.
            _ if k.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.'
            }) => {}
            _ => return None,
        }
    }
    Some(Pointer {
        oid: oid?,
        size: size?,
    })
}

/// The LFS side of one git repository.
#[derive(Clone, Debug)]
pub struct Lfs {
    /// A folder of the repository (its checkout, or a worktree).
    dir: PathBuf,
    /// `<common git dir>/lfs/objects`.
    objects: PathBuf,
}

impl Lfs {
    /// The LFS store of the repository containing `dir`, or `None` outside
    /// a git repository.
    pub fn open(dir: &Path) -> Option<Lfs> {
        let out = git(dir)
            .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let common = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        // `lfs.storage` moves the store (relative to the git dir).
        let storage = git(dir)
            .args(["config", "--get", "lfs.storage"])
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|s| common.join(s))
            .unwrap_or_else(|| common.join("lfs"));
        Some(Lfs {
            dir: dir.to_path_buf(),
            objects: storage.join("objects"),
        })
    }

    fn object_path(&self, oid: &str) -> PathBuf {
        self.objects.join(&oid[..2]).join(&oid[2..4]).join(oid)
    }

    /// The content of `p` if the local LFS store has it.
    pub fn local(&self, p: &Pointer) -> Option<Vec<u8>> {
        let data = fs::read(self.object_path(&p.oid)).ok()?;
        (data.len() as u64 == p.size).then_some(data)
    }

    /// The content of `p`: from the local store, else `git lfs smudge`
    /// (which downloads it). `None` if neither has it.
    pub fn content(&self, p: &Pointer, path: &str) -> Option<Vec<u8>> {
        if let Some(d) = self.local(p) {
            return Some(d);
        }
        let mut child = git(&self.dir)
            .args(["lfs", "smudge", "--", path])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let text = p.text();
        child.stdin.take()?.write_all(text.as_bytes()).ok()?;
        let out = child.wait_with_output().ok()?;
        // Without the object git-lfs passes the pointer through.
        (out.status.success()
            && out.stdout.len() as u64 == p.size
            && parse_pointer(&out.stdout) != Some(p.clone()))
        .then_some(out.stdout)
        .or_else(|| (p.size == 0).then(Vec::new))
    }

    /// What a checkout holds for the stored blob `data` at `path`: the
    /// content if it is a pointer whose content can be had, else `data`.
    pub fn smudge(&self, path: &str, data: Vec<u8>) -> Vec<u8> {
        match parse_pointer(&data) {
            Some(p) => self.content(&p, path).unwrap_or(data),
            None => data,
        }
    }

    /// The pointer for `content` at a path git stores in LFS, saving the
    /// content in the local LFS store as `git add` would. Content that is
    /// a pointer already stays as it is.
    pub fn clean(&self, content: &[u8]) -> Vec<u8> {
        if parse_pointer(content).is_some() {
            return content.to_vec();
        }
        let p = Pointer::of(content);
        let dest = self.object_path(&p.oid);
        if !dest.is_file() {
            if let Some(dir) = dest.parent() {
                let _ = fs::create_dir_all(dir);
                let tmp = dir.join(format!(".{}.{}.tmp", p.oid, std::process::id()));
                if fs::write(&tmp, content).is_ok() && fs::rename(&tmp, &dest).is_err() {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }
        p.text().into_bytes()
    }

    /// Which of `paths` (relative to this repository's top level, or to
    /// `dir` when it is the top level) git stores in LFS: `filter=lfs`.
    pub fn tracked(&self, paths: &[String]) -> BTreeSet<String> {
        lfs_paths(&self.dir, paths)
    }
}

/// An [`Lfs`] opened only when a pointer turns up, for writing stored
/// trees into folders: repositories without LFS never pay for it.
pub struct Smudger {
    from: PathBuf,
    lfs: std::cell::OnceCell<Option<Lfs>>,
}

impl Smudger {
    /// For the repository containing `dir`.
    pub fn new(dir: &Path) -> Smudger {
        Smudger {
            from: dir.to_path_buf(),
            lfs: std::cell::OnceCell::new(),
        }
    }

    /// For showing a stored blob: its LFS pointer, if it is one, and the
    /// content from the local LFS store when it has it (never downloads).
    pub fn show(&self, data: Vec<u8>) -> (Vec<u8>, Option<Pointer>) {
        let Some(p) = parse_pointer(&data) else {
            return (data, None);
        };
        match self
            .lfs
            .get_or_init(|| Lfs::open(&self.from))
            .as_ref()
            .and_then(|l| l.local(&p))
        {
            Some(c) => (c, Some(p)),
            None => (data, Some(p)),
        }
    }

    /// [`Lfs::smudge`].
    pub fn smudge(&self, path: &str, data: Vec<u8>) -> Vec<u8> {
        if parse_pointer(&data).is_none() {
            return data;
        }
        match self.lfs.get_or_init(|| Lfs::open(&self.from)) {
            Some(l) => l.smudge(path, data),
            None => data,
        }
    }
}

/// Which of `paths` (relative to `dir`) have `filter=lfs`, by `git
/// check-attr`. Empty outside a git repository.
pub fn lfs_paths(dir: &Path, paths: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if paths.is_empty() {
        return out;
    }
    let Ok(mut child) = git(dir)
        .args(["check-attr", "-z", "--stdin", "filter"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return out;
    };
    let input: Vec<u8> = paths
        .iter()
        .flat_map(|p| p.bytes().chain(std::iter::once(0)))
        .collect();
    let stdin = child.stdin.take();
    // Feed from a thread: check-attr answers as it reads.
    let feeder = std::thread::spawn(move || {
        if let Some(mut s) = stdin {
            let _ = s.write_all(&input);
        }
    });
    let Ok(res) = child.wait_with_output() else {
        return out;
    };
    let _ = feeder.join();
    let text = String::from_utf8_lossy(&res.stdout);
    let fields: Vec<&str> = text.split('\0').collect();
    for f in fields.chunks(3) {
        if let [path, _, "lfs"] = f {
            out.insert(path.to_string());
        }
    }
    out
}

/// Whether a `.gitattributes` text sends anything to LFS.
pub fn attributes_mention_lfs(text: &str) -> bool {
    text.contains("filter=lfs")
}

/// A pointer if all present sides of a merge are LFS pointers (and at
/// least one is): the three-way merge then has to merge contents.
pub fn all_pointers(sides: &[Option<&[u8]>]) -> Option<Vec<Option<Pointer>>> {
    let mut any = false;
    let mut out = Vec::new();
    for s in sides {
        match s {
            Some(d) => {
                let p = parse_pointer(d)?;
                any = true;
                out.push(Some(p));
            }
            None => out.push(None),
        }
    }
    any.then_some(out)
}

/// After git stopped on a conflict in the checkout `dir` (a `git rebase`),
/// put the content of each conflicted LFS file in its place instead of
/// the pointer lines with conflict markers git leaves (#79): text gets
/// conflict markers around content, binary keeps our side as git does for
/// binary files. The index keeps the conflict; `git add` stores the
/// resolution as a pointer again. Returns the paths it rewrote.
pub fn checkout_conflicts_to_content(dir: &Path, ours: &str, theirs: &str) -> Vec<String> {
    let Ok(out) = git(dir).args(["ls-files", "-u", "-z"]).output() else {
        return Vec::new();
    };
    // path -> stages 1..3 blob ids
    let mut stages: std::collections::BTreeMap<String, [Option<String>; 3]> = Default::default();
    for rec in out.stdout.split(|b| *b == 0) {
        let Ok(rec) = std::str::from_utf8(rec) else {
            continue;
        };
        let Some((info, path)) = rec.split_once('\t') else {
            continue;
        };
        let parts: Vec<&str> = info.split(' ').collect();
        if let [mode, oid, stage] = parts.as_slice() {
            if *mode != "100644" && *mode != "100755" {
                continue;
            }
            if let Ok(n @ 1..=3) = stage.parse::<usize>() {
                stages.entry(path.to_string()).or_default()[n - 1] = Some(oid.to_string());
            }
        }
    }
    if stages.is_empty() {
        return Vec::new();
    }
    let Some(lfs) = Lfs::open(dir) else {
        return Vec::new();
    };
    let top = git(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or_else(|| dir.to_path_buf());
    let blob = |oid: &str| -> Option<Vec<u8>> {
        let o = git(dir).args(["cat-file", "blob", oid]).output().ok()?;
        o.status.success().then_some(o.stdout)
    };
    let sides = crate::resolve::Sides {
        ours: ours.to_string(),
        theirs: theirs.to_string(),
        theirs_first: false,
    };
    let mut done = Vec::new();
    for (path, st) in stages {
        let (Some(o), Some(t)) = (&st[1], &st[2]) else {
            continue;
        };
        let (Some(o), Some(t)) = (blob(o), blob(t)) else {
            continue;
        };
        let b = st[0].as_deref().and_then(blob);
        let (Some(po), Some(pt)) = (parse_pointer(&o), parse_pointer(&t)) else {
            continue;
        };
        let pb = match &b {
            Some(d) => match parse_pointer(d) {
                Some(p) => Some(p),
                None => continue,
            },
            None => None,
        };
        let (Some(co), Some(ct)) = (lfs.content(&po, &path), lfs.content(&pt, &path)) else {
            continue;
        };
        let cb = match &pb {
            Some(p) => match lfs.content(p, &path) {
                Some(c) => Some(c),
                None => continue,
            },
            None => None,
        };
        let text = |d: &[u8]| {
            std::str::from_utf8(d)
                .ok()
                .filter(|t| !t.contains('\0'))
                .map(str::to_string)
        };
        let small = [Some(&co), Some(&ct), cb.as_ref()]
            .iter()
            .flatten()
            .all(|d| d.len() as u64 <= 16 << 20);
        let merged = match (small, text(&co), text(&ct), cb.as_deref().map(text)) {
            (true, Some(o), Some(t), None) => Some((None, o, t)),
            (true, Some(o), Some(t), Some(Some(b))) => Some((Some(b), o, t)),
            _ => None,
        }
        .map(|(b, o, t)| {
            crate::resolve::merge_file(
                b.as_deref(),
                &o,
                &t,
                crate::resolve::Strategy::None,
                None,
                &sides,
            )
            .text
            .into_bytes()
        });
        // Binary: our side, as git leaves a binary conflict.
        let data = merged.unwrap_or(co);
        if fs::write(top.join(&path), data).is_ok() {
            done.push(path);
        }
    }
    done
}

fn git(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_round_trip() {
        let p = Pointer::of(b"hello\n");
        assert_eq!(p.size, 6);
        let t = p.text();
        assert_eq!(parse_pointer(t.as_bytes()), Some(p));
        assert!(parse_pointer(b"hello").is_none());
        assert!(parse_pointer(
            b"version https://git-lfs.github.com/spec/v1\noid sha256:xyz\nsize 1\n"
        )
        .is_none());
        // Conflict markers inside a pointer are not a pointer.
        let marked = format!(
            "{POINTER_VERSION}\n<<<<<<< a\noid sha256:{}\nsize 1\n",
            "0".repeat(64)
        );
        assert!(parse_pointer(marked.as_bytes()).is_none());
    }

    #[test]
    fn matches_git_lfs_clean() {
        // `printf 'hello\n' | git lfs clean`
        assert_eq!(
            Pointer::of(b"hello\n").text(),
            "version https://git-lfs.github.com/spec/v1\noid sha256:5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03\nsize 6\n"
        );
    }
}
