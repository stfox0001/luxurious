//! Storage and convenience methods for NBT compound tags.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

use crate::deserializer::NbtReadHelper;
use crate::serializer::NbtWriteHelper;
use crate::tag::NbtTag;
use crate::{END_ID, Error, Nbt};
use std::collections::hash_map::IntoIter;
use std::io::ErrorKind;

#[macro_export]
/// Creates an [`NbtTag::Compound`](crate::tag::NbtTag::Compound) from key-value pairs.
///
/// The macro also accepts an empty invocation to create an empty compound tag.
macro_rules! nbt_compound_tag {
    { $($key:literal : $tag:expr),+ $(,)* } => {
        {
            let mut compound = NbtCompound::new();
            $( compound.put($key, $tag); )+
            NbtTag::Compound(compound)
        }
    };
    // For empty compounds
    {} => {
        NbtTag::Compound(NbtCompound::new())
    };
}

thread_local! {
    /// The compound whose reads are noted by [`NbtCompound::unread_by`]. Only compared, never followed.
    static WATCHED: Cell<*const NbtCompound> = const { Cell::new(std::ptr::null()) };
    static READ_NAMES: RefCell<HashSet<Box<str>>> = RefCell::default();
}

/// Represents a Compound NBT tag, effectively a hash map.
///
/// Internally, this uses a `HashMap<String, NbtTag>`, which does not preserve insertion order,
/// just like Minecraft: Java Edition, but it does mean lookups are O(1).
///
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NbtCompound {
    /// Tags in the compound, indexed by their names.
    pub child_tags: HashMap<Box<str>, NbtTag>,
}

impl NbtCompound {
    /// Creates an empty compound.
    #[must_use]
    pub fn new() -> Self {
        Self {
            child_tags: HashMap::new(),
        }
    }

    /// Advances a reader past a compound's payload without allocating its tags.
    pub fn skip_content<'a, R: NbtReadHelper<'a>>(reader: &mut R) -> Result<(), Error> {
        Self::skip_content_depth(reader, 0)
    }

    /// Advances a reader past a compound's payload with depth tracking.
    pub fn skip_content_depth<'a, R: NbtReadHelper<'a>>(
        reader: &mut R,
        depth: usize,
    ) -> Result<(), Error> {
        if depth > crate::MAX_NBT_DEPTH {
            return Err(Error::MaxDepthExceeded);
        }

        loop {
            let tag_id = match reader.get_u8() {
                Ok(id) => id,
                Err(Error::Incomplete(e)) if e.kind() == ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e),
            };

            if tag_id == END_ID {
                break;
            }

            reader.skip_string()?;

            // Skip Value
            NbtTag::skip_data_depth(reader, tag_id, depth + 1)?;
        }

        Ok(())
    }

    /// Deserializes a compound payload, starting after the compound's name.
    pub fn deserialize_content<'a, R: NbtReadHelper<'a>>(reader: &mut R) -> Result<Self, Error> {
        Self::deserialize_content_depth(reader, 0)
    }

    /// Deserializes a compound payload inside `depth` lists and compounds.
    pub fn deserialize_content_depth<'a, R: NbtReadHelper<'a>>(
        reader: &mut R,
        depth: usize,
    ) -> Result<Self, Error> {
        match NbtTag::deserialize_nested(reader, None, depth)? {
            NbtTag::Compound(compound) => Ok(compound),
            _ => Ok(Self::new()),
        }
    }

    /// Serializes the compound's entries followed by an end tag.
    pub fn serialize_content<W: NbtWriteHelper>(self, w: &mut W) -> Result<(), Error> {
        for (name, tag) in self.child_tags {
            w.write_u8(tag.get_type_id())?;
            w.write_string(&name)?;
            tag.serialize_data(w)?;
        }
        w.write_u8(END_ID)?;
        Ok(())
    }

    /// Returns `true` when the compound contains no child tags.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.child_tags.is_empty()
    }

    /// Inserts or replaces a tag for `name`.
    pub fn put(&mut self, name: &str, value: impl Into<NbtTag>) {
        self.child_tags.insert(name.into(), value.into());
    }

    /// Inserts a string tag when `name` is not already present.
    pub fn put_string(&mut self, name: &str, value: String) {
        self.put(name, NbtTag::String(value.into()));
    }

    /// Inserts a list tag when `name` is not already present.
    pub fn put_list(&mut self, name: &str, value: Vec<NbtTag>) {
        self.put(name, NbtTag::List(value));
    }

    /// Inserts a byte tag when `name` is not already present.
    pub fn put_byte(&mut self, name: &str, value: i8) {
        self.put(name, NbtTag::Byte(value));
    }

    /// Inserts a boolean encoded as a byte tag when `name` is not already present.
    pub fn put_bool(&mut self, name: &str, value: bool) {
        self.put(name, NbtTag::Byte(i8::from(value)));
    }

    /// Inserts a short tag when `name` is not already present.
    pub fn put_short(&mut self, name: &str, value: i16) {
        self.put(name, NbtTag::Short(value));
    }

    /// Inserts an integer tag when `name` is not already present.
    pub fn put_int(&mut self, name: &str, value: i32) {
        self.put(name, NbtTag::Int(value));
    }
    /// Inserts a long tag when `name` is not already present.
    pub fn put_long(&mut self, name: &str, value: i64) {
        self.put(name, NbtTag::Long(value));
    }

    /// Inserts a float tag when `name` is not already present.
    pub fn put_float(&mut self, name: &str, value: f32) {
        self.put(name, NbtTag::Float(value));
    }

    /// Inserts a double tag when `name` is not already present.
    pub fn put_double(&mut self, name: &str, value: f64) {
        self.put(name, NbtTag::Double(value));
    }

    /// Inserts a compound tag when `name` is not already present.
    pub fn put_compound(&mut self, name: &str, value: Self) {
        self.put(name, NbtTag::Compound(value));
    }

    /// Stores a UUID as a 4-element int array, most significant bits first
    /// (the vanilla `UUID` layout).
    pub fn put_uuid(&mut self, name: &str, value: Uuid) {
        self.put(name, NbtTag::uuid(value));
    }

    /// Copies `other`'s tags into this compound, merging nested compounds (vanilla `CompoundTag.merge`).
    pub fn merge(&mut self, other: &Self) {
        for (name, tag) in &other.child_tags {
            match (tag, self.child_tags.get_mut(name)) {
                (NbtTag::Compound(from), Some(NbtTag::Compound(into))) => into.merge(from),
                _ => {
                    self.child_tags.insert(name.clone(), tag.clone());
                }
            }
        }
    }

    /// Returns the named byte value, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_byte(&self, name: &str) -> Option<i8> {
        self.get(name).and_then(super::tag::NbtTag::extract_byte)
    }

    /// Returns the named tag.
    #[inline]
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&NbtTag> {
        self.note_read(name);
        self.child_tags.get(name)
    }

    /// A tag of a form that `extract` does not know does not count as read.
    fn get_as<'a, T>(
        &'a self,
        name: &str,
        extract: impl FnOnce(&'a NbtTag) -> Option<T>,
    ) -> Option<T> {
        let value = extract(self.child_tags.get(name)?)?;
        self.note_read(name);
        Some(value)
    }

    fn note_read(&self, name: &str) {
        if std::ptr::eq(WATCHED.get(), self) {
            READ_NAMES.with_borrow_mut(|names| names.insert(name.into()));
        }
    }

    /// Runs `read` and returns the tags of this compound it did not ask for by name and type.
    /// Tags of nested compounds are not looked at.
    pub fn unread_by<R>(&self, read: impl FnOnce() -> R) -> (R, Self) {
        let outer = (WATCHED.replace(self), READ_NAMES.take());
        let result = read();
        let names = READ_NAMES.replace(outer.1);
        WATCHED.set(outer.0);
        let child_tags = self
            .child_tags
            .iter()
            .filter(|(name, _)| !names.contains(&**name))
            .map(|(name, tag)| (name.clone(), tag.clone()))
            .collect();
        (result, Self { child_tags })
    }

    /// Returns whether the compound contains `name`.
    #[inline]
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.note_read(name);
        self.child_tags.contains_key(name)
    }

    /// Returns the named short value, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_short(&self, name: &str) -> Option<i16> {
        self.get_as(name, NbtTag::extract_short)
    }

    /// Returns any named numeric value as a short
    #[must_use]
    pub fn get_numeric_short(&self, name: &str) -> Option<i16> {
        self.get_as(name, NbtTag::as_numeric_short)
    }

    /// Returns any named numeric value as an int
    #[must_use]
    pub fn get_numeric_int(&self, name: &str) -> Option<i32> {
        self.get_as(name, NbtTag::as_numeric_int)
    }

    /// Returns the named integer value, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_int(&self, name: &str) -> Option<i32> {
        self.get_as(name, NbtTag::extract_int)
    }

    /// Returns the named long value, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_long(&self, name: &str) -> Option<i64> {
        self.get_as(name, NbtTag::extract_long)
    }

    /// Returns the named float value, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_float(&self, name: &str) -> Option<f32> {
        self.get_as(name, NbtTag::extract_float)
    }

    /// Returns any named numeric value as a float
    #[must_use]
    pub fn get_numeric_float(&self, name: &str) -> Option<f32> {
        self.get_as(name, NbtTag::as_numeric_float)
    }

    /// Returns any named numeric value as a double
    #[must_use]
    pub fn get_numeric_double(&self, name: &str) -> Option<f64> {
        self.get_as(name, NbtTag::as_numeric_double)
    }

    /// Returns the named double value, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_double(&self, name: &str) -> Option<f64> {
        self.get_as(name, NbtTag::extract_double)
    }

    /// Returns the named byte as a boolean, where zero is `false`.
    #[must_use]
    pub fn get_bool(&self, name: &str) -> Option<bool> {
        self.get_as(name, NbtTag::extract_bool)
    }

    /// Returns the named string, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_string(&self, name: &str) -> Option<&str> {
        self.get_as(name, |tag| tag.extract_string())
    }

    /// Returns the named list, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_list(&self, name: &str) -> Option<&[NbtTag]> {
        self.get_as(name, |tag| tag.extract_list())
    }

    /// Returns the named compound, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_compound(&self, name: &str) -> Option<&Self> {
        self.get_as(name, |tag| tag.extract_compound())
    }

    /// Returns the named byte array, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_byte_array(&self, name: &str) -> Option<&[i8]> {
        self.get_as(name, |tag| tag.extract_byte_array())
    }

    /// Returns the named integer array, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_int_array(&self, name: &str) -> Option<&[i32]> {
        self.get_as(name, |tag| tag.extract_int_array())
    }

    /// Returns the named long array, or `None` if the tag is absent or has another type.
    #[must_use]
    pub fn get_long_array(&self, name: &str) -> Option<&[i64]> {
        self.get_as(name, |tag| tag.extract_long_array())
    }

    /// Reads a UUID stored as a 4-element int array, most significant bits
    /// first (the vanilla `UUID` layout written by [`Self::put_uuid`]).
    #[must_use]
    pub fn get_uuid(&self, name: &str) -> Option<Uuid> {
        self.get_as(name, NbtTag::extract_uuid)
    }
}

impl From<Nbt> for NbtCompound {
    fn from(value: Nbt) -> Self {
        value.root_tag
    }
}

impl FromIterator<(String, NbtTag)> for NbtCompound {
    fn from_iter<T: IntoIterator<Item = (String, NbtTag)>>(iter: T) -> Self {
        let mut compound = Self::new();
        for (key, value) in iter {
            compound.put(&key, value);
        }
        compound
    }
}

impl FromIterator<(Box<str>, NbtTag)> for NbtCompound {
    fn from_iter<T: IntoIterator<Item = (Box<str>, NbtTag)>>(iter: T) -> Self {
        let mut compound = Self::new();
        for (key, value) in iter {
            compound.child_tags.insert(key, value);
        }
        compound
    }
}

impl IntoIterator for NbtCompound {
    type Item = (Box<str>, NbtTag);
    type IntoIter = IntoIter<Box<str>, NbtTag>;

    fn into_iter(self) -> Self::IntoIter {
        self.child_tags.into_iter()
    }
}

impl Extend<(String, NbtTag)> for NbtCompound {
    fn extend<T: IntoIterator<Item = (String, NbtTag)>>(&mut self, iter: T) {
        for (key, value) in iter {
            self.put(&key, value);
        }
    }
}

impl Extend<(Box<str>, NbtTag)> for NbtCompound {
    fn extend<T: IntoIterator<Item = (Box<str>, NbtTag)>>(&mut self, iter: T) {
        self.child_tags.extend(iter);
    }
}

// Rust's AsRef is currently not reflexive so we need to implement it manually
impl AsRef<Self> for NbtCompound {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl From<NbtCompound> for NbtTag {
    fn from(value: NbtCompound) -> Self {
        Self::Compound(value)
    }
}

#[cfg(test)]
mod tests {
    use super::NbtCompound;
    use uuid::Uuid;

    #[test]
    fn tags_nothing_asked_for_are_unread() {
        let mut inner = NbtCompound::new();
        inner.put_int("deep", 1);
        let mut nbt = NbtCompound::new();
        nbt.put_int("read", 1);
        nbt.put_int("asked", 2);
        nbt.put_int("unknown", 3);
        nbt.put_int("other_form", 5);
        nbt.put_int("read_by_inner", 4);
        nbt.put_compound("inner", inner.clone());
        let ((), unread) = nbt.unread_by(|| {
            assert_eq!(nbt.get_int("read"), Some(1));
            assert_eq!(nbt.get_string("other_form"), None);
            let (_, unread) = inner.unread_by(|| nbt.get_int("read_by_inner"));
            assert!(unread.has("deep"));
            assert!(nbt.has("asked") && nbt.get("inner").is_some());
        });
        assert!(unread.has("unknown") && unread.has("other_form"));
        assert!(!unread.has("read") && !unread.has("asked"));
        assert!(!unread.has("inner"));
        assert_eq!(nbt.unread_by(|| ()).1, nbt);
    }

    #[test]
    fn uuid_int_array_round_trip() {
        let original = Uuid::from_u128(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);
        let mut nbt = NbtCompound::new();
        nbt.put_uuid("UUID", original);
        assert_eq!(nbt.get_uuid("UUID"), Some(original));

        // Missing or malformed entries fall back to None.
        assert_eq!(nbt.get_uuid("missing"), None);
        let mut short = NbtCompound::new();
        short.put("UUID", crate::tag::NbtTag::IntArray(vec![1, 2, 3]));
        assert_eq!(short.get_uuid("UUID"), None);
    }
}
