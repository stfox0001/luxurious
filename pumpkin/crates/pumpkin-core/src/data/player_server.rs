use crate::{
    entity::{NBTStorage, player::Player},
    server::Server,
};
use crossbeam::atomic::AtomicCell;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_world::data::player_data::{PlayerDataError, PlayerDataStorage, SnapshotId};
use pumpkin_world::data::player_json::PlayerJsonStorage;
use std::sync::Arc;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use tracing::{debug, error};

/// Helper for managing player data in the server context.
///
/// This struct provides server-wide access to the `PlayerDataStorage` and
/// convenience methods for player handling.
pub struct ServerPlayerData {
    storage: Arc<PlayerDataStorage>,
    statistics: Arc<PlayerJsonStorage>,
    save_interval: Duration,
    last_save: AtomicCell<Instant>,
    /// Leaves not saved yet and logins not registered yet, per UUID (s12t fix).
    sessions: std::sync::Mutex<Sessions>,
    /// Woken when an entry of [`Self::sessions`] ends.
    sessions_changed: tokio::sync::Notify,
    /// Test hook (s12t review): the writers of [`Self::snapshot_players_with`] fail every
    /// player data write (the files stay as they are), as a full disk would.
    #[cfg(test)]
    pub fail_data_writes: Arc<std::sync::atomic::AtomicBool>,
}

/// The sessions of [`ServerPlayerData::begin_leave`] and [`ServerPlayerData::begin_join`].
#[derive(Default)]
struct Sessions {
    /// Players whose leave is not saved yet, with the number of such leaves.
    leaving: std::collections::HashMap<uuid::Uuid, usize>,
    /// Players whose login read (or reads) their files and is not registered yet.
    joining: std::collections::HashSet<uuid::Uuid>,
    /// The names (lower case) of the logins in [`Self::joining`] that gave one (simulated
    /// players, whose UUID may be random: s12t review fix).
    joining_names: std::collections::HashSet<String>,
}

/// Why [`ServerPlayerData::begin_join`] refused a login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinRefused {
    /// The player is online (a duplicate login).
    Online,
    /// A leave or another login of the player (or of its name) did not end within the wait.
    Busy,
}

/// A leave of a player whose files are not written yet ([`ServerPlayerData::begin_leave`]).
pub struct LeaveGuard<'a> {
    data: &'a ServerPlayerData,
    uuid: uuid::Uuid,
}

impl Drop for LeaveGuard<'_> {
    fn drop(&mut self) {
        let mut sessions = self.data.lock_sessions();
        if let Some(count) = sessions.leaving.get_mut(&self.uuid) {
            *count -= 1;
            if *count == 0 {
                sessions.leaving.remove(&self.uuid);
            }
        }
        drop(sessions);
        self.data.sessions_changed.notify_waiters();
    }
}

/// A login of a player that reads its files and is not registered yet
/// ([`ServerPlayerData::begin_join`]). Drop it once the player is in the server's list (or the
/// login failed).
pub struct JoinGuard<'a> {
    data: &'a ServerPlayerData,
    uuid: uuid::Uuid,
    name: Option<String>,
}

impl Drop for JoinGuard<'_> {
    fn drop(&mut self) {
        let mut sessions = self.data.lock_sessions();
        sessions.joining.remove(&self.uuid);
        if let Some(name) = &self.name {
            sessions.joining_names.remove(name);
        }
        drop(sessions);
        self.data.sessions_changed.notify_waiters();
    }
}

/// How long a login waits in [`ServerPlayerData::begin_join`].
///
/// It waits for a leave or another login of the same player (s12t review fix: a quit whose
/// save never ends must not hold every later login of that player for ever).
pub const JOIN_WAIT: Duration = Duration::from_secs(10);

/// Test switch (s12t): `S12T_NO_LEAVE_GUARD` set makes logins skip the wait for an unsaved
/// leave, to show that the quit + rejoin test fails without it.
#[cfg(test)]
fn leave_wait_disabled() -> bool {
    std::env::var_os("S12T_NO_LEAVE_GUARD").is_some()
}

#[cfg(not(test))]
const fn leave_wait_disabled() -> bool {
    false
}

/// What [`ServerPlayerData::snapshot_players_with`] serialized in a save cut.
pub struct PlayerSnapshot<W> {
    /// The player data the writer writes (the cut's journal).
    pub journal: Vec<(uuid::Uuid, NbtCompound)>,
    /// For each departed player: whether it was serialized.
    pub departed_included: Vec<bool>,
    /// Writes the files (after the cut).
    pub write: W,
}

/// The outcome of a snapshot's writer (s12t review fix): the player data (inventory, position:
/// what has to agree with the entity files) apart from the statistics and advancements.
pub struct PlayerWrite {
    pub data: Result<(), String>,
    pub other: Result<(), String>,
}

impl PlayerWrite {
    /// The first failure of either part.
    ///
    /// # Errors
    /// A file could not be written.
    pub fn into_result(self) -> Result<(), String> {
        self.data.and(self.other)
    }
}

impl ServerPlayerData {
    /// Creates a new `ServerPlayerData` with specified configuration.
    pub fn new(data_path: impl Into<PathBuf>, save_interval: Duration, enabled: bool) -> Self {
        let data_path = data_path.into();
        Self {
            statistics: Arc::new(PlayerJsonStorage::new(data_path.with_file_name("stats"))),
            storage: Arc::new(PlayerDataStorage::new(data_path, enabled)),
            save_interval,
            last_save: AtomicCell::new(Instant::now()),
            sessions: std::sync::Mutex::default(),
            sessions_changed: tokio::sync::Notify::new(),
            #[cfg(test)]
            fail_data_writes: Arc::default(),
        }
    }

    fn lock_sessions(&self) -> std::sync::MutexGuard<'_, Sessions> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the player `uuid` is quitting: it is out of its world, its save not yet done.
    #[must_use]
    pub fn is_leaving(&self, uuid: &uuid::Uuid) -> bool {
        self.lock_sessions().leaving.contains_key(uuid)
    }

    /// Marks a leave of `uuid` until the guard is dropped (s12t fix). Taken before the player
    /// leaves the world lists ([`Player::remove`]) and dropped after its files are written: a
    /// login of the same UUID that no longer sees the player online waits in
    /// [`Self::begin_join`] instead of reading the files of before the leave (which would
    /// duplicate what the player dropped, or lose what it picked up, in the last session).
    pub fn begin_leave(&self, uuid: uuid::Uuid) -> LeaveGuard<'_> {
        *self.lock_sessions().leaving.entry(uuid).or_default() += 1;
        LeaveGuard { data: self, uuid }
    }

    /// The admission of a login of `uuid` (s12t fix), taken before its files are read and kept
    /// until the player is registered in the server's list:
    /// - waits until no leave of `uuid` is unsaved ([`Self::begin_leave`]), so the files read
    ///   are those the leave wrote;
    /// - waits until no other login of `uuid` holds a [`JoinGuard`], so two logins of one
    ///   player never read the same files and both enter the world;
    /// - then `online` is asked (under the same lock): `None` when the player is online (the
    ///   other login got in first; refuse this one as a duplicate login).
    ///
    /// `name` (simulated players) is reserved the same way, so two logins of one name with
    /// different UUIDs are one at a time too. The wait is at most `wait` (s12t review fix):
    /// [`JOIN_WAIT`], or zero for a login from inside a plugin callback that may be the very
    /// leave or login it would wait for (it would never end).
    ///
    /// # Errors
    /// [`JoinRefused::Online`]: the player (or name) is online. [`JoinRefused::Busy`]: a leave
    /// or another login did not end within `wait`.
    pub async fn begin_join(
        &self,
        uuid: uuid::Uuid,
        name: Option<&str>,
        wait: Duration,
        online: impl Fn() -> bool,
    ) -> Result<JoinGuard<'_>, JoinRefused> {
        let name = name.map(str::to_ascii_lowercase);
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let changed = self.sessions_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut sessions = self.lock_sessions();
                let leaving = !leave_wait_disabled() && sessions.leaving.contains_key(&uuid);
                let name_joining = name
                    .as_ref()
                    .is_some_and(|name| sessions.joining_names.contains(name));
                if !leaving && !sessions.joining.contains(&uuid) && !name_joining {
                    if online() {
                        return Err(JoinRefused::Online);
                    }
                    sessions.joining.insert(uuid);
                    if let Some(name) = &name {
                        sessions.joining_names.insert(name.clone());
                    }
                    return Ok(JoinGuard {
                        data: self,
                        uuid,
                        name,
                    });
                }
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return Err(JoinRefused::Busy);
            }
        }
    }

    /// Handles a player leaving the server.
    ///
    /// This function saves player data when they disconnect. Call it after [`Player::remove`],
    /// which returns the items of open screens to the inventory.
    ///
    /// # Arguments
    ///
    /// * `player` - The player who left.
    ///
    /// # Returns
    ///
    /// A Result indicating success or the error that occurred.
    pub fn handle_player_leave(&self, player: &Arc<Player>) -> Result<(), PlayerDataError> {
        // A player of a region left out of the save at shutdown keeps its files (S12).
        if crate::server::save_cut::is_player_excluded(player) {
            return Ok(());
        }
        self.extract_data_and_save_player(player)
    }

    /// Performs periodic maintenance tasks.
    ///
    /// This function is called synchronously on the server tick loop to check
    /// if it is time to save player data.
    /// Whether [`Self::tick`] takes a snapshot now (the save interval passed and saving is on).
    /// Free region loops (S9) take the core root for the snapshot only then.
    #[must_use]
    pub fn is_save_due(&self) -> bool {
        Instant::now().duration_since(self.last_save.load()) >= self.save_interval
            && self.storage.is_save_enabled()
    }

    pub fn tick(&self, server: &Server) {
        let now = Instant::now();

        // Only save players periodically based on save_interval
        let last_save = self.last_save.load();
        let should_save = now.duration_since(last_save) >= self.save_interval;

        if should_save && self.storage.is_save_enabled() {
            self.last_save.store(now);
            // Started before the player lists are read, so that a player who leaves meanwhile
            // has a newer snapshot
            let snapshot = self.storage.begin_snapshot();
            // Snapshot all online players periodically across all worlds
            let statistics_snapshot = self.statistics.begin_snapshot();
            let advancements = &server.advancement_manager;
            let advancements_snapshot = advancements.files.begin_snapshot();
            let mut snapshots = Vec::new();
            for world in server.worlds.load().iter() {
                for player in world.players.load().iter() {
                    if !player.client.should_persist_player_data() {
                        continue;
                    }
                    // Free region loops (S9): the snapshot runs as a core root and borrows the
                    // player's region first, so the player is between two of its ticks.
                    if crate::server::regions::access::regions_active() {
                        let _ = crate::server::regions::access::ensure(
                            crate::server::regions::access::Target::Entity(
                                player.clone() as Arc<dyn crate::entity::EntityBase>
                            ),
                            crate::server::regions::access::Access::Read,
                        );
                    }
                    let mut nbt = NbtCompound::new();
                    player.write_nbt(&mut nbt);
                    let statistics = statistics_content(player);
                    let progress = advancements.save_enabled.then(|| {
                        player
                            .advancements
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .to_json()
                    });
                    snapshots.push((player.gameprofile.id, nbt, statistics, progress));
                }
            }

            if snapshots.is_empty() {
                return;
            }

            let storage = self.storage.clone();
            let statistics_files = self.statistics.clone();
            let advancements = advancements.clone();
            // The tick runs on a simulation thread with no Tokio context, so use the
            // server's runtime handle instead of `tokio::task::spawn_blocking`.
            server.runtime.spawn_blocking(move || {
                for (uuid, nbt, statistics, progress) in snapshots {
                    if let Err(e) = storage.save_player_data(&uuid, snapshot, nbt) {
                        error!("Failed to save player data for {uuid}: {e}");
                    }
                    if let Err(e) = statistics_files.save(&uuid, statistics_snapshot, &statistics) {
                        error!("Failed to save statistics for {uuid}: {e}");
                    }
                    if let Some(progress) = progress
                        && let Err(e) =
                            advancements
                                .files
                                .save(&uuid, advancements_snapshot, &progress)
                    {
                        error!("Failed to save advancements for {uuid}: {e}");
                    }
                }
                debug!("Periodic player data save completed");
            });
        }
    }

    /// Saves all players' data immediately.
    ///
    /// This function immediately saves all online players' data to disk.
    /// Useful for server shutdown or backup operations.
    pub fn save_all_players(&self, server: &Server) -> Result<(), PlayerDataError> {
        let mut total_players = 0;
        let mut result = Ok(());
        // Started before the player lists are read, as in `tick`
        let snapshot = self.storage.begin_snapshot();

        // Save players from all worlds
        for world in server.worlds.load().iter() {
            for player in world
                .players
                .load()
                .iter()
                .filter(|player| player.client.should_persist_player_data())
            {
                // A failed save must not keep the other players from being saved
                match self.save_player(player, snapshot) {
                    Ok(()) => total_players += 1,
                    Err(e) => result = Err(e),
                }
            }
        }

        debug!("Saved data for {total_players} online players");
        result
    }

    /// The in-memory half of [`Self::save_all_players`] plus the advancements of
    /// `AdvancementManager::save_all_players`, for the save cut of region mode (S12, FINAL
    /// §3.12): every online player that persists and that `skip` does not name (a player in a
    /// region excluded from the save keeps its last saved files) is serialized now; the
    /// returned writer writes the files after the cut. Snapshots are taken before the player
    /// lists are read, as in [`Self::tick`], so a player who leaves meanwhile has a newer one.
    pub fn snapshot_players(
        &self,
        server: &Server,
        skip: &dyn Fn(&Player) -> bool,
    ) -> impl FnOnce() -> Result<(), String> + Send + 'static + use<> {
        let write = self.snapshot_players_with(server, skip, &[]).write;
        move || write().into_result()
    }

    /// [`Self::snapshot_players`] plus `departed`: players that already left the world lists
    /// and whose leave this cut saves (s12t fix, `SaveCutState::depart`). Also returns the
    /// player data the writer writes, for the cut's journal (`server::cut_journal`), and which
    /// departed players were serialized (s12t review fix: one that `skip` names or that does
    /// not persist is not, and its quit has to write it).
    pub fn snapshot_players_with(
        &self,
        server: &Server,
        skip: &dyn Fn(&Player) -> bool,
        departed: &[Arc<Player>],
    ) -> PlayerSnapshot<impl FnOnce() -> PlayerWrite + Send + 'static + use<>> {
        let data_enabled = self.storage.is_save_enabled();
        let advancements = server.advancement_manager.clone();
        let snapshot = self.storage.begin_snapshot();
        let statistics_snapshot = self.statistics.begin_snapshot();
        let advancements_snapshot = advancements.files.begin_snapshot();
        let mut players = Vec::new();
        let worlds = server.worlds.load();
        let online = worlds
            .iter()
            .flat_map(|world| world.players.load_full().to_vec());
        let persists =
            |player: &Player| player.client.should_persist_player_data() && !skip(player);
        let departed_included = departed.iter().map(|player| persists(player)).collect();
        for player in online.chain(departed.iter().cloned()) {
            if !persists(&player) {
                continue;
            }
            let data = data_enabled.then(|| {
                let mut nbt = NbtCompound::new();
                player.write_nbt(&mut nbt);
                (nbt, statistics_content(&player))
            });
            let progress = advancements.save_enabled.then(|| {
                player
                    .advancements
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .to_json()
            });
            players.push((player.gameprofile.id, data, progress));
        }
        let journal = players
            .iter()
            .filter_map(|(uuid, data, _)| data.as_ref().map(|(nbt, _)| (*uuid, nbt.clone())))
            .collect();
        let storage = self.storage.clone();
        let statistics_files = self.statistics.clone();
        #[cfg(test)]
        let fail_data_writes = self.fail_data_writes.clone();
        let write = move || {
            let mut result = PlayerWrite {
                data: Ok(()),
                other: Ok(()),
            };
            for (uuid, data, progress) in players {
                if let Some((nbt, statistics)) = data {
                    if let Err(error) =
                        statistics_files.save(&uuid, statistics_snapshot, &statistics)
                    {
                        result.other =
                            Err(format!("Failed to save statistics for {uuid}: {error}"));
                    }
                    #[cfg(test)]
                    if fail_data_writes.load(std::sync::atomic::Ordering::Acquire) {
                        result.data = Err(format!("Failed to save player data for {uuid}: test"));
                        continue;
                    }
                    if let Err(error) = storage.save_player_data(&uuid, snapshot, nbt) {
                        result.data =
                            Err(format!("Failed to save player data for {uuid}: {error}"));
                    }
                }
                if let Some(progress) = progress
                    && let Err(error) =
                        advancements
                            .files
                            .save(&uuid, advancements_snapshot, &progress)
                {
                    result.other = Err(format!("Failed to save advancements for {uuid}: {error}"));
                }
            }
            result
        };
        PlayerSnapshot {
            journal,
            departed_included,
            write,
        }
    }

    /// Writes a player's data from a save cut's journal again (s12t, `server::cut_journal`: the
    /// server was killed while that cut wrote). Called at the start, before any player is read.
    ///
    /// # Errors
    /// The file could not be written.
    pub fn replay_player_data(
        &self,
        uuid: &uuid::Uuid,
        data: NbtCompound,
    ) -> Result<(), PlayerDataError> {
        self.storage
            .save_player_data(uuid, self.storage.begin_snapshot(), data)
    }

    /// Loads player data and applies it to a player.
    ///
    /// This function loads a player's data and applies it to their Player instance.
    /// For new players, it creates default data without errors.
    ///
    /// # Arguments
    ///
    /// * `player` - The player to load data for and apply to.
    ///
    /// # Returns
    ///
    /// A Result indicating success or the error that occurred.
    pub fn load_data(&self, uuid: &uuid::Uuid) -> Result<Option<NbtCompound>, PlayerDataError> {
        let result = self.storage.load_player_data(uuid);

        match result {
            Ok((should_load, data)) => {
                if !should_load {
                    // No data to load, continue with default data
                    return Ok(None);
                }
                Ok(Some(data))
            }
            Err(e) => {
                if self.storage.is_save_enabled() {
                    // Only log as error if player data saving is enabled
                    error!("Error loading player data for {uuid}: {e}");
                } else {
                    // Otherwise just log as info since it's expected
                    debug!("Not loading player data for {uuid} (saving disabled)");
                }
                // Continue with default data even if there's an error
                Ok(None)
            }
        }
    }

    /// Extracts and saves data from a player.
    ///
    /// This function extracts NBT data from a player and saves it to disk.
    ///
    /// # Arguments
    ///
    /// * `player` - The player to extract and save data for.
    ///
    /// # Returns
    ///
    /// A Result indicating success or the error that occurred.
    pub fn extract_data_and_save_player(&self, player: &Player) -> Result<(), PlayerDataError> {
        self.save_player(player, self.storage.begin_snapshot())
    }

    fn save_player(&self, player: &Player, snapshot: SnapshotId) -> Result<(), PlayerDataError> {
        if !self.storage.is_save_enabled() || !player.client.should_persist_player_data() {
            return Ok(());
        }

        let uuid = player.gameprofile.id;
        let statistics_snapshot = self.statistics.begin_snapshot();
        let statistics =
            self.statistics
                .save(&uuid, statistics_snapshot, &statistics_content(player));
        let mut nbt = NbtCompound::new();
        player.write_nbt(&mut nbt);

        self.storage.save_player_data(&uuid, snapshot, nbt)?;
        Ok(statistics?)
    }

    /// Loads the statistics file of a player, which replaces those from the player data.
    pub fn load_statistics(&self, player: &Player) {
        if !self.storage.is_save_enabled() {
            return;
        }
        let uuid = player.gameprofile.id;
        let result = self.statistics.load(&uuid, |content| {
            player
                .stats
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .read_json(content)
        });
        if let Err(error) = result {
            error!("Failed to read the statistics of {uuid}: {error}");
        }
    }
}

fn statistics_content(player: &Player) -> serde_json::Value {
    player
        .stats
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .to_json()
}

#[cfg(test)]
mod test {
    use crate::data::player_server::ServerPlayerData;
    use pumpkin_nbt::compound::NbtCompound;
    use pumpkin_world::data::player_data::PlayerDataStorage;
    use std::time::Duration;
    use std::time::Instant;
    use tempfile::tempdir;
    use uuid::Uuid;

    #[tokio::test]
    async fn player_data_storage_new() {
        // Create a temporary directory for testing
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();

        let storage = PlayerDataStorage::new(path.clone(), true);

        assert_eq!(storage.get_data_path().as_path(), path.as_path());
        // Note: save_enabled might be configured differently in your actual code
    }

    #[tokio::test]
    async fn player_data_storage_get_player_data_path() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();

        let storage = PlayerDataStorage::new(path.clone(), true);

        let uuid = Uuid::new_v4();
        let expected_path = path.join(format!("{uuid}.dat"));

        assert_eq!(storage.get_player_data_path(&uuid), expected_path);
    }

    #[tokio::test]
    async fn player_data_storage_save_and_load() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();

        let storage = PlayerDataStorage::new(path, true); // Ensure saving is enabled for this test

        let uuid = Uuid::new_v4();

        // Create test data
        let mut nbt = NbtCompound::new();
        nbt.put_string("TestKey", "TestValue".to_string());
        nbt.put_int("TestInt", 42);

        // Save the data
        let snapshot = storage.begin_snapshot();
        storage.save_player_data(&uuid, snapshot, nbt).unwrap();

        // Load the data
        let (load_success, loaded_nbt) = storage.load_player_data(&uuid).unwrap();

        assert!(load_success);
        assert_eq!(loaded_nbt.get_string("TestKey").unwrap(), "TestValue");
        assert_eq!(loaded_nbt.get_int("TestInt").unwrap(), 42);
    }

    #[tokio::test]
    async fn player_data_storage_load_nonexistent() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();

        let storage = PlayerDataStorage::new(path, true); // Ensure saving is enabled for this test

        let uuid = Uuid::new_v4();

        // Try to load non-existent data
        let (load_success, empty_nbt) = storage.load_player_data(&uuid).unwrap();

        assert!(!load_success);
        assert_eq!(empty_nbt.child_tags.len(), 0);
    }

    #[tokio::test]
    async fn player_data_storage_disabled() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();

        let storage = PlayerDataStorage::new(path, false);

        let uuid = Uuid::new_v4();
        let mut nbt = NbtCompound::new();
        nbt.put_string("TestKey", "TestValue".to_string());

        // Save should succeed but do nothing
        let save_result = storage.save_player_data(&uuid, storage.begin_snapshot(), nbt);
        assert!(save_result.is_ok());

        // Load should return empty data
        let (load_success, empty_nbt) = storage.load_player_data(&uuid).unwrap();
        assert!(!load_success);
        assert_eq!(empty_nbt.child_tags.len(), 0);
    }

    #[tokio::test]
    async fn server_player_data_new() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();
        let save_interval = Duration::from_mins(5);

        let player_data = ServerPlayerData::new(path, save_interval, true);

        assert_eq!(player_data.save_interval, save_interval);
        assert!(
            Instant::now().duration_since(player_data.last_save.load()) < Duration::from_secs(1)
        );
    }

    #[tokio::test]
    async fn player_data_file_structure() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().to_path_buf();

        let uuid = Uuid::new_v4();
        let storage = PlayerDataStorage::new(path, true);

        // Create and save player data
        let mut nbt = NbtCompound::new();
        nbt.put_string("name", "TestPlayer".to_string());
        nbt.put_int("level", 42);
        let snapshot = storage.begin_snapshot();
        storage.save_player_data(&uuid, snapshot, nbt).unwrap();

        // Verify the file exists
        let player_data_path = storage.get_player_data_path(&uuid);
        assert!(player_data_path.exists());

        // Load it again and verify content
        let (success, loaded_data) = storage.load_player_data(&uuid).unwrap();
        assert!(success);
        assert_eq!(loaded_data.get_string("name").unwrap(), "TestPlayer");
        assert_eq!(loaded_data.get_int("level").unwrap(), 42);
    }
}
