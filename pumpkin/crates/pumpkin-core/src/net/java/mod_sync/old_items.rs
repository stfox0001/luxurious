//! Rewrites modern item and entity NBT into the layout expected by older Java clients.

use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};

/// First protocol version that uses data-component items (Minecraft 1.20.5).
pub const PROTOCOL_1_20_5: i32 = 766;
/// First protocol version that renamed `minecraft:grass` to `minecraft:short_grass` (Minecraft 1.20.3).
pub const PROTOCOL_1_20_3: i32 = 765;
/// First protocol version that stores mob gear in `equipment` instead of `ArmorItems`/`HandItems` (Minecraft 1.21.5).
pub const PROTOCOL_1_21_5: i32 = 770;

/// Rewrites `compound` in place for a client speaking `protocol`.
pub fn convert_nbt_for_protocol(compound: &mut NbtCompound, protocol: i32) {
    if protocol < PROTOCOL_1_21_5 {
        expand_equipment(compound);
    }
    if protocol < PROTOCOL_1_20_5 {
        convert_compound(compound, protocol, false);
    }
}

/// Copies 1.21.5+ `equipment` entries into `ArmorItems` and `HandItems` lists when absent.
fn expand_equipment(compound: &mut NbtCompound) {
    if let Some(equipment) = compound.get_compound("equipment").cloned() {
        if !compound.has("ArmorItems") {
            let armor = ["feet", "legs", "chest", "head"]
                .into_iter()
                .map(|slot| {
                    NbtTag::Compound(equipment.get_compound(slot).cloned().unwrap_or_default())
                })
                .collect();
            compound.put_list("ArmorItems", armor);
        }
        if !compound.has("HandItems") {
            let hands = ["mainhand", "offhand"]
                .into_iter()
                .map(|slot| {
                    NbtTag::Compound(equipment.get_compound(slot).cloned().unwrap_or_default())
                })
                .collect();
            compound.put_list("HandItems", hands);
        }
    }

    for tag in compound.child_tags.values_mut() {
        expand_equipment_in_tag(tag);
    }
}

fn expand_equipment_in_tag(tag: &mut NbtTag) {
    match tag {
        NbtTag::Compound(nested) => expand_equipment(nested),
        NbtTag::List(list) => {
            for item in list {
                expand_equipment_in_tag(item);
            }
        }
        _ => {}
    }
}

fn convert_compound(compound: &mut NbtCompound, protocol: i32, allow_omitted_count: bool) {
    // Merchant recipes may omit `count` on `buy`/`buyB` items in 1.20.5+.
    if let Some(NbtTag::Compound(offers)) = compound.child_tags.get_mut("Offers")
        && let Some(NbtTag::List(recipes)) = offers.child_tags.get_mut("Recipes")
    {
        for recipe_tag in recipes {
            if let NbtTag::Compound(recipe) = recipe_tag {
                for key in ["buy", "buyB", "sell"] {
                    if let Some(NbtTag::Compound(item)) = recipe.child_tags.get_mut(key) {
                        convert_compound(item, protocol, true);
                    }
                }
            }
        }
    }

    let is_modern_item = compound.get_string("id").is_some()
        && (compound.get_int("count").is_some()
            || (allow_omitted_count
                && !compound.has("Count")
                && (compound.has("components") || compound.child_tags.len() <= 2)));

    if is_modern_item {
        convert_item_compound(compound, protocol);
        return;
    }

    for tag in compound.child_tags.values_mut() {
        convert_tag(tag, protocol);
    }
}

fn convert_tag(tag: &mut NbtTag, protocol: i32) {
    match tag {
        NbtTag::Compound(nested) => convert_compound(nested, protocol, false),
        NbtTag::List(list) => {
            for item in list {
                convert_tag(item, protocol);
            }
        }
        _ => {}
    }
}

fn convert_item_compound(compound: &mut NbtCompound, protocol: i32) {
    let raw_id = compound.get_string("id").unwrap_or_default().to_string();
    let mapped_id = rename_item_id(&raw_id, protocol);
    if mapped_id != raw_id {
        compound.put_string("id", mapped_id.to_string());
    }

    let count = match compound.child_tags.remove("count") {
        Some(NbtTag::Int(n)) => clamp_count(n),
        Some(other) => {
            compound.put("count", other);
            1
        }
        None => 1,
    };
    compound.put_byte("Count", count);

    let components = match compound.child_tags.remove("components") {
        Some(NbtTag::Compound(c)) => Some(c),
        _ => None,
    };

    if let Some(components) = components {
        let legacy_tag = convert_components(&components, mapped_id, protocol);
        if !legacy_tag.is_empty() {
            if let Some(NbtTag::Compound(existing)) = compound.child_tags.get_mut("tag") {
                existing.merge(&legacy_tag);
            } else {
                compound.put_compound("tag", legacy_tag);
            }
        }
    }

    // Recurse into any remaining nested compounds/lists (such as `tag`).
    for tag in compound.child_tags.values_mut() {
        convert_tag(tag, protocol);
    }
}

fn clamp_count(n: i32) -> i8 {
    let clamped = n.clamp(i32::from(i8::MIN), i32::from(i8::MAX));
    i8::try_from(clamped).unwrap_or(1)
}

fn rename_item_id(id: &str, protocol: i32) -> &str {
    match id {
        "minecraft:short_grass" if protocol < PROTOCOL_1_20_3 => "minecraft:grass",
        "minecraft:iron_chain" => "minecraft:chain",
        "minecraft:turtle_scute" => "minecraft:scute",
        _ => id,
    }
}

fn is_shulker_box_id(id: &str) -> bool {
    let name = id.strip_prefix("minecraft:").unwrap_or(id);
    name == "shulker_box" || name.ends_with("_shulker_box")
}

#[expect(clippy::too_many_lines)]
fn convert_components(components: &NbtCompound, item_id: &str, protocol: i32) -> NbtCompound {
    let mut tag = NbtCompound::new();
    let mut display = NbtCompound::new();

    if let Some(NbtTag::Compound(custom_data)) = components.get("minecraft:custom_data") {
        tag.merge(custom_data);
    }

    if let Some(damage) = components.get_numeric_int("minecraft:damage") {
        tag.put_int("Damage", damage);
    }

    if let Some(custom_name) = components.get("minecraft:custom_name") {
        display.put_string("Name", text_component_to_json(custom_name));
    }

    if let Some(lore) = components.get_list("minecraft:lore") {
        let converted: Vec<NbtTag> = lore
            .iter()
            .map(|entry| NbtTag::String(text_component_to_json(entry).into()))
            .collect();
        display.put_list("Lore", converted);
    }

    if let Some(enchants) = components.get_compound("minecraft:enchantments") {
        let list = convert_enchantments(enchants);
        if !list.is_empty() {
            tag.put_list("Enchantments", list);
        }
    }

    if let Some(stored) = components.get_compound("minecraft:stored_enchantments") {
        let list = convert_enchantments(stored);
        if !list.is_empty() {
            tag.put_list("StoredEnchantments", list);
        }
    }

    if components.has("minecraft:unbreakable") {
        tag.put_byte("Unbreakable", 1);
    }

    if let Some(cost) = components.get_numeric_int("minecraft:repair_cost") {
        tag.put_int("RepairCost", cost);
    }

    if let Some(cmd_tag) = components.get("minecraft:custom_model_data")
        && let Some(value) = extract_custom_model_data(cmd_tag)
    {
        tag.put_int("CustomModelData", value);
    }

    if let Some(dyed) = components.get("minecraft:dyed_color") {
        let color = match dyed {
            NbtTag::Int(rgb) => Some(*rgb),
            NbtTag::Compound(c) => c.get_numeric_int("rgb"),
            _ => None,
        };
        if let Some(rgb) = color {
            display.put_int("color", rgb);
        }
    }

    if let Some(potion) = components
        .get_compound("minecraft:potion_contents")
        .and_then(|c| c.get_string("potion"))
    {
        tag.put_string("Potion", potion.to_string());
    }

    if let Some(container) = components.get_list("minecraft:container") {
        let mut items = Vec::with_capacity(container.len());
        for entry in container {
            if let NbtTag::Compound(slot_entry) = entry
                && let Some(slot) = slot_entry.get_numeric_int("slot")
                && let Some(mut item) = slot_entry.get_compound("item").cloned()
            {
                convert_compound(&mut item, protocol, true);
                let slot_byte =
                    i8::try_from(slot.clamp(i32::from(i8::MIN), i32::from(i8::MAX))).unwrap_or(0);
                item.put_byte("Slot", slot_byte);
                items.push(NbtTag::Compound(item));
            }
        }
        let mut be_tag = NbtCompound::new();
        if is_shulker_box_id(item_id) {
            be_tag.put_string("id", "minecraft:shulker_box".to_string());
        }
        be_tag.put_list("Items", items);
        tag.put_compound("BlockEntityTag", be_tag);
    }

    if let Some(bundle) = components.get_list("minecraft:bundle_contents") {
        let mut items = Vec::with_capacity(bundle.len());
        for entry in bundle {
            if let NbtTag::Compound(mut item) = entry.clone() {
                convert_compound(&mut item, protocol, true);
                items.push(NbtTag::Compound(item));
            }
        }
        tag.put_list("Items", items);
    }

    if !display.is_empty() {
        if let Some(NbtTag::Compound(existing_display)) = tag.child_tags.get_mut("display") {
            existing_display.merge(&display);
        } else {
            tag.put_compound("display", display);
        }
    }

    tag
}

fn convert_enchantments(compound: &NbtCompound) -> Vec<NbtTag> {
    let levels = compound.get_compound("levels").unwrap_or(compound);
    let mut entries = Vec::with_capacity(levels.child_tags.len());
    for (id, level_tag) in &levels.child_tags {
        if let Some(lvl) = level_tag.as_numeric_short() {
            let mut entry = NbtCompound::new();
            entry.put_string("id", id.to_string());
            entry.put_short("lvl", lvl);
            entries.push(NbtTag::Compound(entry));
        }
    }
    entries
}

fn extract_custom_model_data(tag: &NbtTag) -> Option<i32> {
    match tag {
        NbtTag::Int(n) => Some(*n),
        NbtTag::Compound(c) => c
            .get_list("floats")
            .and_then(|list| list.first())
            .and_then(NbtTag::as_numeric_float)
            .filter(|f| f.is_finite())
            .map(|f| {
                #[expect(clippy::cast_possible_truncation)]
                let rounded = f.clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i32;
                rounded
            }),
        _ => None,
    }
}

fn text_component_to_json(tag: &NbtTag) -> String {
    match tag {
        NbtTag::String(s) => {
            serde_json::to_string(s.as_ref()).unwrap_or_else(|_| "\"\"".to_string())
        }
        _ => serde_json::to_string(&nbt_to_json_value(tag)).unwrap_or_else(|_| "\"\"".to_string()),
    }
}

fn nbt_to_json_value(tag: &NbtTag) -> serde_json::Value {
    match tag {
        NbtTag::End => serde_json::Value::Null,
        NbtTag::Byte(b) => serde_json::Value::Bool(*b != 0),
        NbtTag::Short(n) => serde_json::Value::from(*n),
        NbtTag::Int(n) => serde_json::Value::from(*n),
        NbtTag::Long(n) => serde_json::Value::from(*n),
        NbtTag::Float(n) => serde_json::Number::from_f64(f64::from(*n))
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        NbtTag::Double(n) => serde_json::Number::from_f64(*n)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        NbtTag::ByteArray(arr) => {
            serde_json::Value::Array(arr.iter().map(|b| serde_json::Value::from(*b)).collect())
        }
        NbtTag::String(s) => serde_json::Value::String(s.to_string()),
        NbtTag::List(list) => {
            serde_json::Value::Array(list.iter().map(nbt_to_json_value).collect())
        }
        NbtTag::Compound(c) => {
            let mut map = serde_json::Map::with_capacity(c.child_tags.len());
            for (k, v) in &c.child_tags {
                map.insert(k.to_string(), nbt_to_json_value(v));
            }
            serde_json::Value::Object(map)
        }
        NbtTag::IntArray(arr) => {
            serde_json::Value::Array(arr.iter().map(|n| serde_json::Value::from(*n)).collect())
        }
        NbtTag::LongArray(arr) => {
            serde_json::Value::Array(arr.iter().map(|n| serde_json::Value::from(*n)).collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_damage_enchantments_and_name() {
        let mut sword = NbtCompound::new();
        sword.put_string("id", "minecraft:diamond_sword".to_string());
        sword.put_int("count", 1);

        let mut components = NbtCompound::new();
        components.put_int("minecraft:damage", 42);
        components.put_string("minecraft:custom_name", "Excalibur".to_string());
        components.put_list(
            "minecraft:lore",
            vec![NbtTag::Compound({
                let mut line = NbtCompound::new();
                line.put_string("text", "Sharp".to_string());
                line.put_bool("italic", false);
                line
            })],
        );

        let mut levels = NbtCompound::new();
        levels.put_int("minecraft:sharpness", 5);
        let mut enchants = NbtCompound::new();
        enchants.put_compound("levels", levels);
        components.put_compound("minecraft:enchantments", enchants);
        components.put_compound("minecraft:unbreakable", NbtCompound::new());
        components.put_int("minecraft:repair_cost", 3);

        sword.put_compound("components", components);

        convert_nbt_for_protocol(&mut sword, 763);

        assert_eq!(sword.get_byte("Count"), Some(1));
        assert!(sword.get("count").is_none());
        assert!(sword.get("components").is_none());

        let tag = sword.get_compound("tag").unwrap();
        assert_eq!(tag.get_int("Damage"), Some(42));
        assert_eq!(tag.get_byte("Unbreakable"), Some(1));
        assert_eq!(tag.get_int("RepairCost"), Some(3));

        let display = tag.get_compound("display").unwrap();
        assert_eq!(display.get_string("Name"), Some("\"Excalibur\""));
        let lore = display.get_list("Lore").unwrap();
        assert_eq!(lore.len(), 1);
        let lore_json: serde_json::Value =
            serde_json::from_str(lore[0].extract_string().unwrap()).unwrap();
        assert_eq!(lore_json["text"], "Sharp");
        assert_eq!(lore_json["italic"], false);

        let converted_enchants = tag.get_list("Enchantments").unwrap();
        assert_eq!(converted_enchants.len(), 1);
        let first = converted_enchants[0].extract_compound().unwrap();
        assert_eq!(first.get_string("id"), Some("minecraft:sharpness"));
        assert_eq!(first.get_short("lvl"), Some(5));
    }

    #[test]
    fn converts_shulker_box_inside_chest_and_item_renames() {
        let mut inner_item = NbtCompound::new();
        inner_item.put_string("id", "minecraft:short_grass".to_string());
        inner_item.put_int("count", 16);

        let mut container_entry = NbtCompound::new();
        container_entry.put_int("slot", 2);
        container_entry.put_compound("item", inner_item);

        let mut shulker_components = NbtCompound::new();
        shulker_components.put_list(
            "minecraft:container",
            vec![NbtTag::Compound(container_entry)],
        );

        let mut shulker = NbtCompound::new();
        shulker.put_string("id", "minecraft:blue_shulker_box".to_string());
        shulker.put_int("count", 1);
        shulker.put_byte("Slot", 0);
        shulker.put_compound("components", shulker_components);

        let mut chain = NbtCompound::new();
        chain.put_string("id", "minecraft:iron_chain".to_string());
        chain.put_int("count", 8);
        chain.put_byte("Slot", 1);

        let mut scute = NbtCompound::new();
        scute.put_string("id", "minecraft:turtle_scute".to_string());
        scute.put_int("count", 4);
        scute.put_byte("Slot", 2);

        let mut chest = NbtCompound::new();
        chest.put_string("id", "minecraft:chest".to_string());
        chest.put_list(
            "Items",
            vec![
                NbtTag::Compound(shulker),
                NbtTag::Compound(chain),
                NbtTag::Compound(scute),
            ],
        );

        convert_nbt_for_protocol(&mut chest, 763);

        let items = chest.get_list("Items").unwrap();
        let shulker_out = items[0].extract_compound().unwrap();
        assert_eq!(shulker_out.get_byte("Count"), Some(1));
        let be_tag = shulker_out
            .get_compound("tag")
            .unwrap()
            .get_compound("BlockEntityTag")
            .unwrap();
        assert_eq!(be_tag.get_string("id"), Some("minecraft:shulker_box"));
        let inner = be_tag.get_list("Items").unwrap()[0]
            .extract_compound()
            .unwrap();
        assert_eq!(inner.get_string("id"), Some("minecraft:grass"));
        assert_eq!(inner.get_byte("Count"), Some(16));
        assert_eq!(inner.get_byte("Slot"), Some(2));

        assert_eq!(
            items[1].extract_compound().unwrap().get_string("id"),
            Some("minecraft:chain")
        );
        assert_eq!(
            items[2].extract_compound().unwrap().get_string("id"),
            Some("minecraft:scute")
        );
    }

    #[test]
    fn converts_villager_offers_with_omitted_buy_count() {
        let mut buy = NbtCompound::new();
        buy.put_string("id", "minecraft:emerald".to_string());

        let mut sell = NbtCompound::new();
        sell.put_string("id", "minecraft:enchanted_book".to_string());
        sell.put_int("count", 1);
        let mut stored = NbtCompound::new();
        stored.put_int("minecraft:mending", 1);
        let mut sell_comp = NbtCompound::new();
        sell_comp.put_compound("minecraft:stored_enchantments", stored);
        sell.put_compound("components", sell_comp);

        let mut recipe = NbtCompound::new();
        recipe.put_compound("buy", buy);
        recipe.put_compound("sell", sell);

        let mut offers = NbtCompound::new();
        offers.put_list("Recipes", vec![NbtTag::Compound(recipe)]);

        let mut villager = NbtCompound::new();
        villager.put_compound("Offers", offers);

        convert_nbt_for_protocol(&mut villager, 765);

        let out_recipe = villager
            .get_compound("Offers")
            .unwrap()
            .get_list("Recipes")
            .unwrap()[0]
            .extract_compound()
            .unwrap();
        let out_buy = out_recipe.get_compound("buy").unwrap();
        assert_eq!(out_buy.get_string("id"), Some("minecraft:emerald"));
        assert_eq!(out_buy.get_byte("Count"), Some(1));

        let out_sell = out_recipe.get_compound("sell").unwrap();
        let stored_list = out_sell
            .get_compound("tag")
            .unwrap()
            .get_list("StoredEnchantments")
            .unwrap();
        assert_eq!(stored_list.len(), 1);
        assert_eq!(
            stored_list[0].extract_compound().unwrap().get_string("id"),
            Some("minecraft:mending")
        );
    }

    #[test]
    fn expands_equipment_for_pre_1_21_5_clients() {
        let mut helmet = NbtCompound::new();
        helmet.put_string("id", "minecraft:iron_helmet".to_string());
        helmet.put_int("count", 1);

        let mut mainhand = NbtCompound::new();
        mainhand.put_string("id", "minecraft:bow".to_string());
        mainhand.put_int("count", 1);

        let mut equipment = NbtCompound::new();
        equipment.put_compound("head", helmet);
        equipment.put_compound("mainhand", mainhand);

        let mut skeleton = NbtCompound::new();
        skeleton.put_compound("equipment", equipment);

        // 1.20.4 client (< 766 and < 770): expands equipment and converts items.
        let mut old_skeleton = skeleton.clone();
        convert_nbt_for_protocol(&mut old_skeleton, 765);
        let armor = old_skeleton.get_list("ArmorItems").unwrap();
        assert_eq!(armor.len(), 4);
        assert!(armor[0].extract_compound().unwrap().is_empty());
        assert_eq!(
            armor[3].extract_compound().unwrap().get_byte("Count"),
            Some(1)
        );
        let hands = old_skeleton.get_list("HandItems").unwrap();
        assert_eq!(hands.len(), 2);
        assert_eq!(
            hands[0].extract_compound().unwrap().get_string("id"),
            Some("minecraft:bow")
        );
        assert!(hands[1].extract_compound().unwrap().is_empty());

        // 1.21.4 client (769): expands equipment without rewriting component items.
        let mut mid_skeleton = skeleton;
        convert_nbt_for_protocol(&mut mid_skeleton, 769);
        let mid_armor = mid_skeleton.get_list("ArmorItems").unwrap();
        assert_eq!(
            mid_armor[3].extract_compound().unwrap().get_int("count"),
            Some(1)
        );
    }
}
