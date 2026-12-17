use core::f32;
use std::sync::atomic::{AtomicU32, Ordering};

use super::hanging::{self, HangingShape, WallCheck};
use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase, living::LivingEntity};
use crate::net::java::JavaClient;
use crate::server::Server;
use crossbeam::atomic::AtomicCell;
use pumpkin_data::BlockDirection;
use pumpkin_data::damage::DamageType;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::packet::CURRENT_MC_VERSION;
use pumpkin_data::painting_variant::PaintingVariant;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::{CSetEntityMetadata, Metadata};
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::version::JavaMinecraftVersion;

/// The world stores a painting facing as a horizontal value: 0 south, 1 west,
/// 2 north, 3 east (`Direction.get2DDataValue`). The entity data, and the spawn
/// packet built from it, use the 3D index instead: north 2, south 3, west 4,
/// east 5. Sending the raw horizontal value makes the client read 0 as down,
/// fail the horizontal check in `HangingEntity.setDirection` and disconnect.
const fn facing_from_horizontal(value: u8) -> BlockDirection {
    match value & 3 {
        1 => BlockDirection::West,
        2 => BlockDirection::North,
        3 => BlockDirection::East,
        _ => BlockDirection::South,
    }
}

/// Vanilla reads the field with `getByte`, which yields 0 (south) when it is
/// absent, so a partial entity file keeps a horizontal default.
fn facing_from_nbt(nbt: &NbtCompound) -> BlockDirection {
    facing_from_horizontal(nbt.get_byte("facing").unwrap_or(0) as u8)
}

const fn facing_to_horizontal(direction: BlockDirection) -> u8 {
    match direction {
        BlockDirection::West => 1,
        BlockDirection::North => 2,
        BlockDirection::East => 3,
        _ => 0,
    }
}

/// How far in front of the painting its item appears.
const ITEM_DISTANCE: f64 = 0.15;

pub struct PaintingEntity {
    pub entity: Entity,
    variant_id: AtomicU32,
    /// The block in front of the wall the painting hangs from, and the position this gives the
    /// entity. For an even width or height that position is in another block.
    attached: AtomicCell<(BlockPos, Vector3<f64>)>,
    wall_check: WallCheck,
}

impl PaintingEntity {
    #[must_use]
    pub fn new(entity: Entity) -> Self {
        Self::new_with_variant(entity, PaintingVariant::Alban)
    }

    #[must_use]
    pub fn new_with_variant(entity: Entity, variant: PaintingVariant) -> Self {
        let pos = entity.pos.load();
        Self {
            entity,
            attached: AtomicCell::new((BlockPos::containing_vec(pos), pos)),
            variant_id: AtomicU32::new(variant.id()),
            wall_check: WallCheck::new(),
        }
    }

    #[must_use]
    pub fn variant(&self) -> PaintingVariant {
        let id = self.variant_id.load(Ordering::Relaxed);
        PaintingVariant::all()
            .get(id as usize)
            .copied()
            .unwrap_or(PaintingVariant::Alban)
    }

    pub fn set_variant(&self, variant: PaintingVariant) {
        self.variant_id.store(variant.id(), Ordering::Relaxed);
        self.sync_variant();
    }

    /// Painting variant is a Holder with an inline form: 0 = inline data, registry id is sent +1.
    fn variant_holder_id(&self) -> VarInt {
        VarInt(self.variant_id.load(Ordering::Relaxed) as i32 + 1)
    }

    pub fn sync_variant(&self) {
        self.entity.set_synced_data(
            pumpkin_data::tracked_data::painting::DATA_PAINTING_VARIANT_ID,
            self.variant_holder_id(),
        );
    }

    /// Calculates the exact floating-point center position for a painting of given width and height (in blocks),
    /// placed on `face` of `location`.
    #[must_use]
    pub fn calculate_center_pos(
        location: BlockPos,
        face: BlockDirection,
        width: u32,
        height: u32,
    ) -> Vector3<f64> {
        Self::center_of(location.offset(face.to_offset()), face, width, height)
    }

    /// The middle of a painting attached to the block `target_pos` in front of the wall.
    fn center_of(
        target_pos: BlockPos,
        face: BlockDirection,
        width: u32,
        height: u32,
    ) -> Vector3<f64> {
        let face_ccw = face.rotate_counter_clockwise();
        let step_x = f64::from(face.to_offset().x);
        let step_z = f64::from(face.to_offset().z);
        let ccw_step_x = f64::from(face_ccw.to_offset().x);
        let ccw_step_z = f64::from(face_ccw.to_offset().z);

        let mut x = f64::from(target_pos.0.x) + 0.5 - step_x * 0.46875;
        let mut y = f64::from(target_pos.0.y) + 0.5;
        let mut z = f64::from(target_pos.0.z) + 0.5 - step_z * 0.46875;

        let width_offset = if width.is_multiple_of(2) { 0.5 } else { 0.0 };
        let height_offset = if height.is_multiple_of(2) { 0.5 } else { 0.0 };

        x += width_offset * ccw_step_x;
        z += width_offset * ccw_step_z;
        y += height_offset;

        Vector3::new(x, y, z)
    }

    const fn shape(variant: PaintingVariant) -> HangingShape {
        HangingShape {
            width: variant.width(),
            height: variant.height(),
            margin: 0.0,
        }
    }

    #[must_use]
    pub fn facing(&self) -> BlockDirection {
        BlockDirection::from_index(self.entity.data.load(Ordering::Relaxed) as u8)
            .filter(BlockDirection::is_horizontal)
            .unwrap_or(BlockDirection::South)
    }

    /// Vanilla `recalculateBoundingBox`.
    pub fn attach_to(&self, block: BlockPos) {
        let (variant, facing) = (self.variant(), self.facing());
        let center = Self::center_of(block, facing, variant.width(), variant.height());
        self.attached.store((block, center));
        self.entity.set_pos(center);
        // The client works the position out from the block in the spawn packet.
        self.entity.last_sent_pos.store(center);
        self.entity
            .bounding_box
            .store(Self::shape(variant).bounding_box(center, facing));
    }

    /// The block the painting hangs from. Vanilla `setPos`: a painting that was moved hangs from
    /// the block it was moved to.
    pub fn attached_block(&self) -> BlockPos {
        let (block, center) = self.attached.load();
        let pos = self.entity.pos.load();
        let variant = self.variant();
        if pos != center {
            self.attach_to(BlockPos::containing_vec(pos));
        } else if center != Self::center_of(block, self.facing(), variant.width(), variant.height())
        {
            self.attach_to(block);
        }
        self.attached.load().0
    }

    /// The block of a painting that was saved at its middle, without the block.
    fn block_of_center(
        center: Vector3<f64>,
        facing: BlockDirection,
        width: u32,
        height: u32,
    ) -> Option<BlockPos> {
        const PRECISION: f64 = 1.0e-4;
        let near = BlockPos::containing_vec(center);
        BlockPos::iterate(near.add(-1, -1, -1), near).find(|block| {
            let offset = Self::center_of(*block, facing, width, height).sub(&center);
            offset.length_squared() < PRECISION
        })
    }

    #[must_use]
    pub fn bounding_box(&self) -> BoundingBox {
        self.attached_block();
        Self::shape(self.variant()).bounding_box(self.entity.pos.load(), self.facing())
    }

    /// Checks if a painting of the specified variant fits on the wall at `location` facing `face`.
    /// The wall blocks behind the painting must be solid, and nothing may be in front of them.
    #[must_use]
    pub fn painting_fits(
        world: &crate::world::World,
        location: BlockPos,
        face: BlockDirection,
        variant: PaintingVariant,
    ) -> bool {
        let center = Self::calculate_center_pos(location, face, variant.width(), variant.height());
        hanging::fits(
            world,
            center,
            face,
            &Self::shape(variant),
            &EntityType::PAINTING,
            None,
        )
    }

    /// Chooses a placeable painting variant that fits the wall at `location` facing `face`.
    /// Matches vanilla Minecraft: filters to variants that fit, selects the subset with
    /// the largest area (width * height), and randomly picks one from that subset.
    #[must_use]
    pub fn choose_variant(
        world: &crate::world::World,
        location: BlockPos,
        face: BlockDirection,
    ) -> Option<PaintingVariant> {
        use rand::seq::IndexedRandom;

        let mut fitting_variants = Vec::new();
        let mut max_area = 0;

        for &variant in PaintingVariant::all_placeable() {
            if Self::painting_fits(world, location, face, variant) {
                let area = variant.width() * variant.height();
                if area > max_area {
                    max_area = area;
                    fitting_variants.clear();
                    fitting_variants.push(variant);
                } else if area == max_area {
                    fitting_variants.push(variant);
                }
            }
        }

        let mut rng = rand::rng();
        fitting_variants.choose(&mut rng).copied()
    }

    /// Paper `BlockAttachedEntity`: the removal (`kill` = DEATH when hurt or moved,
    /// `discard(DROP)` when the wall is gone, BlockAttachedEntity.java:78/170/195) comes before
    /// `Painting.dropItem`.
    fn drop_and_remove(
        &self,
        caused_by: Option<&dyn EntityBase>,
        cause: crate::entity::EntityRemoveCause,
    ) {
        let entity = &self.entity;
        entity.remove_with_cause(cause);
        let world = entity.world.load();
        if world.level_info.load().game_rules.entity_drops {
            let pos = entity.pos.load();
            world.play_sound(Sound::EntityPaintingBreak, SoundCategory::Blocks, &pos);

            let is_creative = caused_by.is_some_and(|c| {
                c.cast_any()
                    .downcast_ref::<Player>()
                    .is_some_and(Player::is_creative)
            });
            if !is_creative {
                let in_front = self.facing().to_offset().to_f64() * ITEM_DISTANCE;
                world.spawn_item_at(pos.add(&in_front), ItemStack::new(1, &Item::PAINTING));
            }
        }
    }
}

impl EntityBase for PaintingEntity {
    fn write_custom_nbt(&self, nbt: &mut NbtCompound) {
        nbt.put_byte("facing", facing_to_horizontal(self.facing()) as i8);
        hanging::write_block_pos(nbt, self.attached_block());
        let variant_id = self.variant_id.load(Ordering::Relaxed);
        let variant_str =
            self.entity
                .resolve_dynamic_entry_id("minecraft:painting_variant", variant_id, |_id| {
                    self.variant().asset_id().to_string()
                });
        nbt.put_string("variant", variant_str);
    }

    fn read_custom_nbt(&self, nbt: &NbtCompound) {
        let facing = facing_from_nbt(nbt);
        self.entity
            .data
            .store(i32::from(facing.to_index()), Ordering::Relaxed);
        if let Some(variant_str) = nbt
            .get_string("variant")
            .or_else(|| nbt.get_string("Motive"))
            && let Some(raw_id) =
                self.entity
                    .resolve_dynamic_raw_id("minecraft:painting_variant", variant_str, |n| {
                        PaintingVariant::from_name(n).map(|v| v.id())
                    })
        {
            self.variant_id.store(raw_id, Ordering::Relaxed);
            self.sync_variant();
        }
        let pos = self.entity.pos.load();
        let block = hanging::read_block_pos(nbt, self.entity.block_pos.load())
            .or_else(|| {
                let variant = self.variant();
                Self::block_of_center(pos, self.facing(), variant.width(), variant.height())
            })
            .unwrap_or_else(|| BlockPos::containing_vec(pos));
        self.attach_to(block);
    }

    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn init_data_tracker(&self) {
        self.sync_variant();
    }

    fn send_java_spawn_packet(&self, client: &JavaClient) {
        let mut spawn_packet = self.entity.create_spawn_packet();
        spawn_packet.position = self.attached_block().0.to_f64();
        if let Ok(data) = client.serialize_packet(&spawn_packet) {
            client.try_enqueue_packet(data);
        }
        if let Some(metadata) = self.java_spawn_metadata(CURRENT_MC_VERSION) {
            let packet = CSetEntityMetadata::new(self.entity.entity_id.into(), metadata);
            if let Ok(data) = client.serialize_packet(&packet) {
                client.try_enqueue_packet(data);
            }
        }
    }

    fn java_spawn_metadata(&self, version: JavaMinecraftVersion) -> Option<Box<[u8]>> {
        let mut metadata = Vec::new();
        Metadata::new(
            pumpkin_data::tracked_data::painting::DATA_PAINTING_VARIANT_ID,
            self.variant_holder_id(),
        )
        .write(&mut metadata, &version)
        .ok()?;
        metadata.push(255);
        Some(metadata.into_boxed_slice())
    }

    fn set_variant_name(&self, name: &str) {
        if let Some(variant) = PaintingVariant::from_name(name) {
            self.set_variant(variant);
        } else if let Some(server) = self.entity.world.load().server.upgrade()
            && let Some(raw_id) = server
                .datapack_manager
                .get_dynamic_registry_raw_id("minecraft:painting_variant", name)
        {
            self.variant_id.store(raw_id, Ordering::Relaxed);
            self.sync_variant();
        }
    }

    fn damage_with_context(
        &self,
        _caller: &dyn EntityBase,
        _amount: f32,
        damage_type: DamageType,
        _position: Option<Vector3<f64>>,
        source: Option<&dyn EntityBase>,
        cause: Option<&dyn EntityBase>,
    ) -> bool {
        if let Some(result) = hanging::stays_on_wall(&self.entity, damage_type, source, cause) {
            return result;
        }
        self.drop_and_remove(cause.or(source), crate::entity::EntityRemoveCause::Death);
        true
    }

    fn tick(&self, caller: &dyn EntityBase, server: &Server) {
        self.entity.tick(caller, server);
        self.attached_block();
        if self.wall_check.is_due()
            && hanging::lost_wall(&self.entity, self.facing(), &Self::shape(self.variant()))
        {
            self.drop_and_remove(None, crate::entity::EntityRemoveCause::Drop);
        }
    }

    fn can_hit(&self) -> bool {
        self.entity.is_alive()
    }

    fn move_entity(&self, _caller: &dyn EntityBase, motion: Vector3<f64>) {
        if hanging::moved_off_wall(&self.entity, motion) {
            self.drop_and_remove(None, crate::entity::EntityRemoveCause::Death);
        }
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_and_3d_facings_round_trip() {
        for horizontal in 0u8..4 {
            let direction = facing_from_horizontal(horizontal);
            assert!(direction.is_horizontal(), "{direction:?} is vertical");
            assert_eq!(facing_to_horizontal(direction), horizontal);
        }
    }

    #[test]
    fn south_two_is_not_down_zero() {
        // The old bug: south (0 in the world file) was sent as index 0, which the
        // client reads as down and rejects.
        assert_eq!(facing_from_horizontal(0), BlockDirection::South);
        assert_eq!(facing_from_horizontal(0).to_index(), 3);
    }

    #[test]
    fn missing_facing_defaults_to_south() {
        let nbt = NbtCompound::new();
        assert_eq!(facing_from_nbt(&nbt), BlockDirection::South);
        assert_eq!(facing_from_nbt(&nbt).to_index(), 3);

        let mut with_facing = NbtCompound::new();
        with_facing.put_byte("facing", 1);
        assert_eq!(facing_from_nbt(&with_facing), BlockDirection::West);
    }

    #[test]
    fn out_of_range_values_wrap_into_horizontal_directions() {
        assert!(facing_from_horizontal(4).is_horizontal());
        assert!(facing_from_horizontal(255).is_horizontal());
    }

    #[test]
    fn block_of_an_older_save_is_found() {
        let block = BlockPos::new(-3, 64, -7);
        for facing in [
            BlockDirection::North,
            BlockDirection::South,
            BlockDirection::West,
            BlockDirection::East,
        ] {
            for (width, height) in [(1, 1), (1, 2), (2, 1), (2, 2), (4, 3), (3, 4)] {
                let center = PaintingEntity::center_of(block, facing, width, height);
                assert_eq!(
                    PaintingEntity::block_of_center(center, facing, width, height),
                    Some(block),
                    "{width}x{height} facing {facing:?}"
                );
            }
        }
    }

    #[test]
    fn calculate_center_pos_works() {
        let location = BlockPos(Vector3::new(10, 64, 20));

        // 1x1 painting facing North: placed against block at (10, 64, 20)
        let pos_1x1 = PaintingEntity::calculate_center_pos(location, BlockDirection::North, 1, 1);
        assert_eq!(pos_1x1.x, 10.5);
        assert_eq!(pos_1x1.y, 64.5);
        assert!((pos_1x1.z - 19.96875).abs() < 1e-6);

        // 2x1 painting facing North: width is 2, shifts along counter-clockwise (West = -X)
        let pos_2x1 = PaintingEntity::calculate_center_pos(location, BlockDirection::North, 2, 1);
        assert_eq!(pos_2x1.x, 10.0);
        assert_eq!(pos_2x1.y, 64.5);
        assert!((pos_2x1.z - 19.96875).abs() < 1e-6);

        // 2x2 painting facing North: height is 2, shifts +0.5 along Y
        let pos_2x2 = PaintingEntity::calculate_center_pos(location, BlockDirection::North, 2, 2);
        assert_eq!(pos_2x2.x, 10.0);
        assert_eq!(pos_2x2.y, 65.0);
        assert!((pos_2x2.z - 19.96875).abs() < 1e-6);

        // 4x4 painting facing North
        let pos_4x4 = PaintingEntity::calculate_center_pos(location, BlockDirection::North, 4, 4);
        assert_eq!(pos_4x4.x, 10.0);
        assert_eq!(pos_4x4.y, 65.0);
        assert!((pos_4x4.z - 19.96875).abs() < 1e-6);

        // 1x1 painting facing South: placed on south face of (10, 64, 20) -> target is (10, 64, 21)
        let pos_south = PaintingEntity::calculate_center_pos(location, BlockDirection::South, 1, 1);
        assert_eq!(pos_south.x, 10.5);
        assert_eq!(pos_south.y, 64.5);
        assert!((pos_south.z - 21.03125).abs() < 1e-6);
    }

    #[test]
    fn variant_resolution() {
        assert_eq!(
            PaintingVariant::from_name("minecraft:kebab"),
            Some(PaintingVariant::Kebab)
        );
        assert_eq!(
            PaintingVariant::from_name("kebab"),
            Some(PaintingVariant::Kebab)
        );
        assert_eq!(PaintingVariant::from_name("invalid"), None);
        assert_eq!(PaintingVariant::Kebab.asset_id(), "minecraft:kebab");
    }
}
