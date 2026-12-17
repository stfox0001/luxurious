use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::{
    config::patchbukkit::{DEFAULT_PLUGINS_DIR, LEGACY_PLUGINS_DIR},
    wit::WitContext,
};

pub struct PatchBukkitDirectories {
    pub base: PathBuf,
    pub plugins: PathBuf,
    pub plugin_updates: PathBuf,
    pub jassets: PathBuf,
    /// Cache for the Paper server that is downloaded and patched at runtime
    pub paper: PathBuf,
    /// Working directory of the headless Paper server (its configs and shadow level)
    pub paper_runtime: PathBuf,
}

pub fn get_base_directory(context: &WitContext) -> Result<PathBuf, String> {
    let data_folder = std::path::absolute(PathBuf::from(context.get_data_folder()))
        .map_err(|_| "Failed to get absolute directory from relative")?;
    let server_root = data_folder
        .parent()
        .ok_or("Failed to determine server root from PatchBukkit data folder")?;
    Ok(server_root.join("patchbukkit"))
}

/// The folder the Bukkit/Paper plugin jars are loaded from, for `[plugins] directory` and the
/// `PatchBukkit` base directory `base`.
///
/// The default (`"plugins"`), an empty value, and the old default (`"patchbukkit-plugins"`) all
/// resolve to the server's `plugins` folder. Any other relative path resolves next to `base`
/// (inside `plugins/data`), and an absolute path is used as-is.
///
/// Luxurious reads the same folder before it loads its built-in bridge (`pumpkin::paper`):
/// a change to this rule must be made there too.
#[must_use]
pub fn plugins_directory(base: &Path, plugins_dir_name: &str) -> PathBuf {
    let data_dir = base.parent().unwrap_or(base);
    if plugins_dir_name.is_empty()
        || plugins_dir_name == DEFAULT_PLUGINS_DIR
        || plugins_dir_name == LEGACY_PLUGINS_DIR
    {
        // An old folder that could not be moved stays in use, jars and settings together
        let old = base.join(LEGACY_PLUGINS_DIR);
        if has_plugin_jars(&old).unwrap_or(false) {
            return old;
        }
        data_dir.parent().unwrap_or(data_dir).to_path_buf()
    } else if Path::new(plugins_dir_name).is_absolute() {
        PathBuf::from(plugins_dir_name)
    } else {
        data_dir.join(plugins_dir_name)
    }
}

/// Whether `plugins_dir` holds at least one plugin jar (a `.jar` file directly in it, the files
/// Paper loads). Without one PatchBukkit starts neither the JVM nor Paper. A missing folder holds
/// none; any other error is returned (the caller then starts, so the error is reported and the
/// join gate holds).
pub fn has_plugin_jars(plugins_dir: &Path) -> std::io::Result<bool> {
    let entries = match fs::read_dir(plugins_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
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

pub fn setup_directories(
    context: &WitContext,
    plugins_dir_name: &str,
) -> Result<PatchBukkitDirectories, String> {
    let data_folder = std::path::absolute(PathBuf::from(context.get_data_folder()))
        .map_err(|_| "Failed to get absolute directory from relative")?;
    let server_root = data_folder
        .parent()
        .ok_or("Failed to determine server root from PatchBukkit data folder")?;
    let base = server_root.join("patchbukkit");

    let plugins = plugins_directory(&base, plugins_dir_name);

    let plugin_updates = plugins.join("update");
    let jassets = base.join("jassets");
    let paper = base.join("cache").join("paper");
    let paper_runtime = base.join("paper-runtime");

    fs::create_dir_all(&jassets)
        .map_err(|err| format!("Failed to create jassets folder: {err:?}"))?;

    fs::create_dir_all(&plugins)
        .map_err(|err| format!("Failed to create plugins folder: {err:?}"))?;

    let patchbukkit_jar_dest = jassets.join("patchbukkit.jar");

    let candidates = [
        server_root
            .join("java")
            .join("patchbukkit")
            .join("build")
            .join("libs")
            .join("patchbukkit.jar"),
        server_root
            .join("patchbukkit")
            .join("java")
            .join("patchbukkit")
            .join("build")
            .join("libs")
            .join("patchbukkit.jar"),
    ];

    for candidate in &candidates {
        if candidate.exists() {
            let _ = fs::copy(candidate, &patchbukkit_jar_dest);
            break;
        }
    }

    Ok(PatchBukkitDirectories {
        base,
        plugins,
        plugin_updates,
        jassets,
        paper,
        paper_runtime,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::{has_plugin_jars, plugins_directory};
    use std::{fs, path::Path};

    /// Same table as `pumpkin::paper` tests: the two copies of the folder rule agree.
    #[test]
    fn plugin_folder_follows_the_configured_name() {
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
    fn only_a_jar_file_counts_as_a_plugin() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("plugins");
        assert!(
            !has_plugin_jars(&dir).unwrap(),
            "a missing folder holds no plugin"
        );
        fs::create_dir_all(dir.join("update").join("x.jar")).unwrap();
        fs::create_dir_all(dir.join("data").join("patchbukkit").join("jassets")).unwrap();
        fs::write(
            dir.join("data")
                .join("patchbukkit")
                .join("jassets")
                .join("patchbukkit.jar"),
            b"PK",
        )
        .unwrap();
        fs::write(dir.join("data").join("ignored.jar"), b"PK").unwrap();
        fs::write(dir.join("readme.txt"), b"").unwrap();
        fs::write(dir.join("old.jar.disabled"), b"").unwrap();
        fs::write(dir.join("native.dll"), b"MZ").unwrap();
        fs::write(dir.join("libnative.so"), b"ELF").unwrap();
        fs::create_dir_all(dir.join("LuckPerms")).unwrap();
        assert!(
            !has_plugin_jars(&dir).unwrap(),
            "folders, native libs, and files inside plugins/data are no Paper plugins"
        );
        fs::write(dir.join("LuckPerms.JAR"), b"PK").unwrap();
        assert!(has_plugin_jars(&dir).unwrap());
    }
}
