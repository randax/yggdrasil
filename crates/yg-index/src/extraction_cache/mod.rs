//! Disposable, path-independent worker-local extraction cache.

mod codec;
mod key;

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::pass::FileExtraction;

#[cfg(test)]
use key::GrammarIdentity;
pub(crate) use key::{ExtractionKey, ExtractorIdentity, LanguagePackId};

/// Largest encoded entry the cache stores. Extractions are linear in
/// their source, but with a much larger constant for sources that are
/// little besides call sites, and every repo's entries share the git
/// cache volume with every mirror: a source whose extraction would
/// exceed this is not cached and is simply parsed again by each pass.
/// Four times the pass's own cap on the source it reads.
pub(crate) const MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;

pub(crate) trait ExtractionCache {
    fn get(&mut self, key: &ExtractionKey) -> Option<FileExtraction>;
    fn put(&mut self, key: &ExtractionKey, extraction: &FileExtraction);
    fn sweep(&self);
}

pub(crate) struct NoopCache;

impl ExtractionCache for NoopCache {
    fn get(&mut self, _: &ExtractionKey) -> Option<FileExtraction> {
        None
    }

    fn put(&mut self, _: &ExtractionKey, _: &FileExtraction) {}

    fn sweep(&self) {}
}

/// One pass's view of the repo-local cache. Job leases normally serialize
/// passes for a repo; after lease loss a detached pass can overlap another.
/// Writes use same-directory atomic renames and every read verifies the
/// complete entry. A concurrent sweep may evict a useful entry or remove an
/// in-flight temp file: either costs at most a reparse, never a wrong answer.
pub(crate) struct DirectoryCache {
    path: PathBuf,
    used: HashSet<OsString>,
}

impl DirectoryCache {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            used: HashSet::new(),
        }
    }

    /// Owned by yg-index, beside yg_sync's <repo>.git mirror. The suffix is
    /// distinct from the mirror, its lock, and its <repo>.git.partial* sweep.
    pub(crate) fn for_repo(git_cache: &Path, repo_id: i64) -> Self {
        Self::new(git_cache.join(format!("{repo_id}.extractions")))
    }

    fn read(&mut self, key: &ExtractionKey) -> anyhow::Result<FileExtraction> {
        let name = key.filename()?;
        let bytes = fs::read(self.path.join(&name))?;
        let extraction = codec::decode(&bytes, key)?;
        self.used.insert(name.into());
        Ok(extraction)
    }

    fn write(&mut self, key: &ExtractionKey, extraction: &FileExtraction) -> anyhow::Result<()> {
        let name = key.filename()?;
        let bytes = codec::encode(key, extraction)?;
        anyhow::ensure!(
            bytes.len() <= MAX_ENTRY_BYTES,
            "a {} byte extraction exceeds the {MAX_ENTRY_BYTES} byte entry cap",
            bytes.len()
        );
        fs::create_dir_all(&self.path)?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.path)?;
        temp.write_all(&bytes)?;
        temp.persist(self.path.join(&name))?;
        self.used.insert(name.into());
        Ok(())
    }
}

impl ExtractionCache for DirectoryCache {
    fn get(&mut self, key: &ExtractionKey) -> Option<FileExtraction> {
        match self.read(key) {
            Ok(extraction) => Some(extraction),
            Err(error) => {
                tracing::debug!(cache = %self.path.display(), %error, "extraction cache miss");
                None
            }
        }
    }

    fn put(&mut self, key: &ExtractionKey, extraction: &FileExtraction) {
        if let Err(error) = self.write(key, extraction) {
            tracing::debug!(cache = %self.path.display(), %error, "extraction cache write failed");
        }
    }

    fn sweep(&self) {
        let entries = match fs::read_dir(&self.path) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return,
            Err(error) => {
                tracing::debug!(cache = %self.path.display(), %error, "extraction cache sweep failed");
                return;
            }
        };
        for entry in entries {
            let result = entry.and_then(|entry| {
                if !self.used.contains(&entry.file_name()) {
                    remove_entry(&entry)?;
                }
                Ok(())
            });
            if let Err(error) = result
                && error.kind() != ErrorKind::NotFound
            {
                tracing::debug!(cache = %self.path.display(), %error, "extraction cache sweep entry failed");
            }
        }
    }
}

fn remove_entry(entry: &fs::DirEntry) -> std::io::Result<()> {
    let result = entry.file_type().and_then(|kind| {
        if kind.is_dir() {
            fs::remove_dir_all(entry.path())
        } else {
            fs::remove_file(entry.path())
        }
    });
    match result {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests;
