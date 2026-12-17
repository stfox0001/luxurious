//! The storage of the `/data` command in vanilla's `command_storage.dat`, one for each namespace.

use std::{
    collections::{BTreeSet, HashMap},
    io::ErrorKind,
    path::Path,
    sync::{Mutex, PoisonError},
};

use pumpkin_nbt::compound::NbtCompound;
use pumpkin_world::world_info::{
    MAXIMUM_SUPPORTED_WORLD_DATA_VERSION, WorldInfoError,
    data_files::{load_saved_data, update_saved_data},
};
use tracing::{error, warn};

const FILE: &str = "command_storage.dat";
const CONTENTS: &str = "contents";

/// Reads every storage by its id.
pub fn load(world_path: &Path) -> Result<HashMap<String, NbtCompound>, WorldInfoError> {
    let mut storage = HashMap::new();
    let folders = match std::fs::read_dir(world_path.join("data")) {
        Ok(folders) => folders,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(storage),
        Err(error) => return Err(error.into()),
    };
    for folder in folders {
        let folder = folder?;
        // Worlds from before 26.1 have files of their own in here.
        if !folder.path().is_dir() {
            continue;
        }
        let Ok(namespace) = folder.file_name().into_string() else {
            continue;
        };
        let data = load_saved_data(&folder.path().join(FILE))?;
        let Some(contents) = data.get_compound(CONTENTS) else {
            continue;
        };
        for (path, tag) in &contents.child_tags {
            let id = format!("{namespace}:{path}");
            if let Some(tag) = tag.extract_compound() {
                storage.insert(id, tag.clone());
            } else {
                warn!("Skipped the command storage {id}, which is not a compound");
            }
        }
    }
    Ok(storage)
}

/// Writes every storage. An error in one namespace does not keep the others from being saved.
pub fn save(
    world_path: &Path,
    storage: &Mutex<HashMap<String, NbtCompound>>,
) -> Result<(), WorldInfoError> {
    let namespaces: BTreeSet<String> = storage
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .keys()
        .filter_map(|id| id.split_once(':'))
        .map(|(namespace, _)| namespace.to_string())
        .collect();
    let mut result = Ok(());
    for namespace in namespaces {
        // These are valid namespaces, but as folders they lead elsewhere.
        if matches!(namespace.as_str(), "." | "..") {
            error!("The command storage of the namespace {namespace} cannot be saved");
            continue;
        }
        let file = world_path.join("data").join(&namespace).join(FILE);
        let saved = update_saved_data(&file, MAXIMUM_SUPPORTED_WORLD_DATA_VERSION, |data| {
            let mut contents = data.get_compound(CONTENTS).cloned().unwrap_or_default();
            let storage = storage.lock().unwrap_or_else(PoisonError::into_inner);
            for (id, tag) in storage.iter() {
                if let Some((owner, path)) = id.split_once(':')
                    && owner == namespace
                {
                    // Vanilla `CommandStorage.Container.put` drops an empty storage.
                    if tag.is_empty() {
                        contents.child_tags.remove(path);
                    } else {
                        contents.put_compound(path, tag.clone());
                    }
                }
            }
            data.put_compound(CONTENTS, contents);
        });
        result = result.and(saved);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storages_are_kept_by_namespace() -> Result<(), WorldInfoError> {
        let world = tempfile::tempdir()?;
        let data_dir = world.path().join("data");
        std::fs::create_dir_all(data_dir.join("bad"))?;
        // A file of an older world, and a damaged storage.
        std::fs::write(data_dir.join("raids.dat"), b"old")?;
        std::fs::write(data_dir.join("bad").join(FILE), b"damaged")?;

        let mut tag = NbtCompound::new();
        tag.put_int("v", 7);
        let ids = ["a:b", "a:dir/c", "minecraft:b"];
        let mut storage: HashMap<_, _> = ids.map(|id| (id.to_string(), tag.clone())).into();
        save(world.path(), &Mutex::new(storage.clone()))?;
        assert_eq!(load(world.path())?, storage);
        // The damaged file is set aside, not lost.
        assert_eq!(std::fs::read_dir(data_dir.join("bad"))?.count(), 1);

        storage.insert("a:b".to_string(), NbtCompound::new());
        save(world.path(), &Mutex::new(storage.clone()))?;
        storage.remove("a:b");
        assert_eq!(load(world.path())?, storage);
        Ok(())
    }
}
