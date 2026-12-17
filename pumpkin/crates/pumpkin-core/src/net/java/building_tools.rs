//! The network side of the support for schematic mods, see [`crate::block::accurate_placement`].

use std::borrow::Cow;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use pumpkin_data::BlockDirection;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::{CBlockUpdate, CCustomPayload};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use super::JavaClient;
use crate::entity::player::Player;
use crate::server::Server;

/// Litematica's "Auto" setting uses version 2 once anything arrives on this channel.
const HELLO_CHANNEL: &str = "carpet:hello";
/// An empty NBT compound. Carpet for 1.20.5 and later reads a compound here and finds nothing to
/// do in it. Older Carpet reads a message number, and 10 is not one it knows. So no client takes
/// this server for a Carpet server with rules.
const HELLO_DATA: &[u8] = &[0x0A, 0x00];

impl JavaClient {
    /// Tells the client's mods once that accurate placement works here.
    ///
    /// `has_channels`: the client just registered plugin channels. Litematica and Carpet do not
    /// register [`HELLO_CHANNEL`], so any sign of a mod loader has to do. Unmodified clients are
    /// left out (they would ignore it).
    pub fn announce_accurate_placement(&self, server: &Server, has_channels: bool) {
        let config = &server.advanced_config.networking.java.building_tools;
        if !config.accurate_placement {
            return;
        }
        let modded = has_channels || is_modded_brand((**self.brand.load()).as_deref());
        if modded
            && !self
                .accurate_placement_announced
                .swap(true, Ordering::Relaxed)
        {
            self.try_send_packet(&CCustomPayload::new(HELLO_CHANNEL, HELLO_DATA));
        }
    }
}

fn is_modded_brand(brand: Option<&str>) -> bool {
    brand.is_some_and(|brand| !brand.is_empty() && brand != "vanilla")
}

/// How far from the player's feet a refused click is still answered, on each axis.
const ANSWERED_DISTANCE: f64 = 16.0;

fn is_near(player: Vector3<f64>, pos: BlockPos) -> bool {
    let center = pos.to_centered_f64();
    [
        player.x - center.x,
        player.y - center.y,
        player.z - center.z,
    ]
    .iter()
    .all(|distance| distance.abs() <= ANSWERED_DISTANCE)
}

/// Shows a client the real blocks and items after a placement of a block item the server refused:
/// the client already took the item off its stack and shows the block.
///
/// Only answers for blocks close to the player in chunks the client has. Otherwise a client could
/// ask for any block of the world.
pub fn resync_refused_placement(player: &Player, clicked: BlockPos, face: BlockDirection) {
    let feet = player.position();
    if !is_near(feet, clicked) {
        return;
    }
    let world = player.world();
    for pos in [clicked, BlockPos(clicked.0 + face.to_offset())] {
        let has_chunk = player
            .chunk_sender
            .lock()
            .is_ok_and(|sender| sender.is_chunk_sent(&pos.chunk_position()));
        if !has_chunk || !is_near(feet, pos) {
            continue;
        }
        let state = world.get_block_state_id(&pos);
        player.try_send_client_packet(&CBlockUpdate::new(pos, VarInt(i32::from(state.as_u16()))));
    }
    player.resend_inventory();
}

/// Replaces the names that mods for older Minecraft versions put into the commands they paste
/// with. A proxy translates packets, but not the text of commands.
#[must_use]
pub fn with_current_names(command: &str) -> Cow<'_, str> {
    if let Some(rest) = command.strip_prefix("gamerule sendCommandFeedback")
        && (rest.is_empty() || rest.starts_with(' '))
    {
        return Cow::Owned(format!("gamerule send_command_feedback{rest}"));
    }
    if !command.starts_with("setblock ") && !command.starts_with("fill ") {
        return Cow::Borrowed(command);
    }
    // Text inside NBT is not a block name.
    let (head, nbt) = command.split_at(command.find('{').unwrap_or(command.len()));
    let mut changed = false;
    let words: Vec<Cow<'_, str>> = head
        .split(' ')
        .map(|word| {
            let (name, state) = word.split_at(word.find('[').unwrap_or(word.len()));
            let current = match name {
                "minecraft:grass" | "grass" => "minecraft:short_grass",
                "minecraft:chain" | "chain" => "minecraft:iron_chain",
                _ => return Cow::Borrowed(word),
            };
            changed = true;
            Cow::Owned(format!("{current}{state}"))
        })
        .collect();
    if changed {
        Cow::Owned(words.join(" ") + nbt)
    } else {
        Cow::Borrowed(command)
    }
}

/// A paste without any block command for this long is over, also when the mod never says so.
const PASTE_IDLE: Duration = Duration::from_secs(5);
/// This many block commands in [`PASTE_WINDOW`] are not typed by hand.
const PASTE_COMMANDS: u32 = 8;
const PASTE_WINDOW: Duration = Duration::from_secs(1);

/// Recognises the commands a mod pastes a schematic with.
///
/// Litematica asks for `sendCommandFeedback` before a paste, turns it off and on again after it. When
/// the mod does neither, the number of commands tells.
#[derive(Debug, Default)]
pub struct SchematicPaste {
    /// The last sign of the paste that is going on.
    last: Option<Instant>,
    /// Start of the current window, and the block commands in it.
    window: Option<(Instant, u32)>,
}

impl SchematicPaste {
    /// Whether `command` places blocks for a paste. Has to see every command of the player.
    pub fn is_part_of_paste(&mut self, command: &str, now: Instant) -> bool {
        let mut words = command.split(' ');
        match words.next() {
            Some("gamerule") => {
                if matches!(
                    words.next(),
                    Some("send_command_feedback" | "sendCommandFeedback")
                ) {
                    match words.next() {
                        // The mod asks for the value first, and some versions (Litematica 0.15)
                        // never turn it off after that.
                        None | Some("false") => self.last = Some(now),
                        Some("true") => *self = Self::default(),
                        _ => {}
                    }
                }
                return false;
            }
            Some("setblock" | "fill" | "clone") => {}
            _ => return false,
        }
        let count = match self.window {
            Some((start, count)) if now.duration_since(start) < PASTE_WINDOW => {
                self.window = Some((start, count + 1));
                count + 1
            }
            _ => {
                self.window = Some((now, 1));
                1
            }
        };
        let pasting = count >= PASTE_COMMANDS
            || self
                .last
                .is_some_and(|last| now.duration_since(last) < PASTE_IDLE);
        self.last = pasting.then_some(now);
        pasting
    }
}

/// The same block command in its `strict` form, which updates no other block. `None` when it
/// already has a mode that cannot be combined with it.
#[must_use]
pub fn without_updates(command: &str) -> Option<String> {
    // Block states have no spaces here, NBT may have: it ends with the last brace.
    let nbt_end = command.rfind('}').map_or(0, |index| index + 1);
    let (name, _) = command.split_once(' ')?;
    let words_before_mode = match name {
        "setblock" => 5,
        "fill" => 8,
        "clone" => 10,
        _ => return None,
    };
    let end = if nbt_end > 0 {
        nbt_end
    } else {
        command
            .match_indices(' ')
            .nth(words_before_mode - 1)
            .map_or(command.len(), |(index, _)| index)
    };
    let (placed, mode) = command.split_at(end);
    let mode: Vec<&str> = mode.split_whitespace().collect();
    match (name, mode.as_slice()) {
        (_, []) | ("setblock" | "fill", ["replace"]) => Some(format!("{placed} strict")),
        ("fill", ["replace", filter]) => Some(format!("{placed} replace {filter} strict")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_commands_become_strict() {
        for (command, strict) in [
            ("setblock 1 2 3 stone", Some("setblock 1 2 3 stone strict")),
            (
                "setblock 1 2 3 observer[facing=up] replace",
                Some("setblock 1 2 3 observer[facing=up] strict"),
            ),
            (
                "setblock 1 2 3 oak_sign[rotation=4]{front_text:{messages:[\"a b\"]}}",
                Some("setblock 1 2 3 oak_sign[rotation=4]{front_text:{messages:[\"a b\"]}} strict"),
            ),
            ("setblock 1 2 3 stone keep", None),
            ("setblock 1 2 3 stone strict", None),
            (
                "fill 1 2 3 4 5 6 stone",
                Some("fill 1 2 3 4 5 6 stone strict"),
            ),
            (
                "fill 1 2 3 4 5 6 stone replace air",
                Some("fill 1 2 3 4 5 6 stone replace air strict"),
            ),
            ("fill 1 2 3 4 5 6 stone hollow", None),
            (
                "clone 1 2 3 1 2 3 4 5 6",
                Some("clone 1 2 3 1 2 3 4 5 6 strict"),
            ),
            ("clone 1 2 3 1 2 3 4 5 6 masked", None),
            ("data get block 1 2 3", None),
        ] {
            assert_eq!(without_updates(command).as_deref(), strict, "{command}");
        }
    }

    #[test]
    fn paste_is_recognised() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut paste = SchematicPaste::default();
        // Typed by hand, also a few quick ones.
        for i in 0..7 {
            assert!(!paste.is_part_of_paste("setblock 1 2 3 stone", at(i)));
        }
        assert!(!paste.is_part_of_paste("setblock 1 2 3 stone", at(2000)));

        assert!(!paste.is_part_of_paste("gamerule send_command_feedback false", at(3000)));
        assert!(paste.is_part_of_paste("setblock 1 2 3 stone", at(3050)));
        assert!(paste.is_part_of_paste("fill 1 2 3 4 5 6 stone", at(7000)));
        assert!(!paste.is_part_of_paste("data get block 1 2 3", at(7001)));
        assert!(!paste.is_part_of_paste("gamerule send_command_feedback true", at(7002)));
        assert!(!paste.is_part_of_paste("setblock 1 2 3 stone", at(7003)));

        // Litematica 0.15 only asks: the first block already belongs to the paste.
        assert!(!paste.is_part_of_paste("gamerule send_command_feedback", at(8000)));
        assert!(paste.is_part_of_paste("setblock 1 2 3 stone", at(8050)));
        assert!(!paste.is_part_of_paste("gamerule send_command_feedback true", at(8060)));

        // The mod was stopped in the middle.
        assert!(!paste.is_part_of_paste("gamerule send_command_feedback false", at(9000)));
        assert!(!paste.is_part_of_paste("setblock 1 2 3 stone", at(14_000)));

        // Feedback was off before: only the rate tells.
        let pasted = (0..20)
            .filter(|i| paste.is_part_of_paste("setblock 1 2 3 stone", at(20_000 + i)))
            .count();
        assert_eq!(pasted, 13);
    }

    #[test]
    fn old_names_in_pasted_commands() {
        for (old, new) in [
            (
                "gamerule sendCommandFeedback",
                "gamerule send_command_feedback",
            ),
            (
                "gamerule sendCommandFeedback false",
                "gamerule send_command_feedback false",
            ),
            (
                "setblock 1 2 3 minecraft:grass",
                "setblock 1 2 3 minecraft:short_grass",
            ),
            (
                "fill 1 2 3 4 5 6 minecraft:chain[axis=x,waterlogged=false] replace air",
                "fill 1 2 3 4 5 6 minecraft:iron_chain[axis=x,waterlogged=false] replace air",
            ),
        ] {
            assert_eq!(with_current_names(old), new);
        }
    }

    #[test]
    fn other_commands_stay_as_they_are() {
        for command in [
            "gamerule sendCommandFeedbackX",
            "gamerule send_command_feedback",
            "setblock 1 2 3 minecraft:grass_block[snowy=false]",
            "setblock 1 2 3 minecraft:oak_sign{front_text:{messages:['a chain ','','','']}}",
            "say chain",
            "give @s minecraft:chain",
        ] {
            assert!(matches!(with_current_names(command), Cow::Borrowed(c) if c == command));
        }
    }

    #[test]
    fn only_near_clicks_are_answered() {
        let player = Vector3::new(0.5, 64.0, 0.5);
        for (x, y, z, near) in [
            (0, 63, 0, true),
            (7, 64, -7, true),
            (16, 64, 0, true),
            (17, 64, 0, false),
            (0, 90, 0, false),
            (0, 64, -1000, false),
            (30_000_000, 64, 0, false),
        ] {
            assert_eq!(is_near(player, BlockPos::new(x, y, z)), near, "{x} {y} {z}");
        }
    }

    #[test]
    fn only_modded_clients_get_the_announcement() {
        assert!(is_modded_brand(Some("fabric")));
        assert!(!is_modded_brand(Some("vanilla")));
        assert!(!is_modded_brand(Some("")));
        assert!(!is_modded_brand(None));
    }
}
