use std::path::{Path, PathBuf};

use bytes::Bytes;
use pumpkin_config::chunk::{AnvilChunkConfig, ChunkConfig};
use pumpkin_util::math::vector2::Vector2;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use thiserror::Error;
use tracing::{error, warn};

use crate::chunk::{
    ChunkData, ChunkParsingError, ChunkReadingError, ChunkWritingError,
    format::{
        anvil::{AnvilRegion, CHUNK_COUNT, REGION_SIZE, WORLD_DATA_VERSION},
        linear::LinearV2File,
        pump::{PUMP_CHUNK_MAGIC, PumpFile},
    },
    io::RegionFile,
};

#[derive(Error, Debug)]
pub enum ChunkConversionError {
    #[error("Failed reading source chunk: {0}")]
    Read(#[from] ChunkReadingError),
    #[error("Failed writing target chunk: {0}")]
    Write(#[from] ChunkWritingError),
    #[error("I/O error during conversion: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionFormat {
    Anvil,
    Linear,
    Pump,
}

impl RegionFormat {
    #[must_use]
    pub const fn from_config(config: &ChunkConfig) -> Self {
        match config {
            ChunkConfig::Anvil(_) => Self::Anvil,
            ChunkConfig::Linear => Self::Linear,
            ChunkConfig::Pump => Self::Pump,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Anvil => "anvil",
            Self::Linear => "linear",
            Self::Pump => "pump",
        }
    }

    #[must_use]
    pub fn file_name(self, region: Vector2<i32>) -> String {
        match self {
            Self::Anvil => AnvilRegion::file_name(region),
            Self::Linear => LinearV2File::file_name(region),
            Self::Pump => PumpFile::file_name(region),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ConversionStats {
    pub regions_converted: usize,
    pub chunks_converted: usize,
    /// Chunks that could not be read. Their source file stays, and unless the target has them
    /// from before, nothing may be generated in their place.
    pub unconverted: FxHashSet<Vector2<i32>>,
}

impl ConversionStats {
    fn add(&mut self, other: Self) {
        self.regions_converted += other.regions_converted;
        self.chunks_converted += other.chunks_converted;
        self.unconverted.extend(other.unconverted);
    }
}

const fn chunk_pos(region: Vector2<i32>, index: usize) -> Vector2<i32> {
    Vector2::new(
        region.x * REGION_SIZE as i32 + (index % REGION_SIZE) as i32,
        region.y * REGION_SIZE as i32 + (index / REGION_SIZE) as i32,
    )
}

/// Parses a region filename (`r.<x>.<z>.<ext>`) into its region coordinates and format.
#[must_use]
pub fn parse_region_file_name(file_name: &str) -> Option<(Vector2<i32>, RegionFormat)> {
    let rest = file_name.strip_prefix("r.")?;
    let (x_str, rest) = rest.split_once('.')?;
    let (z_str, ext) = rest.split_once('.')?;
    let x = x_str.parse::<i32>().ok()?;
    let z = z_str.parse::<i32>().ok()?;
    let format = match ext {
        "mca" => RegionFormat::Anvil,
        "linear" => RegionFormat::Linear,
        "pump" => RegionFormat::Pump,
        _ => return None,
    };
    Some((Vector2::new(x, z), format))
}

fn transcode_payload(
    payload: Bytes,
    chunk_pos: Vector2<i32>,
    dst_format: RegionFormat,
) -> Result<Bytes, ChunkReadingError> {
    match dst_format {
        RegionFormat::Pump => {
            if !payload.starts_with(&PUMP_CHUNK_MAGIC) {
                match ChunkData::internal_from_bytes(&payload, chunk_pos) {
                    Ok(chunk) => return Ok(chunk.internal_to_pump_bytes()),
                    // World converters only know the original files.
                    Err(err @ ChunkParsingError::UnsupportedDataVersion(_)) => {
                        return Err(ChunkReadingError::ParsingError(err));
                    }
                    Err(_) => {}
                }
            }
        }
        RegionFormat::Anvil | RegionFormat::Linear => {
            if payload.starts_with(&PUMP_CHUNK_MAGIC) {
                let chunk = ChunkData::internal_from_pump_bytes(&payload, chunk_pos)
                    .map_err(ChunkReadingError::ParsingError)?;
                return Ok(chunk.internal_to_bytes());
            }
        }
    }
    Ok(payload)
}

/// Returns how many chunks were converted and the indices of those that could not be read.
fn transcode_chunks<Src: RegionFile, Dst: RegionFile>(
    mut src: Src,
    dst: &mut Dst,
    region: Vector2<i32>,
    dst_format: RegionFormat,
    dst_config: &Dst::Config,
    src_overwrites_dst: bool,
    remove_source: bool,
) -> Result<(usize, FxHashSet<usize>), ChunkConversionError> {
    let mut raw_chunks = Vec::new();
    for index in 0..CHUNK_COUNT {
        if !src_overwrites_dst && dst.has_chunk(index) {
            continue;
        }
        if let Some(raw) = src.read_chunk(index).transpose() {
            raw_chunks.push((index, raw));
        }
    }

    let mut unreadable: FxHashSet<usize> = raw_chunks.iter().map(|(index, _)| *index).collect();
    let encoded: Result<Vec<(usize, Dst::Encoded)>, ChunkConversionError> = raw_chunks
        .into_par_iter()
        .filter_map(|(index, raw)| {
            let pos = chunk_pos(region, index);
            let payload = raw
                .and_then(Src::decode_chunk)
                .and_then(|decoded| transcode_payload(decoded, pos, dst_format));
            match payload {
                Ok(payload) => Some(
                    Dst::encode_chunk(payload, dst_config)
                        .map(|encoded| (index, encoded))
                        .map_err(Into::into),
                ),
                // One damaged chunk must not cost the world the rest of its region.
                Err(err) => {
                    error!("Failed to convert chunk {} {}: {err}", pos.x, pos.y);
                    None
                }
            }
        })
        .collect();
    let encoded = encoded?;
    let count = encoded.len();
    for (index, chunk) in encoded {
        unreadable.remove(&index);
        dst.stage_chunk(index, chunk);
    }
    if dst.has_staged() {
        dst.flush(true).map_err(ChunkWritingError::IoError)?;
    }
    if remove_source && !unreadable.is_empty() {
        // The file stays for its unreadable chunks. With the others still in it, repairing it
        // later would bring back their old state, as the newer file wins.
        for index in (0..CHUNK_COUNT).filter(|index| !unreadable.contains(index)) {
            src.delete_chunk(index)?;
        }
        src.flush(true)?;
    }
    Ok((count, unreadable))
}

fn convert_into_dst<Dst: RegionFile>(
    src_path: &Path,
    src_format: RegionFormat,
    dst_path: &Path,
    dst_format: RegionFormat,
    region: Vector2<i32>,
    dst_config: &Dst::Config,
    remove_source: bool,
) -> Result<(usize, FxHashSet<usize>), ChunkConversionError> {
    if src_path == dst_path {
        return Ok(Default::default());
    }

    let src_mtime = std::fs::metadata(src_path).and_then(|m| m.modified()).ok();
    let dst_mtime = std::fs::metadata(dst_path).and_then(|m| m.modified()).ok();
    let src_overwrites_dst = match (src_mtime, dst_mtime) {
        (Some(s), Some(d)) => s >= d,
        _ => true,
    };

    let mut dst = Dst::open(dst_path, region)?;
    let mut external_files = Vec::new();
    let (count, unreadable) = match src_format {
        RegionFormat::Anvil => {
            let src = AnvilRegion::open(src_path, region)?;
            if remove_source {
                external_files = src.external_chunk_paths();
            }
            transcode_chunks(
                src,
                &mut dst,
                region,
                dst_format,
                dst_config,
                src_overwrites_dst,
                remove_source,
            )?
        }
        RegionFormat::Linear => transcode_chunks(
            LinearV2File::open(src_path, region)?,
            &mut dst,
            region,
            dst_format,
            dst_config,
            src_overwrites_dst,
            remove_source,
        )?,
        RegionFormat::Pump => transcode_chunks(
            PumpFile::open(src_path, region)?,
            &mut dst,
            region,
            dst_format,
            dst_config,
            src_overwrites_dst,
            remove_source,
        )?,
    };
    drop(dst);

    if !unreadable.is_empty() {
        error!(
            "Keeping {}: {} of its chunks could not be read",
            src_path.display(),
            unreadable.len()
        );
    } else if remove_source {
        std::fs::remove_file(src_path)?;
        for external in external_files {
            if let Err(err) = std::fs::remove_file(&external)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                warn!(
                    "Failed to remove external chunk {}: {err}",
                    external.display()
                );
            }
        }
    }

    Ok((count, unreadable))
}

/// Converts a single region file at `src_path` into the format configured by `target`. Returns
/// how many chunks were converted and the indices of those that could not be read.
pub fn convert_region(
    src_path: &Path,
    src_format: RegionFormat,
    region: Vector2<i32>,
    target: &ChunkConfig,
    remove_source: bool,
) -> Result<(usize, FxHashSet<usize>), ChunkConversionError> {
    let dst_format = RegionFormat::from_config(target);
    if src_format == dst_format {
        return Ok(Default::default());
    }
    let dst_path = src_path.with_file_name(dst_format.file_name(region));
    match target {
        ChunkConfig::Anvil(config) => convert_into_dst::<AnvilRegion>(
            src_path,
            src_format,
            &dst_path,
            dst_format,
            region,
            config,
            remove_source,
        ),
        ChunkConfig::Linear => convert_into_dst::<LinearV2File>(
            src_path,
            src_format,
            &dst_path,
            dst_format,
            region,
            &(),
            remove_source,
        ),
        ChunkConfig::Pump => convert_into_dst::<PumpFile>(
            src_path,
            src_format,
            &dst_path,
            dst_format,
            region,
            &(),
            remove_source,
        ),
    }
}

/// Converts all region files in `folder` (such as a dimension's `region/` or `entities/` folder)
/// that are in another format into `target`.
pub fn convert_folder(
    folder: &Path,
    target: &ChunkConfig,
    remove_source: bool,
) -> Result<ConversionStats, ChunkConversionError> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ConversionStats::default());
        }
        Err(err) => return Err(ChunkConversionError::Io(err)),
    };

    let target_format = RegionFormat::from_config(target);
    let mut to_convert: FxHashMap<Vector2<i32>, Vec<(PathBuf, RegionFormat)>> =
        FxHashMap::default();
    for entry in entries {
        let entry = entry?;
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if let Some((region, format)) = parse_region_file_name(name_str)
            && format != target_format
        {
            let sources = to_convert.entry(region).or_default();
            sources.push((entry.path(), format));
        }
    }

    // A region can have a file of each other format. They go into the same target, so only
    // different regions are converted at the same time.
    Ok(to_convert
        .into_par_iter()
        .map(|(region, sources)| {
            let mut stats = ConversionStats::default();
            for (path, src_format) in sources {
                match convert_region(&path, src_format, region, target, remove_source) {
                    Ok((converted, unreadable)) => {
                        stats.regions_converted += 1;
                        stats.chunks_converted += converted;
                        let unreadable = unreadable.into_iter();
                        stats
                            .unconverted
                            .extend(unreadable.map(|index| chunk_pos(region, index)));
                    }
                    Err(err) => {
                        error!("Failed to convert {}: {err}", path.display());
                        stats
                            .unconverted
                            .extend((0..CHUNK_COUNT).map(|index| chunk_pos(region, index)));
                    }
                }
            }
            stats
        })
        .reduce(ConversionStats::default, |mut total, stats| {
            total.add(stats);
            total
        }))
}

/// All dimension folders under `root_folder`, both 26.2 `dimensions/<ns>/<name>` and legacy
/// root/`DIM-1`/`DIM1`.
fn dimension_folders(root_folder: &Path) -> Vec<PathBuf> {
    let mut dim_folders = vec![
        root_folder.to_path_buf(),
        root_folder.join("DIM-1"),
        root_folder.join("DIM1"),
    ];

    let dimensions_dir = root_folder.join("dimensions");
    if let Ok(namespaces) = std::fs::read_dir(&dimensions_dir) {
        for ns_entry in namespaces.flatten() {
            if let Ok(dims) = std::fs::read_dir(ns_entry.path()) {
                for dim_entry in dims.flatten() {
                    dim_folders.push(dim_entry.path());
                }
            }
        }
    }
    dim_folders
}

/// A region file with chunks of another game version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutdatedRegion {
    pub path: PathBuf,
    /// The data version of the first of them.
    pub version: i32,
    /// Chunk coordinates, in the order of the file.
    pub chunks: Vec<Vector2<i32>>,
}

impl std::fmt::Display for OutdatedRegion {
    /// "`<file>`: 12 chunks of data version 4440: (28, 2), ... "
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const SHOWN: usize = 8;
        write!(
            f,
            "{}: {} chunk{} of data version {}:",
            self.path.display(),
            self.chunks.len(),
            if self.chunks.len() == 1 { "" } else { "s" },
            self.version
        )?;
        for chunk in self.chunks.iter().take(SHOWN) {
            write!(f, " ({}, {})", chunk.x, chunk.y)?;
        }
        if self.chunks.len() > SHOWN {
            f.write_str(" ...")?;
        }
        Ok(())
    }
}

/// The region files of the world that have chunks of another game version.
///
/// Every chunk of a file that `target` is going to convert is looked at, because the conversion
/// removes the file: an old chunk found only afterwards would leave a world that is half
/// converted. Of the other files only some chunks are looked at, on every start; loading an
/// outdated chunk of them fails later.
#[must_use]
pub fn find_outdated_chunks(root_folder: &Path, target: &ChunkConfig) -> Vec<OutdatedRegion> {
    let target = RegionFormat::from_config(target);
    let files: Vec<_> = dimension_folders(root_folder)
        .iter()
        .flat_map(|dim_folder| ["region", "entities"].map(|name| dim_folder.join(name)))
        .filter_map(|folder| std::fs::read_dir(folder).ok())
        .flat_map(Iterator::flatten)
        .filter_map(|entry| {
            let (region, format) = parse_region_file_name(entry.file_name().to_str()?)?;
            Some((entry.path(), region, format))
        })
        .collect();
    let mut outdated: Vec<_> = files
        .into_par_iter()
        .filter_map(|(path, region, format)| {
            let every_chunk = format != target;
            let (version, chunks) = match format {
                RegionFormat::Anvil => {
                    outdated_chunks_in::<AnvilRegion>(&path, region, every_chunk)
                }
                RegionFormat::Linear => {
                    outdated_chunks_in::<LinearV2File>(&path, region, every_chunk)
                }
                // Only written by this server, from chunks of the current version.
                RegionFormat::Pump => None,
            }?;
            Some(OutdatedRegion {
                path,
                version,
                chunks,
            })
        })
        .collect();
    outdated.sort_by(|a, b| a.path.cmp(&b.path));
    outdated
}

fn outdated_chunks_in<R: RegionFile>(
    path: &Path,
    region: Vector2<i32>,
    every_chunk: bool,
) -> Option<(i32, Vec<Vector2<i32>>)> {
    const CHECKED_CHUNKS: usize = 4;

    let file = R::open(path, region)
        .inspect_err(|error| {
            tracing::warn!(
                "Could not check the game version of {}: {error}",
                path.display()
            );
        })
        .ok()?;
    let mut present: Vec<_> = (0..CHUNK_COUNT).filter(|&i| file.has_chunk(i)).collect();
    if !every_chunk {
        let step = present.len().div_ceil(CHECKED_CHUNKS).max(1);
        present = present.into_iter().step_by(step).collect();
    }
    let outdated: Vec<_> = present
        .into_par_iter()
        .filter_map(|index| {
            let payload = R::decode_chunk(file.read_chunk(index).ok()??).ok()?;
            let version = data_version(&payload)?;
            (version != WORLD_DATA_VERSION).then_some((version, chunk_pos(region, index)))
        })
        .collect();
    let version = outdated.first()?.0;
    Some((version, outdated.into_iter().map(|(_, pos)| pos).collect()))
}

/// The `DataVersion` of a chunk's uncompressed NBT. Skips over the other tags without building
/// them, since this runs for every chunk of a world. 0 if there is none, as in chunks from before
/// 1.9; `None` if the NBT is damaged.
fn data_version(nbt: &[u8]) -> Option<i32> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, len: usize) -> Option<&'a [u8]> {
            let (taken, rest) = self.0.split_at_checked(len)?;
            self.0 = rest;
            Some(taken)
        }
        fn byte(&mut self) -> Option<u8> {
            self.take(1).map(|bytes| bytes[0])
        }
        fn int(&mut self) -> Option<i32> {
            Some(i32::from_be_bytes(self.take(4)?.try_into().ok()?))
        }
        fn string(&mut self) -> Option<&'a [u8]> {
            let len = u16::from_be_bytes(self.take(2)?.try_into().ok()?);
            self.take(usize::from(len))
        }
        fn skip_elements(&mut self, size: usize) -> Option<()> {
            let count = usize::try_from(self.int()?).ok()?;
            self.take(count.checked_mul(size)?).map(drop)
        }
        fn skip(&mut self, tag: u8, depth: usize) -> Option<()> {
            let depth = depth.checked_sub(1)?;
            match tag {
                1 => self.take(1).map(drop),
                2 => self.take(2).map(drop),
                3 | 5 => self.take(4).map(drop),
                4 | 6 => self.take(8).map(drop),
                7 => self.skip_elements(1),
                8 => self.string().map(drop),
                9 => {
                    let element = self.byte()?;
                    let count = usize::try_from(self.int()?).ok()?;
                    if element != 0 {
                        for _ in 0..count {
                            self.skip(element, depth)?;
                        }
                    }
                    Some(())
                }
                10 => loop {
                    let element = self.byte()?;
                    if element == 0 {
                        return Some(());
                    }
                    self.string()?;
                    self.skip(element, depth)?;
                },
                11 => self.skip_elements(4),
                12 => self.skip_elements(8),
                _ => None,
            }
        }
    }

    let mut reader = Reader(nbt);
    if reader.byte()? != 10 {
        return None;
    }
    reader.string()?;
    loop {
        let tag = reader.byte()?;
        if tag == 0 {
            return Some(0);
        }
        let name = reader.string()?;
        if tag == 3 && name == b"DataVersion" {
            return reader.int();
        }
        reader.skip(tag, 512)?;
    }
}

/// Converts the `region/` and `entities/` directories of all dimensions to `target`.
pub fn convert_world(
    root_folder: &Path,
    target: &ChunkConfig,
    remove_source: bool,
) -> Result<ConversionStats, ChunkConversionError> {
    let mut total = ConversionStats::default();
    for dim_folder in dimension_folders(root_folder) {
        for subfolder in ["region", "entities"] {
            let folder = dim_folder.join(subfolder);
            if folder.is_dir() {
                total.add(convert_folder(&folder, target, remove_source)?);
            }
        }
    }
    Ok(total)
}

/// Parses a format name (`"pump"`, `"anvil"`, `"mca"`, `"linear"`) into a [`ChunkConfig`].
#[must_use]
pub fn parse_chunk_config(format: &str, anvil_default: AnvilChunkConfig) -> Option<ChunkConfig> {
    match format.trim().to_ascii_lowercase().as_str() {
        "pump" | ".pump" => Some(ChunkConfig::Pump),
        "anvil" | "mca" | ".mca" => Some(ChunkConfig::Anvil(anvil_default)),
        "linear" | ".linear" => Some(ChunkConfig::Linear),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use tempfile::TempDir;

    #[test]
    fn converts_regions_across_anvil_linear_and_pump() {
        let dir = TempDir::new().unwrap();
        let region_dir = dir.path().join("region");
        std::fs::create_dir_all(&region_dir).unwrap();
        let coords = Vector2::new(1, -2);

        let mca_path = region_dir.join(AnvilRegion::file_name(coords));
        let anvil_cfg = AnvilChunkConfig::default();
        let mut anvil = AnvilRegion::open(&mca_path, coords).unwrap();
        let payload_a = Bytes::from(vec![0xAA; 512]);
        let payload_b = Bytes::from(vec![0xBB; 1024]);
        anvil.stage_chunk(
            0,
            AnvilRegion::encode_chunk(payload_a.clone(), &anvil_cfg).unwrap(),
        );
        anvil.stage_chunk(
            511,
            AnvilRegion::encode_chunk(payload_b.clone(), &anvil_cfg).unwrap(),
        );
        anvil.flush(true).unwrap();
        drop(anvil);

        // Anvil -> Pump
        let stats = convert_folder(&region_dir, &ChunkConfig::Pump, true).unwrap();
        assert_eq!(stats.regions_converted, 1);
        assert_eq!(stats.chunks_converted, 2);
        assert!(!mca_path.exists());
        let pump_path = region_dir.join(PumpFile::file_name(coords));
        assert!(pump_path.exists());

        let pump = PumpFile::open(&pump_path, coords).unwrap();
        assert_eq!(
            PumpFile::decode_chunk(pump.read_chunk(0).unwrap().unwrap()).unwrap(),
            payload_a
        );
        assert_eq!(
            PumpFile::decode_chunk(pump.read_chunk(511).unwrap().unwrap()).unwrap(),
            payload_b
        );
        drop(pump);

        // Pump -> Linear
        let stats = convert_folder(&region_dir, &ChunkConfig::Linear, true).unwrap();
        assert_eq!(stats.regions_converted, 1);
        assert_eq!(stats.chunks_converted, 2);
        assert!(!pump_path.exists());
        let linear_path = region_dir.join(LinearV2File::file_name(coords));
        assert!(linear_path.exists());

        // Linear -> Anvil
        let stats = convert_folder(&region_dir, &ChunkConfig::Anvil(anvil_cfg), true).unwrap();
        assert_eq!(stats.regions_converted, 1);
        assert_eq!(stats.chunks_converted, 2);
        assert!(!linear_path.exists());
        assert!(mca_path.exists());

        let reopened = AnvilRegion::open(&mca_path, coords).unwrap();
        assert_eq!(
            AnvilRegion::decode_chunk(reopened.read_chunk(0).unwrap().unwrap()).unwrap(),
            payload_a
        );
        assert_eq!(
            AnvilRegion::decode_chunk(reopened.read_chunk(511).unwrap().unwrap()).unwrap(),
            payload_b
        );
    }

    #[test]
    fn damaged_chunk_does_not_stop_conversion_and_keeps_the_source() {
        let dir = TempDir::new().unwrap();
        let coords = Vector2::new(0, 0);
        let anvil_cfg = AnvilChunkConfig::default();
        let mca_path = dir.path().join(AnvilRegion::file_name(coords));
        let mut anvil = AnvilRegion::open(&mca_path, coords).unwrap();
        for index in 0..3 {
            let payload = Bytes::from(vec![index as u8; 512]);
            anvil.stage_chunk(
                index,
                AnvilRegion::encode_chunk(payload, &anvil_cfg).unwrap(),
            );
        }
        anvil.flush(true).unwrap();
        drop(anvil);

        // Chunk 1 is in the fourth sector; keep its length and compression byte.
        let mut bytes = std::fs::read(&mca_path).unwrap();
        bytes[3 * 4096 + 5..3 * 4096 + 15].fill(0xFF);
        std::fs::write(&mca_path, &bytes).unwrap();

        let stats = convert_folder(dir.path(), &ChunkConfig::Pump, true).unwrap();
        assert_eq!(stats.chunks_converted, 2);
        assert_eq!(
            stats.unconverted,
            FxHashSet::from_iter([Vector2::new(1, 0)])
        );
        let pump = PumpFile::open(&dir.path().join(PumpFile::file_name(coords)), coords).unwrap();
        assert_eq!(
            [0, 1, 2].map(|index| pump.has_chunk(index)),
            [true, false, true]
        );
        // Only the damaged chunk stays in the source, as it was.
        let source = AnvilRegion::open(&mca_path, coords).unwrap();
        assert_eq!(
            [0, 1, 2].map(|index| source.has_chunk(index)),
            [false, true, false]
        );
        let kept = std::fs::read(&mca_path).unwrap();
        assert_eq!(kept[3 * 4096..4 * 4096], bytes[3 * 4096..4 * 4096]);
    }

    /// A chunk as the converters see it: other tags around the version, also nested ones.
    fn chunk_nbt(version: i32) -> Bytes {
        use pumpkin_nbt::{Nbt, compound::NbtCompound, tag::NbtTag};

        let mut inner = NbtCompound::new();
        inner.put_int("DataVersion", 1);
        inner.put("longs", NbtTag::LongArray(vec![1, 2, 3]));
        let mut root = NbtCompound::new();
        root.put(
            "sections",
            NbtTag::List(vec![NbtTag::Compound(inner.clone())]),
        );
        root.put("Heightmaps", NbtTag::Compound(inner));
        root.put("Status", NbtTag::String("minecraft:full".into()));
        root.put_int("DataVersion", version);
        root.put("empty", NbtTag::List(Vec::new()));
        Nbt::new(String::new(), root).write()
    }

    /// N1 of the 1.0.0 final test: vanilla's upgrade left one chunk of a region at the old
    /// version. It must be found before the good chunks are converted and their file is removed.
    #[test]
    fn one_outdated_chunk_is_found_before_the_conversion() {
        let root = TempDir::new().unwrap();
        let region_dir = root.path().join("dimensions/minecraft/overworld/region");
        std::fs::create_dir_all(&region_dir).unwrap();
        let coords = Vector2::new(-1, 0);
        let config = AnvilChunkConfig::default();
        let path = region_dir.join(AnvilRegion::file_name(coords));
        let old = 2 * REGION_SIZE + 28;
        let write = |old_version: i32| {
            let _ = std::fs::remove_file(&path);
            let mut anvil = AnvilRegion::open(&path, coords).unwrap();
            for index in 0..CHUNK_COUNT {
                let version = if index == old {
                    old_version
                } else {
                    WORLD_DATA_VERSION
                };
                anvil.stage_chunk(
                    index,
                    AnvilRegion::encode_chunk(chunk_nbt(version), &config).unwrap(),
                );
            }
            anvil.flush(true).unwrap();
        };

        write(4440);
        let before = std::fs::read(&path).unwrap();
        let found = find_outdated_chunks(root.path(), &ChunkConfig::Pump);
        assert_eq!(
            found,
            [OutdatedRegion {
                path: path.clone(),
                version: 4440,
                chunks: vec![Vector2::new(-4, 2)],
            }]
        );
        let message = found[0].to_string();
        assert!(message.contains("r.-1.0.mca: 1 chunk of data version 4440: (-4, 2)"));
        assert_eq!(std::fs::read(&path).unwrap(), before);

        write(WORLD_DATA_VERSION);
        assert_eq!(find_outdated_chunks(root.path(), &ChunkConfig::Pump), []);
    }

    #[test]
    fn damaged_nbt_has_no_data_version() {
        let nbt = chunk_nbt(77);
        assert_eq!(data_version(&nbt), Some(77));
        for len in 0..20 {
            assert_eq!(data_version(&nbt[..len]), None);
        }
        assert_eq!(data_version(&[0xFF; 64]), None);
    }

    #[test]
    fn region_that_cannot_be_opened_is_kept_and_reported() {
        let dir = TempDir::new().unwrap();
        let region = Vector2::new(-1, 2);
        let path = dir.path().join(LinearV2File::file_name(region));
        std::fs::write(&path, [0xFF; 256]).unwrap();

        let stats = convert_folder(dir.path(), &ChunkConfig::Pump, true).unwrap();
        assert_eq!(stats.regions_converted, 0);
        assert_eq!(stats.unconverted.len(), CHUNK_COUNT);
        assert!(stats.unconverted.contains(&Vector2::new(-32, 64)));
        assert!(stats.unconverted.contains(&Vector2::new(-1, 95)));
        assert_eq!(std::fs::read(&path).unwrap(), [0xFF; 256]);
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn transcodes_chunk_data_between_nbt_and_pump_binary() {
        use crate::{
            chunk::{
                ChunkHeightmaps, ChunkLight, ChunkSections,
                format::anvil::SingleChunkDataSerializer,
            },
            tick::scheduler::ChunkTickScheduler,
        };
        use pumpkin_data::{Block, chunk::ChunkStatus};
        use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
        use rustc_hash::FxHashMap;
        use std::sync::{
            Mutex,
            atomic::{AtomicBool, AtomicU64},
        };

        let dir = TempDir::new().unwrap();
        let region_dir = dir.path().join("region");
        std::fs::create_dir_all(&region_dir).unwrap();
        let region_coords = Vector2::new(0, 0);
        let chunk_pos = Vector2::new(3, 5);
        let chunk_index = 5 * REGION_SIZE + 3;

        let sections = ChunkSections::new(24, -64);
        sections.set_block_absolute_y(2, -60, 4, Block::DIAMOND_ORE.default_state.id);
        sections.set_block_absolute_y(7, 64, 9, Block::OAK_LOG.default_state.id);

        let chunk = ChunkData {
            section: sections,
            heightmap: Mutex::new(ChunkHeightmaps::default()),
            x: chunk_pos.x,
            z: chunk_pos.y,
            block_ticks: ChunkTickScheduler::default(),
            fluid_ticks: ChunkTickScheduler::default(),
            pending_block_entities: Mutex::new(FxHashMap::default()),
            light_engine: Mutex::new(ChunkLight::default()),
            light_populated: AtomicBool::new(true),
            status: ChunkStatus::Full,
            dirty: AtomicBool::new(false),
            blending_data: None,
            inhabited_time: AtomicU64::new(12345),
            custom_data: Mutex::new(NbtCompound::default()),
            preserved_tags: Mutex::new(NbtCompound::default()),
            structure_spawn_bounds: std::sync::OnceLock::new(),
            needs_decoration: std::sync::atomic::AtomicBool::new(false),
        };
        chunk.set_custom_data("test_ns", "flag", NbtTag::Int(99));
        // A root tag Pumpkin does not model, like vanilla's `carving_mask`.
        let carving_mask = NbtTag::ByteArray(vec![1i8, 2, 3].into_boxed_slice());
        chunk
            .preserved_tags
            .lock()
            .unwrap()
            .put("carving_mask", carving_mask.clone());

        let mca_path = region_dir.join(AnvilRegion::file_name(region_coords));
        let anvil_cfg = AnvilChunkConfig::default();
        let mut anvil = AnvilRegion::open(&mca_path, region_coords).unwrap();
        let nbt_bytes = AnvilRegion::serialize_chunk(&chunk).unwrap();
        assert_eq!(nbt_bytes[0], 0x0A);
        anvil.stage_chunk(
            chunk_index,
            AnvilRegion::encode_chunk(nbt_bytes, &anvil_cfg).unwrap(),
        );
        anvil.flush(true).unwrap();
        drop(anvil);

        // Convert Anvil (.mca with Java NBT) -> Pump (.pump with PCHK binary)
        convert_folder(&region_dir, &ChunkConfig::Pump, true).unwrap();
        let pump_path = region_dir.join(PumpFile::file_name(region_coords));
        let pump = PumpFile::open(&pump_path, region_coords).unwrap();
        let pump_decoded =
            PumpFile::decode_chunk(pump.read_chunk(chunk_index).unwrap().unwrap()).unwrap();
        assert!(pump_decoded.starts_with(&PUMP_CHUNK_MAGIC));
        let parsed_pump = ChunkData::from_bytes(&pump_decoded, chunk_pos).unwrap();
        assert_eq!(
            parsed_pump.section.get_block_absolute_y(2, -60, 4),
            Some(Block::DIAMOND_ORE.default_state.id)
        );
        assert_eq!(
            parsed_pump.section.get_block_absolute_y(7, 64, 9),
            Some(Block::OAK_LOG.default_state.id)
        );
        assert_eq!(
            parsed_pump.get_custom_data("test_ns", "flag"),
            Some(NbtTag::Int(99))
        );
        assert_eq!(
            parsed_pump
                .preserved_tags
                .lock()
                .unwrap()
                .get("carving_mask"),
            Some(&carving_mask)
        );
        drop(pump);

        // Convert Pump (.pump with PCHK binary) -> Anvil (.mca with Java NBT)
        convert_folder(&region_dir, &ChunkConfig::Anvil(anvil_cfg), true).unwrap();
        let anvil = AnvilRegion::open(&mca_path, region_coords).unwrap();
        let anvil_decoded =
            AnvilRegion::decode_chunk(anvil.read_chunk(chunk_index).unwrap().unwrap()).unwrap();
        assert_eq!(anvil_decoded[0], 0x0A);
        let parsed_anvil = ChunkData::from_bytes(&anvil_decoded, chunk_pos).unwrap();
        assert_eq!(
            parsed_anvil.section.get_block_absolute_y(2, -60, 4),
            Some(Block::DIAMOND_ORE.default_state.id)
        );
        assert_eq!(
            parsed_anvil.section.get_block_absolute_y(7, 64, 9),
            Some(Block::OAK_LOG.default_state.id)
        );
        assert_eq!(
            parsed_anvil.get_custom_data("test_ns", "flag"),
            Some(NbtTag::Int(99))
        );
        let mut cursor = std::io::Cursor::new(anvil_decoded.as_ref());
        let mut reader = pumpkin_nbt::deserializer::NbtReadHelperJava::new(&mut cursor);
        let root = pumpkin_nbt::Nbt::read(&mut reader).unwrap().root_tag;
        assert_eq!(root.get("carving_mask"), Some(&carving_mask));
    }
}
