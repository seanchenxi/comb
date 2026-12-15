//! Git-backed vault: clone management and `p/<id>/` layout.

use crate::codec::{Codec, codec_for};
use crate::dirs::Dirs;
use crate::entry::{Entry, EntrySet, validate_slug};
use crate::fsutil::write_atomic;
use crate::git::Git;
use crate::hidden::find_invisible;
use crate::project::ProjectId;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

const VAULT_FILE: &str = "comb.vault.yaml";
const INIT_YAML: &str = "format: 1\nencryption: none\n";
const BRANCH: &str = "main";

#[derive(Debug, Deserialize)]
struct VaultFile {
    format: u32,
    encryption: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMeta {
    pub id: ProjectId,
    pub name: String,
    pub remote: Option<String>,
}

pub struct Vault {
    /// Local operations (reset, add, commit…): never killed by a timeout.
    git: Git,
    /// Network operations (fetch, push, ls-remote), bounded by the timeout.
    net: Git,
    codec: Box<dyn Codec>,
}

impl Vault {
    pub fn open_or_clone(dirs: &Dirs, url: &str, timeout: Option<Duration>) -> Result<Vault> {
        Self::open_or_clone_with(dirs, url, &[], timeout)
    }

    /// Like `open_or_clone`, with extra environment for every git call (tests).
    /// `timeout` bounds only the network git calls (clone, push, fetch,
    /// ls-remote); local calls are never killed (a killed reset or commit
    /// would leave the clone half-updated).
    pub fn open_or_clone_with(
        dirs: &Dirs,
        url: &str,
        env: &[(OsString, OsString)],
        timeout: Option<Duration>,
    ) -> Result<Vault> {
        let path = dirs.data.join("vault");
        let with_env = |mut g: Git| {
            for (k, v) in env {
                g = g.with_env(k, v);
            }
            g
        };
        if !path.join(".git").exists() {
            std::fs::create_dir_all(&dirs.data)?;
            let dest = path.to_string_lossy().into_owned();
            with_env(Git::open(&dirs.data))
                .with_timeout(timeout)
                .run(&["clone", "--quiet", "--", url, &dest])?;
        }
        let git = with_env(Git::open(&path));
        let net = with_env(Git::open(&path)).with_timeout(timeout);
        ensure_ready(&git, &net)?;
        let file = path.join(VAULT_FILE);
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        let vf: VaultFile = serde_yaml_ng::from_str(&text)
            .with_context(|| format!("parsing {}", file.display()))?;
        if vf.format != 1 {
            bail!("unsupported vault format {}", vf.format);
        }
        let codec = codec_for(&vf.encryption)?;
        Ok(Vault { git, net, codec })
    }

    /// Handle for local git operations (no timeout).
    pub fn git(&self) -> &Git {
        &self.git
    }

    /// Handle for network git operations (fetch, push), bounded by the timeout.
    pub fn net(&self) -> &Git {
        &self.net
    }

    /// Repairs a clone left dirty by an interrupted run: removes a stale
    /// `index.lock`, aborts a rebase in progress (left by an older comb),
    /// drops uncommitted changes and untracked files. Commits are kept (they
    /// are pending pushes).
    pub fn discard_uncommitted(&self) -> Result<()> {
        let gd = self.git.dir().join(".git");
        // The caller holds the vault lock: no other comb git runs here, so a
        // leftover index.lock is from a killed process.
        let lock = gd.join("index.lock");
        if lock.exists() {
            std::fs::remove_file(&lock)?;
        }
        if gd.join("rebase-merge").exists() || gd.join("rebase-apply").exists() {
            self.git.run(&["rebase", "--abort"])?;
        }
        self.git.run(&["reset", "--quiet", "--hard", "HEAD"])?;
        self.git.run(&["clean", "-fdq"])?;
        Ok(())
    }

    fn project_dir(&self, id: &ProjectId) -> PathBuf {
        self.git.dir().join("p").join(id.as_str())
    }

    pub fn read_entries(&self, id: &ProjectId) -> Result<EntrySet> {
        let dir = self.project_dir(id).join("entries");
        let ext = self.codec.extension();
        let mut out = EntrySet::default();
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
        };
        for item in rd {
            let path = item?.path();
            if path.extension().and_then(|e| e.to_str()) != Some(ext) {
                continue;
            }
            let Some(slug) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let bytes = std::fs::read(&path).map_err(anyhow::Error::from);
            self.add_entry(&mut out, slug, bytes);
        }
        Ok(out)
    }

    /// Entries of `id` as of commit `rev` (e.g. a merge base), without touching
    /// the work tree.
    pub fn read_entries_at(&self, id: &ProjectId, rev: &str) -> Result<EntrySet> {
        let ext = self.codec.extension();
        let prefix = format!("p/{}/entries/", id.as_str());
        let mut out = EntrySet::default();
        let listing = self
            .git
            .run(&["ls-tree", "-z", "--name-only", rev, &prefix])?;
        for path in listing.split('\0').filter(|p| !p.is_empty()) {
            let Some(slug) = path
                .strip_prefix(&prefix)
                .and_then(|n| n.strip_suffix(&format!(".{ext}")))
            else {
                continue;
            };
            let bytes = self
                .git
                .run(&["cat-file", "blob", &format!("{rev}:{path}")])
                .map(String::into_bytes)
                .map_err(anyhow::Error::from);
            self.add_entry(&mut out, slug, bytes);
        }
        Ok(out)
    }

    /// Entry slugs, per project, whose file differs between commits `a` and `b`.
    pub fn entries_touched_between(
        &self,
        a: &str,
        b: &str,
    ) -> Result<BTreeMap<ProjectId, BTreeSet<String>>> {
        let suffix = format!(".{}", self.codec.extension());
        let listing = self.git.run(&[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            a,
            b,
            "--",
            "p/",
        ])?;
        let mut out: BTreeMap<ProjectId, BTreeSet<String>> = BTreeMap::new();
        for path in listing.split('\0').filter(|p| !p.is_empty()) {
            let parts: Vec<&str> = path.split('/').collect();
            if let ["p", id, "entries", file] = parts.as_slice()
                && let Some(slug) = file.strip_suffix(&suffix)
                && let Some(id) = ProjectId::parse(id)
            {
                out.entry(id).or_default().insert(slug.to_string());
            }
        }
        Ok(out)
    }

    fn add_entry(&self, out: &mut EntrySet, slug: &str, bytes: Result<Vec<u8>>) {
        let parsed = validate_slug(slug)
            .and(bytes)
            .and_then(|b| self.codec.decode(&b))
            .and_then(|b| String::from_utf8(b).map_err(Into::into))
            .and_then(|text| {
                if let Some((_, c)) = find_invisible(&text) {
                    bail!("invisible character U+{:04X}", c as u32);
                }
                Entry::parse(slug, &text, "unknown")
            });
        match parsed {
            Ok(e) => {
                out.entries.insert(slug.to_string(), e);
            }
            Err(e) => {
                // Unknown, not deleted: the sync keeps the file untouched.
                out.skipped.insert(slug.to_string());
                out.warnings
                    .push(format!("skipped vault entry '{slug}': {e:#}"))
            }
        }
    }

    /// Writes `entries` and removes vault entries whose slug is absent. Files
    /// of the slugs in `keep` (unreadable entries) are neither written nor
    /// removed. Does not commit.
    pub fn write_entries(
        &self,
        id: &ProjectId,
        project: &ProjectMeta,
        entries: &BTreeMap<String, Entry>,
        keep: &BTreeSet<String>,
    ) -> Result<()> {
        let pdir = self.project_dir(id);
        let edir = pdir.join("entries");
        let ext = self.codec.extension();
        for slug in entries.keys() {
            validate_slug(slug)?;
        }
        write_atomic(
            &pdir.join("project.yaml"),
            serde_yaml_ng::to_string(project)?.as_bytes(),
        )?;
        for (slug, entry) in entries.iter().filter(|(s, _)| !keep.contains(*s)) {
            let bytes = self.codec.encode(entry.to_text().as_bytes())?;
            write_atomic(&edir.join(format!("{slug}.{ext}")), &bytes)?;
        }
        if let Ok(rd) = std::fs::read_dir(&edir) {
            for item in rd {
                let path = item?.path();
                if path.extension().and_then(|e| e.to_str()) != Some(ext) {
                    continue;
                }
                let stale = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| !entries.contains_key(s) && !keep.contains(s));
                if stale {
                    std::fs::remove_file(&path)
                        .with_context(|| format!("removing {}", path.display()))?;
                }
            }
        }
        Ok(())
    }

    pub fn list_projects(&self) -> Result<Vec<ProjectMeta>> {
        let root = self.git.dir().join("p");
        let rd = match std::fs::read_dir(&root) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", root.display())),
        };
        let mut out = Vec::new();
        for item in rd {
            let file = item?.path().join("project.yaml");
            if let Ok(text) = std::fs::read_to_string(&file) {
                out.push(
                    serde_yaml_ng::from_str(&text)
                        .with_context(|| format!("parsing {}", file.display()))?,
                );
            }
        }
        out.sort_by(|a: &ProjectMeta, b| a.id.cmp(&b.id));
        Ok(out)
    }
}

/// Brings the local clone to a usable state; idempotent so an interrupted
/// first open (e.g. push failed offline) is repaired by the next one.
fn ensure_ready(git: &Git, net: &Git) -> Result<()> {
    let remote_ref = format!("refs/remotes/origin/{BRANCH}");
    let has_remote_main = git
        .run(&["rev-parse", "--verify", "--quiet", &remote_ref])
        .is_ok();
    if has_remote_main {
        if git.head()?.is_none() {
            // Dangling or unborn HEAD (remote default branch differs from main).
            git.run(&[
                "checkout",
                "--quiet",
                "-B",
                BRANCH,
                &format!("origin/{BRANCH}"),
            ])?;
            git.run(&["branch", "--set-upstream-to", &format!("origin/{BRANCH}")])?;
        }
        return Ok(());
    }
    // No origin/main locally: only initialise when the remote has no branches at all.
    if !net
        .run(&["ls-remote", "--heads", "origin"])?
        .trim()
        .is_empty()
    {
        bail!("vault remote has branches but no '{BRANCH}' branch");
    }
    git.run(&["symbolic-ref", "HEAD", &format!("refs/heads/{BRANCH}")])?;
    if !git.dir().join(VAULT_FILE).exists() {
        write_atomic(&git.dir().join(VAULT_FILE), INIT_YAML.as_bytes())?;
    }
    git.commit_all("vault: init")?;
    net.push_set_upstream(BRANCH)?;
    Ok(())
}
