# Notice

Luxurious is a modified version of two programs:

- [Pumpkin](https://github.com/Pumpkin-MC/Pumpkin), a Minecraft server written in Rust, by Aleksander Medvedev and the Pumpkin contributors. Licensed under the GNU General Public License v3.0.
- [PatchBukkit](https://github.com/Pumpkin-MC/PatchBukkit), which runs Paper, Spigot and Bukkit plugins on Pumpkin. Licensed under the GNU General Public License v3.0.

Both have been modified from their upstream versions. This notice was written on 2026-12-09, and the changes go on after that date (latest release: 1.0.0, modified on 2026-12-17). The modified versions are distributed under the same license, GPL-3.0; see `LICENSE`. All original copyright notices and author credits are kept.

Since 2026-12-14 the `luxurious` executable also carries PatchBukkit's library (cargo feature `paper`); it is the same GPL-3.0 PatchBukkit code, built from the `patchbukkit` folder next to this one.

The name "Luxurious" is only used for what users see (the executable, server brand, server list, console and configuration file name). The code, crates, modules and plugin API keep their upstream names.

## Accurate block placement

The way schematic mods send a block's wanted state inside the click position ("accurate placement protocol" versions 2 and 3) comes from Tweakeroo and Litematica by masa, Carpet Extra by gnembon and contributors, and Servux. Only the format was followed; no source of these projects was copied. `building-tools.accurate-placement` in `luxurious.yml` turns it off.

## Data for client mods

The packets that show server data in client mods are an own implementation of their public formats; no source was copied.

- PCA sync protocol, by plusls and the MasaGadget contributors (`building-tools.pca-sync`). The LGPL-3.0 implementation in [Leaves](https://github.com/LeavesMC/Leaves), also part of [Lophine](https://github.com/LophineLabs/Lophine), served as a reference for the format.
- Servux protocols for MiniHUD, by masa, sakura-ryoko and contributors (`building-tools.servux`), with the same reference: structure boxes, HUD data and entity data.

## ViaVersion

ViaVersion and ViaBackwards run unchanged as plugins; Luxurious contains none of their code.

## Lithium

Some optimisations of the game logic follow [Lithium](https://github.com/CaffeineMC/lithium) by the CaffeineMC contributors (JellySquid and others), licensed under the GNU Lesser General Public License v3.0. No Lithium source was copied; the ideas below were reimplemented in Rust for Pumpkin's code. Each can be turned off in the `[optimizations]` section of the advanced configuration, and each gives the same game results as the code without it (the same blocks, entities, AI decisions and update order; only the work done to get there differs).

- `village_distance_cache`: like vanilla's cached `PoiManager` village distances, which Lithium keeps; the distance of a chunk section to the nearest village is remembered until a point of interest changes.
- `secondary_poi_skip`: Lithium `ai.sensor.secondary_poi`; villagers whose profession has no secondary job site skip the block scan for one.
- `path_type_cache_pool`: in the spirit of Lithium `ai.pathing`; the path type cache of a finished search is cleared in constant time and reused instead of a new 40 KiB one per search.
- `navigation_fast_path`: in the spirit of Lithium `entity.inactive_navigations`; a block change costs a mob whose navigator is free one uncontended lock instead of a queue round trip (changes already queued are applied first, in order).
- `sensor_sort_keys`: Lithium-style hot loop work; brain sensors compute each entity's distance once when they sort by distance.
- `island_report_memo`: in the spirit of Lithium's per-section block flags and entity section caches (Luxurious entity island planning); during one planning pass, whether a chunk section holds blocks that change on contact and which mobs listen to game events are looked up once instead of once per entity.
- `island_plan_lean`: Lithium-style allocation and bookkeeping cuts in Luxurious entity island planning; id maps are built only when an entity has links, and grid buffers are reused between passes.
- `item_fluid_recheck_skip`: Lithium-style item entity hot path work; an item that did not move and found no fluid in its base tick skips the second fluid scan of the same tick, which would find none either.
- `tick_filter_chunk_memo`: Lithium-style entity tick bookkeeping; whether an entity's chunk is active and loaded is asked once per chunk instead of once per entity.
- `hopper_sleeping`: Lithium `block.hopper` and `world.block_entity_ticking.sleeping.hopper`; a hopper whose tick changed nothing (locked, or nothing to push and nothing to pull) stops ticking until something it reads changes: its own slots or state, the source above it, the target it faces (both halves of a double chest), an item entity or container entity reaching those blocks, a chunk load or unload next to it, or a region merge or split. It keeps counting its tick time while asleep, as Lithium does for the cooldown of an insert. Hoppers stay awake while a plugin listens to hopper events.
- `block_entity_sleeping`: Lithium `world.block_entity_ticking.sleeping.furnace`; an unlit furnace, blast furnace or smoker without cooking progress and without input or fuel stops ticking until its block, its contents or its chunk changes.
- `block_box_reads`: in the spirit of Lithium `world.chunk_access` and `entity.collisions`; movement, inside-block and fluid scans of an entity read the blocks of their box once per chunk instead of looking each block up.
- `collision_scan_buffers`: Lithium-style allocation-free collision loops; the movement collision scan reuses per-thread buffers for its boxes.
- `entity_box_query`: in the spirit of Lithium `entity.collisions.intersection`; box queries of the entity index test the exact bounds before sorting and take an entity spanning several cells from one cell only, so no dedup pass is needed.
- `unpushable_skip`: Lithium `entity.collisions.unpushable_cramming`; the pushing and cramming check of a living entity leaves out kinds of entities that can never be pushed before looking at them.
- `push_check_reuse`: Lithium-style hot loop work; one pushing pass asks each entity's climbing state (`isPushable`) and the scoreboard teams once instead of once per pair.

## Krypton

Some optimisations of the network code follow [Krypton](https://github.com/astei/krypton) by Andrew Steinborn (astei), licensed under the GNU Lesser General Public License v3.0. No Krypton source was copied; the ideas below were reimplemented in Rust for Pumpkin's network code. Each can be turned off in the `[optimizations]` section of the advanced configuration, and with each the client receives the same bytes, in the same order and with the same end-of-tick flush.

- `cfb8_fast`: like Krypton's (Velocity's) faster AES/CFB8; the shift register is kept in one 128-bit value, and decryption works out the key stream of many bytes in parallel because the ciphertext it depends on is already known.
- `frame_buffer_reuse`: Krypton-style allocation cuts; the connection writer frames each batch of packets into the buffer of the last batch instead of a new one.
- `large_write_buffer`: in the spirit of Krypton's flush consolidation; a 64 KiB socket write buffer per logged-in connection, so a tick's packets reach the socket in one or a few writes. Same bytes, same order, same end-of-tick flush; only the moment inside a tick at which bytes are handed to the socket before that flush differs (with 8 KiB a busy tick's first bytes go out early, with 64 KiB they wait for the flush like vanilla's `suspendFlushing`, unless the tick has more than 64 KiB). The outbound limit (`MAX_PENDING_BYTES`) releases a packet once it is in the buffer, as before, so for a stalled client up to 64 KiB of wire bytes instead of 8 KiB count as sent.

Without a switch, because it fixes a bug in every setting: compression now reserves the whole output size first, so compression level 0 no longer fails with "Unexpected compressor status" on packets larger than the last one; the output bytes at other levels are unchanged.

Already in Pumpkin before this and so without a switch: the flush consolidation itself (packets of a game tick are written without flushing and flushed once at the end of the tick, like vanilla's `suspendFlushing`) and reused compression buffers. Tried and left out because they measured no gain on real chunk packets: libdeflate compression (zlib-rs, which Pumpkin uses, was as fast or faster) and sharing compressed bytes between connections (few hits).

## Other ideas

No source of these projects was copied; only the ideas were reimplemented in Rust. Each can be turned off in the `[optimizations]` section of the advanced configuration.

- `lazy_containers`: the idea of LazyContainerAgent; the items of a chest, barrel, shulker box or similar container are decoded from the saved chunk only when something first reads them, not when the chunk loads.
- Light batching follows the idea of [Starlight](https://github.com/PaperMC/Starlight) by Spottedleaf (LGPL-3.0): the light of changed blocks is worked out on a thread of the level, in batches.
- `compact_mob_tick` (off by default) and the tried-and-dropped compact push pass follow ideas from [Entity Collision Optimizer](https://github.com/water2004/EntityCollisionOptimizer) by water2004 (MIT): fewer repeated lookups inside one mob turn, with the same results.
- `parallel_sensors`, `parallel_crowd_push`, `living_rest_fast_path`, `crowd_ai`, `shared_sensors`, `brain_index`: Luxurious' own work for dense crowds; the same results with the switch on or off.

Without a switch, because it fixes a bug: a player who still sends packets is no longer timed out while their region's tick is stalled (vanilla answers keep-alives off the main thread).
