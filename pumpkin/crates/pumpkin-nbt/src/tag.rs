//! The in-memory representation of individual NBT tags.

use std::io::ErrorKind;

use compound::NbtCompound;
use deserializer::NbtReadHelper;
use serializer::NbtWriteHelper;
use uuid::Uuid;

use crate::{
    BYTE_ARRAY_ID, BYTE_ID, COMPOUND_ID, DOUBLE_ID, END_ID, Error, FLOAT_ID, INT_ARRAY_ID, INT_ID,
    LIST_ID, LONG_ARRAY_ID, LONG_ID, SHORT_ID, STRING_ID, compound, deserializer, serializer,
};

/// A value represented by one of the tag types defined by the NBT format.
#[derive(Clone, Debug, PartialEq)]
#[repr(u8)]
pub enum NbtTag {
    /// Marks the end of a compound.
    End = END_ID,
    /// An 8-bit signed integer.
    Byte(i8) = BYTE_ID,
    /// A 16-bit signed integer.
    Short(i16) = SHORT_ID,
    /// A 32-bit signed integer.
    Int(i32) = INT_ID,
    /// A 64-bit signed integer.
    Long(i64) = LONG_ID,
    /// A 32-bit floating-point number.
    Float(f32) = FLOAT_ID,
    /// A 64-bit floating-point number.
    Double(f64) = DOUBLE_ID,
    /// An array of 8-bit signed integers.
    ByteArray(Box<[i8]>) = BYTE_ARRAY_ID,
    /// A string.
    String(Box<str>) = STRING_ID,
    /// A sequence of tags.
    List(Vec<Self>) = LIST_ID,
    /// A map of named tags.
    Compound(NbtCompound) = COMPOUND_ID,
    /// An array of 32-bit signed integers.
    IntArray(Vec<i32>) = INT_ARRAY_ID,
    /// An array of 64-bit signed integers.
    LongArray(Vec<i64>) = LONG_ARRAY_ID,
}

impl NbtTag {
    /// Returns the numeric id associated with the data type.
    #[must_use]
    pub const fn get_type_id(&self) -> u8 {
        // SAFETY: Since Self is repr(u8), it is guaranteed to hold the discriminant in the first byte
        // See https://doc.rust-lang.org/reference/items/enumerations.html#pointer-casting
        unsafe { *std::ptr::from_ref::<Self>(self).cast::<u8>() }
    }

    /// Serializes the tag's type ID followed by its payload.
    pub fn serialize<W: NbtWriteHelper>(self, w: &mut W) -> serializer::Result<()> {
        w.write_u8(self.get_type_id())?;
        self.serialize_data(w)?;
        Ok(())
    }

    /// Gets the element type of [`NbtTag::List`] the provided `Vec`
    /// represents. If any elements in the `Vec` are found to be of
    /// different types, this returns [`COMPOUND_ID`].
    #[must_use]
    fn get_list_element_type_id(list: &[Self]) -> u8 {
        let mut element_id = END_ID;

        for tag in list {
            let id = tag.get_type_id();
            if element_id == END_ID {
                element_id = id;
            } else if element_id != id {
                return COMPOUND_ID;
            }
        }

        element_id
    }

    /// Tries to unwrap (flatten) a wrapped `NbtTag`. If there is a wrapped tag, it is returned.
    /// If no unwrap is possible, this returns the given tag.
    fn flatten(tag: Self) -> Self {
        if let Self::Compound(mut compound) = tag {
            // Try to get the wrapped tag, stored by "".
            if Self::is_wrapper_compound(&compound) {
                compound
                    .child_tags
                    .remove("")
                    .unwrap_or(Self::Compound(compound))
            } else {
                Self::Compound(compound)
            }
        } else {
            tag
        }
    }

    /// Returns whether an [`NbtCompound`] is a wrapper compound.
    ///
    /// A *wrapper compound* is a compound that stores exactly one
    /// key-value pair, an empty string key (`""`) and an `NbtTag`.
    fn is_wrapper_compound(compound: &NbtCompound) -> bool {
        compound.child_tags.len() == 1 && compound.child_tags.contains_key("")
    }

    /// Wraps the provided tag if needed with the provided element type of list
    /// the wrapped tag, if any, would be added to.
    fn wrap_tag_if_needed(element_type: u8, tag: Self) -> Self {
        if element_type == COMPOUND_ID {
            if let Self::Compound(compound) = &tag
                && !Self::is_wrapper_compound(compound)
            {
                tag
            } else {
                Self::wrap_tag(tag)
            }
        } else {
            tag
        }
    }

    fn wrap_tag(tag: Self) -> Self {
        let mut compound = NbtCompound::new();
        compound.put("", tag);
        Self::Compound(compound)
    }

    /// Serializes the tag payload without writing its type ID. Nested lists and compounds are
    /// written with a stack of their own: commands can nest them deeper than a thread's stack has
    /// room for in recursion.
    pub fn serialize_data<W: NbtWriteHelper>(self, w: &mut W) -> serializer::Result<()> {
        enum Open {
            List(std::vec::IntoIter<NbtTag>, u8),
            Compound(std::collections::hash_map::IntoIter<Box<str>, NbtTag>),
        }
        let mut open = Vec::new();
        let mut next = Some(self);
        loop {
            match next.take() {
                Some(Self::List(list)) => {
                    let len = list.len();
                    if len > i32::MAX as usize {
                        return Err(Error::LargeLength(len));
                    }
                    let list_element_id = Self::get_list_element_type_id(&list);
                    w.write_u8(list_element_id)?;
                    w.write_i32(len as i32)?;
                    open.push(Open::List(list.into_iter(), list_element_id));
                }
                Some(Self::Compound(compound)) => {
                    open.push(Open::Compound(compound.child_tags.into_iter()));
                }
                Some(tag) => tag.serialize_flat_data(w)?,
                None => {}
            }
            match open.last_mut() {
                None => return Ok(()),
                Some(Open::List(tags, list_element_id)) => {
                    // Since tags in the same list tag must have the same type,
                    // we need to handle those of different tag types by
                    // wrapping them in `NbtCompound`s if needed.
                    next = tags
                        .next()
                        .map(|tag| Self::wrap_tag_if_needed(*list_element_id, tag));
                    if next.is_none() {
                        open.pop();
                    }
                }
                Some(Open::Compound(tags)) => {
                    if let Some((name, tag)) = tags.next() {
                        w.write_u8(tag.get_type_id())?;
                        w.write_string(&name)?;
                        next = Some(tag);
                    } else {
                        w.write_u8(END_ID)?;
                        open.pop();
                    }
                }
            }
        }
    }

    /// Writes a payload that holds no other tags.
    fn serialize_flat_data<W: NbtWriteHelper>(self, w: &mut W) -> serializer::Result<()> {
        match self {
            Self::End | Self::List(_) | Self::Compound(_) => {}
            Self::Byte(byte) => w.write_i8(byte)?,
            Self::Short(short) => w.write_i16(short)?,
            Self::Int(int) => w.write_i32(int)?,
            Self::Long(long) => w.write_i64(long)?,
            Self::Float(float) => w.write_f32(float)?,
            Self::Double(double) => w.write_f64(double)?,
            Self::ByteArray(byte_array) => {
                let len = byte_array.len();
                if len > i32::MAX as usize {
                    return Err(Error::LargeLength(len));
                }

                w.write_i32(len as i32)?;
                // SAFETY: `i8` and `u8` have identical layouts, and the slice is only read.
                let bytes = unsafe {
                    std::slice::from_raw_parts(byte_array.as_ptr().cast::<u8>(), byte_array.len())
                };
                w.write_slice(bytes)?;
            }
            Self::String(string) => {
                w.write_string(&string)?;
            }
            Self::IntArray(int_array) => {
                let len = int_array.len();
                if len > i32::MAX as usize {
                    return Err(Error::LargeLength(len));
                }

                w.write_i32(len as i32)?;
                for int in int_array {
                    w.write_i32(int)?;
                }
            }
            Self::LongArray(long_array) => {
                let len = long_array.len();
                if len > i32::MAX as usize {
                    return Err(Error::LargeLength(len));
                }

                w.write_i32(len as i32)?;
                for long in long_array {
                    w.write_i64(long)?;
                }
            }
        }
        Ok(())
    }

    /// Deserializes a type ID and its following payload.
    pub fn deserialize<'a, R: NbtReadHelper<'a>>(reader: &mut R) -> Result<Self, Error> {
        let tag_id = reader.get_u8()?;
        Self::deserialize_data(reader, tag_id)
    }

    /// Advances a reader past the payload belonging to `tag_id`.
    pub fn skip_data<'a, R: NbtReadHelper<'a>>(reader: &mut R, tag_id: u8) -> Result<(), Error> {
        Self::skip_data_depth(reader, tag_id, 0)
    }

    /// Advances a reader past the payload belonging to `tag_id` with depth tracking.
    pub fn skip_data_depth<'a, R: NbtReadHelper<'a>>(
        reader: &mut R,
        tag_id: u8,
        depth: usize,
    ) -> Result<(), Error> {
        if depth > crate::MAX_NBT_DEPTH {
            return Err(Error::MaxDepthExceeded);
        }

        match tag_id {
            END_ID => Ok(()),
            BYTE_ID => reader.skip_i8(),
            SHORT_ID => reader.skip_i16(),
            INT_ID => reader.skip_i32(),
            LONG_ID => reader.skip_i64(),
            FLOAT_ID => reader.skip_f32(),
            DOUBLE_ID => reader.skip_f64(),
            BYTE_ARRAY_ID => {
                let len = reader.get_i32()?;
                if len < 0 {
                    return Err(Error::NegativeLength(len));
                }
                let len = len as usize;
                if len > reader.max_array_length() {
                    return Err(Error::LargeLength(len));
                }
                reader.skip_bytes(len as i64)
            }
            STRING_ID => reader.skip_string(),
            LIST_ID => {
                let tag_type_id = reader.get_u8()?;
                let len = reader.get_i32()?;
                if len < 0 {
                    return Err(Error::NegativeLength(len));
                }
                if tag_type_id == END_ID && len > 0 {
                    return Err(Error::InvalidListTag(tag_type_id));
                }

                let len = len as usize;
                if len > reader.max_array_length() {
                    return Err(Error::LargeLength(len));
                }

                for _ in 0..len {
                    Self::skip_data_depth(reader, tag_type_id, depth + 1)?;
                }

                Ok(())
            }
            COMPOUND_ID => NbtCompound::skip_content_depth(reader, depth + 1),
            INT_ARRAY_ID => {
                let len = reader.get_i32()?;
                if len < 0 {
                    return Err(Error::NegativeLength(len));
                }

                let len = len as usize;
                if len > reader.max_array_length() {
                    return Err(Error::LargeLength(len));
                }

                for _ in 0..len {
                    reader.skip_i32()?;
                }

                Ok(())
            }
            LONG_ARRAY_ID => {
                let len = reader.get_i32()?;
                if len < 0 {
                    return Err(Error::NegativeLength(len));
                }

                let len = len as usize;
                if len > reader.max_array_length() {
                    return Err(Error::LargeLength(len));
                }

                for _ in 0..len {
                    reader.skip_i64()?;
                }

                Ok(())
            }
            _ => Err(Error::UnknownTagId(tag_id)),
        }
    }

    /// Deserializes a payload whose type is identified by `tag_id`.
    pub fn deserialize_data<'a, R: NbtReadHelper<'a>>(
        reader: &mut R,
        tag_id: u8,
    ) -> Result<Self, Error> {
        Self::deserialize_data_depth(reader, tag_id, 0)
    }

    /// Deserializes a payload whose type is identified by `tag_id`. `depth` is the number of lists
    /// and compounds it is in; as in vanilla's `NbtAccounter`, at most 512 can be open.
    pub fn deserialize_data_depth<'a, R: NbtReadHelper<'a>>(
        reader: &mut R,
        tag_id: u8,
        depth: usize,
    ) -> Result<Self, Error> {
        Self::deserialize_nested(reader, Some(tag_id), depth)
    }

    /// Reads a payload, or with `None` the content of a compound. Nested lists and compounds are
    /// read with a stack of their own, which a thread's stack might not have room for.
    pub(crate) fn deserialize_nested<'a, R: NbtReadHelper<'a>>(
        reader: &mut R,
        tag_id: Option<u8>,
        depth: usize,
    ) -> Result<Self, Error> {
        enum Open {
            List {
                tags: Vec<NbtTag>,
                len: usize,
                element: u8,
            },
            Compound {
                compound: NbtCompound,
                name: Box<str>,
            },
        }
        let mut open = Vec::new();
        let mut next = tag_id.unwrap_or(COMPOUND_ID);
        loop {
            let mut value = match next {
                LIST_ID | COMPOUND_ID if depth + open.len() >= crate::MAX_NBT_DEPTH => {
                    return Err(Error::MaxDepthExceeded);
                }
                LIST_ID => {
                    let element = reader.get_u8()?;
                    let len = reader.get_i32()?;
                    if len < 0 {
                        return Err(Error::NegativeLength(len));
                    }
                    if element == END_ID && len > 0 {
                        return Err(Error::InvalidListTag(element));
                    }
                    let len = len as usize;
                    if len > reader.max_array_length() {
                        return Err(Error::LargeLength(len));
                    }
                    let tags = Vec::with_capacity(len.min(4096));
                    open.push(Open::List { tags, len, element });
                    None
                }
                COMPOUND_ID => {
                    let compound = NbtCompound::new();
                    let name = Box::default();
                    open.push(Open::Compound { compound, name });
                    None
                }
                tag_id => Some(Self::deserialize_flat_data(reader, tag_id)?),
            };
            loop {
                match open.last_mut() {
                    None => return Ok(value.unwrap_or(Self::End)),
                    Some(Open::List { tags, len, element }) => {
                        if let Some(tag) = value.take() {
                            if tag.get_type_id() != *element {
                                return Err(Error::InvalidListTag(tag.get_type_id()));
                            }
                            // Try unwrapping the tag.
                            tags.push(Self::flatten(tag));
                        }
                        if tags.len() < *len {
                            next = *element;
                            break;
                        }
                    }
                    Some(Open::Compound { compound, name }) => {
                        if let Some(tag) = value.take() {
                            compound.child_tags.insert(std::mem::take(name), tag);
                        }
                        let tag_id = match reader.get_u8() {
                            Ok(id) => id,
                            Err(Error::Incomplete(e)) if e.kind() == ErrorKind::UnexpectedEof => {
                                END_ID
                            }
                            Err(e) => return Err(e),
                        };
                        if tag_id != END_ID {
                            *name = reader.get_string()?.into();
                            next = tag_id;
                            break;
                        }
                    }
                }
                value = open.pop().map(|done| match done {
                    Open::List { tags, .. } => Self::List(tags),
                    Open::Compound { compound, .. } => Self::Compound(compound),
                });
            }
        }
    }

    /// Reads a payload that holds no other tags.
    fn deserialize_flat_data<'a, R: NbtReadHelper<'a>>(
        reader: &mut R,
        tag_id: u8,
    ) -> Result<Self, Error> {
        match tag_id {
            END_ID => Ok(Self::End),
            BYTE_ID => {
                let byte = reader.get_i8()?;
                Ok(Self::Byte(byte))
            }
            SHORT_ID => {
                let short = reader.get_i16()?;
                Ok(Self::Short(short))
            }
            INT_ID => {
                let int = reader.get_i32()?;
                Ok(Self::Int(int))
            }
            LONG_ID => {
                let long = reader.get_i64()?;
                Ok(Self::Long(long))
            }
            FLOAT_ID => {
                let float = reader.get_f32()?;
                Ok(Self::Float(float))
            }
            DOUBLE_ID => {
                let double = reader.get_f64()?;
                Ok(Self::Double(double))
            }
            BYTE_ARRAY_ID => {
                let len = reader.get_i32()?;
                if len < 0 {
                    return Err(Error::NegativeLength(len));
                }

                let len = len as usize;
                if len > reader.max_array_length() {
                    return Err(Error::LargeLength(len));
                }
                Ok(Self::ByteArray(reader.get_byte_array(len)?.into()))
            }
            STRING_ID => Ok(Self::String(reader.get_string()?.into_owned().into())),
            INT_ARRAY_ID => {
                let len = reader.get_i32()?;
                if len < 0 {
                    return Err(Error::NegativeLength(len));
                }

                let len = len as usize;
                if len > reader.max_array_length() {
                    return Err(Error::LargeLength(len));
                }

                Ok(Self::IntArray(reader.get_i32_array(len)?))
            }
            LONG_ARRAY_ID => {
                let len = reader.get_i32()?;
                if len < 0 {
                    return Err(Error::NegativeLength(len));
                }

                let len = len as usize;
                if len > reader.max_array_length() {
                    return Err(Error::LargeLength(len));
                }

                Ok(Self::LongArray(reader.get_i64_array(len)?))
            }
            _ => Err(Error::UnknownTagId(tag_id)),
        }
    }

    /// Returns the contained byte, if this is a byte tag.
    #[must_use]
    pub const fn extract_byte(&self) -> Option<i8> {
        match self {
            Self::Byte(byte) => Some(*byte),
            _ => None,
        }
    }

    /// Returns the contained short, if this is a short tag.
    #[must_use]
    pub const fn extract_short(&self) -> Option<i16> {
        match self {
            Self::Short(short) => Some(*short),
            _ => None,
        }
    }

    /// Returns the contained integer, if this is an integer tag.
    #[must_use]
    pub const fn extract_int(&self) -> Option<i32> {
        match self {
            Self::Int(int) => Some(*int),
            _ => None,
        }
    }

    /// Returns the contained long, if this is a long tag.
    #[must_use]
    pub const fn extract_long(&self) -> Option<i64> {
        match self {
            Self::Long(long) => Some(*long),
            _ => None,
        }
    }

    /// Returns the contained float, if this is a float tag.
    #[must_use]
    pub const fn extract_float(&self) -> Option<f32> {
        match self {
            Self::Float(float) => Some(*float),
            _ => None,
        }
    }

    /// Returns the contained double, if this is a double tag.
    #[must_use]
    pub const fn extract_double(&self) -> Option<f64> {
        match self {
            Self::Double(double) => Some(*double),
            _ => None,
        }
    }

    /// Converts any numeric tag to a short, `NumericTag.shortValue`.
    #[must_use]
    #[expect(clippy::cast_possible_truncation)]
    pub fn as_numeric_short(&self) -> Option<i16> {
        match *self {
            Self::Byte(byte) => Some(byte.into()),
            Self::Short(short) => Some(short),
            Self::Int(int) => Some(int as i16),
            Self::Long(long) => Some(long as i16),
            Self::Float(float) => Some(float.floor() as i32 as i16),
            Self::Double(double) => Some(double.floor() as i32 as i16),
            _ => None,
        }
    }

    /// Converts any numeric tag to an int, `NumericTag.intValue`.
    #[must_use]
    #[expect(clippy::cast_possible_truncation)]
    pub fn as_numeric_int(&self) -> Option<i32> {
        match *self {
            Self::Byte(byte) => Some(byte.into()),
            Self::Short(short) => Some(short.into()),
            Self::Int(int) => Some(int),
            Self::Long(long) => Some(long as i32),
            Self::Float(float) => Some(float.floor() as i32),
            Self::Double(double) => Some(double.floor() as i32),
            _ => None,
        }
    }

    /// Converts any numeric tag to a double, `NumericTag.doubleValue`.
    #[must_use]
    #[expect(clippy::cast_precision_loss)]
    pub fn as_numeric_double(&self) -> Option<f64> {
        match *self {
            Self::Byte(byte) => Some(byte.into()),
            Self::Short(short) => Some(short.into()),
            Self::Int(int) => Some(int.into()),
            Self::Long(long) => Some(long as f64),
            Self::Float(float) => Some(float.into()),
            Self::Double(double) => Some(double),
            _ => None,
        }
    }

    /// Converts any numeric tag to a float, `NumericTag.floatValue`.
    #[must_use]
    #[expect(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    pub fn as_numeric_float(&self) -> Option<f32> {
        match *self {
            Self::Byte(byte) => Some(byte.into()),
            Self::Short(short) => Some(short.into()),
            Self::Int(int) => Some(int as f32),
            Self::Long(long) => Some(long as f32),
            Self::Float(float) => Some(float),
            Self::Double(double) => Some(double as f32),
            _ => None,
        }
    }

    /// Returns the contained byte as a boolean, where zero is `false`.
    #[must_use]
    pub fn extract_bool(&self) -> Option<bool> {
        match self {
            Self::Byte(byte) => Some(byte != &0),
            _ => None,
        }
    }

    /// Returns the contained byte array, if this is a byte-array tag.
    #[must_use]
    pub fn extract_byte_array(&self) -> Option<&[i8]> {
        match self {
            Self::ByteArray(byte_array) => Some(byte_array),
            _ => None,
        }
    }

    /// Returns the contained string, if this is a string tag.
    #[must_use]
    pub fn extract_string(&self) -> Option<&str> {
        match self {
            Self::String(string) => Some(string),
            _ => None,
        }
    }

    /// Returns the contained list, if this is a list tag.
    #[must_use]
    pub fn extract_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(list) => Some(list),
            _ => None,
        }
    }

    /// Returns the contained compound, if this is a compound tag.
    #[must_use]
    pub const fn extract_compound(&self) -> Option<&NbtCompound> {
        match self {
            Self::Compound(compound) => Some(compound),
            _ => None,
        }
    }

    /// Returns the contained integer array, if this is an integer-array tag.
    #[must_use]
    pub fn extract_int_array(&self) -> Option<&[i32]> {
        match self {
            Self::IntArray(int_array) => Some(int_array),
            _ => None,
        }
    }

    /// A UUID as a 4-element int array, most significant bits first (the vanilla `UUID` layout).
    #[must_use]
    pub fn uuid(value: Uuid) -> Self {
        let value = value.as_u128();
        Self::IntArray(vec![
            (value >> 96) as i32,
            ((value >> 64) & 0xFFFF_FFFF) as i32,
            ((value >> 32) & 0xFFFF_FFFF) as i32,
            (value & 0xFFFF_FFFF) as i32,
        ])
    }

    /// Reads a UUID written by [`Self::uuid`].
    #[must_use]
    pub fn extract_uuid(&self) -> Option<Uuid> {
        let &[a, b, c, d] = self.extract_int_array()? else {
            return None;
        };
        Some(Uuid::from_u128(
            ((a as u32 as u128) << 96)
                | ((b as u32 as u128) << 64)
                | ((c as u32 as u128) << 32)
                | (d as u32 as u128),
        ))
    }

    /// Returns the contained long array, if this is a long-array tag.
    #[must_use]
    pub fn extract_long_array(&self) -> Option<&[i64]> {
        match self {
            Self::LongArray(long_array) => Some(long_array),
            _ => None,
        }
    }
}

impl From<&str> for NbtTag {
    fn from(value: &str) -> Self {
        Self::String(value.into())
    }
}

impl From<&[i8]> for NbtTag {
    fn from(value: &[i8]) -> Self {
        Self::ByteArray(value.into())
    }
}

impl From<f32> for NbtTag {
    fn from(value: f32) -> Self {
        Self::Float(value)
    }
}

impl From<f64> for NbtTag {
    fn from(value: f64) -> Self {
        Self::Double(value)
    }
}

impl From<bool> for NbtTag {
    fn from(value: bool) -> Self {
        Self::Byte(i8::from(value))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::deserializer::NbtReadHelperJava;
    use crate::serializer::NbtWriteHelperJava;

    fn nested(depth: usize) -> NbtTag {
        (1..depth).fold(NbtTag::Compound(NbtCompound::new()), |tag, i| {
            if i % 2 == 0 {
                NbtTag::List(vec![tag])
            } else {
                let mut compound = NbtCompound::new();
                compound.put("a", tag);
                NbtTag::Compound(compound)
            }
        })
    }

    fn round_trip(tag: NbtTag) -> Result<NbtTag, Error> {
        let mut bytes = Vec::new();
        tag.serialize(&mut NbtWriteHelperJava::new(&mut bytes))?;
        NbtTag::deserialize(&mut NbtReadHelperJava::new(Cursor::new(bytes.as_slice())))
    }

    #[test]
    fn deep_tags_are_written_and_read_without_recursion() {
        assert_eq!(round_trip(nested(512)).ok(), Some(nested(512)));
        assert!(matches!(
            round_trip(nested(513)),
            Err(Error::MaxDepthExceeded)
        ));
        let mut mixed = NbtCompound::new();
        mixed.put(
            "list",
            NbtTag::List(vec![NbtTag::Int(1), NbtTag::String("x".into())]),
        );
        mixed.put("empty", NbtTag::List(Vec::new()));
        mixed.put("deep", nested(40));
        let read = round_trip(NbtTag::Compound(mixed.clone())).ok();
        let Some(NbtTag::Compound(read)) = read else {
            panic!("not read back: {read:?}");
        };
        assert_eq!(read.get("deep"), mixed.get("deep"));
        assert_eq!(read.get("empty"), mixed.get("empty"));
        assert_eq!(read.get_list("list").map(<[NbtTag]>::len), Some(2));
    }
}
