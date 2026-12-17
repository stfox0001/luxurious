//! The Paper plugin bridge that is built into Luxurious (feature `paper`, on by default).
//!
//! The bridge is `PatchBukkit`, a native WIT plugin that runs Bukkit/Paper plugins in a headless
//! Paper server inside an embedded JVM. The executable carries its library (see `build.rs`) and
//! puts it into the plugin folder as [`BRIDGE_FILE`] before the plugins are loaded, so it loads
//! through the normal native WIT plugin loader exactly like a `PatchBukkit` library that a server
//! owner puts there.
//!
//! It is only put there when it has work: when `PatchBukkit`'s plugin folder holds a plugin jar, or
//! `start-without-plugins = true` is set in `PatchBukkit`'s `[settings]`. Without one Luxurious
//! starts no JVM, downloads no Paper and loads no bridge library, and an old bridge file is
//! removed. A `PatchBukkit` library of the owner's own in the plugin folder (`patchbukkit.dll`,
//! `libpatchbukkit.so`, `patchbukkit-<version>.dll`, ...) is used instead of the built-in one, and
//! `[plugins.overrides.patchbukkit] enabled = false` turns the bridge off.
//!
//! The decision is made once at startup: a plugin reload or a jar copied in later does not add
//! or remove the bridge; restart the server for that.

use std::{
    fs, io,
    io::Write as _,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use pumpkin_config::plugins::PluginsConfig;
use tracing::{error, info, warn};

/// The plugin name of `PatchBukkit`, also the name of its data folder.
pub const PLUGIN_NAME: &str = "patchbukkit";

/// `PatchBukkit`'s config file in its data folder.
pub const CONFIG_FILE: &str = "patchbukkit.config.toml";

const DEFAULT_PLUGINS_DIR: &str = "plugins";
const LEGACY_PLUGINS_DIR: &str = "patchbukkit-plugins";

/// The file the built-in bridge is written to in the plugin folder. Luxurious owns this file: it
/// is rewritten when it differs from the executable's copy and removed when the bridge is idle.
pub const BRIDGE_FILE: &str = if cfg!(target_os = "windows") {
    "luxurious-paper-bridge.dll"
} else if cfg!(target_os = "macos") {
    "luxurious-paper-bridge.dylib"
} else {
    "luxurious-paper-bridge.so"
};

/// The library carried by this executable, `None` for a build without the bridge (feature
/// `paper` off, or built without the `patchbukkit` checkout or its jar; see `build.rs`).
#[cfg(luxurious_paper_bridge)]
pub static BRIDGE_LIBRARY: Option<&[u8]> = Some(include_bytes!(env!("LUXURIOUS_PAPER_BRIDGE")));
/// The library carried by this executable, `None` for a build without the bridge (feature
/// `paper` off, or built without the `patchbukkit` checkout or its jar; see `build.rs`).
#[cfg(not(luxurious_paper_bridge))]
pub static BRIDGE_LIBRARY: Option<&[u8]> = None;

/// What happens to the Paper plugin bridge at startup.
#[derive(Debug, PartialEq, Eq)]
pub enum Bridge {
    /// Turned off through `[plugins.overrides.patchbukkit] enabled = false`.
    Disabled,
    /// The plugin folder holds a `PatchBukkit` library of the server owner's own, which is used.
    OwnLibrary(PathBuf),
    /// No plugin jar in `plugins_dir` and no `start-without-plugins`: no bridge, no JVM.
    Idle { plugins_dir: PathBuf },
    /// The bridge is loaded and runs the plugins of `plugins_dir`.
    Start { plugins_dir: PathBuf },
    /// The bridge has work in `plugins_dir`, but this executable carries none.
    Unavailable { plugins_dir: PathBuf },
}

const fn native_extension() -> &'static str {
    if cfg!(target_os = "windows") {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    }
}

/// Whether `name` is the file name of a `PatchBukkit` library: `patchbukkit.<ext>` or
/// `libpatchbukkit.<ext>`, optionally with a version (`patchbukkit-1.2.dll`,
/// `libpatchbukkit-x86_64-linux.so`), but not another library whose name starts the same way
/// (`patchbukkit-helper.dll`).
fn is_patchbukkit_library(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let Some(stem) = name.strip_suffix(&format!(".{}", native_extension())) else {
        return false;
    };
    let stem = stem.strip_prefix("lib").unwrap_or(stem);
    let Some(rest) = stem.strip_prefix(PLUGIN_NAME) else {
        return false;
    };
    rest.is_empty()
        || rest
            .strip_prefix(['-', '_'])
            .and_then(|version| version.chars().next())
            .is_some_and(|c| c.is_ascii_digit())
        // The names of PatchBukkit's own release artifacts: `patchbukkit-<arch>-<os>`
        || ["-x64-", "-arm64-", "-x86_64-", "-aarch64-"]
            .iter()
            .any(|arch| rest.starts_with(arch))
}

/// A `PatchBukkit` library of the owner's own in `plugin_root`, if there is one.
fn own_library(plugin_root: &Path) -> Option<PathBuf> {
    fs::read_dir(plugin_root)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_patchbukkit_library)
                && path.is_file()
        })
}

/// `PatchBukkit`'s plugin folder (`[plugins] directory`) for its base folder `base`, following
/// `PatchBukkit`'s own rule (`patchbukkit::directories::plugins_directory`; a change there must be
/// made here too, and the test tables on both sides are the same).
fn plugins_directory(base: &Path, directory: &str) -> PathBuf {
    let data_dir = base.parent().unwrap_or(base);
    if directory.is_empty() || directory == DEFAULT_PLUGINS_DIR || directory == LEGACY_PLUGINS_DIR {
        // An old folder that could not be moved stays in use, jars and settings together
        let old = base.join(LEGACY_PLUGINS_DIR);
        if has_plugin_jars(&old).unwrap_or(false) {
            return old;
        }
        data_dir.parent().unwrap_or(data_dir).to_path_buf()
    } else if Path::new(directory).is_absolute() {
        PathBuf::from(directory)
    } else {
        data_dir.join(directory)
    }
}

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

/// Moves the Paper plugins of the old layout (`plugins/data/patchbukkit/patchbukkit-plugins`)
/// into `plugin_root`, once at startup.
///
/// All or nothing: a plugin whose jar moves without its folder would start with default settings.
/// When a name is taken or a move fails, everything stays in the old folder, which
/// [`plugins_directory`] then keeps using. Does nothing for a custom `[plugins] directory`.
pub fn migrate_legacy_plugins(plugin_root: &Path) {
    migrate_legacy_plugins_with(plugin_root, |from, to| fs::rename(from, to));
}

fn migrate_legacy_plugins_with(plugin_root: &Path, mover: impl Fn(&Path, &Path) -> io::Result<()>) {
    let old_dir = plugin_root
        .join("data")
        .join(PLUGIN_NAME)
        .join(LEGACY_PLUGINS_DIR);
    let Some((plugins_dir, _)) = patchbukkit_settings(plugin_root) else {
        return;
    };
    if plugins_dir != plugin_root && plugins_dir != old_dir {
        return;
    }
    match fs::symlink_metadata(&old_dir) {
        Ok(meta) if meta.is_dir() && !is_symlink_or_junction(&meta) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return,
        Ok(_) | Err(_) => {
            warn!(
                "Paper plugins are not moved: {} is no plain folder",
                old_dir.display()
            );
            return;
        }
    }
    let names = match fs::read_dir(&old_dir).and_then(|entries| {
        entries
            .map(|entry| Ok(entry?.file_name()))
            .collect::<io::Result<Vec<_>>>()
    }) {
        Ok(names) => names,
        Err(err) => {
            error!(
                "Paper plugins are not moved: cannot read {}: {err}",
                old_dir.display()
            );
            return;
        }
    };
    for name in &names {
        let target = plugin_root.join(name);
        if entry_exists(&target).unwrap_or(true) {
            warn!(
                "Paper plugins stay in {}: {} exists too. Move them to {} yourself, one of the two has to go",
                old_dir.display(),
                target.display(),
                plugin_root.display()
            );
            return;
        }
    }
    for (index, name) in names.iter().enumerate() {
        let (from, to) = (old_dir.join(name), plugin_root.join(name));
        let Err(err) = mover(&from, &to) else {
            continue;
        };
        error!(
            "Paper plugins stay in {}: cannot move {} to {}: {err}",
            old_dir.display(),
            from.display(),
            to.display()
        );
        for name in &names[..index] {
            let (from, to) = (old_dir.join(name), plugin_root.join(name));
            if let Err(err) = mover(&to, &from) {
                error!(
                    "Cannot move {} back to {}: {err}",
                    to.display(),
                    from.display()
                );
            }
        }
        return;
    }
    for name in &names {
        info!(
            "Moved {} to {}",
            old_dir.join(name).display(),
            plugin_root.join(name).display()
        );
    }
    if let Err(err) = fs::remove_dir(&old_dir) {
        warn!(
            "Could not remove the empty folder {}: {err}",
            old_dir.display()
        );
    }
}

/// `PatchBukkit`'s plugin folder and its `start-without-plugins` switch, read from its config in
/// `<plugin_root>/data/patchbukkit`. `None` for a config that cannot be read or does not parse:
/// `PatchBukkit` then reports the error itself.
fn patchbukkit_settings(plugin_root: &Path) -> Option<(PathBuf, bool)> {
    let base = plugin_root.join("data").join(PLUGIN_NAME);
    let path = base.join(CONFIG_FILE);
    let config = match fs::read_to_string(&path) {
        Ok(text) => match text.parse::<toml::Table>() {
            Ok(config) => config,
            Err(e) => {
                warn!(
                    "Paper plugin bridge: {} does not parse ({e}); starting PatchBukkit so that \
                     it reports the error",
                    path.display()
                );
                return None;
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => toml::Table::new(),
        Err(e) => {
            warn!(
                "Paper plugin bridge: cannot read {} ({e}); starting PatchBukkit so that it \
                 reports the error",
                path.display()
            );
            return None;
        }
    };
    let section = |name: &str| config.get(name).and_then(toml::Value::as_table);
    let directory = section("plugins")
        .and_then(|plugins| plugins.get("directory"))
        .and_then(toml::Value::as_str)
        .unwrap_or(DEFAULT_PLUGINS_DIR);
    let forced = section("settings")
        .and_then(|settings| settings.get("start-without-plugins"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    Some((plugins_directory(&base, directory), forced))
}

/// Whether `dir` holds a plugin jar (a `.jar` file directly in it, the files Paper loads).
/// A missing folder holds none; any other error is returned.
fn has_plugin_jars(dir: &Path) -> io::Result<bool> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
            && path.is_file()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Decides what happens to the bridge for the plugin folder `plugin_root`.
///
/// When the jar folder or the config cannot be read, the bridge starts: `PatchBukkit` then
/// reports the error, and its join gate (`block-joins-until-ready`) still holds players back.
#[must_use]
pub fn decide(plugin_root: &Path, config: &PluginsConfig) -> Bridge {
    if config
        .overrides
        .get(PLUGIN_NAME)
        .is_some_and(|plugin| !plugin.enabled)
    {
        return Bridge::Disabled;
    }
    if let Some(path) = own_library(plugin_root) {
        return Bridge::OwnLibrary(path);
    }
    let Some((plugins_dir, forced)) = patchbukkit_settings(plugin_root) else {
        return Bridge::Start {
            plugins_dir: plugin_root.join("data").join(PLUGIN_NAME),
        };
    };
    let has_jars = has_plugin_jars(&plugins_dir).unwrap_or_else(|e| {
        warn!(
            "Paper plugin bridge: cannot look into {} ({e}); starting PatchBukkit",
            plugins_dir.display()
        );
        true
    });
    if forced || has_jars {
        Bridge::Start { plugins_dir }
    } else {
        Bridge::Idle { plugins_dir }
    }
}

/// Writes `library` to `path` through a new file of its own next to it, renamed over `path`, so
/// a stopped write never leaves half a library to load and two starts never share a file.
fn write_atomically(path: &Path, library: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    let mut attempt = 0u32;
    let (partial, mut file) = loop {
        let partial = dir.join(format!(
            ".luxurious-paper-bridge.{}.{nanos}.{attempt}.part",
            std::process::id()
        ));
        // `create_new` fails on any existing entry, links included: nothing is followed or
        // truncated
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&partial)
        {
            Ok(file) => break (partial, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 16 => attempt += 1,
            Err(e) => return Err(e),
        }
    };
    let written = file
        .write_all(library)
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            drop(file);
            fs::rename(&partial, path)
        });
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written
}

/// Puts `library` into `plugin_root` as [`BRIDGE_FILE`] for [`Bridge::Start`] and removes that
/// file otherwise (also when `library` is `None`). True if the file was written.
pub fn install(plugin_root: &Path, bridge: &Bridge, library: Option<&[u8]>) -> io::Result<bool> {
    let path = plugin_root.join(BRIDGE_FILE);
    let (Bridge::Start { .. }, Some(library)) = (bridge, library) else {
        return match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(false),
        };
    };
    if fs::read(&path).is_ok_and(|current| current == library) {
        return Ok(false);
    }
    write_atomically(&path, library)?;
    Ok(true)
}

/// Whether [`BRIDGE_FILE`] in `plugin_root` is what the plugin scan should find for `bridge`: the
/// carried library for a start, nothing otherwise.
fn bridge_file_is_right(plugin_root: &Path, bridge: &Bridge, library: Option<&[u8]>) -> bool {
    let current = fs::read(plugin_root.join(BRIDGE_FILE));
    match (bridge, library) {
        (Bridge::Start { .. }, Some(library)) => current.is_ok_and(|current| current == library),
        _ => current.is_err_and(|e| e.kind() == io::ErrorKind::NotFound),
    }
}

/// Prepares the plugin folder `plugin_root` before the plugins are loaded.
///
/// Decides, installs or removes the bridge file and tells the owner what it did. Returns the
/// decision, or an error when the bridge file could not be brought into the right state (the
/// plugin scan would then load an old or unwanted bridge): the server must not start then.
///
/// # Errors
/// The bridge file could not be written or removed.
pub fn prepare_with(
    plugin_root: &Path,
    config: &PluginsConfig,
    library: Option<&[u8]>,
) -> Result<Bridge, String> {
    migrate_legacy_plugins(plugin_root);
    let mut bridge = decide(plugin_root, config);
    if library.is_none()
        && let Bridge::Start { plugins_dir } = bridge
    {
        bridge = Bridge::Unavailable { plugins_dir };
    }
    if let Err(e) = install(plugin_root, &bridge, library)
        && !bridge_file_is_right(plugin_root, &bridge, library)
    {
        // A failed replace may leave the old file: remove it, so at least nothing stale loads
        let _ = fs::remove_file(plugin_root.join(BRIDGE_FILE));
        if !bridge_file_is_right(plugin_root, &bridge, library) {
            return Err(format!(
                "Paper plugin bridge: could not update {} ({e}); the plugin loader would load an \
                 old or unwanted bridge. Is another server running from this folder?",
                plugin_root.join(BRIDGE_FILE).display()
            ));
        }
        if matches!(bridge, Bridge::Start { .. }) {
            return Err(format!(
                "Paper plugin bridge: could not write {} ({e}), so the Paper plugins would not \
                 load",
                plugin_root.join(BRIDGE_FILE).display()
            ));
        }
    }
    match &bridge {
        Bridge::Disabled => info!("Paper plugin bridge: turned off in the plugin configuration"),
        Bridge::OwnLibrary(path) => info!(
            "Paper plugin bridge: using {} instead of the built-in bridge",
            path.display()
        ),
        Bridge::Idle { plugins_dir } => {
            // The folder is there for the owner to fill
            let _ = fs::create_dir_all(plugins_dir);
            info!(
                "Paper plugin bridge: no plugin jar in {}, so no JVM and no Paper are started. \
                 Put Paper plugin jars there and restart, or set `start-without-plugins = true` \
                 under [settings] in {}",
                plugins_dir.display(),
                plugin_root
                    .join("data")
                    .join(PLUGIN_NAME)
                    .join(CONFIG_FILE)
                    .display()
            );
        }
        Bridge::Start { plugins_dir } => info!(
            "Paper plugin bridge: starting for the plugins in {}",
            plugins_dir.display()
        ),
        Bridge::Unavailable { plugins_dir } => error!(
            "Paper plugin bridge: {} holds Paper plugins (or start-without-plugins is set), but \
             this build of Luxurious carries no Paper bridge; they are NOT loaded. Use a build \
             with the bridge (tools/build-luxurious.sh) or put a PatchBukkit library into {}",
            plugins_dir.display(),
            plugin_root.display()
        ),
    }
    Ok(bridge)
}

/// [`prepare_with`] for the server's `./plugins` folder and the bridge in this executable.
pub fn prepare(config: &PluginsConfig) -> Result<Bridge, String> {
    prepare_with(Path::new("plugins"), config, BRIDGE_LIBRARY)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::{
        BRIDGE_FILE, Bridge, decide, install, is_patchbukkit_library, migrate_legacy_plugins,
        migrate_legacy_plugins_with, plugins_directory, prepare_with,
    };
    use pumpkin_config::plugins::{PluginOverride, PluginsConfig};
    use std::{fs, io, path::Path};

    const LIBRARY: Option<&[u8]> = Some(b"MZ not a real library");

    fn legacy_jar_dir(root: &Path) -> std::path::PathBuf {
        root.join("data")
            .join("patchbukkit")
            .join("patchbukkit-plugins")
    }

    fn ext() -> &'static str {
        super::native_extension()
    }

    #[test]
    fn no_plugin_jar_loads_no_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let config = PluginsConfig::default();

        // A fresh server: no plugin folder at all
        let bridge = prepare_with(&root, &config, LIBRARY).unwrap();
        assert_eq!(
            bridge,
            Bridge::Idle {
                plugins_dir: root.clone()
            }
        );
        assert!(!root.join(BRIDGE_FILE).exists(), "no library is written");
        assert!(root.is_dir(), "the plugins folder is made for the owner");
        assert!(!root.join("data").exists(), "plugins/data is not created");

        // Other files are no plugins, and a bridge left from a run with plugins goes away
        fs::write(root.join("notes.txt"), b"").unwrap();
        fs::create_dir_all(root.join("update").join("x.jar")).unwrap();
        fs::write(root.join(BRIDGE_FILE), LIBRARY.unwrap()).unwrap();
        assert!(matches!(
            prepare_with(&root, &config, LIBRARY).unwrap(),
            Bridge::Idle { .. }
        ));
        assert!(
            !root.join(BRIDGE_FILE).exists(),
            "the idle bridge is removed"
        );
    }

    #[test]
    fn native_library_alone_does_not_start_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let config = PluginsConfig::default();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(format!("my_native_plugin.{}", ext())), b"native").unwrap();

        assert_eq!(
            prepare_with(&root, &config, LIBRARY).unwrap(),
            Bridge::Idle {
                plugins_dir: root.clone()
            }
        );
        assert!(!root.join(BRIDGE_FILE).exists());
    }

    #[test]
    fn plugins_data_is_never_counted_as_a_paper_plugin() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let config = PluginsConfig::default();
        fs::create_dir_all(root.join("data").join("patchbukkit").join("jassets")).unwrap();
        fs::write(
            root.join("data")
                .join("patchbukkit")
                .join("jassets")
                .join("patchbukkit.jar"),
            b"PK",
        )
        .unwrap();
        fs::write(root.join("data").join("nested.jar"), b"PK").unwrap();

        assert_eq!(
            prepare_with(&root, &config, LIBRARY).unwrap(),
            Bridge::Idle {
                plugins_dir: root.clone()
            }
        );
        assert!(!root.join(BRIDGE_FILE).exists());
    }

    #[test]
    fn a_plugin_jar_installs_the_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let config = PluginsConfig::default();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("LuckPerms.jar"), b"PK").unwrap();

        let bridge = decide(&root, &config);
        assert_eq!(
            bridge,
            Bridge::Start {
                plugins_dir: root.clone()
            }
        );
        assert!(install(&root, &bridge, LIBRARY).unwrap(), "written");
        assert_eq!(fs::read(root.join(BRIDGE_FILE)).unwrap(), LIBRARY.unwrap());
        assert!(!install(&root, &bridge, LIBRARY).unwrap(), "unchanged");
        // A bridge of an older executable is replaced
        assert!(install(&root, &bridge, Some(b"MZ newer")).unwrap());
        assert_eq!(fs::read(root.join(BRIDGE_FILE)).unwrap(), b"MZ newer");
        let names: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2, "only the bridge and the jar: {names:?}");
    }

    #[test]
    fn old_layout_migrates_jars_and_folders_and_starts_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let old = legacy_jar_dir(&root);
        fs::create_dir_all(old.join("LuckPerms")).unwrap();
        fs::write(old.join("LuckPerms.jar"), b"PK").unwrap();
        fs::write(old.join("LuckPerms").join("config.yml"), b"storage: h2").unwrap();

        let config = PluginsConfig::default();
        assert_eq!(
            prepare_with(&root, &config, LIBRARY).unwrap(),
            Bridge::Start {
                plugins_dir: root.clone()
            }
        );
        assert!(root.join("LuckPerms.jar").is_file());
        assert_eq!(
            fs::read_to_string(root.join("LuckPerms").join("config.yml")).unwrap(),
            "storage: h2"
        );
        assert!(!old.exists(), "empty legacy folder is removed");
        assert!(root.join(BRIDGE_FILE).is_file());

        // Second start does nothing and keeps working
        assert_eq!(
            prepare_with(&root, &config, LIBRARY).unwrap(),
            Bridge::Start {
                plugins_dir: root.clone()
            }
        );
        assert!(!old.exists());
    }

    #[test]
    fn both_exist_leaves_both_untouched_and_keeps_old_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let old = legacy_jar_dir(&root);
        fs::create_dir_all(old.join("Essentials")).unwrap();
        fs::write(old.join("Essentials.jar"), b"old-jar").unwrap();
        fs::write(old.join("Essentials").join("config.yml"), b"old-cfg").unwrap();
        fs::write(old.join("OnlyOld.jar"), b"only-old").unwrap();

        fs::create_dir_all(root.join("Essentials")).unwrap();
        fs::write(root.join("Essentials.jar"), b"new-jar").unwrap();
        fs::write(root.join("Essentials").join("config.yml"), b"new-cfg").unwrap();

        migrate_legacy_plugins(&root);

        assert_eq!(fs::read(root.join("Essentials.jar")).unwrap(), b"new-jar");
        assert_eq!(fs::read(old.join("Essentials.jar")).unwrap(), b"old-jar");
        assert_eq!(
            fs::read(root.join("Essentials").join("config.yml")).unwrap(),
            b"new-cfg"
        );
        assert_eq!(
            fs::read(old.join("Essentials").join("config.yml")).unwrap(),
            b"old-cfg"
        );
        assert!(old.join("OnlyOld.jar").is_file(), "all or nothing");
        assert!(!root.join("OnlyOld.jar").exists());
        assert_eq!(
            prepare_with(&root, &PluginsConfig::default(), LIBRARY).unwrap(),
            Bridge::Start { plugins_dir: old },
            "the old folder stays in use"
        );
    }

    #[test]
    fn failed_plugin_move_keeps_data_and_old_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let old = legacy_jar_dir(&root);
        fs::create_dir_all(old.join("Locked")).unwrap();
        fs::write(old.join("Locked").join("config.yml"), b"mine").unwrap();
        fs::write(old.join("Locked.jar"), b"PK").unwrap();

        // The folder is locked: whichever comes first, jar and folder stay together
        migrate_legacy_plugins_with(&root, |from, to| {
            if from == old.join("Locked") {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked"));
            }
            fs::rename(from, to)
        });

        assert_eq!(fs::read(old.join("Locked.jar")).unwrap(), b"PK");
        assert_eq!(
            fs::read(old.join("Locked").join("config.yml")).unwrap(),
            b"mine"
        );
        assert!(!root.join("Locked.jar").exists() && !root.join("Locked").exists());
        assert_eq!(
            decide(&root, &PluginsConfig::default()),
            Bridge::Start { plugins_dir: old }
        );
    }

    #[test]
    fn old_default_directory_in_config_uses_plugins_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let base = root.join("data").join("patchbukkit");
        let old = legacy_jar_dir(&root);
        fs::create_dir_all(&old).unwrap();
        fs::write(
            base.join("patchbukkit.config.toml"),
            "[plugins]\ndirectory = \"patchbukkit-plugins\"\n",
        )
        .unwrap();
        fs::write(old.join("Vault.jar"), b"PK").unwrap();

        let config = PluginsConfig::default();
        assert_eq!(
            prepare_with(&root, &config, LIBRARY).unwrap(),
            Bridge::Start {
                plugins_dir: root.clone()
            }
        );
        assert!(root.join("Vault.jar").is_file());
        assert!(!old.exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_in_old_plugins_is_moved_as_link() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let old = legacy_jar_dir(&root);
        fs::create_dir_all(&old).unwrap();

        let target = dir.path().join("external.jar");
        fs::write(&target, b"PK").unwrap();
        symlink(&target, old.join("Linked.jar")).unwrap();

        migrate_legacy_plugins(&root);

        let meta = fs::symlink_metadata(root.join("Linked.jar")).unwrap();
        assert!(meta.file_type().is_symlink());
        assert_eq!(fs::read_link(root.join("Linked.jar")).unwrap(), target);
        assert!(!old.exists());
    }

    /// A build without the bridge (feature off, or built without patchbukkit) removes a bridge
    /// left by another build, so the plugin scan never loads it.
    #[test]
    fn a_build_without_the_bridge_removes_an_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let config = PluginsConfig::default();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("LuckPerms.jar"), b"PK").unwrap();
        fs::write(root.join(BRIDGE_FILE), LIBRARY.unwrap()).unwrap();
        assert_eq!(
            prepare_with(&root, &config, None).unwrap(),
            Bridge::Unavailable {
                plugins_dir: root.clone()
            }
        );
        assert!(!root.join(BRIDGE_FILE).exists());
    }

    /// A bridge file that cannot be replaced or removed stops the start instead of loading.
    #[cfg(unix)]
    #[test]
    fn a_bridge_that_cannot_be_updated_stops_the_start() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let config = PluginsConfig::default();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("LuckPerms.jar"), b"PK").unwrap();
        fs::write(root.join(BRIDGE_FILE), b"MZ old").unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o555)).unwrap();
        let result = prepare_with(&root, &config, LIBRARY);
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        // root ignores permissions; the test only means something for a normal user
        if fs::read(root.join(BRIDGE_FILE)).unwrap() == b"MZ old" {
            assert!(result.is_err());
        }
    }

    /// Same table as `patchbukkit::directories` tests: the two copies of the folder rule agree.
    #[test]
    fn plugin_folder_rule_matches_patchbukkit() {
        let base = Path::new("srv")
            .join("plugins")
            .join("data")
            .join("patchbukkit");
        let server_plugins = Path::new("srv").join("plugins");
        assert_eq!(plugins_directory(&base, "plugins"), server_plugins);
        assert_eq!(
            plugins_directory(&base, "patchbukkit-plugins"),
            server_plugins
        );
        assert_eq!(plugins_directory(&base, ""), server_plugins);
        assert_eq!(
            plugins_directory(&base, "bukkit"),
            Path::new("srv").join("plugins").join("data").join("bukkit")
        );
        assert_eq!(
            plugins_directory(&base, "../bukkit"),
            Path::new("srv")
                .join("plugins")
                .join("data")
                .join("../bukkit")
        );
        let absolute = std::env::temp_dir().join("pb-abs-plugins");
        assert_eq!(
            plugins_directory(&base, absolute.to_str().unwrap()),
            absolute
        );
    }

    #[test]
    fn config_moves_the_jar_folder_or_forces_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        let base = root.join("data").join("patchbukkit");
        let old = legacy_jar_dir(&root);
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("Untouched.jar"), b"PK").unwrap();
        let config = PluginsConfig::default();

        fs::write(
            base.join("patchbukkit.config.toml"),
            "[plugins]\ndirectory = \"bukkit\"\n",
        )
        .unwrap();
        let moved = root.join("data").join("bukkit");
        assert_eq!(
            prepare_with(&root, &config, LIBRARY).unwrap(),
            Bridge::Idle {
                plugins_dir: moved.clone()
            }
        );
        assert!(
            old.join("Untouched.jar").is_file(),
            "custom directory does not migrate patchbukkit-plugins"
        );
        fs::remove_file(old.join("Untouched.jar")).unwrap();
        fs::create_dir_all(&moved).unwrap();
        fs::write(moved.join("Chunky.jar"), b"PK").unwrap();
        assert_eq!(decide(&root, &config), Bridge::Start { plugins_dir: moved });

        fs::write(
            base.join("patchbukkit.config.toml"),
            "[settings]\nstart-without-plugins = true\n",
        )
        .unwrap();
        assert!(matches!(decide(&root, &config), Bridge::Start { .. }));
        // Keys are case sensitive, as in PatchBukkit's serde config
        fs::write(
            base.join("patchbukkit.config.toml"),
            "[settings]\nStart-Without-Plugins = true\n",
        )
        .unwrap();
        assert!(matches!(decide(&root, &config), Bridge::Idle { .. }));

        // A broken config is left to PatchBukkit to report
        fs::write(base.join("patchbukkit.config.toml"), "[plugins\n").unwrap();
        assert!(matches!(decide(&root, &config), Bridge::Start { .. }));
    }

    #[test]
    fn only_patchbukkit_libraries_replace_the_bridge() {
        for name in [
            "patchbukkit",
            "libpatchbukkit",
            "PatchBukkit",
            "patchbukkit-1.2.0",
            "patchbukkit_2",
            "patchbukkit-X64-Windows",
            "libpatchbukkit-ARM64-Linux",
        ] {
            assert!(
                is_patchbukkit_library(&format!("{name}.{}", ext())),
                "{name}"
            );
        }
        for name in [
            "patchbukkit-helper",
            "patchbukkitx",
            "my-patchbukkit",
            "luxurious-paper-bridge",
        ] {
            assert!(
                !is_patchbukkit_library(&format!("{name}.{}", ext())),
                "{name}"
            );
        }
        assert!(!is_patchbukkit_library("patchbukkit.jar"));
    }

    #[test]
    fn own_library_or_override_wins() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plugins");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("WorldEdit.jar"), b"PK").unwrap();
        fs::write(root.join(BRIDGE_FILE), LIBRARY.unwrap()).unwrap();

        let mut config = PluginsConfig::default();
        config.overrides.insert(
            "patchbukkit".to_string(),
            PluginOverride {
                enabled: false,
                ..PluginOverride::default()
            },
        );
        assert_eq!(
            prepare_with(&root, &config, LIBRARY).unwrap(),
            Bridge::Disabled
        );
        assert!(!root.join(BRIDGE_FILE).exists());

        // An unrelated library is no replacement
        fs::write(root.join(format!("patchbukkit-helper.{}", ext())), b"x").unwrap();
        let config = PluginsConfig::default();
        assert!(matches!(
            prepare_with(&root, &config, LIBRARY).unwrap(),
            Bridge::Start { .. }
        ));
        assert!(root.join(BRIDGE_FILE).exists());

        let own = root.join(if cfg!(target_os = "windows") {
            "patchbukkit.dll"
        } else if cfg!(target_os = "macos") {
            "libpatchbukkit.dylib"
        } else {
            "libpatchbukkit.so"
        });
        fs::write(&own, b"own").unwrap();
        assert_eq!(
            prepare_with(&root, &config, LIBRARY).unwrap(),
            Bridge::OwnLibrary(own)
        );
        assert!(
            !root.join(BRIDGE_FILE).exists(),
            "two PatchBukkits would load"
        );
    }

    /// The executable carries a native WIT plugin library that the plugin loader takes.
    #[cfg(luxurious_paper_bridge)]
    #[test]
    fn the_carried_bridge_is_a_native_wit_plugin() {
        use pumpkin_core::plugin::loader::PluginLoader as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(BRIDGE_FILE);
        fs::write(&path, super::BRIDGE_LIBRARY.unwrap()).unwrap();
        let loader = pumpkin_wasm_host::WasmPluginLoader::new(false).native_wit_loader();
        assert!(
            loader.can_load(&path),
            "the native WIT plugin loader takes it"
        );
    }
}
