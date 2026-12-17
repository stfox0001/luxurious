use std::sync::atomic::Ordering;

use pumpkin_data::attributes::Attributes;
use pumpkin_data::data_component_impl::EquipmentSlot;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::particle::Particle;
use pumpkin_data::sound::Sound;
use pumpkin_data::tag;
use pumpkin_util::math::vector3::Vector3;

use super::{Enchantment, EnchantmentHelper};
use crate::entity::EntityBase;
use crate::entity::attributes::{Modifier, ModifierOperation, send_attribute_updates_for_living};
use crate::entity::living::{LivingEntity, attribute_modifier_slot_matches};

const SOUL_SPEED_MODIFIER_ID: &str = "minecraft:enchantment.soul_speed/feet";
const SOUL_SPEED_ATTRIBUTES: [Attributes; 2] =
    [Attributes::MOVEMENT_SPEED, Attributes::MOVEMENT_EFFICIENCY];

/// The `minecraft:attributes` effect of an enchantment. Efficiency is kept up to date with the
/// held item by `Player::get_mining_speed`.
fn attribute_effect(
    enchantment: &'static Enchantment,
    level: i32,
) -> Option<(&'static Attributes, f64, ModifierOperation)> {
    let linear = |per_level: f32| f64::from(per_level + per_level * (level - 1) as f32);
    Some(match enchantment {
        e if *e == Enchantment::AQUA_AFFINITY => (
            &Attributes::SUBMERGED_MINING_SPEED,
            linear(4.0),
            ModifierOperation::MultiplyTotal,
        ),
        e if *e == Enchantment::BLAST_PROTECTION => (
            &Attributes::EXPLOSION_KNOCKBACK_RESISTANCE,
            linear(0.15),
            ModifierOperation::Add,
        ),
        e if *e == Enchantment::DEPTH_STRIDER => (
            &Attributes::WATER_MOVEMENT_EFFICIENCY,
            linear(0.333_333_34),
            ModifierOperation::Add,
        ),
        e if *e == Enchantment::FIRE_PROTECTION => (
            &Attributes::BURNING_TIME,
            linear(-0.15),
            ModifierOperation::MultiplyBase,
        ),
        e if *e == Enchantment::RESPIRATION => (
            &Attributes::OXYGEN_BONUS,
            linear(1.0),
            ModifierOperation::Add,
        ),
        e if *e == Enchantment::SWEEPING_EDGE => (
            &Attributes::SWEEPING_DAMAGE_RATIO,
            f64::from(level as f32 / (level + 1) as f32),
            ModifierOperation::Add,
        ),
        e if *e == Enchantment::SWIFT_SNEAK => (
            &Attributes::SNEAKING_SPEED,
            linear(0.15),
            ModifierOperation::Add,
        ),
        _ => return None,
    })
}

/// Vanilla `EnchantmentHelper.forEachModifier`.
pub fn for_each_modifier(
    stack: &ItemStack,
    slot: &EquipmentSlot,
    mut visitor: impl FnMut(&'static Attributes, Modifier),
) {
    EnchantmentHelper::run_iteration_on_item(stack, |enchantment, level| {
        if !enchantment
            .slots
            .iter()
            .any(|group| attribute_modifier_slot_matches(group, slot))
        {
            return;
        }
        if let Some((attribute, amount, operation)) = attribute_effect(enchantment, level) {
            visitor(
                attribute,
                Modifier {
                    id: format!(
                        "minecraft:enchantment.{}/{}",
                        enchantment.registry_key,
                        slot.to_name()
                    ),
                    amount,
                    operation,
                },
            );
        }
    });
}

fn on_soul_speed_block(living: &LivingEntity) -> bool {
    let entity = &living.entity;
    let below = entity.get_block_pos_below_that_affects_my_movement();
    entity
        .world
        .load()
        .get_block_state_id(&below)
        .to_block_id()
        .has_tag(tag::Block::MINECRAFT_SOUL_SPEED_BLOCKS)
}

fn is_flying(living: &LivingEntity) -> bool {
    let entity = &living.entity;
    entity.is_fall_flying()
        || entity
            .world
            .load()
            .get_player_by_id(entity.entity_id)
            .is_some_and(|player| player.is_flying())
}

/// Vanilla `EnchantmentHelper.stopLocationBasedEffects`.
pub fn stop_location_based_effects(living: &LivingEntity) {
    if living.active_soul_speed.swap(0, Ordering::Relaxed) == 0 {
        return;
    }
    for attribute in &SOUL_SPEED_ATTRIBUTES {
        living.update_attribute(attribute, |instance| {
            instance.remove_modifier(SOUL_SPEED_MODIFIER_ID);
        });
    }
    send_attribute_updates_for_living(living, SOUL_SPEED_ATTRIBUTES.to_vec());
}

/// Vanilla `EnchantmentHelper.runLocationChangedEffects` for the boots, the only item with such
/// enchantments.
pub fn run_location_changed_effects(living: &LivingEntity, boots: &ItemStack) {
    let entity = &living.entity;
    let on_ground = entity.on_ground.load(Ordering::Relaxed);
    let is_passenger = entity.has_vehicle();

    if on_ground && !is_passenger && boots.get_enchantment_level(&Enchantment::FROST_WALKER) > 0 {
        EnchantmentHelper::on_location_changed(entity, boots, entity.pos.load());
    }

    let level = boots.get_enchantment_level(&Enchantment::SOUL_SPEED);
    let was_active = living.active_soul_speed.load(Ordering::Relaxed) > 0;
    if level <= 0 && !was_active {
        return;
    }
    let on_soul_block = on_soul_speed_block(living);
    let is_active = level > 0
        && !is_passenger
        && (on_soul_block || was_active && !on_ground)
        && !is_flying(living);
    if !is_active {
        stop_location_based_effects(living);
    } else if !was_active {
        living.active_soul_speed.store(level, Ordering::Relaxed);
        let speed = f64::from(0.0105f32.mul_add((level - 1) as f32, 0.0405));
        for (attribute, amount) in SOUL_SPEED_ATTRIBUTES.iter().zip([speed, 1.0]) {
            living.update_attribute(attribute, |instance| {
                instance.add_or_replace_modifier(Modifier {
                    id: SOUL_SPEED_MODIFIER_ID.to_string(),
                    amount,
                    operation: ModifierOperation::Add,
                });
            });
        }
        send_attribute_updates_for_living(living, SOUL_SPEED_ATTRIBUTES.to_vec());
    }
    if level > 0 && on_ground && on_soul_block && rand::random::<f32>() < 0.04 * level as f32 {
        living.damage_equipped_item(&entity.world.load(), &EquipmentSlot::FEET, 1);
    }
}

/// The `minecraft:tick` effects of soul speed, the only enchantment that has them.
pub fn tick_effects(caller: &dyn EntityBase, living: &LivingEntity) {
    const PERIOD: i32 = 5;
    const MIN_HORIZONTAL_SPEED: f64 = 1.0e-5;

    let entity = &living.entity;
    if living.active_soul_speed.load(Ordering::Relaxed) == 0
        || entity.tick_count.load(Ordering::Relaxed) % PERIOD != 0
        || !entity.on_ground.load(Ordering::Relaxed)
        || is_flying(living)
        || !on_soul_speed_block(living)
    {
        return;
    }
    let movement = caller.known_movement();
    // The predicate measures blocks per second.
    if movement.x.hypot(movement.z) * 20.0 < MIN_HORIZONTAL_SPEED {
        return;
    }
    let world = entity.world.load();
    let pos = entity.pos.load();
    let width = f64::from(entity.entity_dimension.load().width);
    let offset = || (rand::random::<f64>() - 0.5) * width;
    world.spawn_particle(
        pos.add_raw(offset(), 0.1, offset()),
        Vector3::new((movement.x * -0.2) as f32, 0.1, (movement.z * -0.2) as f32),
        1.0,
        0,
        Particle::Soul,
    );
    if rand::random::<f32>() < 0.35 {
        world.play_sound_fine(
            Sound::ParticleSoulEscape,
            caller.sound_source(),
            &pos,
            0.6,
            rand::random::<f32>().mul_add(0.4, 0.6),
        );
    }
}
