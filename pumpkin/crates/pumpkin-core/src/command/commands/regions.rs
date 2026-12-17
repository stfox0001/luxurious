//! `/regions`: the regions of `[world.regions] mode = "regions"` and their tick numbers (FINAL
//! §3.14, step S11). Debug builds also have `/regions debug sleep <ms> [<region>]`, which makes
//! every tick of a region sleep, for the independence test of FINAL §5 S9.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use pumpkin_util::PermissionLvl;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::color::NamedColor;

use crate::command::CommandSource;
use crate::command::argument_builder::{ArgumentBuilder, argument, command};
use crate::command::argument_types::resource_key::{DIMENSION_REGISTRY, ResourceKeyArgument};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::server::Server;
use crate::server::regions::stats::{self, LoopNumbers, RegionReport};
use crate::world::World;

const DESCRIPTION: &str = "Lists the tick regions and their TPS.";
const PERMISSION: &str = "luxurious:command.regions";
/// Region lines one `/regions` prints, slowest first.
const MAX_LINES: usize = 16;

static ERROR_INVALID_DIMENSION: CommandErrorType<1> =
    CommandErrorType::new("argument.dimension.invalid", "argument.dimension.invalid");

/// `12.3 TPS 4.5 ms`.
fn loop_text(numbers: &LoopNumbers) -> String {
    format!("{:.1} TPS {:.1} ms", numbers.tps, numbers.mspt)
}

const fn tps_color(tps: f64, rate: f64) -> NamedColor {
    if tps >= rate * 0.9 {
        NamedColor::Green
    } else if tps >= rate * 0.75 {
        NamedColor::Yellow
    } else {
        NamedColor::Red
    }
}

/// The region with the lowest TPS (the highest MSPT on a tie).
fn slowest(reports: &[RegionReport]) -> Option<&RegionReport> {
    reports.iter().min_by(|a, b| {
        a.numbers
            .tps
            .total_cmp(&b.numbers.tps)
            .then(b.numbers.mspt.total_cmp(&a.numbers.mspt))
    })
}

/// One `/regions` line.
#[must_use]
pub fn region_line(report: &RegionReport, nanos_per_tick: i64) -> String {
    let n = &report.numbers;
    let mut line = format!(
        "#{} {} {} | {} sec {} ch | {} pl {} ent | {} (p50 {:.1} p95 {:.1}) | lent {:.1}% wait {:.1}% | rt {} lag {}",
        report.id,
        report.world,
        report.state,
        report.sections,
        report.chunks,
        report.players,
        report.entities,
        loop_text(n),
        n.p50_ms,
        n.p95_ms,
        report.lent_percent(nanos_per_tick),
        report.wait_percent(nanos_per_tick),
        report.rt,
        report.lag,
    );
    if report.debug_sleep_ms > 0 {
        let _ = write!(line, " | sleep {} ms", report.debug_sleep_ms);
    }
    line
}

fn mode_name(server: &Server) -> &'static str {
    if server.regions_free() {
        "free"
    } else {
        "lockstep"
    }
}

/// The region line `/tick query` and `/tps` add in `regions` mode (FINAL §3.13: G, the region
/// at the sender, the slowest region and the count); `None` in `global` mode, where both print
/// exactly vanilla's lines.
#[must_use]
pub fn summary_line(
    server: &Server,
    world: Option<&Arc<World>>,
    position: Vector3<f64>,
) -> Option<TextComponent> {
    if !server.regions_mode() {
        return None;
    }
    let reports = stats::server_report(server);
    let mut text = format!(
        "Regions: {} ({}); server tick {}",
        reports.len(),
        mode_name(server),
        loop_text(&stats::g_numbers(server))
    );
    if let Some(here) = world.and_then(|world| stats::region_at(world, position)) {
        let numbers = stats::region_numbers(server, &here);
        let _ = write!(text, "; here #{} {}", here.id, loop_text(&numbers));
    }
    if let Some(slow) = slowest(&reports) {
        let _ = write!(text, "; slowest #{} {}", slow.id, loop_text(&slow.numbers));
    }
    Some(TextComponent::text(text))
}

/// `/tps` in `regions` mode: one line for each region, the sender's first, then the slowest.
/// Regions without players that keep up are only counted. `None` in `global` mode.
#[must_use]
pub fn tps_lines(
    server: &Server,
    world: Option<&Arc<World>>,
    position: Vector3<f64>,
) -> Option<Vec<TextComponent>> {
    if !server.regions_mode() {
        return None;
    }
    let here = world
        .and_then(|world| stats::region_at(world, position))
        .map(|region| region.id);
    Some(tps_region_lines(
        stats::server_report(server),
        here,
        f64::from(server.tick_rate_manager.tickrate()),
    ))
}

fn tps_region_lines(
    mut reports: Vec<RegionReport>,
    here: Option<u64>,
    rate: f64,
) -> Vec<TextComponent> {
    let all = reports.len();
    reports.retain(|report| {
        Some(report.id) == here || report.players > 0 || report.numbers.tps < rate * 0.9
    });
    reports.sort_by(|a, b| {
        (Some(b.id) == here)
            .cmp(&(Some(a.id) == here))
            .then(a.numbers.tps.total_cmp(&b.numbers.tps))
            .then(b.numbers.mspt.total_cmp(&a.numbers.mspt))
    });
    reports.truncate(MAX_LINES);
    let mut lines: Vec<TextComponent> = reports
        .iter()
        .map(|report| {
            TextComponent::text(tps_region_line(report, Some(report.id) == here))
                .color_named(tps_color(report.numbers.tps, rate))
        })
        .collect();
    if all > lines.len() {
        lines.push(
            TextComponent::text(format!("+ {} other regions (/regions)", all - lines.len()))
                .color_named(NamedColor::Gray),
        );
    }
    lines
}

/// `> #7 20.0 TPS 3.2 ms | overworld 120 -340 | Alex, Steve | 85 entities`; `>` is the sender's.
fn tps_region_line(report: &RegionReport, here: bool) -> String {
    /// Names one line shows.
    const NAMES: usize = 4;
    let world = report
        .world
        .strip_prefix("minecraft:")
        .unwrap_or(report.world);
    let mut line = format!(
        "{} #{} {} | {world}",
        if here { '>' } else { '-' },
        report.id,
        loop_text(&report.numbers)
    );
    if let Some((x, z)) = report.at {
        let _ = write!(line, " {x} {z}");
    }
    if !report.names.is_empty() {
        let shown = report.names.len().min(NAMES);
        let _ = write!(line, " | {}", report.names[..shown].join(", "));
        if report.names.len() > shown {
            let _ = write!(line, " +{}", report.names.len() - shown);
        }
    }
    let _ = write!(line, " | {} entities", report.entities);
    line
}

/// The lines of `/regions` for the regions of `world` (all worlds if `None`).
#[must_use]
pub fn report_lines(server: &Server, world: Option<&World>) -> Vec<TextComponent> {
    if !server.regions_mode() {
        return vec![TextComponent::text(
            "Regions are off: [world.regions] mode = \"global\".",
        )];
    }
    let mut reports = world.map_or_else(
        || stats::server_report(server),
        |world| stats::world_report(server, world),
    );
    let rate = f64::from(server.tick_rate_manager.tickrate());
    let nanos_per_tick = server.tick_rate_manager.nanoseconds_per_tick();
    let loops = server.region_loops();
    let mut lines = vec![TextComponent::text(format!(
        "Regions: {} ({}, {} drivers, {} compensations); server tick {}",
        reports.len(),
        mode_name(server),
        loops.map_or(0, |loops| loops.drivers()),
        loops.map_or(0, |loops| loops
            .stats()
            .compensations
            .load(Ordering::Relaxed)),
        loop_text(&stats::g_numbers(server)),
    ))];
    // Slowest first.
    reports.sort_by(|a, b| {
        a.numbers
            .tps
            .total_cmp(&b.numbers.tps)
            .then(a.id.cmp(&b.id))
    });
    for report in reports.iter().take(MAX_LINES) {
        lines.push(
            TextComponent::text(region_line(report, nanos_per_tick))
                .color_named(tps_color(report.numbers.tps, rate)),
        );
    }
    if reports.len() > MAX_LINES {
        lines.push(TextComponent::text(format!(
            "... and {} more",
            reports.len() - MAX_LINES
        )));
    }
    lines
}

struct RegionsExecutor {
    with_world: bool,
}

impl CommandExecutor for RegionsExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let server = context.server();
        let world = if self.with_world {
            let key = ResourceKeyArgument::get_registry_key(
                context,
                "dimension",
                &Identifier::vanilla_static("dimension"),
                &ERROR_INVALID_DIMENSION,
            )?;
            let name = key.identifier.to_string();
            Some(
                server
                    .worlds
                    .load()
                    .iter()
                    .find(|world| world.dimension.minecraft_name == name)
                    .cloned()
                    .ok_or_else(|| {
                        ERROR_INVALID_DIMENSION.create_without_context(TextComponent::text(name))
                    })?,
            )
        } else {
            None
        };
        let lines = report_lines(server, world.as_deref());
        let count = lines.len().saturating_sub(1);
        for line in lines {
            context.source.send_message(line);
        }
        Ok(i32::try_from(count).unwrap_or(i32::MAX))
    }
}

/// Sets the debug sleep of the region at the sender (or of region `id`).
#[cfg(debug_assertions)]
fn set_debug_sleep(source: &CommandSource, millis: u64, id: Option<u64>) -> Option<u64> {
    let server = source.server();
    let region = id.map_or_else(
        || {
            source
                .world
                .as_ref()
                .and_then(|world| stats::region_at(world, source.position))
        },
        |id| {
            server.worlds.load().iter().find_map(|world| {
                world
                    .regions()?
                    .record(id)
                    .filter(|region| !region.is_dead())
            })
        },
    )?;
    region.debug_sleep_ms.store(millis, Ordering::Relaxed);
    Some(region.id)
}

#[cfg(debug_assertions)]
struct DebugSleepExecutor {
    with_id: bool,
}

#[cfg(debug_assertions)]
impl CommandExecutor for DebugSleepExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        use crate::command::argument_types::core::integer::IntegerArgumentType;
        let millis = IntegerArgumentType::get(context, "ms")?;
        let id = if self.with_id {
            Some(u64::try_from(IntegerArgumentType::get(context, "region")?).unwrap_or(0))
        } else {
            None
        };
        let millis = u64::try_from(millis).unwrap_or(0);
        let message = set_debug_sleep(context.source.as_ref(), millis, id).map_or_else(
            || "No region there.".to_string(),
            |region| format!("Region #{region} now sleeps {millis} ms per tick."),
        );
        context.source.send_message(TextComponent::text(message));
        Ok(1)
    }
}

/// Registers `/regions` (S11 FIX). Only a server with region loops calls this
/// (`Server::register_regions_command`, before plugins load), so `global` mode keeps today's
/// command tree. A plugin that registers `regions` later (`WorldGuard`'s alias) takes the name
/// and leaves ours as `minecraft:regions` (`CommandDispatcher::register`). If a plugin
/// command `regions` exists already, ours is not added, so it never merges into it.
pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    // Several tests install loops on one registry: registering twice is not an error here.
    let _ = registry.register_permission(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Three),
    ));
    if dispatcher.has_command("regions") {
        return;
    }

    let node = command("regions", DESCRIPTION)
        .requires(PERMISSION)
        .then(
            argument("dimension", ResourceKeyArgument(DIMENSION_REGISTRY))
                .executes(RegionsExecutor { with_world: true }),
        )
        .executes(RegionsExecutor { with_world: false });
    #[cfg(debug_assertions)]
    let node = {
        use crate::command::argument_builder::literal;
        use crate::command::argument_types::core::integer::IntegerArgumentType;
        node.then(
            literal("debug").then(
                literal("sleep").then(
                    argument("ms", IntegerArgumentType::new(0, 60_000))
                        .then(
                            argument("region", IntegerArgumentType::with_min(1))
                                .executes(DebugSleepExecutor { with_id: true }),
                        )
                        .executes(DebugSleepExecutor { with_id: false }),
                ),
            ),
        )
    };
    dispatcher.register(node);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::regions::stats::LoopNumbers;

    fn report(id: u64, tps: f64, mspt: f64) -> RegionReport {
        RegionReport {
            id,
            world: "minecraft:overworld",
            state: "free",
            sections: 1,
            chunks: 4,
            players: 1,
            entities: 2,
            names: vec!["Alex".into()],
            at: Some((120, -340)),
            rt: 100,
            lag: 0,
            numbers: LoopNumbers {
                tps,
                mspt,
                p50_ms: mspt,
                p95_ms: mspt,
                ticks: 100,
            },
            lent_ms: 0.0,
            lends: 0,
            wait_ms: 500.0,
            queue_delay_ms: 0.0,
            debug_sleep_ms: 0,
        }
    }

    #[test]
    fn the_slowest_region_is_the_lowest_tps_then_the_highest_mspt() {
        let reports = [
            report(1, 20.0, 2.0),
            report(2, 5.0, 200.0),
            report(3, 5.0, 210.0),
        ];
        assert_eq!(slowest(&reports).map(|r| r.id), Some(3));
        assert!(slowest(&[]).is_none());
    }

    #[test]
    fn tps_shows_the_senders_region_first_then_the_slowest() {
        let mut idle = report(4, 20.0, 0.1);
        idle.players = 0;
        idle.names.clear();
        let reports = vec![
            report(1, 20.0, 2.0),
            report(2, 5.0, 200.0),
            report(3, 20.0, 3.0),
            idle,
        ];
        let text = |line: &TextComponent| line.clone().get_text();
        let lines: Vec<String> = tps_region_lines(reports, Some(3), 20.0)
            .iter()
            .map(text)
            .collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(
            lines[0],
            "> #3 20.0 TPS 3.0 ms | overworld 120 -340 | Alex | 2 entities"
        );
        assert!(lines[1].starts_with("- #2 5.0 TPS"), "{lines:?}");
        assert!(lines[2].starts_with("- #1 "), "{lines:?}");
        assert!(lines[3].starts_with("+ 1 other"), "{lines:?}");
    }

    #[test]
    fn a_region_line_names_its_numbers() {
        let line = region_line(&report(7, 19.96, 3.24), 50_000_000);
        assert!(
            line.starts_with(
                "#7 minecraft:overworld free | 1 sec 4 ch | 1 pl 2 ent | 20.0 TPS 3.2 ms"
            ),
            "{line}"
        );
        // 500 ms of 100 ticks at 50 ms is 10 %.
        assert!(line.contains("wait 10.0%"), "{line}");
    }
}
