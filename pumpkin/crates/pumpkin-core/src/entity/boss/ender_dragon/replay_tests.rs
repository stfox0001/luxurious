//! Replays the dragon's logic with a fixed seed and compares it with recordings of vanilla 26.3.
//!
//! The recordings come from a real vanilla server: a dragon with its random seeded, set to the
//! holding pattern at (0, 128, 0) over a flat world of one bedrock layer at y -64, without a
//! fight, players or crystals. Every 20th tick and the ticks around each phase change are kept,
//! with the raw bits of the position, rotation and movement.

use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::random::RandomImpl;

use super::ai::{Aabb, DragonCore, DragonWorld, PlayerQuery, WallBlock};
use super::phase::{PhaseId, TargetInfo};

/// The flat test world: bedrock at y -64, air above.
struct FlatWorld;

impl DragonWorld for FlatWorld {
    fn height_no_leaves(&self, _x: i32, _z: i32) -> i32 {
        -63
    }

    fn height_motion_blocking(&self, _x: i32, _z: i32) -> i32 {
        -63
    }

    fn alive_crystals(&self) -> Option<i32> {
        None
    }

    fn nearest_player(&self, _query: PlayerQuery, _x: f64, _y: f64, _z: f64) -> Option<TargetInfo> {
        None
    }

    fn target(&self, _id: i32) -> Option<TargetInfo> {
        None
    }

    fn has_line_of_sight(&self, _target: &TargetInfo) -> bool {
        false
    }

    fn crystal_removed(&self, _id: i32) -> bool {
        true
    }

    fn crystals_in(&self, _area: &Aabb) -> Vec<(i32, Vector3<f64>)> {
        Vec::new()
    }

    fn wall_block(&self, pos: BlockPos) -> WallBlock {
        if pos.0.y == -64 {
            WallBlock::Immune
        } else {
            WallBlock::Passable
        }
    }

    fn mob_griefing(&self) -> bool {
        true
    }

    fn is_empty_block(&self, pos: BlockPos) -> bool {
        pos.0.y != -64
    }
}

struct Expected {
    tick: i32,
    phase: i32,
    pos: [u64; 3],
    y_rot: u32,
    delta: [u64; 3],
    in_wall: bool,
    y_rot_a: u32,
}

fn parse(data: &str) -> Vec<Expected> {
    data.lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let hex64 = |s: &str| u64::from_str_radix(s, 16).unwrap();
            let hex32 = |s: &str| u32::from_str_radix(s, 16).unwrap();
            Expected {
                tick: f[0].parse().unwrap(),
                phase: f[1].parse().unwrap(),
                pos: [hex64(f[2]), hex64(f[3]), hex64(f[4])],
                y_rot: hex32(f[5]),
                delta: [hex64(f[6]), hex64(f[7]), hex64(f[8])],
                in_wall: f[9] == "1",
                y_rot_a: hex32(f[10]),
            }
        })
        .collect()
}

/// Runs the dragon like vanilla's server tick: the ambient sound roll of `Mob.baseTick`, then
/// `aiStep`.
fn replay(seed: u64, data: &str) {
    let expected = parse(data);
    let last = expected.last().unwrap().tick;
    let mut core = DragonCore::new(seed, Vector3::new(0.0, 128.0, 0.0), 200.0);
    core.set_phase(PhaseId::HoldingPattern);
    let mut ambient_sound_time = 0;
    let mut phases = Vec::new();
    let mut next = expected.iter().peekable();
    for tick in 0..=last {
        core.tick_count = tick + 1;
        core.effects.clear();
        let roll = core.random.next_bounded_i32(1000);
        let time = ambient_sound_time;
        ambient_sound_time += 1;
        if roll < time {
            ambient_sound_time = -80;
            core.voice_pitch();
        }
        core.ai_step(&FlatWorld);
        if phases.last() != Some(&core.phase()) {
            phases.push(core.phase());
        }
        let Some(want) = next.next_if(|want| want.tick == tick) else {
            continue;
        };
        let got = (
            core.phase().id(),
            [
                core.pos.x.to_bits(),
                core.pos.y.to_bits(),
                core.pos.z.to_bits(),
            ],
            core.y_rot.to_bits(),
            [
                core.delta.x.to_bits(),
                core.delta.y.to_bits(),
                core.delta.z.to_bits(),
            ],
            core.in_wall,
            core.y_rot_a.to_bits(),
        );
        let wanted = (
            want.phase,
            want.pos,
            want.y_rot,
            want.delta,
            want.in_wall,
            want.y_rot_a,
        );
        assert_eq!(
            got, wanted,
            "seed {seed}, tick {tick}: phase, position, yRot, movement, inWall, yRotA"
        );
    }
    assert!(next.next().is_none());
    // The recordings go through the holding pattern, the landing, the sitting scan and the
    // takeoff back to the holding pattern.
    assert_eq!(
        phases,
        [
            PhaseId::HoldingPattern,
            PhaseId::LandingApproach,
            PhaseId::Landing,
            PhaseId::SittingScanning,
            PhaseId::Takeoff,
            PhaseId::HoldingPattern,
        ]
    );
}

#[test]
fn the_dragon_flies_like_vanilla_with_seed_12345() {
    replay(12345, include_str!("testdata/dragon_12345.txt"));
}

#[test]
fn the_dragon_flies_like_vanilla_with_seed_777() {
    replay(777, include_str!("testdata/dragon_777.txt"));
}
