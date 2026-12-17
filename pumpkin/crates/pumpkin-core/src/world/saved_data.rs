//! Helpers to read and update the entries of vanilla's saved data files.
//!
//! An update writes a field only if it does not already read as the new value. So a saved value
//! stays as it is when this server does not know all of it, such as a text component of a type
//! it lacks, and like in vanilla's codecs an optional field with its default is left out.

use pumpkin_data::packet::CURRENT_MC_VERSION;
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_util::text::TextComponent;

/// Updates a field. It is removed if `write` returns `None`.
pub fn update_field<T: PartialEq>(
    entry: &mut NbtCompound,
    field: &str,
    value: &T,
    read: impl FnOnce(Option<&NbtTag>) -> T,
    write: impl FnOnce(&T) -> Option<NbtTag>,
) {
    if read(entry.get(field)) == *value {
        return;
    }
    match write(value) {
        Some(tag) => entry.put(field, tag),
        None => {
            entry.child_tags.remove(field);
        }
    }
}

pub fn update_bool(entry: &mut NbtCompound, field: &str, value: bool, default: bool) {
    if entry.get_bool(field).unwrap_or(default) != value {
        entry.put_bool(field, value);
    }
}

pub fn update_int(entry: &mut NbtCompound, field: &str, value: i32, default: i32) {
    if entry.get_int(field).unwrap_or(default) != value {
        entry.put_int(field, value);
    }
}

pub fn read_text(tag: Option<&NbtTag>) -> Option<TextComponent> {
    tag.map(TextComponent::from_nbt)
}

pub fn update_text(entry: &mut NbtCompound, field: &str, text: &TextComponent) {
    update_optional_text(entry, field, Some(text));
}

pub fn update_optional_text(entry: &mut NbtCompound, field: &str, text: Option<&TextComponent>) {
    update_field(entry, field, &text.cloned(), read_text, |text| {
        let text = text.as_ref()?;
        Some(text.to_nbt_tag_for_version(&CURRENT_MC_VERSION))
    });
}

/// An enum that is saved by name.
pub trait SavedName: Copy + PartialEq + 'static {
    const DEFAULT: Self;
    const NAMES: &'static [(&'static str, Self)];

    fn read(tag: Option<&NbtTag>) -> Self {
        tag.and_then(NbtTag::extract_string)
            .and_then(|name| Self::NAMES.iter().find(|(known, _)| *known == name))
            .map_or(Self::DEFAULT, |(_, value)| *value)
    }

    fn update(self, entry: &mut NbtCompound, field: &str) {
        update_field(entry, field, &self, Self::read, |value| {
            let (name, _) = Self::NAMES.iter().find(|(_, named)| named == value)?;
            Some((*name).into())
        });
    }
}
