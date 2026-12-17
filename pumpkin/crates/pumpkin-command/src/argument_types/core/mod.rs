use pumpkin_util::text::TextComponent;

use crate::{
    errors::{command_syntax_error::CommandSyntaxError, error_types::CommandErrorType},
    string_reader::StringReader,
};

pub mod bool;
pub mod double;
pub mod float;
pub mod integer;
pub mod long;
pub mod string;

/// How Java writes a number.
pub trait JavaText {
    fn java_text(&self) -> String;
}

macro_rules! impl_java_text {
    ($($number:ty => $text:expr),+) => {$(
        impl JavaText for $number {
            fn java_text(&self) -> String {
                $text(*self)
            }
        }
    )+};
}

impl_java_text!(
    i32 => |value: i32| value.to_string(),
    i64 => |value: i64| value.to_string(),
    f32 => pumpkin_nbt::snbt::java_float,
    f64 => pumpkin_nbt::snbt::java_double
);

/// Helper method for parsing with a reader and returning an [`Err`] if outside the range.
#[inline]
pub fn within_or_err<T>(
    reader: &mut StringReader,
    reader_start: usize,
    value: T,
    min: T,
    max: T,
    too_low_error_type: &'static CommandErrorType<2>,
    too_high_error_type: &'static CommandErrorType<2>,
) -> Result<T, CommandSyntaxError>
where
    T: PartialOrd + JavaText + Copy,
{
    if value < min {
        reader.set_cursor(reader_start);
        Err(too_low_error_type.create(
            reader,
            TextComponent::text(min.java_text()),
            TextComponent::text(value.java_text()),
        ))
    } else if value > max {
        reader.set_cursor(reader_start);
        Err(too_high_error_type.create(
            reader,
            TextComponent::text(max.java_text()),
            TextComponent::text(value.java_text()),
        ))
    } else {
        Ok(value)
    }
}
