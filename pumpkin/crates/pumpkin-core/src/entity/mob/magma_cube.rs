use crate::entity::mob::conversion::split_cube;
use rand::RngExt;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use pumpkin_data::{attributes::Attributes, sound::Sound};
use pumpkin_nbt::compound::NbtCompound;

use crate::entity::{
    Entity, EntityBase,
    attributes::apply_attributes,
    custom_sound::CustomSound,
    mob::{Mob, MobEntity, slime::SlimeEntity},
};

pub struct MagmaCubeEntity {
    pub slime: Arc<SlimeEntity>,
}

impl MagmaCubeEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let cube = Self {
            slime: SlimeEntity::new(entity),
        };
        cube.set_size_attributes();
        Arc::new(cube)
    }

    fn set_size_attributes(&self) {
        let size = self.slime.get_size();
        let mut attributes = self
            .slime
            .get_mob_entity()
            .living_entity
            .attributes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(speed) = attributes.get_mut(&Attributes::MOVEMENT_SPEED.id) {
            speed.base_value = 0.2;
            speed.dirty.store(true, Ordering::Relaxed);
        }
        if let Some(damage) = attributes.get_mut(&Attributes::ATTACK_DAMAGE.id) {
            damage.base_value = (size + 2) as f64;
            damage.dirty.store(true, Ordering::Relaxed);
        }
        if let Some(armor) = attributes.get_mut(&Attributes::ARMOR.id) {
            armor.base_value = (size * 3) as f64;
            armor.dirty.store(true, Ordering::Relaxed);
        }
    }
}

impl CustomSound for MagmaCubeEntity {
    fn death_sound(&self) -> Option<Sound> {
        let size = self.slime.get_size();
        Some(if size == 1 {
            Sound::EntityMagmaCubeDeathSmall
        } else {
            Sound::EntityMagmaCubeDeath
        })
    }
    fn hurt_sound(&self) -> Option<Sound> {
        let size = self.slime.get_size();
        Some(if size == 1 {
            Sound::EntityMagmaCubeHurtSmall
        } else {
            Sound::EntityMagmaCubeHurt
        })
    }
}

impl Mob for MagmaCubeEntity {
    fn get_light_level_dependent_magic_value(&self) -> f32 {
        1.0
    }

    fn is_monster_class(&self) -> bool {
        false
    }

    fn xp_reward(&self) -> u32 {
        self.slime.xp_reward()
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        self.slime.mob_write_nbt(nbt);
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        self.slime.mob_read_nbt(nbt);
        self.set_size_attributes();
        if let Some(packed) = nbt.get_list("attributes") {
            apply_attributes(&self.get_mob_entity().living_entity, packed);
        }
    }

    fn get_mob_entity(&self) -> &MobEntity {
        self.slime.get_mob_entity()
    }

    fn mob_passenger_attachment_point(
        &self,
        passenger: &dyn crate::entity::EntityBase,
        index: usize,
    ) -> Option<pumpkin_util::math::vector3::Vector3<f64>> {
        self.slime.mob_passenger_attachment_point(passenger, index)
    }

    fn mob_metadata(&self) -> Option<crate::entity::mob::MobMetadata> {
        self.slime.mob_metadata()
    }

    fn mob_tick(&self, caller: &dyn EntityBase) {
        self.slime.mob_tick(caller);
    }

    fn on_removed(&self) {
        let count = 2 + self.get_random().random_range(0..3);
        split_cube(self, self.slime.get_size(), count, |cube, size| {
            if let Some(cube) = cube.cast_any().downcast_ref::<Self>() {
                cube.slime.set_size(size, true);
                cube.set_size_attributes();
            }
        });
    }

    fn mob_receives_player_touch(&self) -> bool {
        true
    }

    fn mob_player_collision(&self, player: &Arc<crate::entity::player::Player>) {
        self.slime.deal_damage(player);
    }
}
