//! Vanilla `ComponentUtils.resolve`: fills in the parts of a text that depend on the source of the
//! command. It works on the tags, because a text that is sent has no such parts.

use std::cell::Cell;

use pumpkin_data::packet::CURRENT_MC_VERSION;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::NumberFormat;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::color::NamedColor;
use tracing::warn;

use crate::command::CommandSource;
use crate::command::argument_types::argument_type::ArgumentType;
use crate::command::argument_types::coordinates::block_pos::BlockPosArgumentType;
use crate::command::argument_types::entity::NOT_SINGLE_ENTITY_ERROR_TYPE;
use crate::command::argument_types::entity_selector::EntitySelector;
use crate::command::argument_types::entity_selector::parser::EntitySelectorParser;
use crate::command::argument_types::nbt_path::NbtPathArgumentType;
use crate::command::commands::data::{
    BlockDataAccessor, DataAccessor, EntityDataAccessor, StorageDataAccessor, snbt_colorful_display,
};
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::string_reader::StringReader;
use crate::entity::EntityBase;

const DEPTH_LIMIT: usize = 100;
const NBT_LIMIT: usize = 65536;

/// The fields of the contents that are replaced.
const DYNAMIC_FIELDS: [&str; 12] = [
    "type",
    "selector",
    "separator",
    "score",
    "nbt",
    "interpret",
    "plain",
    "entity",
    "block",
    "storage",
    "source",
    "extra",
];

struct TextResolver<'a> {
    source: &'a CommandSource,
    /// Who `*` stands for in a score.
    reader: Option<&'a dyn EntityBase>,
    nbt_count: Cell<usize>,
}

/// Resolves a text for a source, and for the entity that will see it.
pub fn resolve_text(
    source: &CommandSource,
    reader: Option<&dyn EntityBase>,
    text: &NbtTag,
) -> Result<TextComponent, CommandSyntaxError> {
    let resolver = TextResolver {
        source,
        reader,
        nbt_count: Cell::new(0),
    };
    Ok(TextComponent::from_nbt(&resolver.resolve(text, 0)?))
}

/// Vanilla `ComponentUtils.formatList`.
#[must_use]
pub fn join_texts(
    texts: impl IntoIterator<Item = TextComponent>,
    separator: &TextComponent,
) -> TextComponent {
    let mut texts = texts.into_iter();
    let Some(first) = texts.next() else {
        return TextComponent::empty();
    };
    let Some(second) = texts.next() else {
        return first;
    };
    let mut result = TextComponent::empty().add_child(first);
    for text in std::iter::once(second).chain(texts) {
        result = result.add_child(separator.clone()).add_child(text);
    }
    result
}

/// The separator of lists in messages.
#[must_use]
pub fn default_separator() -> TextComponent {
    TextComponent::text(", ").color_named(NamedColor::Gray)
}

fn parse_selector(text: &str) -> Result<EntitySelector, CommandSyntaxError> {
    let mut reader = StringReader::new(text.to_owned());
    EntitySelectorParser::new(&mut reader, true).parse_and_consume()
}

fn to_tag(text: &TextComponent) -> NbtTag {
    text.to_nbt_tag_for_version(&CURRENT_MC_VERSION)
}

/// A text as a compound, which can take a style and children.
fn to_compound(tag: NbtTag) -> NbtCompound {
    match tag {
        NbtTag::Compound(compound) => compound,
        NbtTag::List(mut texts) if !texts.is_empty() => {
            let rest = texts.split_off(1);
            let mut first = to_compound(texts.remove(0));
            append_children(&mut first, rest);
            first
        }
        tag => {
            let mut compound = NbtCompound::new();
            let text = tag.extract_string().unwrap_or_default().to_owned();
            compound.put_string("text", text);
            compound
        }
    }
}

fn append_children(text: &mut NbtCompound, children: Vec<NbtTag>) {
    if children.is_empty() {
        return;
    }
    let mut extra = match text.child_tags.remove("extra") {
        Some(NbtTag::List(extra)) => extra,
        _ => Vec::new(),
    };
    extra.extend(children);
    text.put_list("extra", extra);
}

impl TextResolver<'_> {
    fn resolve(&self, tag: &NbtTag, depth: usize) -> Result<NbtTag, CommandSyntaxError> {
        if depth > DEPTH_LIMIT {
            return Ok(tag.clone());
        }
        match tag {
            NbtTag::List(texts) => Ok(NbtTag::List(self.resolve_all(texts, depth)?)),
            NbtTag::Compound(text) => self.resolve_compound(text, depth).map(NbtTag::Compound),
            _ => Ok(tag.clone()),
        }
    }

    fn resolve_all(
        &self,
        texts: &[NbtTag],
        depth: usize,
    ) -> Result<Vec<NbtTag>, CommandSyntaxError> {
        texts
            .iter()
            .map(|text| self.resolve(text, depth + 1))
            .collect()
    }

    /// The contents that depend on the source.
    fn contents(
        &self,
        text: &NbtCompound,
        depth: usize,
    ) -> Result<Option<NbtTag>, CommandSyntaxError> {
        let kind = text.get_string("type");
        let is_kind = |name: &str| {
            let is_static = || text.get("text").is_some() || text.get("translate").is_some();
            kind.map_or_else(|| !is_static(), |kind| kind == name) && text.get(name).is_some()
        };
        Ok(if is_kind("score") {
            Some(self.score(text)?)
        } else if is_kind("selector") {
            Some(self.selector(text, depth)?)
        } else if is_kind("nbt") {
            Some(self.nbt(text, depth)?)
        } else {
            None
        })
    }

    fn resolve_compound(
        &self,
        text: &NbtCompound,
        depth: usize,
    ) -> Result<NbtCompound, CommandSyntaxError> {
        let mut result = text.clone();
        let contents = self.contents(text, depth)?;
        let children = match text.get_list("extra") {
            Some(extra) => self.resolve_all(extra, depth)?,
            None => Vec::new(),
        };
        result.child_tags.remove("extra");
        if let Some(contents) = contents {
            for field in DYNAMIC_FIELDS {
                result.child_tags.remove(field);
            }
            let mut contents = to_compound(contents);
            contents.child_tags.extend(result.child_tags);
            result = contents;
        }
        append_children(&mut result, children);
        if let Some(arguments) = text.get_list("with") {
            result.put_list("with", self.resolve_all(arguments, depth)?);
        }
        if let Some(hover) = text.get_compound("hover_event")
            && hover.get_string("action") == Some("show_text")
            && let Some(value) = hover.get("value")
        {
            let mut hover = hover.clone();
            hover.put("value", self.resolve(value, depth + 1)?);
            result.put_compound("hover_event", hover);
        }
        Ok(result)
    }

    fn separator(
        &self,
        text: &NbtCompound,
        default: TextComponent,
        depth: usize,
    ) -> Result<TextComponent, CommandSyntaxError> {
        text.get("separator").map_or(Ok(default), |separator| {
            Ok(TextComponent::from_nbt(&self.resolve(separator, depth)?))
        })
    }

    fn selector(&self, text: &NbtCompound, depth: usize) -> Result<NbtTag, CommandSyntaxError> {
        let separator = self.separator(text, default_separator(), depth)?;
        let selector = parse_selector(text.get_string("selector").unwrap_or_default())?;
        let entities = selector.find_entities(self.source)?;
        let names = entities.iter().map(|entity| entity.get_display_name());
        Ok(to_tag(&join_texts(names, &separator)))
    }

    fn score(&self, text: &NbtCompound) -> Result<NbtTag, CommandSyntaxError> {
        let empty = || to_tag(&TextComponent::empty());
        let Some((name, objective)) = text
            .get_compound("score")
            .and_then(|score| Some((score.get_string("name")?, score.get_string("objective")?)))
        else {
            return Ok(empty());
        };
        let holder = match (name, self.reader) {
            ("*", Some(reader)) => reader.get_scoreboard_name(),
            _ => self.score_holder(name)?,
        };
        let scoreboard = self
            .source
            .server()
            .scoreboard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((objective, score)) = scoreboard
            .get_objective(objective)
            .zip(scoreboard.get_score(&holder, objective))
        else {
            return Ok(empty());
        };
        let value = score.value.0.to_string();
        let format = score
            .number_format
            .as_ref()
            .or(objective.number_format.as_ref());
        Ok(to_tag(&match format {
            None => TextComponent::text(value),
            Some(NumberFormat::Blank) => TextComponent::empty(),
            Some(NumberFormat::Fixed(text)) => text.clone(),
            Some(NumberFormat::Styled(style)) => {
                let mut text = TextComponent::text(value);
                *text.0.style = style.clone();
                text
            }
        }))
    }

    fn score_holder(&self, name: &str) -> Result<String, CommandSyntaxError> {
        let Ok(selector) = parse_selector(name) else {
            return Ok(name.to_owned());
        };
        match selector.find_entities(self.source)?.as_slice() {
            [] => Ok(name.to_owned()),
            [entity] => Ok(entity.get_scoreboard_name()),
            _ => Err(NOT_SINGLE_ENTITY_ERROR_TYPE.create_without_context()),
        }
    }

    fn data(&self, text: &NbtCompound) -> Result<Vec<NbtCompound>, CommandSyntaxError> {
        if let Some(selector) = text.get_string("entity") {
            let entities = parse_selector(selector)?.find_entities(self.source)?;
            return entities
                .into_iter()
                .map(|entity| EntityDataAccessor::new(entity).get_data())
                .collect();
        }
        if let Some(position) = text.get_string("block") {
            let mut reader = StringReader::new(position.to_owned());
            let coordinates =
                ArgumentType::<CommandSource>::parse(&BlockPosArgumentType, &mut reader)?;
            let world = self.source.world();
            let position = BlockPos::floored_v(coordinates.resolve(self.source));
            let data =
                BlockDataAccessor::new(position, world.clone()).and_then(|block| block.get_data());
            return Ok(data.into_iter().collect());
        }
        let Some(storage) = text.get_string("storage") else {
            return Ok(Vec::new());
        };
        let storage = if storage.contains(':') {
            storage.to_owned()
        } else {
            format!("minecraft:{storage}")
        };
        let storage = StorageDataAccessor::new(storage, self.source.server().clone());
        Ok(vec![storage.get_data()?])
    }

    fn nbt(&self, text: &NbtCompound, depth: usize) -> Result<NbtTag, CommandSyntaxError> {
        let count = self.nbt_count.get();
        if count > NBT_LIMIT {
            return Ok(to_tag(&TextComponent::empty()));
        }
        self.nbt_count.set(count + 1);

        let mut reader = StringReader::new(text.get_string("nbt").unwrap_or_default().to_owned());
        let path = ArgumentType::<CommandSource>::parse(&NbtPathArgumentType, &mut reader)?;
        let separator = self.separator(text, TextComponent::text(", "), depth)?;
        let tags = self
            .data(text)?
            .into_iter()
            .filter_map(|data| path.get(&NbtTag::Compound(data)).ok())
            .flatten();

        let interpret = text.get_bool("interpret").unwrap_or(false);
        let plain = text.get_bool("plain").unwrap_or(false);
        let mut texts = tags.filter_map(|tag| {
            if interpret {
                return self
                    .resolve(&tag, depth)
                    .inspect_err(|error| warn!("Failed to parse component: {tag}: {error:?}"))
                    .ok();
            }
            let text = snbt_colorful_display(&tag);
            Some(to_tag(&if plain {
                TextComponent::text(text.get_text())
            } else {
                text
            }))
        });
        let Some(first) = texts.next() else {
            return Ok(to_tag(&TextComponent::empty()));
        };
        let rest: Vec<_> = texts.flat_map(|text| [to_tag(&separator), text]).collect();
        if rest.is_empty() {
            return Ok(first);
        }
        // As in vanilla the first text takes the others as its children.
        let mut first = to_compound(first);
        append_children(&mut first, rest);
        Ok(NbtTag::Compound(first))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_texts_have_separators_between_them() {
        let join = |names: &[&'static str]| {
            join_texts(
                names.iter().map(|name| TextComponent::text(*name)),
                &default_separator(),
            )
        };
        assert_eq!(join(&[]).get_text(), "");
        assert_eq!(join(&["a"]), TextComponent::text("a"));
        assert_eq!(join(&["a", "b", "c"]).get_text(), "a, b, c");
    }

    #[test]
    fn lists_and_strings_become_compounds_with_children() {
        let list = NbtTag::List(vec!["a".into(), "b".into()]);
        let mut text = to_compound(list);
        append_children(&mut text, vec!["c".into()]);
        assert_eq!(text.get_string("text"), Some("a"));
        assert_eq!(text.get_list("extra").map(<[_]>::len), Some(2));
    }
}
