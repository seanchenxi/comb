//! Wrapper around the system `git` binary (never a shell, never libgit2).

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git {} timed out after {}s", .args.join(" "), .after.as_secs())]
    Timeout { args: Vec<String>, after: Duration },
    #[error("git {} failed: {}", .args.join(" "), .stderr.trim())]
    Failed { args: Vec<String>, stderr: String },
    #[error("git I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, GitError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    Pushed,
    Rejected,
    NothingToPush,
}

#[derive(Debug, Clone)]
pub struct Git {
    dir: PathBuf,
    timeout: Option<Duration>,
    program: PathBuf,
    env: Vec<(OsString, OsString)>,
    /// Whether network calls get `ssh -o BatchMode=yes`: decided once per
    /// handle, at its first network call (reset when the handle changes).
    batch_ssh: OnceLock<bool>,
}

impl Git {
    /// Handle on an existing repository directory.
    pub fn open(dir: impl Into<PathBuf>) -> Git {
        Git {
            dir: dir.into(),
            timeout: None,
            program: PathBuf::from("git"),
            env: Vec::new(),
            batch_ssh: OnceLock::new(),
        }
    }

    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Git {
        self.timeout = timeout;
        self
    }

    /// Override the git executable (tests).
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> Git {
        self.program = program.into();
        self.batch_ssh = OnceLock::new();
        self
    }

    /// Extra environment variable for every git invocation.
    pub fn with_env(mut self, key: impl Into<OsString>, val: impl Into<OsString>) -> Git {
        self.env.push((key.into(), val.into()));
        self.batch_ssh = OnceLock::new();
        self
    }

    /// Timeout applied to every call of this handle, if any.
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `git clone <url> <dest>`, returns a handle on `dest`.
    pub fn clone(url: &str, dest: &Path, timeout: Option<Duration>) -> Result<Git> {
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)?;
        let dest_s = dest.to_string_lossy();
        Git::open(parent)
            .with_timeout(timeout)
            .run(&["clone", "--", url, &dest_s])?;
        Ok(Git::open(dest))
    }

    /// Run git in `dir`, returning stdout. Kills the child after `timeout`.
    pub fn run(&self, args: &[&str]) -> Result<String> {
        let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let mut cmd = Command::new(&self.program);
        cmd.args(args)
            .current_dir(&self.dir)
            .env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        if self.needs_batch_ssh(args) {
            // Never wait for an ssh passphrase or host-key prompt (hooks
            // run without a terminal): fail fast instead.
            cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd.spawn()?;
        let out_h = drain(child.stdout.take());
        let err_h = drain(child.stderr.take());
        let start = Instant::now();
        let status = loop {
            if let Some(st) = child.try_wait()? {
                break st;
            }
            if let Some(t) = self.timeout
                && start.elapsed() >= t
            {
                kill_tree(&mut child);
                let _ = child.wait();
                return Err(GitError::Timeout {
                    args: argv,
                    after: t,
                });
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let stdout = out_h.join().unwrap_or_default();
        let stderr = err_h.join().unwrap_or_default();
        if status.success() {
            Ok(String::from_utf8_lossy(&stdout).into_owned())
        } else {
            Err(GitError::Failed {
                args: argv,
                stderr: String::from_utf8_lossy(&stderr).into_owned(),
            })
        }
    }

    /// A network call, and the user chose no ssh command of their own
    /// (`GIT_SSH_COMMAND`, `GIT_SSH`, `core.sshCommand`). The `git config`
    /// probe runs once per handle, not before every network call.
    fn needs_batch_ssh(&self, args: &[&str]) -> bool {
        const NETWORK: [&str; 5] = ["clone", "fetch", "pull", "push", "ls-remote"];
        if !args.first().is_some_and(|a| NETWORK.contains(a)) {
            return false;
        }
        *self.batch_ssh.get_or_init(|| {
            let set =
                |k: &str| std::env::var_os(k).is_some() || self.env.iter().any(|(ek, _)| ek == k);
            if set("GIT_SSH_COMMAND") || set("GIT_SSH") {
                return false;
            }
            let local = Git {
                dir: self.dir.clone(),
                timeout: self.timeout,
                program: self.program.clone(),
                env: self.env.clone(),
                batch_ssh: OnceLock::from(false),
            };
            !local
                .run(&["config", "--get", "core.sshCommand"])
                .is_ok_and(|v| !v.trim().is_empty())
        })
    }

    pub fn fetch(&self) -> Result<()> {
        self.run(&["fetch", "--quiet", "origin"]).map(|_| ())
    }

    /// Current commit, `None` on an unborn branch.
    pub fn head(&self) -> Result<Option<String>> {
        self.rev_parse("HEAD")
    }

    /// Commit of `origin/<current branch>`, `None` if it does not exist.
    pub fn remote_head(&self) -> Result<Option<String>> {
        let branch = self.branch()?;
        self.rev_parse(&format!("refs/remotes/origin/{branch}"))
    }

    fn rev_parse(&self, rev: &str) -> Result<Option<String>> {
        match self.run(&["rev-parse", "--verify", "--quiet", rev]) {
            Ok(s) => Ok(Some(s.trim().to_string())),
            Err(GitError::Failed { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn branch(&self) -> Result<String> {
        Ok(self
            .run(&["symbolic-ref", "--short", "HEAD"])?
            .trim()
            .to_string())
    }

    /// Fast-forward to `origin/<branch>`; true if HEAD moved. Never merges.
    pub fn fast_forward(&self) -> Result<bool> {
        let Some(remote) = self.remote_head()? else {
            return Ok(false);
        };
        let before = self.head()?;
        if before.as_deref() == Some(remote.as_str()) {
            return Ok(false);
        }
        if before.is_none() {
            self.run(&["reset", "--hard", &remote])?;
        } else {
            self.run(&["merge", "--ff-only", "--quiet", &remote])?;
        }
        Ok(self.head()? != before)
    }

    /// Stage everything and commit; `None` if there was nothing to commit.
    pub fn commit_all(&self, msg: &str) -> Result<Option<String>> {
        self.run(&["add", "-A"])?;
        if self.run(&["status", "--porcelain"])?.trim().is_empty() {
            return Ok(None);
        }
        self.run(&["commit", "--quiet", "-m", msg])?;
        self.head()
    }

    /// Commits on HEAD not yet on `origin/<branch>`.
    pub fn ahead_count(&self) -> Result<usize> {
        if self.head()?.is_none() {
            return Ok(0);
        }
        let range = match self.remote_head()? {
            Some(_) => format!("origin/{}..HEAD", self.branch()?),
            None => "HEAD".to_string(),
        };
        let out = self.run(&["rev-list", "--count", &range])?;
        out.trim().parse().map_err(|_| GitError::Failed {
            args: vec!["rev-list".into(), "--count".into(), range],
            stderr: format!("unexpected output {out:?}"),
        })
    }

    pub fn push(&self) -> Result<PushOutcome> {
        if self.ahead_count()? == 0 {
            return Ok(PushOutcome::NothingToPush);
        }
        let refspec = format!("HEAD:refs/heads/{}", self.branch()?);
        match self.run(&["push", "--quiet", "origin", &refspec]) {
            Ok(_) => Ok(PushOutcome::Pushed),
            Err(GitError::Failed { stderr, .. }) if is_rejection(&stderr) => {
                Ok(PushOutcome::Rejected)
            }
            Err(e) => Err(e),
        }
    }

    /// `git push -u origin <branch>` (first push of a new branch).
    pub fn push_set_upstream(&self, branch: &str) -> Result<()> {
        self.run(&["push", "--quiet", "-u", "origin", branch])
            .map(|_| ())
    }

    pub fn origin_url(&self) -> Result<Option<String>> {
        match self.run(&["config", "--get", "remote.origin.url"]) {
            Ok(s) => Ok(Some(s.trim().to_string()).filter(|s| !s.is_empty())),
            Err(GitError::Failed { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Append `path` to `.git/info/exclude` if absent. Absolute paths inside the
    /// work tree are written as `/relative`. Outside any git repository there is
    /// nothing to exclude from: a no-op.
    pub fn exclude_locally(&self, path: &Path) -> Result<()> {
        let line = self.exclude_line(path);
        let rel = match self.run(&["rev-parse", "--git-path", "info/exclude"]) {
            Ok(rel) => rel,
            Err(GitError::Failed { .. }) => return Ok(()),
            Err(e) => return Err(e),
        };
        let file = self.dir.join(rel.trim());
        let existing = match std::fs::read_to_string(&file) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        if existing.lines().any(|l| l == line) {
            return Ok(());
        }
        let mut content = existing;
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&line);
        content.push('\n');
        let parent = file.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(content.as_bytes())?;
        tmp.persist(&file).map_err(|e| e.error)?;
        Ok(())
    }

    fn exclude_line(&self, path: &Path) -> String {
        if path.is_absolute() {
            let root = self.dir.canonicalize().unwrap_or_else(|_| self.dir.clone());
            let p = path
                .parent()
                .and_then(|p| p.canonicalize().ok())
                .and_then(|p| path.file_name().map(|f| p.join(f)))
                .unwrap_or_else(|| path.to_path_buf());
            if let Ok(rel) = p
                .strip_prefix(&root)
                .or_else(|_| path.strip_prefix(&self.dir))
            {
                return format!("/{}", rel.to_string_lossy());
            }
        }
        path.to_string_lossy().into_owned()
    }

    pub fn is_tracked(&self, path: &Path) -> Result<bool> {
        let p = path.to_string_lossy();
        Ok(!self.run(&["ls-files", "--", &p])?.trim().is_empty())
    }
}

/// Kill git and everything it spawned (ssh, git-remote-https) via its process group.
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    // SAFETY: plain syscall; the child leads its own process group (pgid == pid).
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
    let _ = child.kill();
}

fn drain<R: Read + Send + 'static>(r: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = r {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    })
}

fn is_rejection(stderr: &str) -> bool {
    let s = stderr.to_lowercase();
    s.contains("rejected") || s.contains("non-fast-forward") || s.contains("fetch first")
}
