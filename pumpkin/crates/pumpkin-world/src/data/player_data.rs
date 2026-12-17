use crate::chunk::io::write_file_atomically;
use dashmap::DashMap;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::nbt_compress::{read_gzip_compound_tag, write_gzip_compound_tag_to_bytes};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::{debug, error, warn};
use uuid::Uuid;

const BACKUP_EXTENSION: &str = "dat_old";

/// Vanilla `Util.safeReplaceFile` tries as often, without a delay.
const REPLACE_ATTEMPTS: usize = 10;
const REPLACE_RETRY_DELAY: Duration = Duration::from_millis(50);

/// Manages the storage and retrieval of player data on disk.
///
/// Files are replaced atomically and the previous one is kept as `.dat_old`.
pub struct PlayerDataStorage {
    /// Path to the directory where player data is stored
    data_path: PathBuf,
    /// Whether player data saving is enabled
    save_enabled: bool,
    /// The number handed out by the next [`Self::begin_snapshot`]
    next_snapshot: AtomicU64,
    /// The newest snapshot written for each player. Locked while the player's files are in use.
    newest_written: DashMap<Uuid, Arc<Mutex<SnapshotId>>>,
}

/// The order in which player data was captured. See [`PlayerDataStorage::begin_snapshot`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct SnapshotId(u64);

impl SnapshotId {
    pub(super) const fn new(order: u64) -> Self {
        Self(order)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PlayerDataError {
    #[error("IO error: {0}")]
    Io(#[from] io::Error),
    #[error("NBT error: {0}")]
    Nbt(String),
}

impl PlayerDataStorage {
    /// Creates a new `PlayerDataStorage` with the specified data path and cache expiration time.
    pub fn new(data_path: impl Into<PathBuf>, enabled: bool) -> Self {
        let path = data_path.into();
        if !path.exists()
            && let Err(e) = fs::create_dir_all(&path)
        {
            error!(
                "Failed to create player data directory at {}: {e}",
                path.display()
            );
        }

        Self {
            data_path: path,
            save_enabled: enabled,
            next_snapshot: AtomicU64::new(0),
            newest_written: DashMap::new(),
        }
    }

    #[must_use]
    pub const fn get_data_path(&self) -> &PathBuf {
        &self.data_path
    }

    #[must_use]
    pub const fn is_save_enabled(&self) -> bool {
        self.save_enabled
    }

    pub const fn set_save_enabled(&mut self, enabled: bool) {
        self.save_enabled = enabled;
    }

    /// Returns the path for a player's data file based on their UUID.
    #[must_use]
    pub fn get_player_data_path(&self, uuid: &Uuid) -> PathBuf {
        self.get_data_path().join(format!("{uuid}.dat"))
    }

    /// Starts a snapshot of player data.
    ///
    /// Call this before reading the player's state, so that a later snapshot never holds older
    /// state than an earlier one.
    pub fn begin_snapshot(&self) -> SnapshotId {
        SnapshotId(self.next_snapshot.fetch_add(1, Ordering::Relaxed))
    }

    fn newest_written(&self, uuid: &Uuid) -> Arc<Mutex<SnapshotId>> {
        self.newest_written.entry(*uuid).or_default().clone()
    }

    /// Loads player data from its NBT file.
    ///
    /// Like vanilla, falls back to `.dat_old` when the `.dat` file is missing or unreadable.
    ///
    /// # Arguments
    ///
    /// * `uuid` - The UUID of the player to load data for.
    ///
    /// # Returns
    ///
    /// A Result containing either the player's NBT data or an error.
    pub fn load_player_data(&self, uuid: &Uuid) -> Result<(bool, NbtCompound), PlayerDataError> {
        // If player data saving is disabled, return empty data
        if !self.is_save_enabled() {
            return Ok((false, NbtCompound::new()));
        }

        let newest_written = self.newest_written(uuid);
        let _files = newest_written
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        let path = self.get_player_data_path(uuid);
        let result = match read_player_file(&path) {
            Ok(Some(nbt)) => {
                debug!("Loaded player data for {uuid} from disk");
                return Ok((true, nbt));
            }
            Ok(None) => Ok((false, NbtCompound::new())),
            Err(e) => {
                error!("Failed to read player data for {uuid}: {e}");
                self.set_corrupted_aside(uuid, &path);
                Err(e)
            }
        };

        match read_player_file(&path.with_extension(BACKUP_EXTENSION)) {
            Ok(Some(nbt)) => {
                warn!("Loaded player data for {uuid} from the backup file");
                Ok((true, nbt))
            }
            Ok(None) => {
                debug!("No player data backup found for {uuid}");
                result
            }
            Err(e) => {
                error!("Failed to read player data backup for {uuid}: {e}");
                Err(e)
            }
        }
    }

    /// Renames an unreadable file, so that the next save neither destroys it nor copies it over
    /// the good backup.
    fn set_corrupted_aside(&self, uuid: &Uuid, path: &Path) {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let corrupted = self
            .get_data_path()
            .join(format!("{uuid}_corrupted_{seconds}.dat"));
        match fs::rename(path, &corrupted) {
            Ok(()) => warn!("Kept the unreadable file as {}", corrupted.display()),
            Err(e) => error!("Failed to rename {}: {e}", path.display()),
        }
    }

    /// Saves player data to its NBT file.
    ///
    /// A snapshot older than the one on disk is skipped. If saving fails, the file on disk stays
    /// as it was.
    ///
    /// # Arguments
    ///
    /// * `uuid` - The UUID of the player to save data for.
    /// * `snapshot` - The snapshot started before `data` was captured.
    /// * `data` - The NBT compound data to save.
    ///
    /// # Returns
    ///
    /// A Result indicating success or the error that occurred.
    pub fn save_player_data(
        &self,
        uuid: &Uuid,
        snapshot: SnapshotId,
        data: NbtCompound,
    ) -> Result<(), PlayerDataError> {
        // Skip saving if disabled in config
        if !self.is_save_enabled() {
            return Ok(());
        }

        let newest_written = self.newest_written(uuid);
        let mut newest_written = newest_written
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if snapshot < *newest_written {
            debug!("Skipped saving an outdated snapshot of player data for {uuid}");
            return Ok(());
        }

        if let Err(e) = write_player_file(&self.get_player_data_path(uuid), data) {
            error!("Failed to write player data for {uuid}: {e}");
            return Err(e);
        }
        *newest_written = snapshot;
        debug!("Saved player data for {uuid} to disk");
        Ok(())
    }
}

/// Returns `None` if the file does not exist.
fn read_player_file(path: &Path) -> Result<Option<NbtCompound>, PlayerDataError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    read_gzip_compound_tag(file)
        .map(Some)
        .map_err(|e| PlayerDataError::Nbt(e.to_string()))
}

fn write_player_file(path: &Path, data: NbtCompound) -> Result<(), PlayerDataError> {
    let bytes =
        write_gzip_compound_tag_to_bytes(data).map_err(|e| PlayerDataError::Nbt(e.to_string()))?;
    // Not `fs::copy`, which leaves a broken backup if the server is killed meanwhile
    let backup_path = path.with_extension(BACKUP_EXTENSION);
    if path.exists()
        && let Err(e) =
            fs::read(path).and_then(|old| write_file_atomically(&backup_path, &old, false))
    {
        warn!("Failed to back up {}: {e}", path.display());
    }
    Ok(replace_file(path, &bytes)?)
}

pub(super) fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // Windows refuses to replace a file while a backup program or virus scanner reads it
    for _ in 1..REPLACE_ATTEMPTS {
        match write_file_atomically(path, bytes, true) {
            Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied => {
                thread::sleep(REPLACE_RETRY_DELAY);
            }
            result => return result,
        }
    }
    write_file_atomically(path, bytes, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{TempDir, tempdir};

    fn storage() -> (TempDir, PlayerDataStorage) {
        let dir = tempdir().unwrap();
        let storage = PlayerDataStorage::new(dir.path(), true);
        (dir, storage)
    }

    fn data(value: i32) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.put_int("value", value);
        nbt
    }

    fn save(storage: &PlayerDataStorage, uuid: &Uuid, value: i32) {
        storage
            .save_player_data(uuid, storage.begin_snapshot(), data(value))
            .unwrap();
    }

    /// A directory in place of the temporary file makes the write fail.
    fn fail_to_save(storage: &PlayerDataStorage, uuid: &Uuid, value: i32) {
        let temp_path = storage.get_player_data_path(uuid).with_extension("tmp");
        fs::create_dir(&temp_path).unwrap();
        storage
            .save_player_data(uuid, storage.begin_snapshot(), data(value))
            .unwrap_err();
        fs::remove_dir(&temp_path).unwrap();
    }

    fn load(storage: &PlayerDataStorage, uuid: &Uuid) -> Option<i32> {
        let (found, nbt) = storage.load_player_data(uuid).unwrap();
        found.then(|| nbt.get_int("value").unwrap())
    }

    #[test]
    fn failed_save_keeps_the_last_good_file() {
        let (_dir, storage) = storage();
        let uuid = Uuid::new_v4();
        save(&storage, &uuid, 1);

        fail_to_save(&storage, &uuid, 2);
        assert_eq!(load(&storage, &uuid), Some(1));

        save(&storage, &uuid, 3);
        assert_eq!(load(&storage, &uuid), Some(3));
    }

    #[cfg(windows)]
    #[test]
    fn save_waits_for_another_program_to_close_the_file() {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_SHARE_READ_WRITE: u32 = 3;

        let (_dir, storage) = storage();
        let uuid = Uuid::new_v4();
        save(&storage, &uuid, 1);

        let reader = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(storage.get_player_data_path(&uuid))
            .unwrap();
        thread::scope(|scope| {
            scope.spawn(move || {
                thread::sleep(REPLACE_RETRY_DELAY);
                drop(reader);
            });
            save(&storage, &uuid, 2);
        });
        assert_eq!(load(&storage, &uuid), Some(2));
    }

    #[test]
    fn unreadable_file_falls_back_to_the_backup() {
        let (dir, storage) = storage();
        let uuid = Uuid::new_v4();
        save(&storage, &uuid, 1);
        save(&storage, &uuid, 2);

        let path = storage.get_player_data_path(&uuid);
        let truncated = fs::read(&path).unwrap()[..20].to_vec();
        fs::write(&path, &truncated).unwrap();
        assert_eq!(load(&storage, &uuid), Some(1));

        // The unreadable file is kept, and the next save leaves the good backup alone.
        let corrupted = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().contains("_corrupted_"))
            .unwrap();
        assert_eq!(fs::read(corrupted).unwrap(), truncated);
        save(&storage, &uuid, 3);
        assert_eq!(load(&storage, &uuid), Some(3));
        fs::remove_file(&path).unwrap();
        assert_eq!(load(&storage, &uuid), Some(1));
    }

    #[test]
    fn older_snapshot_never_replaces_a_newer_one() {
        let (_dir, storage) = storage();
        let (uuid, other) = (Uuid::new_v4(), Uuid::new_v4());
        let periodic = storage.begin_snapshot();
        save(&storage, &uuid, 2);

        for player in [uuid, other] {
            storage
                .save_player_data(&player, periodic, data(1))
                .unwrap();
        }
        assert_eq!(load(&storage, &uuid), Some(2));
        assert_eq!(load(&storage, &other), Some(1));
    }

    #[test]
    fn older_snapshot_is_written_if_the_newer_one_failed() {
        let (_dir, storage) = storage();
        let uuid = Uuid::new_v4();
        let periodic = storage.begin_snapshot();
        fail_to_save(&storage, &uuid, 2);

        storage.save_player_data(&uuid, periodic, data(1)).unwrap();
        assert_eq!(load(&storage, &uuid), Some(1));
    }
}
