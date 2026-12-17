use std::collections::HashMap;

use pumpkin_data::{Block, BlockState, BlockStateId, Property};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "PascalCase")]
pub struct BlockStateCodec {
    /// Block name
    #[serde(
        deserialize_with = "parse_block_name",
        serialize_with = "block_to_string"
    )]
    pub name: &'static Block,
    /// Key-value pairs of properties
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties: Option<HashMap<String, String>>,
}

fn parse_block_name<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<&'static Block, D::Error> {
    let s = String::deserialize(deserializer)?;
    let block =
        Block::from_name(s.as_str()).ok_or(serde::de::Error::custom("Invalid block name"))?;
    Ok(block)
}

fn block_to_string<S: Serializer>(block: &'static Block, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(block.name)
}

impl BlockStateCodec {
    #[must_use]
    pub fn get_state(&self) -> &'static BlockState {
        let state_id = self.get_state_id();
        BlockState::from_id(state_id)
    }

    #[must_use]
    pub const fn get_block(&self) -> &'static Block {
        self.name
    }

    /// Prefer this over `get_state` when the only the state ID is needed
    #[must_use]
    pub fn get_state_id(&self) -> BlockStateId {
        let block = self.name;

        let Some(properties_map) = &self.properties else {
            return block.default_state.id;
        };

        let props_iter = properties_map
            .iter()
            .filter_map(|(k, v)| Property::from_str_pair(k, v))
            .collect::<Vec<Property>>();

        let block_properties = block.from_properties(&props_iter);
        block_properties.to_state_id(block)
    }

    /// Writes a state as vanilla `BlockState.CODEC`: the id alone for a default state, else `id`
    /// and `properties`.
    #[must_use]
    pub fn state_to_nbt(state_id: BlockStateId) -> NbtTag {
        let block = Block::from_state_id(state_id);
        let id = format!("minecraft:{}", block.name);
        if state_id == block.default_state.id {
            return NbtTag::String(id.into());
        }
        let mut nbt = NbtCompound::new();
        nbt.put_string("id", id);
        if let Some(properties) = block.properties(state_id) {
            let properties = properties.to_props();
            if !properties.is_empty() {
                let mut properties_nbt = NbtCompound::new();
                for property in properties {
                    properties_nbt.put_string(property.key_str(), property.value_str().to_string());
                }
                nbt.put_compound("properties", properties_nbt);
            }
        }
        NbtTag::Compound(nbt)
    }

    /// Reads a state written by [`Self::state_to_nbt`], or in the form before 26.3 with `Name` and
    /// `Properties`. Unknown blocks give `None`.
    #[must_use]
    pub fn state_from_nbt(nbt: &NbtTag) -> Option<BlockStateId> {
        let nbt = match nbt {
            NbtTag::String(id) => return Some(Block::from_name(id)?.default_state.id),
            NbtTag::Compound(nbt) => nbt,
            _ => return None,
        };
        let id = nbt.get_string("id").or_else(|| nbt.get_string("Name"))?;
        let block = Block::from_name(id)?;
        let Some(properties) = nbt
            .get_compound("properties")
            .or_else(|| nbt.get_compound("Properties"))
        else {
            return Some(block.default_state.id);
        };
        let properties = properties
            .child_tags
            .iter()
            .filter_map(|(key, value)| Property::from_str_pair(key, value.extract_string()?))
            .collect::<Vec<Property>>();
        Some(block.from_properties(&properties).to_state_id(block))
    }
}

#[cfg(test)]
mod test {
    use pumpkin_data::BlockStateId;

    use crate::chunk::palette::BLOCK_NETWORK_MAX_BITS;

    #[test]
    fn block_state_nbt_matches_vanilla_layout() {
        use super::BlockStateCodec;
        use pumpkin_data::Block;
        use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};

        let grass = Block::GRASS_BLOCK.default_state.id;
        assert_eq!(
            BlockStateCodec::state_to_nbt(grass),
            NbtTag::String("minecraft:grass_block".into())
        );

        let state = |id_key: &str, properties_key: &str| {
            let mut properties = NbtCompound::new();
            properties.put_string("snowy", "true".to_string());
            let mut nbt = NbtCompound::new();
            nbt.put_string(id_key, "minecraft:grass_block".to_string());
            nbt.put_compound(properties_key, properties);
            NbtTag::Compound(nbt)
        };
        let nbt = state("id", "properties");
        let snowy = BlockStateCodec::state_from_nbt(&nbt).unwrap();
        assert_ne!(snowy, grass);
        assert_eq!(BlockStateCodec::state_to_nbt(snowy), nbt);
        assert_eq!(
            BlockStateCodec::state_from_nbt(&state("Name", "Properties")),
            Some(snowy)
        );
    }

    #[test]
    fn proper_network_bits_per_entry() {
        let addressable = 1u32 << BLOCK_NETWORK_MAX_BITS;
        assert!(
            u32::from(BlockStateId::COUNT) <= addressable,
            "We need to update our constants! {} states do not fit in {BLOCK_NETWORK_MAX_BITS} bits",
            BlockStateId::COUNT
        );
    }
}
