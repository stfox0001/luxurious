# PatchBukkit

A plugin for [PumpkinMC](https://pumpkinmc.org/) that adds support for [PaperMC](https://papermc.io/), [Spigot](https://www.spigotmc.org/), and [Bukkit](https://dev.bukkit.org/) plugins.

## Installation

1. **Requirement**: Install Java 25 or newer.
2. **Download**: Grab the library matching your operating system from the Releases page:
3. **Deploy**: Place the downloaded file into your PumpkinMC `plugins/` directory. (Run PumpkinMC once to generate this folder if it doesn't exist).
4. **Initialize**: Restart PumpkinMC. This creates a new `patchbukkit/` directory in your server root.
5. **Add Plugins**: Drop your .jar plugin files (Paper/Spigot/Bukkit) into the newly created `patchbukkit/patchbukkit-plugins/` folder and restart.

## Built into Luxurious

Luxurious (the Pumpkin fork in the `pumpkin` folder next to this one) carries PatchBukkit in its executable (cargo feature `paper`, on by default), so no separate library is needed:

- Layout: `pumpkin/` and `patchbukkit/` are sibling folders of the Luxurious repository. PatchBukkit builds only against the fork: its tests use the fork's crates as path dependencies (`../../pumpkin/crates/...`) and its WIT bindings come from `../../pumpkin/crates/pumpkin-plugin-wit/v0.2`.
- Build: `pumpkin/tools/build-luxurious.sh` (gradle jar, then `cargo build -p pumpkin` with `LUXURIOUS_PAPER_REQUIRED=1`; the build script of the `pumpkin` package builds this crate's library and puts it into `luxurious`). A plain `cargo build -p pumpkin` without this folder or without the gradle jar builds Luxurious without the bridge and says so in a cargo warning; a jar older than the Java sources also gets a warning.
- Start: with a plugin jar in `plugins/data/patchbukkit/patchbukkit-plugins` (or the folder set in `[plugins] directory`), Luxurious writes the library to `plugins/luxurious-paper-bridge.dll` (`.so`/`.dylib`) and it loads like any native plugin. Without one, no library is loaded, no JVM is started and Paper is not downloaded. `start-without-plugins = true` in `[settings]` starts it anyway. A PatchBukkit library you put in `plugins/` yourself (`patchbukkit.dll`, `libpatchbukkit.so`, `patchbukkit-<version or arch>.dll`, ...) is used instead of the built-in one. The decision is made at startup only; restart after adding or removing jars. If the bridge file cannot be written or removed (for example another server running from the same folder holds it), Luxurious refuses to start rather than load an old bridge.
- The separate library still works: PatchBukkit itself also stays idle without plugin jars.

## Development

If you wish to contribute to PatchBukkit, follow the following steps:

1. Run `./build.sh` 
2. Copy the generated native library from `rust/target/debug/` (or `rust/target/release/`) to your PumpkinMC `plugins/` directory.
3. Start Pumpkin once to create the `patchbukkit/` directory in your server root, then place your `.jar` plugins in `plugins/data/patchbukkit/patchbukkit-plugins`.

There is also an [architecture guide](https://github.com/Pumpkin-MC/PatchBukkit/blob/master/ARCHITECTURE.md) available.
