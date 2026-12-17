# Luxurious

Luxurious is a Minecraft Java Edition server for **Minecraft 26.3**, written in Rust. It runs **Paper, Spigot and Bukkit plugins**, splits the world into regions that tick in parallel (in the style of Folia), and is set up the same way as a vanilla or Paper server.

Current version: **1.0.0** (`1.0.0+26.3-26.63`).

> Luxurious is a modified version of [Pumpkin](https://github.com/Pumpkin-MC/Pumpkin) and [PatchBukkit](https://github.com/Pumpkin-MC/PatchBukkit). It is an independent project: it is not made, supported or endorsed by the Pumpkin team, by PaperMC or by Mojang / Microsoft. Please report problems here, not to those projects.

[繁體中文說明](#繁體中文)

## Features

- **Paper plugins**: put Paper, Spigot or Bukkit plugin jars into the `plugins` folder, as on Paper. The first start with a plugin downloads Paper from PaperMC; nothing from Mojang or PaperMC is shipped in this repository or in the release packages.
- **Other client versions**: the regular ViaVersion and ViaBackwards plugin jars work, so older and newer clients can join.
- **Regions**: areas of the world that do not touch each other tick on their own threads. `/tps` shows the whole server and every region.
- **Vanilla-style setup**: `server.properties`, `ops.json`, `whitelist.json` and the other vanilla files, plus one short `luxurious.yml`.
- **Client mod data**: PCA sync (MasaGadget and others) and Servux data (MiniHUD structure boxes and others), each with a switch.
- **Optimisations**: crowd and mob AI work, lazy container loading, network and lighting work. Each one can be turned off in the `[optimizations]` section of the advanced configuration. Credits for the ideas behind them are in [pumpkin/NOTICE.md](pumpkin/NOTICE.md).

Luxurious does not aim at exact vanilla behaviour in every detail. Small timing differences can exist; crashes, data loss and item duplication are treated as bugs.

## Download and run

Release packages for Windows and Linux (x86-64) are on the [Releases](../../releases) page. Each package contains the server and a Java runtime for the plugin bridge.

- **Windows**: unzip, then run `luxurious.exe` in the folder.
- **Linux** (glibc 2.35 or newer, e.g. Ubuntu 22.04, Debian 12): `tar xzf luxurious-1.0.0-linux-x64.tar.gz`, then `cd luxurious-1.0.0 && ./start.sh`. Do not run it as root.

Stop the server with `stop` in the console (Ctrl+C and SIGTERM also save and stop). Open TCP port 25565 for players. By running a server you agree to the [Minecraft EULA](https://aka.ms/MinecraftEULA).

## Build from source

Requirements: Rust (stable, tested with 1.100.1), a JDK 25 for the plugin bridge's Java part, and Git Bash or another POSIX shell on Windows.

```sh
git clone https://github.com/stfox0001/luxurious.git
cd luxurious/pumpkin
tools/build-luxurious.sh --release
# the server is target/release/luxurious(.exe)
```

The two folders must stay next to each other: `pumpkin/` is the server, `patchbukkit/` is the Paper plugin bridge built into it. Without the bridge: `cargo build --release -p pumpkin --no-default-features --features plugin-v0_2`.

## Licence and credits

Luxurious is free software under the **GNU General Public License v3.0** ([pumpkin/LICENSE](pumpkin/LICENSE), [patchbukkit/LICENSE](patchbukkit/LICENSE)). It keeps all copyright notices of Pumpkin (Aleksander Medvedev and the Pumpkin contributors) and of PatchBukkit. Ideas taken from other projects (Lithium, Krypton, Starlight, ViaVersion, Servux, Entity Collision Optimizer and others) were reimplemented, not copied; the full list is in [pumpkin/NOTICE.md](pumpkin/NOTICE.md).

Minecraft is a trademark of Mojang Synergies AB. Luxurious is not an official Minecraft product.

---

## 繁體中文

Luxurious 是用 Rust 寫的 **Minecraft 26.3** Java 版伺服器，可以直接用 **Paper、Spigot、Bukkit 插件**，世界會分成多個區域、用多核心同時運算（類似 Folia），設定方式和原版、Paper 一樣。

- **插件**：把插件 jar 放進 `plugins` 資料夾。第一次有插件開服時，會自動從 PaperMC 下載 Paper；本倉庫和發行套件都不附 Mojang 或 PaperMC 的檔案。
- **其他版本客戶端**：直接用 ViaVersion、ViaBackwards 插件。
- **分區**：互不相連的區域各自用一個執行緒運算，`/tps` 會顯示全服和每個分區。
- **設定**：原版的 `server.properties` 等檔案，加一個很短的 `luxurious.yml`。
- **優化**：每一項都能在進階設定的 `[optimizations]` 關掉。

下載：到 [Releases](../../releases) 下載 Windows 或 Linux 套件，解壓縮後執行 `luxurious.exe`（Windows）或 `./start.sh`（Linux）。關服請在主控台輸入 `stop`。開伺服器代表同意 [Minecraft EULA](https://aka.ms/MinecraftEULA)。

Luxurious 改自 [Pumpkin](https://github.com/Pumpkin-MC/Pumpkin) 和 [PatchBukkit](https://github.com/Pumpkin-MC/PatchBukkit)，以 GPL-3.0 授權釋出，是獨立專案，和 Pumpkin 團隊、PaperMC、Mojang 都沒有關係，有問題請在這裡回報。
