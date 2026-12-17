use std::{
    fs::{self, File},
    io::{Cursor, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use pumpkin_data::game_rules::{GameRule, GameRuleRegistry, GameRuleValue};
use pumpkin_nbt::{
    COMPOUND_ID, Nbt,
    cesu8::to_java_cesu8,
    compound::NbtCompound,
    deserializer::NbtReadHelperJava,
    nbt_compress::read_gzip_compound_tag,
    serializer::{NbtWriteHelper, NbtWriteHelperJava},
    tag::NbtTag,
};
use pumpkin_util::math::vector2::Vector2;
use serde::{Deserialize, Serialize};
use tracing::{error, warn};

use crate::world_info::{
    LevelData, MAXIMUM_SUPPORTED_WORLD_DATA_VERSION, WorldGenSettings, WorldInfoError,
};

// Vanilla ChunkMap.FORCED_TICKET_LEVEL is the entity-ticking level (31 in 26.3).
const FORCED_TICKET_LEVEL: i32 = 31;
const CHUNK_TICKETS_FILE: &str = "chunk_tickets.dat";

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

const CLOCK_PARTIAL_TICK: &str = "partial_tick";
const CLOCK_RATE: &str = "rate";
const CLOCK_PAUSED: &str = "paused";

/// Held while a data file is read, changed and replaced, so that two saves cannot mix.
static UPDATE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct DataFileRoot<T> {
    #[serde(rename = "data")]
    pub data: T,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct WeatherData {
    #[serde(rename = "rain_time", default)]
    pub rain_time: i32,
    #[serde(rename = "raining", default)]
    pub raining: bool,
    #[serde(rename = "thundering", default)]
    pub thundering: bool,
    #[serde(rename = "thunder_time", default)]
    pub thunder_time: i32,
    #[serde(rename = "clear_weather_time", default)]
    pub clear_weather_time: i32,
    #[serde(rename = "DataVersion", default)]
    pub data_version: i32,
}

impl Default for WeatherData {
    fn default() -> Self {
        Self {
            rain_time: 0,
            raining: false,
            thundering: false,
            thunder_time: 0,
            clear_weather_time: -1,
            data_version: 0,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct WorldGenSettingsData {
    #[serde(flatten)]
    pub settings: WorldGenSettings,
    #[serde(rename = "DataVersion", default)]
    pub data_version: i32,
    #[serde(rename = "bonus_chest", default)]
    pub bonus_chest: bool,
    #[serde(rename = "generate_structures", default = "default_true")]
    pub generate_structures: bool,
}

const fn default_true() -> bool {
    true
}

impl WorldGenSettingsData {
    #[must_use]
    pub const fn new(settings: WorldGenSettings, data_version: i32) -> Self {
        Self {
            settings,
            data_version,
            bonus_chest: false,
            generate_structures: true,
        }
    }
}

/// Vanilla `ClockState`.
#[derive(Clone, PartialEq, Debug)]
pub struct DimensionClock {
    pub total_ticks: i64,
    pub partial_tick: f32,
    pub rate: f32,
    pub paused: bool,
}

impl Default for DimensionClock {
    fn default() -> Self {
        Self {
            total_ticks: 0,
            partial_tick: 0.0,
            rate: 1.0,
            paused: false,
        }
    }
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct WorldClocksData {
    pub clocks: std::collections::HashMap<String, DimensionClock>,
    pub data_version: i32,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct WanderingTraderData {
    #[serde(rename = "spawn_delay", default = "default_wandering_trader_delay")]
    pub spawn_delay: i32,
    #[serde(rename = "spawn_chance", default = "default_wandering_trader_chance")]
    pub spawn_chance: i32,
    #[serde(rename = "DataVersion", default)]
    pub data_version: i32,
}

pub const DEFAULT_WANDERING_TRADER_SPAWN_DELAY: i32 = 24_000;
pub const DEFAULT_WANDERING_TRADER_SPAWN_CHANCE: i32 = 25;

#[must_use]
pub const fn default_wandering_trader_delay() -> i32 {
    DEFAULT_WANDERING_TRADER_SPAWN_DELAY
}
#[must_use]
pub const fn default_wandering_trader_chance() -> i32 {
    DEFAULT_WANDERING_TRADER_SPAWN_CHANCE
}

impl Default for WanderingTraderData {
    fn default() -> Self {
        Self {
            spawn_delay: default_wandering_trader_delay(),
            spawn_chance: default_wandering_trader_chance(),
            data_version: 0,
        }
    }
}

#[must_use]
pub fn minecraft_data_dir(level_folder: &Path) -> PathBuf {
    level_folder.join("data").join("minecraft")
}

/// Finds overworld data, keeping an existing root copy authoritative over Paper's layout.
pub(super) fn find_overworld_data_file(level_folder: &Path, name: &str) -> Option<PathBuf> {
    let root = minecraft_data_dir(level_folder).join(name);
    // An inspection error is not absence; let the reader report it rather than use stale data.
    match root.try_exists() {
        Ok(true) | Err(_) => return Some(root),
        Ok(false) => {}
    }

    let overworld = level_folder
        .join("dimensions")
        .join("minecraft")
        .join("overworld");
    let path = minecraft_data_dir(&overworld).join(name);
    match path.try_exists() {
        Ok(true) | Err(_) => Some(path),
        Ok(false) => None,
    }
}

/// Ensures the `<world>/data/minecraft/` directory exists.
pub fn ensure_minecraft_data_dir(level_folder: &Path) -> Result<PathBuf, WorldInfoError> {
    let dir = minecraft_data_dir(level_folder);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Reads a data file, or `None` if there is none.
fn read_saved_data(path: &Path) -> Result<Option<NbtCompound>, WorldInfoError> {
    let file = match fs::read(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    // Vanilla `SavedDataStorage.readTagFromDisk` also takes files that are not compressed. Not
    // `read_gzip_compound_tag`: it cuts a file off at 64 MiB, and a save would lose the rest.
    let nbt = if file.starts_with(&GZIP_MAGIC) {
        let mut nbt = Vec::new();
        GzDecoder::new(&file[..]).read_to_end(&mut nbt)?;
        nbt
    } else {
        file
    };
    let root = Nbt::read(&mut NbtReadHelperJava::for_file(Cursor::new(nbt)))
        .map_err(|error| WorldInfoError::DeserializationError(error.to_string()))?
        .root_tag;
    match root.get("data") {
        None | Some(NbtTag::Compound(_)) => Ok(Some(root)),
        Some(_) => Err(WorldInfoError::DeserializationError(
            "data is not a compound".to_string(),
        )),
    }
}

/// Names the file in an I/O error, which the system's message does not.
fn name_file(error: WorldInfoError, path: &Path) -> WorldInfoError {
    match error {
        WorldInfoError::IoError(error) => {
            std::io::Error::new(error.kind(), format!("{}: {error}", path.display())).into()
        }
        error => error,
    }
}

/// Like [`read_saved_data`], but moves a file that cannot be read aside, so that the next save
/// does not wipe it. An error means that the file is still there, as when another program
/// has locked it.
fn read_or_set_aside(path: &Path) -> Result<Option<NbtCompound>, WorldInfoError> {
    read_saved_data(path).or_else(|error| {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let mut aside = path.as_os_str().to_owned();
        aside.push(format!(".corrupt-{time}"));
        if fs::rename(path, &aside).is_err() {
            return Err(name_file(error, path));
        }
        error!(
            "Could not read {} ({error}). It is now {} and its data is not loaded",
            path.display(),
            Path::new(&aside).display()
        );
        Ok(None)
    })
}

/// Reads the `data` of a data file, empty if there is no file. A file that cannot be read is
/// kept under another name.
///
/// # Errors
/// Returns an error if the file can neither be read nor renamed.
pub fn load_saved_data(path: &Path) -> Result<NbtCompound, WorldInfoError> {
    // Saves replace a file as a whole. So a load can do without the lock, which a save holds
    // while it waits for the disk, and maps are loaded in the tick.
    let root = read_saved_data(path).or_else(|_| {
        let _guard = UPDATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        read_or_set_aside(path)
    })?;
    Ok(root
        .and_then(|root| root.get_compound("data").cloned())
        .unwrap_or_default())
}

/// Lets `change` edit the `data` of a data file, creating the file if needed. What `change`
/// leaves alone stays, so tags this server does not know are not lost.
///
/// # Errors
/// Returns an error if the file cannot be read or replaced. The old file is then still there.
pub fn update_saved_data(
    path: &Path,
    data_version: i32,
    change: impl FnOnce(&mut NbtCompound),
) -> Result<(), WorldInfoError> {
    let _guard = UPDATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut root = read_or_set_aside(path)?.unwrap_or_default();
    let saved = root.get_compound("data");
    let mut data = saved.cloned().unwrap_or_default();
    // Older Pumpkin versions wrote the version here, where vanilla does not look for it.
    data.child_tags.remove("DataVersion");
    change(&mut data);
    data.child_tags.values_mut().for_each(empty_long_strings);
    // Most files do not change between two saves, and waiting for the disk is slow.
    if saved == Some(&data) && root.get_int("DataVersion") == Some(data_version) {
        return Ok(());
    }
    root.put_int("DataVersion", data_version);
    root.put_compound("data", data);
    replace_saved_data(path, root).map_err(|error| name_file(error, path))
}

/// Replaces `path` once the new file is complete, so a crash leaves the old or the new one.
fn replace_saved_data(path: &Path, root: NbtCompound) -> Result<(), WorldInfoError> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    write_synced(Path::new(&temporary), root)?;
    fs::rename(temporary, path)?;
    Ok(())
}

/// Writes a gzip-compressed NBT file and waits until it is on the disk.
pub(super) fn write_synced(path: &Path, root: NbtCompound) -> Result<(), WorldInfoError> {
    // Not `write_gzip_compound_tag`: it drops the rest of the data on an error, and returns `Ok`.
    let mut nbt = Vec::new();
    let mut writer = NbtWriteHelperJava::new(&mut nbt);
    writer
        .write_u8(COMPOUND_ID)
        .and_then(|()| writer.write_string(""))
        .and_then(|()| root.serialize_content(&mut writer))
        .map_err(|e| WorldInfoError::SerializationError(e.to_string()))?;

    let mut encoder = GzEncoder::new(File::create(path)?, Compression::default());
    encoder.write_all(&nbt)?;
    encoder.finish()?.sync_all()?;
    Ok(())
}

/// Empties the strings that are too long for NBT, like vanilla `NbtIo.StringFallbackDataOutput`.
fn empty_long_strings(tag: &mut NbtTag) {
    match tag {
        NbtTag::String(string) => {
            let max = usize::from(u16::MAX);
            // The Java encoding takes at most two bytes for each byte of UTF-8.
            if string.len() > max / 2 && to_java_cesu8(string).len() > max {
                error!("Could not save an NBT string of {} bytes", string.len());
                *string = Box::default();
            }
        }
        NbtTag::List(list) => list.iter_mut().for_each(empty_long_strings),
        NbtTag::Compound(compound) => compound
            .child_tags
            .values_mut()
            .for_each(empty_long_strings),
        _ => {}
    }
}

/// Reads weather from the root data directory, falling back to Paper's overworld directory.
///
/// Returns defaults if neither file exists, or if the selected file is damaged. It is then kept
/// under another name. A damaged root file does not trigger the Paper fallback.
///
/// # Errors
/// Returns an error if the file can neither be read nor renamed.
pub fn read_weather(level_folder: &Path) -> Result<WeatherData, WorldInfoError> {
    let Some(path) = find_overworld_data_file(level_folder, "weather.dat") else {
        return Ok(WeatherData::default());
    };
    let Some(compound) = read_or_set_aside(&path)? else {
        return Ok(WeatherData::default());
    };
    let c = compound.get_compound("data").unwrap_or(&compound);
    Ok(WeatherData {
        clear_weather_time: c.get_int("clear_weather_time").unwrap_or(0),
        rain_time: c.get_int("rain_time").unwrap_or(0),
        thunder_time: c.get_int("thunder_time").unwrap_or(0),
        raining: c.get_bool("raining").unwrap_or(false),
        thundering: c.get_bool("thundering").unwrap_or(false),
        data_version: compound.get_int("DataVersion").unwrap_or(0),
    })
}

pub fn write_weather(level_folder: &Path, data: &WeatherData) -> Result<(), WorldInfoError> {
    let path = minecraft_data_dir(level_folder).join("weather.dat");
    update_saved_data(&path, data.data_version, |data_comp| {
        data_comp.put_int("clear_weather_time", data.clear_weather_time);
        data_comp.put_int("rain_time", data.rain_time);
        data_comp.put_int("thunder_time", data.thunder_time);
        data_comp.put_bool("raining", data.raining);
        data_comp.put_bool("thundering", data.thundering);
    })
}

/// Reads persistent `/forceload` chunks for one dimension.
pub fn read_forced_chunks(dimension_folder: &Path) -> Vec<Vector2<i32>> {
    let path = minecraft_data_dir(dimension_folder).join(CHUNK_TICKETS_FILE);
    match read_ticket_storage(&path) {
        Ok(Some(root)) => match root
            .get_compound("data")
            .ok_or_else(|| {
                WorldInfoError::DeserializationError(
                    "chunk_tickets.dat has no data compound".to_string(),
                )
            })
            .and_then(ticket_list)
        {
            Ok(tickets) => tickets
                .iter()
                .filter_map(|tag| match tag {
                    NbtTag::Compound(ticket) if is_forced_ticket(ticket) => {
                        match ticket.get_int_array("chunk_pos") {
                            Some([x, z]) => Some(Vector2::new(*x, *z)),
                            _ => None,
                        }
                    }
                    _ => None,
                })
                .collect(),
            Err(error) => {
                warn!(
                    "Failed to read forced chunks from {}: {error}",
                    path.display()
                );
                Vec::new()
            }
        },
        Ok(None) => match migrate_legacy_forced_chunks(dimension_folder) {
            Ok(chunks) => chunks,
            Err(error) => {
                warn!("Failed to migrate forced chunks: {error}");
                Vec::new()
            }
        },
        Err(error) => {
            warn!(
                "Failed to read forced chunks from {}: {error}",
                path.display()
            );
            Vec::new()
        }
    }
}

fn read_ticket_storage(path: &Path) -> Result<Option<NbtCompound>, WorldInfoError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    read_gzip_compound_tag(file)
        .map(Some)
        .map_err(|error| WorldInfoError::DeserializationError(error.to_string()))
}

fn ticket_list(data: &NbtCompound) -> Result<&[NbtTag], WorldInfoError> {
    match data.get("tickets") {
        None => Ok(&[]),
        Some(NbtTag::List(tickets))
            if tickets.iter().all(|tag| matches!(tag, NbtTag::Compound(_))) =>
        {
            Ok(tickets)
        }
        _ => Err(WorldInfoError::DeserializationError(
            "chunk_tickets.dat has an invalid tickets list".to_string(),
        )),
    }
}

fn is_forced_ticket(ticket: &NbtCompound) -> bool {
    matches!(
        ticket.get_string("type"),
        Some("minecraft:forced" | "forced")
    )
}

fn migrate_legacy_forced_chunks(
    dimension_folder: &Path,
) -> Result<Vec<Vector2<i32>>, WorldInfoError> {
    let path = minecraft_data_dir(dimension_folder).join("forced_chunks.dat");
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let root = read_gzip_compound_tag(file)
        .map_err(|error| WorldInfoError::DeserializationError(error.to_string()))?;
    let chunks = root.get_list("chunks").ok_or_else(|| {
        WorldInfoError::DeserializationError("forced_chunks.dat has no chunks list".to_string())
    })?;
    let chunks: Vec<_> = chunks
        .iter()
        .map(|tag| match tag {
            NbtTag::IntArray(coords) if coords.len() == 2 => Ok(Vector2::new(coords[0], coords[1])),
            _ => Err(WorldInfoError::DeserializationError(
                "forced_chunks.dat has an invalid chunk position".to_string(),
            )),
        })
        .collect::<Result<_, _>>()?;

    write_forced_chunks(dimension_folder, chunks.iter().copied())?;
    if let Err(error) = fs::remove_file(&path) {
        warn!("Failed to remove migrated {}: {error}", path.display());
    }
    Ok(chunks)
}

/// Saves persistent `/forceload` chunks for one dimension.
pub fn write_forced_chunks(
    dimension_folder: &Path,
    chunks: impl IntoIterator<Item = Vector2<i32>>,
) -> Result<(), WorldInfoError> {
    let path = minecraft_data_dir(dimension_folder).join(CHUNK_TICKETS_FILE);
    let existing = read_ticket_storage(&path)?;
    let is_new = existing.is_none();
    let mut root = existing.unwrap_or_else(|| {
        let mut root = NbtCompound::new();
        root.put_int("DataVersion", MAXIMUM_SUPPORTED_WORLD_DATA_VERSION);
        root
    });
    let mut data = match root.get("data") {
        Some(NbtTag::Compound(data)) => data.clone(),
        None if is_new => NbtCompound::new(),
        _ => {
            return Err(WorldInfoError::DeserializationError(
                "chunk_tickets.dat has an invalid data compound".to_string(),
            ));
        }
    };
    let mut tickets = ticket_list(&data)?.to_vec();
    tickets.retain(|tag| !matches!(tag, NbtTag::Compound(ticket) if is_forced_ticket(ticket)));

    let mut forced_chunks: Vec<_> = chunks.into_iter().collect();
    forced_chunks.sort_unstable_by_key(|pos| (pos.x, pos.y));
    forced_chunks.dedup();
    for pos in forced_chunks {
        let mut ticket = NbtCompound::new();
        ticket.put("chunk_pos", NbtTag::IntArray(vec![pos.x, pos.y]));
        ticket.put_string("type", "minecraft:forced".to_string());
        ticket.put_int("level", FORCED_TICKET_LEVEL);
        tickets.push(NbtTag::Compound(ticket));
    }
    data.put_list("tickets", tickets);
    root.put_compound("data", data);

    replace_saved_data(&path, root)
}

#[must_use]
pub fn json_to_nbt_tag(val: &serde_json::Value) -> NbtTag {
    match val {
        serde_json::Value::Null => NbtTag::End,
        serde_json::Value::Bool(b) => NbtTag::Byte(i8::from(*b)),
        serde_json::Value::Number(n) => n.as_i64().map_or_else(
            || n.as_f64().map_or(NbtTag::End, NbtTag::Double),
            |i| i32::try_from(i).map_or(NbtTag::Long(i), NbtTag::Int),
        ),
        serde_json::Value::String(s) => NbtTag::String(s.clone().into()),
        serde_json::Value::Array(arr) => NbtTag::List(arr.iter().map(json_to_nbt_tag).collect()),
        serde_json::Value::Object(map) => {
            let mut compound = NbtCompound::new();
            for (k, v) in map {
                compound.put(k, json_to_nbt_tag(v));
            }
            NbtTag::Compound(compound)
        }
    }
}

#[must_use]
pub fn nbt_tag_to_json(tag: &NbtTag) -> serde_json::Value {
    match tag {
        NbtTag::Byte(b) => serde_json::Value::Number((*b).into()),
        NbtTag::Short(s) => serde_json::Value::Number((*s).into()),
        NbtTag::Int(i) => serde_json::Value::Number((*i).into()),
        NbtTag::Long(l) => serde_json::Value::Number((*l).into()),
        NbtTag::Float(f) => serde_json::Number::from_f64(*f as f64)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        NbtTag::Double(d) => serde_json::Number::from_f64(*d)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        NbtTag::String(s) => serde_json::Value::String(s.to_string()),
        NbtTag::List(list) => serde_json::Value::Array(list.iter().map(nbt_tag_to_json).collect()),
        NbtTag::Compound(comp) => {
            let mut map = serde_json::Map::new();
            for (k, v) in &comp.child_tags {
                map.insert(k.to_string(), nbt_tag_to_json(v));
            }
            serde_json::Value::Object(map)
        }
        NbtTag::ByteArray(arr) => serde_json::Value::Array(
            arr.iter()
                .map(|b| serde_json::Value::Number((*b).into()))
                .collect(),
        ),
        NbtTag::IntArray(arr) => serde_json::Value::Array(
            arr.iter()
                .map(|i| serde_json::Value::Number((*i).into()))
                .collect(),
        ),
        NbtTag::LongArray(arr) => serde_json::Value::Array(
            arr.iter()
                .map(|l| serde_json::Value::Number((*l).into()))
                .collect(),
        ),
        NbtTag::End => serde_json::Value::Null,
    }
}

#[must_use]
pub fn read_world_gen_settings(level_folder: &Path) -> Option<WorldGenSettings> {
    // Support world generation settings locations used by vanilla and Paper-derived 26.x worlds.
    let paths = [
        minecraft_data_dir(level_folder).join("world_gen_settings.dat"),
        level_folder
            .join("dimensions")
            .join("minecraft")
            .join("overworld")
            .join("data")
            .join("minecraft")
            .join("world_gen_settings.dat"),
    ];

    for path in paths.iter().filter(|path| path.exists()) {
        if let Some(settings) = read_world_gen_settings_file(path) {
            return Some(settings);
        }
    }

    None
}

fn read_world_gen_settings_file(path: &Path) -> Option<WorldGenSettings> {
    match File::open(path) {
        Ok(f) => match read_gzip_compound_tag(f) {
            Ok(compound) => {
                let Some(c) = world_gen_settings_payload(&compound) else {
                    warn!("{} has no seed", path.display());
                    return None;
                };
                let seed = c.get_long("seed")?;
                let mut dimensions = std::collections::HashMap::new();
                if let Some(dims_comp) = c.get_compound("dimensions") {
                    for (dim_name, dim_tag) in &dims_comp.child_tags {
                        if let NbtTag::Compound(dim_c) = dim_tag {
                            let dim_type = dim_c.get_string("type").unwrap_or(dim_name).to_string();
                            if let Some(gen_c) = dim_c.get_compound("generator") {
                                let generator_type = gen_c
                                    .get_string("type")
                                    .unwrap_or("minecraft:noise")
                                    .to_string();
                                let settings = gen_c
                                    .get_string("settings")
                                    .map(|s| {
                                        crate::world_info::GeneratorSettings::Reference(
                                            s.to_string(),
                                        )
                                    })
                                    .or_else(|| {
                                        gen_c.get_compound("settings").map(|settings_c| {
                                            let json_val = nbt_tag_to_json(&NbtTag::Compound(
                                                settings_c.clone(),
                                            ));
                                            crate::world_info::GeneratorSettings::Compound(json_val)
                                        })
                                    });
                                let biome_source = gen_c.get_compound("biome_source").map(|bs_c| {
                                    let biome_type = bs_c
                                        .get_string("type")
                                        .unwrap_or("minecraft:multi_noise")
                                        .to_string();
                                    if let Some(preset) = bs_c.get_string("preset") {
                                        crate::world_info::BiomeSource::WithPreset {
                                            preset: preset.to_string(),
                                            biome_type,
                                        }
                                    } else if let Some(biome) = bs_c.get_string("biome") {
                                        crate::world_info::BiomeSource::Fixed {
                                            biome: biome.to_string(),
                                            biome_type,
                                        }
                                    } else {
                                        crate::world_info::BiomeSource::Simple { biome_type }
                                    }
                                });
                                dimensions.insert(
                                    dim_name.to_string(),
                                    crate::world_info::Dimension {
                                        generator: crate::world_info::Generator {
                                            settings,
                                            biome_source,
                                            generator_type,
                                        },
                                        dimension_type: dim_type,
                                    },
                                );
                            }
                        }
                    }
                }
                Some(WorldGenSettings {
                    seed,
                    dimensions,
                    generate_structures: c.get_bool("generate_structures").unwrap_or(true),
                })
            }
            Err(e) => {
                warn!("Failed to deserialize {}: {e}", path.display());
                None
            }
        },
        Err(e) => {
            warn!("Failed to open {}: {e}", path.display());
            None
        }
    }
}

fn world_gen_settings_payload(mut compound: &NbtCompound) -> Option<&NbtCompound> {
    loop {
        if compound.get_long("seed").is_some() {
            return Some(compound);
        }

        compound = compound
            .get_compound("data")
            .or_else(|| compound.get_compound("Data"))?;
    }
}

pub fn write_world_gen_settings(
    level_folder: &Path,
    settings: &WorldGenSettings,
    data_version: i32,
) -> Result<(), WorldInfoError> {
    let mut inner = NbtCompound::new();
    inner.put_long("seed", settings.seed);
    inner.put_bool("generate_structures", settings.generate_structures);
    inner.put_bool("bonus_chest", false);

    let mut dims_comp = NbtCompound::new();
    for (dim_name, dim) in &settings.dimensions {
        let mut dim_comp = NbtCompound::new();
        dim_comp.put_string("type", dim.dimension_type.clone());

        let mut gen_comp = NbtCompound::new();
        gen_comp.put_string("type", dim.generator.generator_type.clone());
        if let Some(s) = &dim.generator.settings {
            match s {
                crate::world_info::GeneratorSettings::Reference(r) => {
                    gen_comp.put_string("settings", r.clone());
                }
                crate::world_info::GeneratorSettings::Compound(json_val) => {
                    gen_comp.put("settings", json_to_nbt_tag(json_val));
                }
            }
        }
        if let Some(bs) = &dim.generator.biome_source {
            let mut bs_comp = NbtCompound::new();
            match bs {
                crate::world_info::BiomeSource::WithPreset { preset, biome_type } => {
                    bs_comp.put_string("preset", preset.clone());
                    bs_comp.put_string("type", biome_type.clone());
                }
                crate::world_info::BiomeSource::Fixed { biome, biome_type } => {
                    bs_comp.put_string("biome", biome.clone());
                    bs_comp.put_string("type", biome_type.clone());
                }
                crate::world_info::BiomeSource::Simple { biome_type } => {
                    bs_comp.put_string("type", biome_type.clone());
                }
            }
            gen_comp.put_compound("biome_source", bs_comp);
        }
        dim_comp.put_compound("generator", gen_comp);
        dims_comp.put_compound(dim_name, dim_comp);
    }
    inner.put_compound("dimensions", dims_comp);

    let path = minecraft_data_dir(level_folder).join("world_gen_settings.dat");
    update_saved_data(&path, data_version, |data| *data = inner)
}

#[must_use]
pub fn game_rules_to_nbt(level: &LevelData) -> NbtCompound {
    let mut inner = NbtCompound::new();
    for rule in GameRule::all() {
        if !level.is_game_rule_enabled(rule) {
            continue;
        }
        let key = format!("minecraft:{rule}");
        match level.game_rules.get(rule) {
            GameRuleValue::Bool(b) => inner.put(&key, NbtTag::Byte(i8::from(*b))),
            GameRuleValue::Int(i) => inner.put(&key, NbtTag::Int(*i as i32)),
        }
    }
    inner
}

pub fn game_rules_from_nbt(root: &NbtCompound) -> GameRuleRegistry {
    let mut registry = GameRuleRegistry::default();

    let Some(inner) = root.get_compound("data") else {
        warn!("game_rules.dat missing 'data' compound, using defaults");
        return registry;
    };

    for rule in GameRule::all() {
        let key = format!("minecraft:{rule}");
        match registry.get_mut(rule) {
            GameRuleValue::Bool(b) => {
                if let Some(v) = inner.get_byte(&key) {
                    *b = v != 0;
                }
            }
            GameRuleValue::Int(i) => {
                let Some(v) = inner.get_int(&key) else {
                    continue;
                };
                // Vanilla `Codec.intRange`: an out of range value keeps the default.
                if rule
                    .int_bounds()
                    .is_some_and(|(min, max)| !(min..=max).contains(&v))
                {
                    warn!("Game rule {key} value {v} is out of range, using the default");
                } else {
                    *i = i64::from(v);
                }
            }
        }
    }

    registry
}

/// Reads gamerules from the root data directory, falling back to Paper's overworld directory.
///
/// Missing or invalid rules retain their defaults. File access or decoding failures also
/// return defaults rather than falling back from an unreadable root file to a Paper copy.
pub fn read_game_rules(level_folder: &Path) -> GameRuleRegistry {
    let Some(path) = find_overworld_data_file(level_folder, "game_rules.dat") else {
        return GameRuleRegistry::default();
    };

    match File::open(&path) {
        Ok(f) => match read_gzip_compound_tag(f) {
            Ok(compound) => game_rules_from_nbt(&compound),
            Err(e) => {
                warn!("Failed to parse game_rules.dat: {e}");
                GameRuleRegistry::default()
            }
        },
        Err(e) => {
            warn!("Failed to open game_rules.dat: {e}");
            GameRuleRegistry::default()
        }
    }
}

pub fn write_game_rules(
    level_folder: &Path,
    level: &LevelData,
    data_version: i32,
) -> Result<(), WorldInfoError> {
    let path = minecraft_data_dir(level_folder).join("game_rules.dat");
    update_saved_data(&path, data_version, |data| *data = game_rules_to_nbt(level))
}

/// Reads the clocks from the root data directory, falling back to Paper's overworld directory.
/// There are none if the file is damaged, which is then kept under another name.
///
/// # Errors
/// Returns an error if the file can neither be read nor renamed.
pub fn read_world_clocks(level_folder: &Path) -> Result<WorldClocksData, WorldInfoError> {
    let Some(path) = find_overworld_data_file(level_folder, "world_clocks.dat") else {
        return Ok(WorldClocksData::default());
    };
    let root = read_or_set_aside(&path)?.unwrap_or_default();
    Ok(world_clocks_from_nbt(&root))
}

fn world_clocks_from_nbt(root: &NbtCompound) -> WorldClocksData {
    let mut result = WorldClocksData::default();

    let Some(inner) = root.get_compound("data") else {
        return result;
    };

    result.data_version = root.get_int("DataVersion").unwrap_or(0);

    for (key, tag) in &inner.child_tags {
        if let NbtTag::Compound(dim_compound) = tag {
            let default = DimensionClock::default();
            let clock = DimensionClock {
                total_ticks: dim_compound.get_long("total_ticks").unwrap_or(0),
                partial_tick: dim_compound
                    .get_float(CLOCK_PARTIAL_TICK)
                    .filter(|partial_tick| (0.0..1.0).contains(partial_tick))
                    .unwrap_or(default.partial_tick),
                rate: dim_compound
                    .get_float(CLOCK_RATE)
                    .filter(|rate| rate.is_finite() && *rate > 0.0)
                    .unwrap_or(default.rate),
                paused: dim_compound.get_bool(CLOCK_PAUSED).unwrap_or(false),
            };
            result.clocks.insert(key.to_string(), clock);
        }
    }

    result
}

pub fn write_world_clocks(
    level_folder: &Path,
    clocks: &WorldClocksData,
) -> Result<(), WorldInfoError> {
    let path = minecraft_data_dir(level_folder).join("world_clocks.dat");
    let default = DimensionClock::default();
    update_saved_data(&path, clocks.data_version, |data| {
        for (name, clock) in &clocks.clocks {
            let mut saved = data.get_compound(name).cloned().unwrap_or_default();
            saved.put_long("total_ticks", clock.total_ticks);
            // Like vanilla's optional fields, these are left out when they are the default.
            for field in [CLOCK_PARTIAL_TICK, CLOCK_RATE, CLOCK_PAUSED] {
                saved.child_tags.remove(field);
            }
            if clock.partial_tick != default.partial_tick {
                saved.put_float(CLOCK_PARTIAL_TICK, clock.partial_tick);
            }
            if clock.rate != default.rate {
                saved.put_float(CLOCK_RATE, clock.rate);
            }
            if clock.paused {
                saved.put_bool(CLOCK_PAUSED, true);
            }
            data.put_compound(name, saved);
        }
    })
}

/// Reads trader spawn settings, preferring root data over Paper's overworld copy.
///
/// Accepts current and legacy field names in wrapped or unwrapped payloads. Missing data
/// and file access or decoding failures use defaults without bypassing an existing root file.
pub fn read_wandering_trader(level_folder: &Path) -> WanderingTraderData {
    let Some(path) = find_overworld_data_file(level_folder, "wandering_trader.dat") else {
        return WanderingTraderData::default();
    };
    match File::open(&path) {
        Ok(f) => match read_gzip_compound_tag(f) {
            Ok(compound) => {
                let data_compound = compound.get_compound("data");
                let c = data_compound.as_ref().map_or(&compound, |v| v);
                let data_version = compound
                    .get_int("DataVersion")
                    .or_else(|| c.get_int("DataVersion"))
                    .unwrap_or(0);
                WanderingTraderData {
                    spawn_delay: c
                        .get_int("spawn_delay")
                        .or_else(|| c.get_int("WanderingTraderSpawnDelay"))
                        .unwrap_or(24_000),
                    spawn_chance: c
                        .get_int("spawn_chance")
                        .or_else(|| c.get_int("WanderingTraderSpawnChance"))
                        .unwrap_or(25),
                    data_version,
                }
            }
            Err(e) => {
                warn!("Failed to deserialize wandering_trader.dat, using defaults: {e}");
                WanderingTraderData::default()
            }
        },
        Err(e) => {
            warn!("Failed to open wandering_trader.dat, using defaults: {e}");
            WanderingTraderData::default()
        }
    }
}

pub fn write_wandering_trader(
    level_folder: &Path,
    data: &WanderingTraderData,
) -> Result<(), WorldInfoError> {
    let path = minecraft_data_dir(level_folder).join("wandering_trader.dat");
    update_saved_data(&path, data.data_version, |data_comp| {
        data_comp.put_int("spawn_delay", data.spawn_delay);
        data_comp.put_int("spawn_chance", data.spawn_chance);
    })
}

/// Creates an empty root scheduled-events file only when neither supported layout has one.
///
/// Preserves imported events without loading or executing them. A path inspection error
/// also prevents stub creation so potentially existing events are not shadowed.
///
/// # Errors
/// Returns an error if directory creation, file creation, or NBT serialization fails.
pub fn write_scheduled_events_stub(
    level_folder: &Path,
    data_version: i32,
) -> Result<(), WorldInfoError> {
    // Until events can be loaded, do not shadow imported events with an empty root file.
    if find_overworld_data_file(level_folder, "scheduled_events.dat").is_some() {
        return Ok(());
    }
    let dir = ensure_minecraft_data_dir(level_folder)?;
    let path = dir.join("scheduled_events.dat");

    let mut inner = NbtCompound::new();
    inner.put("events", NbtTag::List(vec![]));
    let mut root = NbtCompound::new();
    root.put_int("DataVersion", data_version);
    root.put_compound("data", inner);

    let file = File::create(&path)?;
    pumpkin_nbt::nbt_compress::write_gzip_compound_tag(root, file)
        .map_err(|e| WorldInfoError::SerializationError(e.to_string()))
}

pub fn write_random_sequences_stub(
    level_folder: &Path,
    data_version: i32,
) -> Result<(), WorldInfoError> {
    let dir = ensure_minecraft_data_dir(level_folder)?;
    let path = dir.join("random_sequences.dat");
    if path.exists() {
        return Ok(());
    }

    let mut inner = NbtCompound::new();
    inner.put_int("salt", 0);
    inner.put_compound("sequences", NbtCompound::new());
    let mut root = NbtCompound::new();
    root.put_int("DataVersion", data_version);
    root.put_compound("data", inner);

    let file = File::create(&path)?;
    pumpkin_nbt::nbt_compress::write_gzip_compound_tag(root, file)
        .map_err(|e| WorldInfoError::SerializationError(e.to_string()))
}

pub fn write_stopwatches_stub(
    level_folder: &Path,
    data_version: i32,
) -> Result<(), WorldInfoError> {
    let dir = ensure_minecraft_data_dir(level_folder)?;
    let path = dir.join("stopwatches.dat");
    if path.exists() {
        return Ok(());
    }

    let mut inner = NbtCompound::new();
    inner.put_compound("stopwatches", NbtCompound::new());
    let mut root = NbtCompound::new();
    root.put_int("DataVersion", data_version);
    root.put_compound("data", inner);

    let file = File::create(&path)?;
    pumpkin_nbt::nbt_compress::write_gzip_compound_tag(root, file)
        .map_err(|e| WorldInfoError::SerializationError(e.to_string()))
}
