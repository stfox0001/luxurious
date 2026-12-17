//! FINAL §5 S11 tests: the tick commands reach every region, the loops' statistics and the
//! numbers plugins see, and `/regions` against the per-tick invariants.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use pumpkin_config::world::{InnerParallelism, PluginTpsSource};
use pumpkin_data::dimension::Dimension;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use rustc_hash::FxHashSet;

use super::region::{Region, with_region};
use super::regionizer::RegionizerConfig;
use super::roots::test_roots::{MAIN_TOKEN_TESTS, roots};
use super::scheduler::LoopConfig;
use super::stats;
use crate::command::{CommandSender, CommandSource};
use crate::server::Server;
use crate::server::ticker::Ticker;
use crate::world::World;

const A: Vector2<i32> = Vector2::new(0, 0);
const B: Vector2<i32> = Vector2::new(1000, 0);

fn loop_config() -> LoopConfig {
    LoopConfig {
        drivers: 2,
        max_compensation: 4,
        inner: InnerParallelism::Budget,
        single_region_lockstep: true,
        force_lockstep: false,
        join_timeout: Duration::from_secs(10),
        tps_source: PluginTpsSource::MinWithPlayers,
    }
}

/// Loads and forces `chunks` (empty chunks, no generation).
fn force(world: &World, chunks: &[Vector2<i32>], on: bool) {
    let mut forced = world
        .forced_chunks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for chunk in chunks {
        if on {
            world.level.loaded_chunks.insert(
                *chunk,
                pumpkin_world::chunk::ChunkData::empty_sync(chunk.x, chunk.y),
            );
            forced.insert(*chunk);
        } else {
            forced.remove(chunk);
        }
    }
    drop(forced);
    if on {
        world.level.mark_chunks_as_newly_watched(chunks);
    }
}

/// A server whose overworld has two regions far apart (forced chunks at A and B), the test
/// core roots, and region loops.
async fn two_regions(
    folder: &tempfile::TempDir,
) -> Result<(Arc<Server>, Arc<World>, Arc<Region>, Arc<Region>), Box<dyn std::error::Error>> {
    let server = crate::entity::ai::test_support::server(folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    force(&world, &[A, B], true);
    let regions = world.enable_regions(RegionizerConfig::default())?;
    assert_eq!(regions.region_count(), 2);
    let a = regions.region_of_chunk(A).ok_or("a")?;
    let b = regions.region_of_chunk(B).ok_or("b")?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(loop_config()));
    Ok((server, world, a, b))
}

fn console(server: &Arc<Server>, world: &Arc<World>) -> CommandSource {
    CommandSource::new(
        CommandSender::Console,
        world.clone(),
        None,
        Vector3::new(0.5, 64.0, 0.5),
        Vector2::new(0.0, 0.0),
        "S11".to_string(),
        TextComponent::text("S11"),
        server.clone(),
    )
    .with_silent()
}

/// Runs `command` as the console does: at the end of a G tick (`run_in_tick`), and waits for
/// its result.
fn command(server: &Arc<Server>, world: &Arc<World>, command: &str) -> i32 {
    let (send, receive) = std::sync::mpsc::channel();
    let source = console(server, world);
    let input = command.to_string();
    server.run_in_tick(move |server| {
        let result = server
            .command_dispatcher
            .load()
            .execute_input(&input, &source)
            .map_err(|error| error.message.get_text());
        let _ = send.send(result);
    });
    match receive.recv_timeout(Duration::from_secs(20)) {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => panic!("/{command} failed: {error}"),
        Err(error) => panic!("/{command} did not run: {error}"),
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn g_ticks(server: &Server) -> i32 {
    server.tick_count.load(Ordering::Relaxed)
}

/// Waits until G has finished `n` more ticks.
fn wait_g_ticks(server: &Server, n: i32) {
    let from = g_ticks(server);
    wait_until("G ticks", || g_ticks(server) >= from + n);
}

fn start_ticker(server: &Arc<Server>) -> std::thread::JoinHandle<()> {
    let server = server.clone();
    std::thread::Builder::new()
        .name("Server-Ticker-test".into())
        .spawn(move || Ticker::run(&server))
        .expect("ticker thread")
}

fn stop_ticker(server: &Arc<Server>, ticker: std::thread::JoinHandle<()>) {
    server.stop();
    ticker.join().expect("the ticker ends");
    assert!(
        server.stop_region_loops().is_empty(),
        "every driver ended in time"
    );
}

/// The loops are in lockstep and no region is inside a free tick.
fn wait_lockstep(server: &Server) {
    let loops = server.region_loops().expect("loops");
    wait_until("lockstep", || {
        !loops.is_free() && loops.ticking().is_empty()
    });
}

/// FINAL §5 S11: `/tick freeze`, `step`, `sprint`, `rate`, `unfreeze` on two regions that run on
/// their own loops. Frozen: no game tick anywhere, the frozen passes still tick the regions'
/// players. `step 10`: G's world time and every region did exactly 10 game ticks. `sprint 200`:
/// every region did exactly 200 (lockstep-all), and the previous state (frozen) came back.
/// `rate 40`: every loop runs at 40 per second. `unfreeze`: the regions run free again.
#[tokio::test(flavor = "multi_thread")]
async fn tick_commands_reach_every_region() -> Result<(), Box<dyn std::error::Error>> {
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let (server, world, a, b) = two_regions(&folder).await?;
    tokio::task::spawn_blocking(move || {
        let loops = server.region_loops().expect("loops").clone();
        let manager = &server.tick_rate_manager;
        let ticker = start_ticker(&server);
        let rt = |region: &Region| region.game_time();
        let age = || world.world_clock_age();
        wait_until("free ticks", || {
            loops.is_free()
                && a.region_tick.load(Ordering::Acquire) >= 10
                && b.region_tick.load(Ordering::Acquire) >= 10
        });

        // Freeze.
        assert_eq!(command(&server, &world, "tick freeze"), 1);
        wait_lockstep(&server);
        wait_g_ticks(&server, 1);
        let (a0, b0, w0) = (rt(&a), rt(&b), age());
        let passes = a.region_tick.load(Ordering::Acquire);
        wait_g_ticks(&server, 6);
        assert_eq!((rt(&a), rt(&b), age()), (a0, b0, w0), "frozen");
        assert!(
            a.region_tick.load(Ordering::Acquire) >= passes + 5,
            "frozen passes still tick the region's players"
        );
        assert!(!loops.is_free());

        // Step 10.
        assert_eq!(command(&server, &world, "tick step 10"), 1);
        wait_until("the step", || !manager.is_stepping_forward());
        wait_g_ticks(&server, 2);
        assert_eq!(rt(&a) - a0, 10, "region A stepped 10");
        assert_eq!(rt(&b) - b0, 10, "region B stepped 10");
        assert_eq!(age() - w0, 10, "the world stepped 10");
        assert!(manager.is_frozen() && !loops.is_free());

        // Sprint 200: lockstep-all, then frozen again.
        let (a1, b1, w1) = (rt(&a), rt(&b), age());
        assert_eq!(command(&server, &world, "tick sprint 200"), 1);
        wait_until("the sprint", || !manager.is_sprinting());
        wait_g_ticks(&server, 2);
        assert_eq!(rt(&a) - a1, 200, "region A sprinted 200");
        assert_eq!(rt(&b) - b1, 200, "region B sprinted 200");
        assert_eq!(age() - w1, 200, "the world sprinted 200");
        assert!(manager.is_frozen(), "the frozen state came back");

        // `/tick query`, `/tps` and `/regions` run in regions mode.
        assert_eq!(command(&server, &world, "tick query"), 20);
        assert_eq!(command(&server, &world, "tps"), 20);
        assert_eq!(command(&server, &world, "regions"), 2);
        assert_eq!(command(&server, &world, "regions minecraft:overworld"), 2);

        // Unfreeze: free again, at the rate of `/tick rate`.
        assert_eq!(command(&server, &world, "tick rate 40"), 40);
        assert_eq!(command(&server, &world, "tick unfreeze"), 0);
        wait_until("free again", || loops.is_free());
        std::thread::sleep(Duration::from_millis(500));
        let (a2, b2, w2, g2) = (rt(&a), rt(&b), age(), g_ticks(&server));
        let window = Instant::now();
        std::thread::sleep(Duration::from_secs(2));
        let seconds = window.elapsed().as_secs_f64();
        for (what, done) in [
            ("A", rt(&a) - a2),
            ("B", rt(&b) - b2),
            ("the world", age() - w2),
            ("G", i64::from(g_ticks(&server) - g2)),
        ] {
            let rate = done as f64 / seconds;
            assert!((32.0..=46.0).contains(&rate), "{what} at 40/s: {rate}");
        }
        stop_ticker(&server, ticker);
    })
    .await?;
    Ok(())
}

/// FINAL §3.13/§3.14: with region A sleeping 200 ms per tick (`/regions debug sleep`), A's
/// measured rate is about 5 TPS and its MSPT about 200 ms while B and G keep 20; `/regions`
/// lists A first; the plugin numbers follow `plugin_tps_source` and the calling region.
#[tokio::test(flavor = "multi_thread")]
async fn region_stats_and_plugin_numbers_follow_each_loop() -> Result<(), Box<dyn std::error::Error>>
{
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let (server, world, a, b) = two_regions(&folder).await?;
    tokio::task::spawn_blocking(move || {
        let ticker = start_ticker(&server);
        let sleep = format!("regions debug sleep 200 {}", a.id);
        assert_eq!(command(&server, &world, &sleep), 1);
        assert_eq!(a.debug_sleep_ms.load(Ordering::Relaxed), 200);
        std::thread::sleep(Duration::from_millis(3500));

        let a_numbers = stats::region_numbers(&server, &a);
        let b_numbers = stats::region_numbers(&server, &b);
        let g_numbers = stats::g_numbers(&server);
        assert!(
            (3.5..=6.0).contains(&a_numbers.tps),
            "A at about 5 TPS: {a_numbers:?}"
        );
        assert!(
            a_numbers.mspt >= 150.0,
            "A's MSPT has its sleep: {a_numbers:?}"
        );
        assert!(
            (17.0..=22.0).contains(&b_numbers.tps),
            "B at 20: {b_numbers:?}"
        );
        assert!(b_numbers.mspt < 50.0, "{b_numbers:?}");
        assert!(
            (17.0..=22.0).contains(&g_numbers.tps),
            "G at 20: {g_numbers:?}"
        );

        // `/regions`: both regions, the slowest first, its sleep shown.
        let report = stats::world_report(&server, &world);
        assert_eq!(
            report.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![a.id.min(b.id), a.id.max(b.id)]
        );
        let lines = crate::command::commands::regions::report_lines(&server, None);
        assert_eq!(lines.len(), 3);
        let first = lines[1].clone().get_text();
        assert!(
            first.starts_with(&format!("#{} ", a.id)) && first.contains("sleep 200 ms"),
            "{first}"
        );

        // Plugin numbers. No player anywhere: min_with_players is G's.
        let min = server.plugin_tps_from(PluginTpsSource::MinWithPlayers);
        assert!((17.0..=20.0).contains(&min), "{min}");
        let global = server.plugin_tps_from(PluginTpsSource::Global);
        assert!((17.0..=20.0).contains(&global), "{global}");
        // Folia style: code of region A sees A.
        let in_a = with_region(&a, || server.plugin_tps_from(PluginTpsSource::Region));
        assert!((3.5..=6.0).contains(&in_a), "{in_a}");
        let outside = server.plugin_tps_from(PluginTpsSource::Region);
        assert!((17.0..=20.0).contains(&outside), "{outside}");
        let mspt_in_a = with_region(&a, || server.plugin_mspt());
        assert!(mspt_in_a >= 150.0, "{mspt_in_a}");
        assert!(server.plugin_mspt() < 50.0);
        let times_in_a = with_region(&a, || server.plugin_tick_times_nanos());
        assert!(times_in_a.iter().any(|t| *t >= 150_000_000));
        // The configured source is min_with_players.
        let tps = server.plugin_tps();
        assert!((17.0..=20.0).contains(&tps), "{tps}");
        stop_ticker(&server, ticker);

        // S11 FIX: a handler of a chain that region A's code dispatched (A's code took the main
        // token) runs on another thread: it still sees A's numbers, and G's once the chain ends.
        let chain = 0x7_5110_0001;
        with_region(&a, || super::borrow::main_token().acquired(chain));
        let other = server.clone();
        let (mspt, times, tps) = std::thread::spawn(move || {
            super::borrow::with_chain(chain, || {
                (
                    other.plugin_mspt(),
                    other.plugin_tick_times_nanos(),
                    other.plugin_tps_from(PluginTpsSource::Region),
                )
            })
        })
        .join()
        .expect("handler thread");
        assert!(mspt >= 150.0, "the dispatching region's MSPT: {mspt}");
        assert!(times.iter().any(|t| *t >= 150_000_000));
        assert!(tps < 10.0, "the dispatching region's TPS: {tps}");
        super::borrow::main_token().release(chain);
        let other = server;
        let after =
            std::thread::spawn(move || super::borrow::with_chain(chain, || other.plugin_mspt()))
                .join()
                .expect("thread");
        assert!(after < 50.0, "G's after the chain ended: {after}");
    })
    .await?;
    Ok(())
}

/// FINAL §5 S11: a `/tick step` in lockstep, with a merge and a split inside the epoch. Every
/// region ticks inside every step tick: the merged region and the split children end exactly
/// 100 game ticks after the start, as the world does (a region that ticked once more or less
/// would also break the lockstep clock rule, which panics in debug builds). Afterwards
/// `/regions` matches the per-tick invariant checker.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_counts_for_regions_merged_and_split_in_it() -> Result<(), Box<dyn std::error::Error>>
{
    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let west = Vector2::new(0, 0);
    let east = Vector2::new(40, 0);
    force(&world, &[west, east], true);
    let regions = world.enable_regions(RegionizerConfig {
        split_check_interval: 5,
        ..RegionizerConfig::default()
    })?;
    assert_eq!(regions.region_count(), 2);
    let bridge: Vec<_> = (16..40).map(|x| Vector2::new(x, 0)).collect();
    let step = |server: &Arc<Server>| {
        server.tick_rate_manager.tick();
        server.tick();
        server.update_tick_times(50_000_000);
    };
    let manager = &server.tick_rate_manager;
    manager.set_frozen(&server, true);
    for _ in 0..3 {
        step(&server);
    }
    let start = world.world_clock_age();
    assert!(manager.step_game_if_paused(&server, 100));
    let mut counts = Vec::new();
    for i in 0..130 {
        if i == 10 {
            force(&world, &bridge, true);
        }
        if i == 30 {
            force(&world, &bridge, false);
        }
        if i == 32 {
            // The bridge's sections (dead since the last G phase) are past the dead-section
            // TTL from now on.
            server.tick_count.fetch_add(150, Ordering::Relaxed);
        }
        step(&server);
        counts.push(regions.region_count());
    }
    assert!(!manager.is_stepping_forward());
    assert!(counts.contains(&1), "the bridge merged them: {counts:?}");
    assert_eq!(regions.region_count(), 2, "split again: {counts:?}");
    assert_eq!(world.world_clock_age(), start + 100);
    for region in regions.regions() {
        assert_eq!(region.game_time(), start + 100, "region {}", region.id);
    }

    // `/regions` against the invariant checker (FINAL §6 per-tick checker).
    let report = stats::world_report(&server, &world);
    let live: Vec<_> = {
        let mut ids: Vec<_> = regions.regions().iter().map(|r| r.id).collect();
        ids.sort_unstable();
        ids
    };
    assert_eq!(report.iter().map(|r| r.id).collect::<Vec<_>>(), live);
    let mut seen = FxHashSet::default();
    for (entry, region) in report.iter().zip(
        live.iter()
            .map(|id| regions.record(*id).expect("live record")),
    ) {
        let chunks = region.chunk_set.load();
        assert_eq!(entry.chunks, chunks.len());
        assert!(entry.chunks > 0);
        assert_eq!(
            entry.sections,
            regions.with_regionizer(|r| r.section_count(region.id))
        );
        assert_eq!(entry.state, "free");
        assert_eq!(entry.rt, start + 100);
        for chunk in chunks.iter() {
            assert_eq!(regions.owner_id(*chunk), Some(region.id));
            assert!(seen.insert(*chunk), "chunk {chunk:?} in two regions");
        }
        // The checker panics in debug builds on any broken rule.
        regions.check_after_tick(&region, &world.entities.load());
    }
    Ok(())
}

/// S11 FIX: `/regions` exists only with region loops (`global` keeps today's command tree), and a
/// plugin that registers `regions` (`WorldGuard`'s alias) takes the name for everyone its own
/// permission lets in, leaving ours as `minecraft:regions` (op level 3).
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_regions_command_takes_the_name() -> Result<(), Box<dyn std::error::Error>> {
    use crate::command::argument_builder::{ArgumentBuilder, command as literal_command};
    use crate::command::context::command_context::CommandContext;
    use crate::command::node::CommandExecutorResult;

    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    assert!(
        !server.command_dispatcher.load().has_command("regions"),
        "global mode has no /regions"
    );
    assert!(server.set_region_loops(loop_config()));
    let dispatcher = server.command_dispatcher.load();
    assert!(dispatcher.is_builtin("regions"));
    let level_two = CommandSource::new(
        CommandSender::Dummy,
        world.clone(),
        None,
        Vector3::new(0.5, 64.0, 0.5),
        Vector2::new(0.0, 0.0),
        "S11".to_string(),
        TextComponent::text("S11"),
        server.clone(),
    )
    .with_silent();
    assert!(
        dispatcher.execute_input("regions", &level_two).is_err(),
        "ours needs op level 3"
    );
    assert_eq!(
        dispatcher.execute_input("regions", &console(&server, &world)),
        Ok(0)
    );

    let mut with_plugin = (**dispatcher).clone();
    // As `PluginContext::register_command` does.
    let mut node: crate::command::node::detached::CommandDetachedNode =
        literal_command("regions", "WorldGuard's alias")
            .executes(|_: &CommandContext| -> CommandExecutorResult { Ok(7) })
            .into();
    node.meta.source = Some("worldguard".to_string());
    with_plugin.register(node);
    assert_eq!(with_plugin.execute_input("regions", &level_two), Ok(7));
    assert!(!with_plugin.is_builtin("regions"));
    assert_eq!(
        with_plugin.builtin_name("regions").as_deref(),
        Some("minecraft:regions")
    );
    assert!(
        with_plugin
            .execute_input("minecraft:regions", &level_two)
            .is_err()
    );
    assert_eq!(
        with_plugin.execute_input("minecraft:regions", &console(&server, &world)),
        Ok(0)
    );
    assert!(server.stop_region_loops().is_empty());
    Ok(())
}

/// FINAL §3.13 `min_with_players`: a player in the slow region pulls the plugin TPS down to that
/// region's, while the `global` source keeps the server tick's.
#[tokio::test(flavor = "multi_thread")]
async fn min_with_players_follows_the_slow_region_with_a_player()
-> Result<(), Box<dyn std::error::Error>> {
    use pumpkin_util::GameMode;

    let _serial = MAIN_TOKEN_TESTS.lock().await;
    let folder = tempfile::tempdir()?;
    let server = crate::entity::ai::test_support::server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let _player = server
        .spawn_simulated_player(
            &world,
            "Slow",
            Vector3::new(0.5, 64.0, 0.5),
            GameMode::Creative,
        )
        .await?;
    force(&world, &[A, B], true);
    let regions = world.enable_regions(RegionizerConfig::default())?;
    assert_eq!(regions.region_count(), 2);
    let a = regions.region_of_chunk(A).ok_or("a")?;
    assert!(server.plugin_manager.install_core_roots(roots()));
    assert!(server.set_region_loops(loop_config()));
    tokio::task::spawn_blocking(move || {
        let ticker = start_ticker(&server);
        let sleep = format!("regions debug sleep 200 {}", a.id);
        assert_eq!(command(&server, &world, &sleep), 1);
        std::thread::sleep(Duration::from_millis(3500));
        let report = stats::world_report(&server, &world);
        let in_a = report.iter().find(|r| r.id == a.id).expect("A");
        assert_eq!(in_a.players, 1, "{report:?}");
        let min = server.plugin_tps_from(PluginTpsSource::MinWithPlayers);
        assert!((3.5..=6.0).contains(&min), "A's TPS: {min}");
        let global = server.plugin_tps_from(PluginTpsSource::Global);
        assert!((17.0..=20.0).contains(&global), "G's TPS: {global}");
        assert!((3.5..=6.0).contains(&server.plugin_tps()));
        stop_ticker(&server, ticker);
    })
    .await?;
    Ok(())
}
