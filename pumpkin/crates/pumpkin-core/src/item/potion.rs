use crate::entity::living::{EffectSource, LivingEntity};
use pumpkin_data::data_component_impl::PotionContentsImpl;
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::potion::{Effect, Potion};

/// The color of water.
pub const DEFAULT_COLOR: i32 = 0x38_5D_C6;

/// Utilities for reading potion contents from an `ItemStack` and applying effects.
pub struct PotionContents;

/// Source context for applying potion effects (affects scaling rules).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PotionApplicationSource {
    /// Normal application (drinking / splash)
    Normal,
    /// `AreaEffectCloud` application (shorter durations and weaker instant potency)
    AreaEffectCloud,
    Arrow,
}

impl PotionApplicationSource {
    const fn instant_scale(self, scale: f32) -> Option<f32> {
        match self {
            Self::AreaEffectCloud => Some(scale * 0.5),
            Self::Arrow => None,
            Self::Normal => Some(scale),
        }
    }

    const fn duration_scale(self, scale: f32) -> f32 {
        match self {
            Self::AreaEffectCloud => scale * 0.25,
            Self::Arrow | Self::Normal => scale,
        }
    }
}

impl PotionContents {
    /// Read effects from an `ItemStack`'s `PotionContents` data component.
    #[must_use]
    pub fn read_potion_effects(
        stack: &ItemStack,
    ) -> Vec<(&'static StatusEffect, i32, u8, bool, bool, bool)> {
        stack
            .get_data_component::<PotionContentsImpl>()
            .map(Self::effects)
            .unwrap_or_default()
            .into_iter()
            .map(|effect| {
                (
                    effect.effect_type,
                    effect.duration,
                    effect.amplifier,
                    effect.ambient,
                    effect.show_particles,
                    effect.show_icon,
                )
            })
            .collect()
    }

    /// The effects of the potion, then the custom ones.
    #[must_use]
    pub fn effects(contents: &PotionContentsImpl) -> Vec<Effect> {
        let potion = contents
            .potion_id
            .and_then(|id| Potion::from_id(id.try_into().ok()?));
        let custom = contents.custom_effects.iter().filter_map(|effect| {
            Some(Effect {
                effect_type: StatusEffect::from_minecraft_name(&effect.effect_id)?,
                duration: effect.duration,
                amplifier: effect.amplifier as u8,
                ambient: effect.ambient,
                show_particles: effect.show_particles,
                show_icon: effect.show_icon,
                blend: false,
            })
        });
        potion
            .into_iter()
            .flat_map(|potion| potion.effects.iter().cloned())
            .chain(custom)
            .collect()
    }

    /// Vanilla `PotionContents.getColor`, without the alpha of the default.
    #[must_use]
    pub fn color(contents: &PotionContentsImpl) -> i32 {
        if let Some(color) = contents.custom_color {
            return color;
        }
        let (mut rgb, mut total) = ([0; 3], 0);
        for effect in Self::effects(contents) {
            if effect.show_particles {
                let weight = i32::from(effect.amplifier) + 1;
                for (channel, shift) in rgb.iter_mut().zip([16, 8, 0]) {
                    *channel += weight * ((effect.effect_type.color >> shift) & 0xFF);
                }
                total += weight;
            }
        }
        if total == 0 {
            return DEFAULT_COLOR;
        }
        rgb.iter()
            .fold(0, |color, channel| (color << 8) | (channel / total))
    }

    /// Apply instant or duration effects to a target living entity.
    pub fn apply_effects_to(
        target: &LivingEntity,
        effects: Vec<(&'static StatusEffect, i32, u8, bool, bool, bool)>,
        scale: f32,
        source: PotionApplicationSource,
        effect_source: Option<EffectSource<'_>>,
        entity_source: Option<&dyn crate::entity::EntityBase>,
    ) {
        let cause = match source {
            PotionApplicationSource::Normal if entity_source.is_some() => "POTION_SPLASH",
            PotionApplicationSource::Normal => "POTION_DRINK",
            PotionApplicationSource::AreaEffectCloud => "AREA_EFFECT_CLOUD",
            PotionApplicationSource::Arrow => "ARROW",
        };
        for (effect_type, duration, amplifier, ambient, show_particles, show_icon) in effects {
            // Like vanilla, instant effects are applied once and never added to the active
            // effects, where they would linger.
            if !target.apply_instant_effect(
                effect_type,
                amplifier,
                source.instant_scale(scale).map(f64::from),
                effect_source,
            ) {
                // Duration scaling
                let duration_scale = source.duration_scale(scale);

                // TODO: compare against `living::INFINITE_DURATION` instead of -1.
                let dur = if duration == -1 {
                    -1
                } else {
                    ((duration as f32) * duration_scale).max(1.0) as i32
                };
                let eff = pumpkin_data::potion::Effect {
                    effect_type,
                    duration: dur,
                    amplifier,
                    ambient,
                    show_particles,
                    show_icon,
                    blend: false,
                };
                target.add_effect_for(eff, entity_source, cause);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PotionApplicationSource;
    use pumpkin_data::data_component_impl::PotionDurationScaleImpl;
    use pumpkin_data::item::Item;
    use pumpkin_data::item_stack::ItemStack;

    #[test]
    fn tipped_arrow_scale_shortens_duration_without_reducing_instant_potency() {
        let tipped_arrow = ItemStack::new(1, &Item::TIPPED_ARROW);
        let scale = tipped_arrow
            .get_data_component::<PotionDurationScaleImpl>()
            .expect("tipped arrows should define a potion duration scale")
            .scale;

        assert_eq!(PotionApplicationSource::Arrow.duration_scale(scale), 0.125);
        assert_eq!(
            (160.0 * PotionApplicationSource::Arrow.duration_scale(scale)) as i32,
            20
        );
        assert_eq!(PotionApplicationSource::Arrow.instant_scale(scale), None);
    }
}
