//! Lock files a killed git child left inside a mirror.

use std::path::{Path, PathBuf};

/// The lock files git takes at a bare repository's top level.
const TOP_LEVEL_LOCKS: [&str; 4] = [
    "shallow.lock",
    "packed-refs.lock",
    "config.lock",
    "HEAD.lock",
];

/// Remove every lock file git left in `mirror`: a child killed mid-fetch
/// leaves them behind, and each one fails all later fetches of what it
/// guards. The caller holds the repo's mirror lock, under which all of
/// our git work on a mirror happens, so any lock found is stale.
/// Best-effort: a lock that cannot be removed fails the fetch that
/// follows, visibly. `objects/` is never touched.
pub(super) async fn sweep_stale_locks(mirror: &Path) {
    let mirror = mirror.to_path_buf();
    // A join error means the sweep panicked; the fetch reports the lock.
    let _ = tokio::task::spawn_blocking(move || stale_locks(&mirror).iter().for_each(remove_lock))
        .await;
}

fn remove_lock(lock: &PathBuf) {
    match std::fs::remove_file(lock) {
        Ok(()) => tracing::warn!(lock = %lock.display(), "removed a stale git lock file"),
        Err(error) => {
            tracing::warn!(lock = %lock.display(), %error, "could not remove a stale git lock file");
        }
    }
}

fn stale_locks(mirror: &Path) -> Vec<PathBuf> {
    let mut locks: Vec<PathBuf> = TOP_LEVEL_LOCKS
        .iter()
        .map(|name| mirror.join(name))
        .filter(|lock| lock.is_file())
        .collect();
    collect_ref_locks(&mirror.join("refs"), &mut locks);
    locks
}

/// Every `*.lock` file under `dir`. A refname component can never end
/// in `.lock`, so no ref is mistaken for one.
fn collect_ref_locks(dir: &Path, locks: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            collect_ref_locks(&path, locks);
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "lock") {
            locks.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sweeps_git_locks_but_neither_refs_nor_objects() {
        let mirror = tempfile::tempdir().unwrap();
        let path = |relative: &str| mirror.path().join(relative);
        for dir in ["refs/heads/feature", "refs/tags", "objects/pack"] {
            std::fs::create_dir_all(path(dir)).unwrap();
        }
        let stale = [
            "HEAD.lock",
            "config.lock",
            "packed-refs.lock",
            "shallow.lock",
            "refs/heads/main.lock",
            "refs/heads/feature/x.lock",
            "refs/tags/v1.lock",
        ];
        let kept = [
            "HEAD",
            "config",
            "other.lock",
            "refs/heads/main",
            "refs/heads/feature/x",
            "objects/pack/pack-1.keep",
            "objects/pack/tmp.lock",
        ];
        for file in stale.iter().chain(&kept) {
            std::fs::write(path(file), []).unwrap();
        }

        sweep_stale_locks(mirror.path()).await;

        for file in stale {
            assert!(!path(file).exists(), "{file} must be swept");
        }
        for file in kept {
            assert!(path(file).exists(), "{file} must be kept");
        }
    }
}
