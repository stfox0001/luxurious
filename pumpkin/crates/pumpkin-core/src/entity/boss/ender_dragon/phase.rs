//! Vanilla `EnderDragonPhase` ids and the state each `DragonPhaseInstance` keeps.
//!
//! Vanilla creates one instance per phase the first time it is used and keeps it, so a phase's
//! fields (for example the holding pattern's direction) survive between uses. Every state here
//! lives as long as the dragon, which is the same.

use pumpkin_util::math::vector3::Vector3;

use super::path::DragonPath;

/// Vanilla `EnderDragonPhase`, by id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PhaseId {
    HoldingPattern = 0,
    StrafePlayer = 1,
    LandingApproach = 2,
    Landing = 3,
    Takeoff = 4,
    SittingFlaming = 5,
    SittingScanning = 6,
    SittingAttacking = 7,
    ChargingPlayer = 8,
    Dying = 9,
    Hover = 10,
}

impl PhaseId {
    pub const ALL: [Self; 11] = [
        Self::HoldingPattern,
        Self::StrafePlayer,
        Self::LandingApproach,
        Self::Landing,
        Self::Takeoff,
        Self::SittingFlaming,
        Self::SittingScanning,
        Self::SittingAttacking,
        Self::ChargingPlayer,
        Self::Dying,
        Self::Hover,
    ];

    #[must_use]
    pub const fn id(self) -> i32 {
        self as i32
    }

    /// Vanilla `EnderDragonPhase.getById`: unknown ids are the holding pattern.
    #[must_use]
    pub const fn from_id(id: i32) -> Self {
        if id >= 0 && (id as usize) < Self::ALL.len() {
            Self::ALL[id as usize]
        } else {
            Self::HoldingPattern
        }
    }

    /// Vanilla `DragonPhaseInstance.isSitting`: the three sitting phases and the hover.
    #[must_use]
    pub const fn is_sitting(self) -> bool {
        matches!(
            self,
            Self::SittingFlaming | Self::SittingScanning | Self::SittingAttacking | Self::Hover
        )
    }

    /// Vanilla `getFlySpeed`.
    #[must_use]
    pub const fn fly_speed(self) -> f32 {
        match self {
            Self::Landing => 1.5,
            Self::ChargingPlayer | Self::Dying => 3.0,
            Self::Hover => 1.0,
            _ => 0.6,
        }
    }

    /// The name vanilla's `toString` uses.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::HoldingPattern => "HoldingPattern",
            Self::StrafePlayer => "StrafePlayer",
            Self::LandingApproach => "LandingApproach",
            Self::Landing => "Landing",
            Self::Takeoff => "Takeoff",
            Self::SittingFlaming => "SittingFlaming",
            Self::SittingScanning => "SittingScanning",
            Self::SittingAttacking => "SittingAttacking",
            Self::ChargingPlayer => "ChargingPlayer",
            Self::Dying => "Dying",
            Self::Hover => "Hover",
        }
    }

    /// The Bukkit `EnderDragon.Phase` name of this phase.
    #[must_use]
    pub const fn bukkit_name(self) -> &'static str {
        match self {
            Self::HoldingPattern => "CIRCLING",
            Self::StrafePlayer => "STRAFING",
            Self::LandingApproach => "FLY_TO_PORTAL",
            Self::Landing => "LAND_ON_PORTAL",
            Self::Takeoff => "LEAVE_PORTAL",
            Self::SittingFlaming => "BREATH_ATTACK",
            Self::SittingScanning => "SEARCH_FOR_BREATH_ATTACK_TARGET",
            Self::SittingAttacking => "ROAR_BEFORE_ATTACK",
            Self::ChargingPlayer => "CHARGE_PLAYER",
            Self::Dying => "DYING",
            Self::Hover => "HOVER",
        }
    }

    /// The phase of a Bukkit `EnderDragon.Phase` name.
    #[must_use]
    pub fn from_bukkit_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|phase| phase.bukkit_name() == name)
    }
}

/// An entity a phase aims at, as vanilla reads it from the `LivingEntity` it holds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TargetInfo {
    pub id: i32,
    pub pos: Vector3<f64>,
    /// `getBbHeight`, for `getY(0.5)`.
    pub height: f32,
}

impl TargetInfo {
    /// Vanilla `Entity.getY(double)`.
    #[must_use]
    pub fn y_at(&self, scale: f64) -> f64 {
        self.pos.y + f64::from(self.height) * scale
    }
}

#[derive(Default, Clone, Debug)]
pub struct HoldingPattern {
    pub current_path: Option<DragonPath>,
    pub target_location: Option<Vector3<f64>>,
    pub clockwise: bool,
}

#[derive(Default, Clone, Debug)]
pub struct StrafePlayer {
    pub fireball_charge: i32,
    pub current_path: Option<DragonPath>,
    pub target_location: Option<Vector3<f64>>,
    pub attack_target: Option<TargetInfo>,
    pub holding_pattern_clockwise: bool,
}

#[derive(Default, Clone, Debug)]
pub struct LandingApproach {
    pub current_path: Option<DragonPath>,
    pub target_location: Option<Vector3<f64>>,
}

#[derive(Default, Clone, Debug)]
pub struct Landing {
    pub target_location: Option<Vector3<f64>>,
}

#[derive(Default, Clone, Debug)]
pub struct Takeoff {
    pub first_tick: bool,
    pub current_path: Option<DragonPath>,
    pub target_location: Option<Vector3<f64>>,
}

#[derive(Default, Clone, Debug)]
pub struct SittingFlaming {
    pub flame_ticks: i32,
    pub flame_count: i32,
    /// Whether the phase holds a flame cloud (vanilla `flame != null`).
    pub has_flame: bool,
}

#[derive(Default, Clone, Debug)]
pub struct SittingScanning {
    pub scanning_time: i32,
}

#[derive(Default, Clone, Debug)]
pub struct SittingAttacking {
    pub attacking_ticks: i32,
}

#[derive(Default, Clone, Debug)]
pub struct ChargingPlayer {
    pub target_location: Option<Vector3<f64>>,
    pub time_since_charge: i32,
}

#[derive(Default, Clone, Debug)]
pub struct Dying {
    pub target_location: Option<Vector3<f64>>,
    pub time: i32,
}

#[derive(Default, Clone, Debug)]
pub struct Hover {
    pub target_location: Option<Vector3<f64>>,
}

/// One instance of every phase (vanilla `EnderDragonPhaseManager.phases`).
#[derive(Default, Clone, Debug)]
pub struct PhaseStates {
    pub holding: HoldingPattern,
    pub strafe: StrafePlayer,
    pub approach: LandingApproach,
    pub landing: Landing,
    pub takeoff: Takeoff,
    pub flaming: SittingFlaming,
    pub scanning: SittingScanning,
    pub attacking: SittingAttacking,
    pub charge: ChargingPlayer,
    pub dying: Dying,
    pub hover: Hover,
}

impl PhaseStates {
    /// Vanilla `getFlyTargetLocation` of a phase.
    #[must_use]
    pub const fn fly_target(&self, phase: PhaseId) -> Option<Vector3<f64>> {
        match phase {
            PhaseId::HoldingPattern => self.holding.target_location,
            PhaseId::StrafePlayer => self.strafe.target_location,
            PhaseId::LandingApproach => self.approach.target_location,
            PhaseId::Landing => self.landing.target_location,
            PhaseId::Takeoff => self.takeoff.target_location,
            PhaseId::ChargingPlayer => self.charge.target_location,
            PhaseId::Dying => self.dying.target_location,
            PhaseId::Hover => self.hover.target_location,
            PhaseId::SittingFlaming | PhaseId::SittingScanning | PhaseId::SittingAttacking => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_names_are_vanilla() {
        for (index, phase) in PhaseId::ALL.into_iter().enumerate() {
            assert_eq!(phase.id(), index as i32);
            assert_eq!(PhaseId::from_id(phase.id()), phase);
            assert_eq!(PhaseId::from_bukkit_name(phase.bukkit_name()), Some(phase));
        }
        assert_eq!(PhaseId::from_id(11), PhaseId::HoldingPattern);
        assert_eq!(PhaseId::from_id(-1), PhaseId::HoldingPattern);
        assert!(PhaseId::Hover.is_sitting());
        assert!(!PhaseId::Landing.is_sitting());
        assert!(!PhaseId::Takeoff.is_sitting());
    }
}
