//! `data/manifest.json`: provenance for every downloaded original.
//!
//! One entry per file (path relative to `data/`, source URL, date, size,
//! SHA-256, license). Partial archive extractions get one entry whose `path` is
//! the member listing TSV, with `members` set: the listing carries each
//! member's CRC-32 from the archive, which `ingest verify` checks.

use crate::util;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub path: String,
    pub url: String,
    pub downloaded: String,
    pub size: u64,
    pub sha256: String,
    pub license: String,
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct File {
    generated: String,
    note: String,
    files: Vec<Entry>,
}

pub struct Manifest {
    path: PathBuf,
    base: PathBuf,
    entries: BTreeMap<String, Entry>,
}

const NOTE: &str = "Downloaded originals, written by `ingest fetch`. Paths are relative to data/. \
Entries with `members` describe a partial archive extraction; see the listing TSV at `path`.";

impl Manifest {
    /// Load `<data>/manifest.json`, or start empty.
    pub fn load(data: &Path) -> Result<Self> {
        let path = data.join("manifest.json");
        let entries = if path.exists() {
            let f: File = serde_json::from_slice(&fs::read(&path)?)
                .with_context(|| format!("parse {}", path.display()))?;
            f.files.into_iter().map(|e| (e.path.clone(), e)).collect()
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            path,
            base: data.to_path_buf(),
            entries,
        })
    }

    pub fn save(&self) -> Result<()> {
        let f = File {
            generated: util::today(),
            note: NOTE.into(),
            files: self.entries.values().cloned().collect(),
        };
        util::write_atomic(&self.path, &serde_json::to_vec_pretty(&f)?)
    }

    pub fn base(&self) -> &Path {
        &self.base
    }

    pub fn get(&self, path: &Path) -> Option<&Entry> {
        self.entries.get(&util::rel(&self.base, path))
    }

    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.values()
    }

    /// Hash `path` and upsert its entry. If an entry already exists with the
    /// same size and hash, its original download date is kept.
    pub fn record(&mut self, path: &Path, url: &str, license: &str, note: &str) -> Result<()> {
        self.record_with(path, url, license, note, None)
    }

    pub fn record_with(
        &mut self,
        path: &Path,
        url: &str,
        license: &str,
        note: &str,
        members: Option<(u64, u64)>,
    ) -> Result<()> {
        let key = util::rel(&self.base, path);
        let (file_size, sha256) = util::sha256_file(path)?;
        // For a member listing, `size` is the total size of the extracted members.
        let (size, members) = match members {
            Some((count, bytes)) => (bytes, Some(count)),
            None => (file_size, None),
        };
        let downloaded = match self.entries.get(&key) {
            Some(e) if e.sha256 == sha256 && e.size == size => e.downloaded.clone(),
            _ => fs::metadata(path)
                .and_then(|m| m.modified())
                .map(util::date_of)
                .unwrap_or_else(|_| util::today()),
        };
        self.entries.insert(
            key.clone(),
            Entry {
                path: key,
                url: url.into(),
                downloaded,
                size,
                sha256,
                license: license.into(),
                note: note.into(),
                members,
            },
        );
        Ok(())
    }

    pub fn remove(&mut self, path: &Path) {
        self.entries.remove(&util::rel(&self.base, path));
    }

    /// Drop entries whose path starts with `prefix` (used when a raster clip is re-tiled).
    pub fn remove_prefix(&mut self, prefix: &str) {
        self.entries.retain(|k, _| !k.starts_with(prefix));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_date_preservation() {
        let dir = std::env::temp_dir().join(format!("ingest-manifest-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("raw")).unwrap();
        let f = dir.join("raw/a.txt");
        fs::write(&f, b"abc").unwrap();

        let mut m = Manifest::load(&dir).unwrap();
        m.record(&f, "https://example.org/a.txt", "CC0", "test")
            .unwrap();
        // pretend it was downloaded long ago
        m.entries.get_mut("raw/a.txt").unwrap().downloaded = "2000-01-01".into();
        m.save().unwrap();

        let mut m = Manifest::load(&dir).unwrap();
        let e = m.get(&f).unwrap().clone();
        assert_eq!(e.size, 3);
        assert_eq!(e.sha256, util::sha256_bytes(b"abc"));
        // unchanged content keeps the original date
        m.record(&f, "https://example.org/a.txt", "CC0", "test")
            .unwrap();
        assert_eq!(m.get(&f).unwrap().downloaded, "2000-01-01");
        // changed content gets a new date
        fs::write(&f, b"abcd").unwrap();
        m.record(&f, "https://example.org/a.txt", "CC0", "test")
            .unwrap();
        assert_ne!(m.get(&f).unwrap().downloaded, "2000-01-01");
        fs::remove_dir_all(&dir).unwrap();
    }
}
