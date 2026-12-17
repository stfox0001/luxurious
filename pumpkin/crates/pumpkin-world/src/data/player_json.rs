use super::player_data::{SnapshotId, replace_file};
use dashmap::DashMap;
use serde_json::{Map, Value};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{error, warn};
use uuid::Uuid;

/// The JSON files Minecraft keeps for each player next to the player data, such as the statistics.
///
/// A file that could not be understood is never replaced before a copy of it exists.
pub struct PlayerJsonStorage {
    directory: PathBuf,
    next_snapshot: AtomicU64,
    /// Locked while the player's file is in use.
    files: DashMap<Uuid, Arc<Mutex<FileState>>>,
}

#[derive(Default)]
struct FileState {
    newest_written: SnapshotId,
    needs_copy: bool,
}

impl PlayerJsonStorage {
    #[must_use]
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            next_snapshot: AtomicU64::new(1),
            files: DashMap::new(),
        }
    }

    #[must_use]
    pub fn path(&self, uuid: &Uuid) -> PathBuf {
        self.directory.join(format!("{uuid}.json"))
    }

    /// Call this before reading the state that [`Self::save`] gets.
    pub fn begin_snapshot(&self) -> SnapshotId {
        SnapshotId::new(self.next_snapshot.fetch_add(1, Ordering::Relaxed))
    }

    fn file(&self, uuid: &Uuid) -> Arc<Mutex<FileState>> {
        self.files.entry(*uuid).or_default().clone()
    }

    /// Reads a player's file with `read`, which returns whether it understood everything.
    ///
    /// `read` is not called if there is no file or if it is no JSON object.
    pub fn load(
        &self,
        uuid: &Uuid,
        read: impl FnOnce(Map<String, Value>) -> bool,
    ) -> io::Result<()> {
        let file = self.file(uuid);
        let mut file = file.lock().unwrap_or_else(PoisonError::into_inner);
        let path = self.path(uuid);
        let content = match fs::read(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                file.needs_copy = true;
                return Err(error);
            }
        };
        let result = serde_json::from_slice(&content).map(read);
        if !matches!(result, Ok(true)) {
            file.needs_copy = keep_copy(&path).is_err();
        }
        result.map(|_| ()).map_err(io::Error::from)
    }

    /// Replaces a player's file, unless a newer snapshot has already been written.
    pub fn save(&self, uuid: &Uuid, snapshot: SnapshotId, content: &Value) -> io::Result<()> {
        let file = self.file(uuid);
        let mut file = file.lock().unwrap_or_else(PoisonError::into_inner);
        if snapshot < file.newest_written {
            return Ok(());
        }
        let path = self.path(uuid);
        if file.needs_copy {
            keep_copy(&path)?;
            file.needs_copy = false;
        }
        replace_file(&path, &serde_json::to_vec(content)?)?;
        file.newest_written = snapshot;
        Ok(())
    }
}

fn keep_copy(path: &Path) -> io::Result<()> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let copy = path.with_file_name(format!("{name}_corrupted_{seconds}.json"));
    match fs::copy(path, &copy) {
        Ok(_) => {
            warn!(
                "{} could not be fully read, kept a copy as {}",
                path.display(),
                copy.display()
            );
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            error!("Failed to copy {}: {error}", path.display());
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn copies(directory: &Path) -> Vec<Vec<u8>> {
        fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains("_corrupted_"))
            .map(|path| fs::read(path).unwrap())
            .collect()
    }

    #[test]
    fn keeps_a_copy_of_what_it_cannot_read() {
        let directory = tempdir().unwrap();
        let uuid = Uuid::new_v4();
        let storage = PlayerJsonStorage::new(directory.path().to_owned());
        fs::write(storage.path(&uuid), b"{\"broken").unwrap();

        assert!(storage.load(&uuid, |_| true).is_err());
        let snapshot = storage.begin_snapshot();
        storage.save(&uuid, snapshot, &json!({"new": 1})).unwrap();

        assert_eq!(copies(directory.path()), [b"{\"broken".to_vec()]);
        let mut loaded = Map::new();
        storage
            .load(&uuid, |content| {
                loaded = content;
                true
            })
            .unwrap();
        assert_eq!(Value::Object(loaded), json!({"new": 1}));
    }

    #[test]
    fn older_snapshot_never_replaces_a_newer_one() {
        let directory = tempdir().unwrap();
        let uuid = Uuid::new_v4();
        let storage = PlayerJsonStorage::new(directory.path().to_owned());
        let (old, new) = (storage.begin_snapshot(), storage.begin_snapshot());
        storage.save(&uuid, new, &json!({"new": 1})).unwrap();
        storage.save(&uuid, old, &json!({"old": 1})).unwrap();
        assert_eq!(fs::read(storage.path(&uuid)).unwrap(), b"{\"new\":1}");
    }
}
