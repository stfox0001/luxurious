//! The journal of a save cut (s12t review fix, region mode): one cut's writes become atomic
//! across files, so a hard kill while they are written can neither double nor lose what moved
//! between a player file and the entity files (or between two entity region files).
//!
//! Before a cut of `save-all` or of an autosave writes, everything it is about to write for
//! the players and the entity chunks is put in one journal file in the server's world folder:
//! written to a temporary file and renamed (the rename is the commit). Then the files are
//! written, and the journal is deleted once every one of them is in its file. A server that
//! finds a journal at its start was killed while that cut wrote (or a write of that cut
//! failed): before any world is opened or any player is read, it writes the journal's records
//! again ([`recover`]) and deletes the journal; if that fails the server does not start, and the
//! journal stays.
//!
//! The file is a sequence of independently framed records (one per player and per entity
//! chunk, then an end record that counts them), so a journal of any size can be read again: no
//! record has to fit a limit of the whole document.
//!
//! A world is named by its world folder and dimension, so the worlds a plugin creates in other
//! folders (or with the same dimension in another folder) are told apart, and their chunks are
//! written into their folder at the start, before the plugin creates them again.
//!
//! Not covered: a power loss (no sync), a write outside a cut (a chunk unload, a quit's direct
//! write at the stop or after its cut was given up, see `Server::save_leaving_player`), and the
//! block chunks (as before, they follow their own dirty-save path). A chunk unloaded between a
//! cut and a kill is written again from the journal at the start with the cut's records, which
//! are older than those of the unload (an entity that moved meanwhile into a chunk the unload
//! saved would then be in both); the window is the time between the commit and the end of the
//! cut's writes.
//!
//! Global mode never writes a journal, so its files are unchanged.

use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use pumpkin_config::world::LevelConfig;
use pumpkin_nbt::Nbt;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::deserializer::{NbtReadHelperJava, NbtStreamReader};
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_world::level::SyncEntityChunk;
use tracing::{error, warn};
use uuid::Uuid;

/// The journal's file in the server's world folder.
pub const FILE_NAME: &str = "luxurious_cut.journal";
/// Where a journal that cannot be decoded is moved, so no later cut replaces it unseen.
pub const BAD_FILE_NAME: &str = "luxurious_cut.journal.bad";
/// The first bytes of a journal (format 2: framed records).
const MAGIC: &[u8; 8] = b"LUXCUT2\n";

/// The entity chunks of one world: position and entities.
pub type WorldChunks = Vec<(Vector2<i32>, Vec<NbtCompound>)>;

/// One world of a journal: its world folder, its dimension and its entity chunks.
pub struct JournalWorld<C> {
    pub root: PathBuf,
    pub dimension: String,
    pub chunks: C,
}

/// A world of a cut as it is committed: the chunks the cut froze.
pub type FrozenWorld = JournalWorld<Vec<(Vector2<i32>, SyncEntityChunk)>>;

/// What one cut writes, as read back from a journal: the player data of its players and the
/// changed entity chunks of every world it saves.
#[derive(Default)]
pub struct Journal {
    pub players: Vec<(Uuid, NbtCompound)>,
    pub worlds: Vec<JournalWorld<WorldChunks>>,
}

fn path(root: &Path) -> PathBuf {
    root.join(FILE_NAME)
}

fn temp_path(root: &Path) -> PathBuf {
    root.join(format!("{FILE_NAME}.tmp"))
}

fn push_frame(out: &mut Vec<u8>, record: NbtCompound) -> io::Result<()> {
    let bytes = Nbt::new(String::new(), record).write();
    let len = u32::try_from(bytes.len())
        .map_err(|_| io::Error::other("a record of the cut journal is larger than 4 GiB"))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&bytes);
    Ok(())
}

fn encode(
    root: &Path,
    players: &[(Uuid, NbtCompound)],
    worlds: &[FrozenWorld],
) -> io::Result<Vec<u8>> {
    let mut out = MAGIC.to_vec();
    for (uuid, data) in players {
        let mut record = NbtCompound::new();
        record.put_string("kind", "player".to_string());
        record.put_string("uuid", uuid.to_string());
        record.put("data", NbtTag::Compound(data.clone()));
        push_frame(&mut out, record)?;
    }
    let mut chunk_count = 0i64;
    for world in worlds {
        // Relative to the journal's folder when the world is inside it (the main world, a
        // plugin's world): a copied or moved server folder still names its own worlds.
        let root = world
            .root
            .strip_prefix(root)
            .unwrap_or(&world.root)
            .to_string_lossy()
            .into_owned();
        for (pos, chunk) in &world.chunks {
            let entities = chunk
                .data
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .cloned()
                .map(NbtTag::Compound)
                .collect();
            let mut record = NbtCompound::new();
            record.put_string("kind", "chunk".to_string());
            record.put_string("root", root.clone());
            record.put_string("dimension", world.dimension.clone());
            record.put_int("x", pos.x);
            record.put_int("z", pos.y);
            record.put_list("entities", entities);
            push_frame(&mut out, record)?;
            chunk_count += 1;
        }
    }
    let mut end = NbtCompound::new();
    end.put_string("kind", "end".to_string());
    end.put_long("players", i64::try_from(players.len()).unwrap_or(i64::MAX));
    end.put_long("chunks", chunk_count);
    push_frame(&mut out, end)?;
    Ok(out)
}

fn decode(bytes: &[u8]) -> Result<Journal, String> {
    let rest = bytes
        .strip_prefix(MAGIC.as_slice())
        .ok_or("not a cut journal of this server version")?;
    let mut cursor = io::Cursor::new(rest);
    let mut journal = Journal::default();
    let mut chunk_count = 0i64;
    loop {
        let mut len = [0; 4];
        cursor
            .read_exact(&mut len)
            .map_err(|_| "the journal ends before its end record")?;
        let len = u32::from_le_bytes(len) as usize;
        let start = usize::try_from(cursor.position()).map_err(|_| "position")?;
        let frame = rest
            .get(start..start.saturating_add(len))
            .ok_or("a record of the journal is cut off")?;
        cursor.set_position((start + len) as u64);
        let mut reader = io::Cursor::new(frame);
        let record = Nbt::read(&mut NbtReadHelperJava::new(NbtStreamReader(&mut reader)))
            .map_err(|error| format!("a record of the journal cannot be read: {error}"))?
            .root_tag;
        match record.get_string("kind") {
            Some("player") => {
                let uuid = record
                    .get_string("uuid")
                    .and_then(|uuid| Uuid::parse_str(uuid).ok())
                    .ok_or("a player record without a UUID")?;
                let data = record
                    .get_compound("data")
                    .ok_or("a player record without data")?;
                journal.players.push((uuid, data.clone()));
            }
            Some("chunk") => {
                let (Some(root), Some(dimension), Some(x), Some(z), Some(list)) = (
                    record.get_string("root"),
                    record.get_string("dimension"),
                    record.get_int("x"),
                    record.get_int("z"),
                    record.get_list("entities"),
                ) else {
                    return Err("a chunk record misses a field".to_string());
                };
                let entities = list
                    .iter()
                    .map(|tag| match tag {
                        NbtTag::Compound(entity) => Ok(entity.clone()),
                        _ => Err("an entity record is not a compound".to_string()),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let root = PathBuf::from(root);
                let index = journal
                    .worlds
                    .iter()
                    .position(|world| world.root == root && world.dimension == dimension)
                    .unwrap_or_else(|| {
                        journal.worlds.push(JournalWorld {
                            root,
                            dimension: dimension.to_string(),
                            chunks: Vec::new(),
                        });
                        journal.worlds.len() - 1
                    });
                journal.worlds[index]
                    .chunks
                    .push((Vector2::new(x, z), entities));
                chunk_count += 1;
            }
            Some("end") => {
                let players = i64::try_from(journal.players.len()).unwrap_or(i64::MAX);
                if record.get_long("players") != Some(players)
                    || record.get_long("chunks") != Some(chunk_count)
                {
                    return Err("the journal's end record does not match its records".into());
                }
                if usize::try_from(cursor.position()).ok() != Some(rest.len()) {
                    return Err("bytes after the journal's end record".into());
                }
                return Ok(journal);
            }
            _ => return Err("a record of an unknown kind".to_string()),
        }
    }
}

/// Commits the journal of a cut into the server's world folder `root`: a temporary file
/// renamed over the journal (the rename is the commit). `worlds` holds the chunks the cut
/// writes (frozen at the cut, nothing else changes them).
///
/// # Errors
/// The journal could not be encoded or written; an older journal is then still there.
pub fn commit(
    root: &Path,
    players: &[(Uuid, NbtCompound)],
    worlds: &[FrozenWorld],
) -> io::Result<()> {
    let bytes = encode(root, players, worlds)?;
    let temp = temp_path(root);
    std::fs::write(&temp, bytes)?;
    std::fs::rename(temp, path(root))
}

/// Why [`load`] could not give a journal.
#[derive(Debug)]
pub enum LoadError {
    /// The file is there but cannot be read now (it may be readable later).
    Io(io::Error),
    /// The file was read but is not a journal this server can decode.
    Malformed(String),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Malformed(error) => write!(f, "malformed: {error}"),
        }
    }
}

/// The journal a killed server left in `root`, if any.
///
/// # Errors
/// A journal is there but cannot be read or decoded.
pub fn load(root: &Path) -> Result<Option<Journal>, LoadError> {
    // A temporary file was never committed: its cut wrote nothing yet.
    let _ = std::fs::remove_file(temp_path(root));
    let bytes = match std::fs::read(path(root)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(LoadError::Io(error)),
    };
    decode(&bytes).map(Some).map_err(LoadError::Malformed)
}

/// Deletes the journal of `root` (its cut wrote all its files, or it was written again).
///
/// # Errors
/// The journal is there and cannot be deleted.
pub fn clear(root: &Path) -> io::Result<()> {
    match std::fs::remove_file(path(root)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The start's recovery (s12t review fix): writes the journal a killed server left in `root`
/// again (players with `replay_player`, entity chunks into the world folder they name) and
/// deletes it. Runs before any world is opened and before any player is read. Returns whether
/// a journal was written again.
///
/// A journal that cannot be decoded is moved to [`BAD_FILE_NAME`] (it can never be written
/// again; kept for a person to look at) and the start goes on.
///
/// # Errors
/// The journal cannot be read now, or one of its writes failed: the journal stays where it is
/// and the server must not start (a later save would replace it, and its cut would be lost).
pub async fn recover(
    root: &Path,
    level_config: &LevelConfig,
    replay_player: impl Fn(&Uuid, NbtCompound) -> Result<(), String>,
) -> Result<bool, String> {
    let journal = match load(root) {
        Ok(Some(journal)) => journal,
        Ok(None) => return Ok(false),
        Err(LoadError::Malformed(reason)) => {
            let bad = root.join(BAD_FILE_NAME);
            std::fs::rename(path(root), &bad).map_err(|error| {
                format!(
                    "the cut journal cannot be decoded ({reason}) and cannot be moved to {}: \
                     {error}",
                    bad.display()
                )
            })?;
            error!(
                "The journal of the last save cut cannot be decoded ({reason}); it was moved to {} \
                 and the start goes on without it",
                bad.display()
            );
            return Ok(false);
        }
        Err(LoadError::Io(error)) => {
            return Err(format!("the cut journal cannot be read: {error}"));
        }
    };
    warn!(
        "The server stopped while a save was written; writing that save again ({} players, {} \
         worlds)",
        journal.players.len(),
        journal.worlds.len()
    );
    let mut failures = Vec::new();
    for (uuid, data) in journal.players {
        if let Err(error) = replay_player(&uuid, data) {
            failures.push(format!("player {uuid}: {error}"));
        }
    }
    for world in journal.worlds {
        let world_root = if world.root.is_absolute() {
            world.root.clone()
        } else {
            root.join(&world.root)
        };
        if let Err(error) = pumpkin_world::level::replay_entity_chunks(
            level_config,
            &world_root,
            &world.dimension,
            world.chunks,
        )
        .await
        {
            failures.push(format!(
                "entities of {} in {}: {error}",
                world.dimension,
                world.root.display()
            ));
        }
    }
    if !failures.is_empty() {
        return Err(format!(
            "the journal of the last save cut could not be written again: {}",
            failures.join("; ")
        ));
    }
    clear(root).map_err(|error| format!("the cut journal cannot be deleted: {error}"))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(pos: Vector2<i32>, entities: Vec<NbtCompound>) -> (Vector2<i32>, SyncEntityChunk) {
        let data = pumpkin_world::chunk::ChunkEntityData::empty(pos.x, pos.y, false);
        *data.data.lock().expect("lock") = entities;
        (pos, std::sync::Arc::new(data))
    }

    fn item(id: &str) -> NbtCompound {
        let mut entity = NbtCompound::new();
        entity.put_string("id", id.to_string());
        entity
    }

    #[test]
    fn a_journal_round_trips_through_its_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert!(load(dir.path()).expect("load").is_none());
        let uuid = Uuid::new_v4();
        let mut data = NbtCompound::new();
        data.put_int("value", 7);
        commit(
            dir.path(),
            &[(uuid, data)],
            &[
                JournalWorld {
                    root: PathBuf::from("world"),
                    dimension: "minecraft:overworld".to_string(),
                    chunks: vec![
                        chunk(Vector2::new(3, -4), vec![item("minecraft:item")]),
                        chunk(Vector2::new(5, 6), vec![]),
                    ],
                },
                // The same dimension in another world folder (a plugin's world) stays apart.
                JournalWorld {
                    root: PathBuf::from("plugin_world"),
                    dimension: "minecraft:overworld".to_string(),
                    chunks: vec![chunk(Vector2::new(1, 1), vec![item("minecraft:pig")])],
                },
            ],
        )
        .expect("commit");
        let journal = load(dir.path()).expect("load").expect("a journal");
        assert_eq!(journal.players.len(), 1);
        assert_eq!(journal.players[0].0, uuid);
        assert_eq!(journal.players[0].1.get_int("value"), Some(7));
        assert_eq!(journal.worlds.len(), 2);
        let main = &journal.worlds[0];
        assert_eq!(main.root, PathBuf::from("world"));
        assert_eq!(main.chunks.len(), 2);
        assert_eq!(main.chunks[0].0, Vector2::new(3, -4));
        assert_eq!(main.chunks[0].1.len(), 1);
        assert!(main.chunks[1].1.is_empty());
        assert_eq!(journal.worlds[1].root, PathBuf::from("plugin_world"));
        assert_eq!(
            journal.worlds[1].chunks[0].1[0].get_string("id"),
            Some("minecraft:pig")
        );
        clear(dir.path()).expect("clear");
        clear(dir.path()).expect("clear twice");
        assert!(load(dir.path()).expect("load").is_none());
    }

    /// Review M3: a journal larger than one NBT document may be read (64 MiB uncompressed) is
    /// read back whole: every record is framed on its own.
    #[test]
    fn a_journal_over_64_mib_is_read_back() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut big = NbtCompound::new();
        // 3.2 MB per entity (an NBT array holds at most 512 000 elements), 25 chunks.
        big.put("blob", NbtTag::LongArray(vec![7i64; 400_000]));
        let chunks: Vec<_> = (0..25)
            .map(|x| chunk(Vector2::new(x, 0), vec![big.clone()]))
            .collect();
        let world = JournalWorld {
            root: PathBuf::from("world"),
            dimension: "minecraft:overworld".to_string(),
            chunks,
        };
        commit(dir.path(), &[], &[world]).expect("commit");
        let size = std::fs::metadata(dir.path().join(FILE_NAME))
            .expect("metadata")
            .len();
        assert!(size > 64 << 20, "the journal is only {size} bytes");
        let journal = load(dir.path()).expect("load").expect("a journal");
        assert_eq!(journal.worlds[0].chunks.len(), 25);
    }

    /// A journal cut off (or otherwise broken) is reported as malformed, never read in part.
    #[test]
    fn a_broken_journal_is_malformed() {
        let dir = tempfile::tempdir().expect("temp dir");
        commit(
            dir.path(),
            &[(Uuid::new_v4(), NbtCompound::new())],
            &[JournalWorld {
                root: PathBuf::from("world"),
                dimension: "minecraft:overworld".to_string(),
                chunks: vec![chunk(Vector2::new(0, 0), vec![item("minecraft:item")])],
            }],
        )
        .expect("commit");
        let file = dir.path().join(FILE_NAME);
        let bytes = std::fs::read(&file).expect("read");
        std::fs::write(&file, &bytes[..bytes.len() - 3]).expect("write");
        assert!(matches!(load(dir.path()), Err(LoadError::Malformed(_))));
        std::fs::write(&file, b"garbage").expect("write");
        assert!(matches!(load(dir.path()), Err(LoadError::Malformed(_))));
    }
}
