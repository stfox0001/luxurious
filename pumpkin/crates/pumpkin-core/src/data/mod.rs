use std::{
    collections::HashSet,
    env, fs, io,
    path::{Path, PathBuf},
    sync::{LazyLock, PoisonError, RwLock},
};

use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

const DATA_FOLDER: &str = "data/";

/// Player list JSON files stored in the server root (migrated from `data/`).
pub const PLAYER_LIST_FILES: [&str; 5] = [
    "ops.json",
    "whitelist.json",
    "banned-players.json",
    "banned-ips.json",
    "usercache.json",
];

/// Root paths whose migration from `data/` failed during this run; reads and writes fall back
/// to the old file in `data/` so no bans or ops are lost.
static LEGACY_JSON_FALLBACKS: LazyLock<RwLock<HashSet<PathBuf>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

fn is_symlink_or_junction(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn entry_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Resolves the path of a player list JSON file under `root`, falling back to `data/` if its
/// migration failed during this run.
#[must_use]
pub(crate) fn resolve_json_path(root: &Path, file_name: &Path) -> PathBuf {
    let new_path = root.join(file_name);
    if LEGACY_JSON_FALLBACKS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&new_path)
    {
        root.join(DATA_FOLDER).join(file_name)
    } else {
        new_path
    }
}

/// Moves legacy player list JSON files from `<root>/data/` to `<root>/` once at startup.
///
/// Existing root files are never overwritten; failed moves are logged and fall back to the old
/// file for this run.
pub fn migrate_legacy_player_lists(root: &Path) {
    migrate_legacy_player_lists_with(root, |from, to| fs::rename(from, to));
}

fn migrate_legacy_player_lists_with(root: &Path, mover: impl Fn(&Path, &Path) -> io::Result<()>) {
    let data_dir = root.join(DATA_FOLDER);
    let meta = match fs::symlink_metadata(&data_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return,
        Err(err) => {
            error!("Cannot inspect {}: {err}", data_dir.display());
            return;
        }
    };
    if is_symlink_or_junction(&meta) || !meta.is_dir() {
        warn!(
            "Skipping player list migration: {} is not a regular directory",
            data_dir.display()
        );
        return;
    }

    for file_name in PLAYER_LIST_FILES {
        let src = data_dir.join(file_name);
        let dst = root.join(file_name);

        match entry_exists(&src) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(err) => {
                error!("Cannot inspect {}: {err}", src.display());
                continue;
            }
        }

        match entry_exists(&dst) {
            Ok(true) => {
                LEGACY_JSON_FALLBACKS
                    .write()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&dst);
                warn!(
                    "Both {} and {} exist; leaving both untouched and using {}",
                    src.display(),
                    dst.display(),
                    dst.display()
                );
            }
            Ok(false) => match mover(&src, &dst) {
                Ok(()) => {
                    LEGACY_JSON_FALLBACKS
                        .write()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&dst);
                    info!("Moved {} to {}", src.display(), dst.display());
                }
                Err(err) => {
                    error!(
                        "Failed to move {} to {} ({err}); continuing to use {} for this run",
                        src.display(),
                        dst.display(),
                        src.display()
                    );
                    LEGACY_JSON_FALLBACKS
                        .write()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(dst);
                }
            },
            Err(err) => {
                error!(
                    "Cannot inspect {} ({err}); continuing to use {} for this run",
                    dst.display(),
                    src.display()
                );
                LEGACY_JSON_FALLBACKS
                    .write()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(dst);
            }
        }
    }
}

pub mod op;

pub mod advancement_data;
pub mod banlist_serializer;
pub mod banned_ip;
pub mod banned_player;
pub mod datapack;
pub mod player_server;
pub mod usercache;
pub mod whitelist;

#[derive(Default)]
pub struct VanillaData {
    pub banned_ip_list: RwLock<banned_ip::BannedIpList>,
    pub banned_player_list: RwLock<banned_player::BannedPlayerList>,
    pub operator_config: RwLock<op::OperatorConfig>,
    pub user_cache: RwLock<usercache::UserCache>,
    pub whitelist_config: RwLock<whitelist::WhitelistConfig>,
}

impl VanillaData {
    #[must_use]
    pub fn load() -> Self {
        Self {
            banned_ip_list: RwLock::new(banned_ip::BannedIpList::load()),
            banned_player_list: RwLock::new(banned_player::BannedPlayerList::load()),
            operator_config: RwLock::new(op::OperatorConfig::load()),
            user_cache: RwLock::new(usercache::UserCache::load()),
            whitelist_config: RwLock::new(whitelist::WhitelistConfig::load()),
        }
    }
}

pub trait LoadJSONConfiguration {
    #[must_use]
    fn load() -> Self
    where
        Self: Sized + Default + Serialize + for<'de> Deserialize<'de>,
    {
        let exe_dir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::load_from(&exe_dir)
    }

    #[must_use]
    fn load_from(root: &Path) -> Self
    where
        Self: Sized + Default + Serialize + for<'de> Deserialize<'de>,
    {
        let path = resolve_json_path(root, Self::get_path());

        let config = if path.exists() {
            let file_content = match fs::read_to_string(&path) {
                Ok(c) => c,
                Err(err) => {
                    error!(
                        "Couldn't read configuration file at {}: {err}",
                        path.display()
                    );
                    return Self::default();
                }
            };

            match serde_json::from_str(&file_content) {
                Ok(c) => c,
                Err(err) => {
                    error!(
                        "Couldn't parse data config at {}. Reason: {err}. Falling back to default.",
                        path.display()
                    );
                    Self::default()
                }
            }
        } else {
            let content = Self::default();

            if let Ok(json_str) = serde_json::to_string_pretty(&content) {
                let _ = fs::write(&path, json_str);
            }

            content
        };

        config.validate();
        config
    }

    fn get_path() -> &'static Path;

    fn validate(&self);
}

pub trait SaveJSONConfiguration: LoadJSONConfiguration {
    fn save(&self)
    where
        Self: Sized + Default + Serialize + for<'de> Deserialize<'de>,
    {
        let exe_dir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        self.save_to(&exe_dir);
    }

    fn save_to(&self, root: &Path)
    where
        Self: Sized + Default + Serialize + for<'de> Deserialize<'de>,
    {
        let path = resolve_json_path(root, Self::get_path());

        let content = match serde_json::to_string_pretty(self) {
            Ok(content) => content,
            Err(err) => {
                warn!(
                    "Couldn't serialize data config to {}. Reason: {err}",
                    path.display()
                );
                return;
            }
        };

        if let Err(err) = fs::write(&path, content) {
            warn!(
                "Couldn't write data config to {}. Reason: {err}",
                path.display()
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::{
        LoadJSONConfiguration, PLAYER_LIST_FILES, SaveJSONConfiguration,
        migrate_legacy_player_lists, migrate_legacy_player_lists_with, op::OperatorConfig,
        resolve_json_path, usercache::UserCache,
    };
    use std::{fs, io, path::Path};

    #[test]
    fn fresh_server_creates_lists_in_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        migrate_legacy_player_lists(root);
        let ops = OperatorConfig::load_from(root);
        assert!(ops.ops.is_empty());
        assert!(root.join("ops.json").is_file());
        assert!(!root.join("data").exists());

        let cache = UserCache::load_from(root);
        cache.save_to(root);
        assert!(root.join("usercache.json").is_file());
        assert!(!root.join("data").exists());
    }

    #[test]
    fn full_old_layout_moves_five_json_files_and_keeps_other_data() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let data_dir = root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        for name in PLAYER_LIST_FILES {
            fs::write(data_dir.join(name), format!("[/* {name} */]")).unwrap();
        }
        fs::write(data_dir.join("other.dat"), b"keep").unwrap();

        migrate_legacy_player_lists(root);

        for name in PLAYER_LIST_FILES {
            assert!(root.join(name).is_file(), "{name} moved to root");
            assert!(!data_dir.join(name).exists(), "{name} removed from data/");
        }
        assert_eq!(fs::read(data_dir.join("other.dat")).unwrap(), b"keep");

        // Second start does nothing
        migrate_legacy_player_lists(root);
        for name in PLAYER_LIST_FILES {
            assert!(root.join(name).is_file());
            assert!(!data_dir.join(name).exists());
        }
    }

    #[test]
    fn both_exist_leaves_both_and_uses_new_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let data_dir = root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let old_ops = r#"[{"uuid":"00000000-0000-0000-0000-000000000001","name":"OldOp","level":4,"bypassesPlayerLimit":false}]"#;
        let new_ops = r#"[{"uuid":"00000000-0000-0000-0000-000000000002","name":"NewOp","level":4,"bypassesPlayerLimit":false}]"#;
        fs::write(data_dir.join("ops.json"), old_ops).unwrap();
        fs::write(root.join("ops.json"), new_ops).unwrap();

        migrate_legacy_player_lists(root);

        assert_eq!(
            fs::read_to_string(data_dir.join("ops.json")).unwrap(),
            old_ops
        );
        assert_eq!(fs::read_to_string(root.join("ops.json")).unwrap(), new_ops);
        let loaded = OperatorConfig::load_from(root);
        assert_eq!(loaded.ops.len(), 1);
        assert_eq!(loaded.ops[0].name, "NewOp");
    }

    #[test]
    fn failed_move_keeps_old_file_and_uses_it_for_this_run() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let data_dir = root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let old_ops = r#"[{"uuid":"00000000-0000-0000-0000-000000000001","name":"KeptOp","level":4,"bypassesPlayerLimit":true}]"#;
        fs::write(data_dir.join("ops.json"), old_ops).unwrap();

        migrate_legacy_player_lists_with(root, |_, _| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked"))
        });

        assert!(data_dir.join("ops.json").is_file());
        assert!(!root.join("ops.json").exists());
        assert_eq!(
            resolve_json_path(root, Path::new("ops.json")),
            data_dir.join("ops.json")
        );

        let loaded = OperatorConfig::load_from(root);
        assert_eq!(loaded.ops.len(), 1);
        assert_eq!(loaded.ops[0].name, "KeptOp");

        loaded.save_to(root);
        assert!(
            !root.join("ops.json").exists(),
            "save stays on the old file"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_is_moved_as_a_link() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let data_dir = root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let target = dir.path().join("external-ops.json");
        fs::write(&target, "[]").unwrap();
        symlink(&target, data_dir.join("ops.json")).unwrap();

        migrate_legacy_player_lists(root);

        let meta = fs::symlink_metadata(root.join("ops.json")).unwrap();
        assert!(meta.file_type().is_symlink());
        assert_eq!(fs::read_link(root.join("ops.json")).unwrap(), target);
        assert!(!data_dir.join("ops.json").exists());
    }
}
