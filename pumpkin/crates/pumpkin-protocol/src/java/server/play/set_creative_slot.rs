use pumpkin_data::packet::serverbound::play::SET_CREATIVE_MODE_SLOT;
use pumpkin_macros::java_packet;
use pumpkin_util::version::JavaMinecraftVersion;

use crate::{
    ServerPacket,
    codec::item_stack_seralizer::ItemStackSerializer,
    ser::{NetworkReadExt, ReadingError},
};

#[java_packet(SET_CREATIVE_MODE_SLOT)]
pub struct SSetCreativeSlot {
    pub slot: i16,
    pub clicked_item: ItemStackSerializer<'static>,
}

impl SSetCreativeSlot {
    #[must_use]
    pub const fn new(slot: i16, clicked_item: ItemStackSerializer<'static>) -> Self {
        Self { slot, clicked_item }
    }
}

impl<'a> ServerPacket<'a> for SSetCreativeSlot {
    fn read(mut read: &mut &'a [u8], version: &JavaMinecraftVersion) -> Result<Self, ReadingError> {
        let slot = if *version >= JavaMinecraftVersion::V_1_20_5 {
            read.get_u16_be()? as i16
        } else {
            read.get_i16_be()?
        };
        // Vanilla decodes the item through `ByteBufCodecs.trackDepth`, the only packet that bounds
        // item nesting by its codec depth count.
        let clicked_item = crate::codec::data_component::track_codec_depth(|| {
            if *version >= JavaMinecraftVersion::V_1_21_5 {
                ItemStackSerializer::read_length_prefixed_optional(&mut read)
            } else {
                ItemStackSerializer::read(&mut read)
            }
        })?;
        validate_like_vanilla(&clicked_item)?;
        Ok(Self { slot, clicked_item })
    }
}

/// Part of vanilla `ItemStack.validatedStreamCodec`: the received stack must encode with
/// `ItemStack.CODEC`, and so must every item inside it (`ItemStackTemplate.CODEC` in bundles,
/// containers, charged projectiles, use remainders, pot decorations, sulfur cubes). Their `count`
/// and `max_stack_size` are `ExtraCodecs.intRange(1, 99)`. Pumpkin would otherwise keep a stack it
/// later refuses to save, and the stack (or the nested item) would be lost.
fn validate_like_vanilla(item: &ItemStackSerializer<'_>) -> Result<(), ReadingError> {
    use pumpkin_data::data_component_impl::{
        BundleContentsImpl, ChargedProjectilesImpl, ContainerImpl, MaxStackSizeImpl,
        PotDecorationsImpl, SulfurCubeContentImpl, UseRemainderImpl,
    };
    use pumpkin_data::item_stack::ItemStack;

    fn in_range(value: i64) -> Result<(), ReadingError> {
        if (1..=99).contains(&value) {
            Ok(())
        } else {
            Err(ReadingError::Message(format!(
                "Value must be within range [1;99]: {value}"
            )))
        }
    }

    let top = item.0.as_ref();
    if top.is_empty() {
        return Ok(());
    }
    // A worklist, not recursion: items may be nested hundreds of levels deep.
    let mut pending: Vec<&ItemStack> = vec![top];
    while let Some(stack) = pending.pop() {
        in_range(i64::from(stack.item_count))?;
        if let Some(max) = stack.get_data_component::<MaxStackSizeImpl>() {
            in_range(i64::from(max.size))?;
        }
        if let Some(bundle) = stack.get_data_component::<BundleContentsImpl>() {
            pending.extend(&bundle.items);
        }
        if let Some(container) = stack.get_data_component::<ContainerImpl>() {
            pending.extend(container.items.iter().map(|(_, item)| item));
        }
        if let Some(remainder) = stack.get_data_component::<UseRemainderImpl>() {
            pending.extend(&remainder.remainder);
        }
        if let Some(pot) = stack.get_data_component::<PotDecorationsImpl>() {
            pending.extend(
                [&pot.back, &pot.left, &pot.right, &pot.front]
                    .into_iter()
                    .flatten(),
            );
        }
        if let Some(cube) = stack.get_data_component::<SulfurCubeContentImpl>() {
            pending.push(&cube.item);
        }
        if let Some(charged) = stack.get_data_component::<ChargedProjectilesImpl>() {
            for projectile in &charged.projectiles {
                in_range(projectile.get_int("count").map_or(1, i64::from))?;
            }
        }
    }
    Ok(())
}

impl crate::ClientPacket for SSetCreativeSlot {
    fn write_packet_data(
        &self,
        mut write: impl std::io::Write,
        version: &JavaMinecraftVersion,
    ) -> Result<(), crate::ser::WritingError> {
        use crate::ser::NetworkWriteExt;
        write.write_i16_be(self.slot)?;
        if *version >= JavaMinecraftVersion::V_1_21_5 {
            self.clicked_item
                .write_length_prefixed_with_version(&mut write, version)?;
        } else {
            self.clicked_item.write_with_version(&mut write, version)?;
        }
        Ok(())
    }
}
