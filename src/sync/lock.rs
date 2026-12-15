//! Inter-process lock on the vault clone (`<data>/vault.lock`).

use anyhow::{Context, Result};
use std::path::Path;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(100);

/// Another comb held the lock for longer than the allowed wait.
#[derive(Debug, thiserror::Error)]
#[error("un autre comb utilise le coffre depuis plus de {} s ({})", .waited.as_secs_f32(), .path.display())]
pub struct LockBusy {
    pub waited: Duration,
    pub path: std::path::PathBuf,
}

/// Runs `f` while holding an exclusive lock on `path`, waiting at most `wait`.
pub fn with_lock<T>(path: &Path, wait: Duration, f: impl FnOnce() -> Result<T>) -> Result<T> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let mut lock = fd_lock::RwLock::new(file);
    let start = Instant::now();
    loop {
        match lock.try_write() {
            Ok(_guard) => return f(),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if start.elapsed() >= wait {
                    return Err(LockBusy {
                        waited: wait,
                        path: path.to_path_buf(),
                    }
                    .into());
                }
            }
            Err(e) => return Err(e).with_context(|| format!("locking {}", path.display())),
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_holder_waits_then_times_out() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("vault.lock");
        let r = with_lock(&p, Duration::from_secs(1), || {
            let inner = with_lock(&p, Duration::from_millis(200), || Ok(()));
            assert!(inner.unwrap_err().downcast_ref::<LockBusy>().is_some());
            Ok(42)
        });
        assert_eq!(r.unwrap(), 42);
        assert_eq!(with_lock(&p, Duration::ZERO, || Ok(1)).unwrap(), 1);
    }
}
