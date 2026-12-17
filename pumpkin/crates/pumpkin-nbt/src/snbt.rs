//! Text forms of tags, as Java writes them.

use crate::{compound::NbtCompound, tag::NbtTag};
use std::fmt::{self, Display, Formatter, LowerExp, Write};

fn java_number<T: Display + LowerExp>(value: T, abs: f64) -> String {
    if abs.is_nan() {
        return "NaN".to_owned();
    }
    if abs.is_infinite() {
        return format!("{value}").replace("inf", "Infinity");
    }
    if abs == 0.0 || (1.0e-3..1.0e7).contains(&abs) {
        let text = format!("{value}");
        return if text.contains('.') {
            text
        } else {
            text + ".0"
        };
    }
    let text = format!("{value:e}");
    match text.split_once('e') {
        Some((digits, exponent)) if digits.contains('.') => format!("{digits}E{exponent}"),
        Some((digits, exponent)) => format!("{digits}.0E{exponent}"),
        None => text,
    }
}

/// `Double.toString`.
#[must_use]
pub fn java_double(value: f64) -> String {
    java_number(value, value.abs())
}

/// `Float.toString`.
#[must_use]
pub fn java_float(value: f32) -> String {
    java_number(value, f64::from(value.abs()))
}

/// Puts quotes around a string: single ones if the first quote in it is a double one.
#[must_use]
pub fn quote_and_escape(input: &str) -> String {
    let quote = match input.chars().find(|c| matches!(c, '"' | '\'')) {
        Some('"') => '\'',
        _ => '"',
    };
    let mut result = String::with_capacity(input.len() + 2);
    result.push(quote);
    for c in input.chars() {
        match c {
            '\\' => result.push_str("\\\\"),
            '\u{8}' => result.push_str("\\b"),
            '\t' => result.push_str("\\t"),
            '\n' => result.push_str("\\n"),
            '\u{c}' => result.push_str("\\f"),
            '\r' => result.push_str("\\r"),
            c if c < ' ' => {
                let _ = write!(result, "\\x{:02x}", c as u32);
            }
            c => {
                if c == quote {
                    result.push('\\');
                }
                result.push(c);
            }
        }
    }
    result.push(quote);
    result
}

fn is_unquoted_key(key: &str) -> bool {
    key.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '.' | '_'))
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
        && !key.eq_ignore_ascii_case("true")
        && !key.eq_ignore_ascii_case("false")
}

fn write_list<T>(
    f: &mut Formatter<'_>,
    open: &str,
    values: &[T],
    mut write: impl FnMut(&mut Formatter<'_>, &T) -> fmt::Result,
) -> fmt::Result {
    f.write_str(open)?;
    for (i, value) in values.iter().enumerate() {
        if i > 0 {
            f.write_char(',')?;
        }
        write(f, value)?;
    }
    f.write_char(']')
}

impl Display for NbtCompound {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut entries: Vec<_> = self.child_tags.iter().collect();
        entries.sort_unstable_by_key(|(key, _)| *key);
        f.write_char('{')?;
        for (i, (key, value)) in entries.into_iter().enumerate() {
            if i > 0 {
                f.write_char(',')?;
            }
            if is_unquoted_key(key) {
                write!(f, "{key}:{value}")?;
            } else {
                write!(f, "{}:{value}", quote_and_escape(key))?;
            }
        }
        f.write_char('}')
    }
}

impl Display for NbtTag {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::End => f.write_str("END"),
            Self::Byte(v) => write!(f, "{v}b"),
            Self::Short(v) => write!(f, "{v}s"),
            Self::Int(v) => write!(f, "{v}"),
            Self::Long(v) => write!(f, "{v}L"),
            Self::Float(v) => write!(f, "{}f", java_float(*v)),
            Self::Double(v) => write!(f, "{}d", java_double(*v)),
            Self::String(v) => f.write_str(&quote_and_escape(v)),
            Self::Compound(v) => write!(f, "{v}"),
            Self::ByteArray(v) => write_list(f, "[B;", v, |f, v| write!(f, "{v}B")),
            Self::List(v) => write_list(f, "[", v, |f, v| write!(f, "{v}")),
            Self::IntArray(v) => write_list(f, "[I;", v, |f, v| write!(f, "{v}")),
            Self::LongArray(v) => write_list(f, "[L;", v, |f, v| write!(f, "{v}L")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_written_like_in_java() {
        for (value, text) in [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.0e7, "1.0E7"),
            (9_999_999.0, "9999999.0"),
            (1.0e-3, "0.001"),
            (9.99e-4, "9.99E-4"),
            (f64::NEG_INFINITY, "-Infinity"),
            (f64::NAN, "NaN"),
        ] {
            assert_eq!(java_double(value), text);
        }
        assert_eq!(java_float(0.1), "0.1");
        assert_eq!(java_float(12_345_678.0), "1.2345678E7");
    }

    #[test]
    fn tags_are_written_like_in_java() {
        let mut nbt = NbtCompound::new();
        nbt.put_string("b c", "it's \"x\"\n".to_owned());
        nbt.put_byte("a", 1);
        nbt.put("1", NbtTag::List(vec![NbtTag::Float(1.5), NbtTag::Int(2)]));
        nbt.put("l", NbtTag::LongArray(vec![1, 2]));
        assert_eq!(
            nbt.to_string(),
            r#"{"1":[1.5f,2],a:1b,"b c":"it's \"x\"\n",l:[L;1L,2L]}"#
        );
        assert_eq!(quote_and_escape("say \"it's\""), r#"'say "it\'s"'"#);
    }
}
