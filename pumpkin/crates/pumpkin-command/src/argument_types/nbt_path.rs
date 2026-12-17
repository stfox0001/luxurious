#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::must_use_candidate
)]

use pumpkin_data::translation;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::text::TextComponent;

use crate::argument_types::argument_type::{ArgumentType, JavaClientArgumentType};
use crate::context::command_context::CommandContext;
use crate::errors::command_syntax_error::CommandSyntaxError;
use crate::errors::error_types::CommandErrorType;
use crate::snbt::SnbtParser;
use crate::string_reader::StringReader;

pub const ERROR_INVALID_NODE: CommandErrorType<0> = CommandErrorType::new(
    translation::java::ARGUMENTS_NBTPATH_NODE_INVALID,
    translation::java::ARGUMENTS_NBTPATH_NODE_INVALID,
);

pub const ERROR_DATA_TOO_DEEP: CommandErrorType<0> = CommandErrorType::new(
    translation::java::ARGUMENTS_NBTPATH_TOO_DEEP,
    translation::java::ARGUMENTS_NBTPATH_TOO_DEEP,
);

pub const ERROR_NOTHING_FOUND: CommandErrorType<1> = CommandErrorType::new(
    translation::java::ARGUMENTS_NBTPATH_NOTHING_FOUND,
    translation::java::ARGUMENTS_NBTPATH_NOTHING_FOUND,
);

pub const ERROR_EXPECTED_LIST: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_DATA_MODIFY_EXPECTED_LIST,
    translation::java::COMMANDS_DATA_MODIFY_EXPECTED_LIST,
);

pub const ERROR_INVALID_INDEX: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_DATA_MODIFY_INVALID_INDEX,
    translation::java::COMMANDS_DATA_MODIFY_INVALID_INDEX,
);

/// Checks if an NBT tag exceeds the maximum nesting depth (512).
pub fn is_too_deep(tag: &NbtTag, depth: usize) -> bool {
    if depth >= 512 {
        return true;
    }
    match tag {
        NbtTag::Compound(compound) => {
            for child in compound.child_tags.values() {
                if is_too_deep(child, depth + 1) {
                    return true;
                }
            }
        }
        NbtTag::List(list) => {
            for child in list {
                if is_too_deep(child, depth + 1) {
                    return true;
                }
            }
        }
        _ => {}
    }
    false
}

/// Recursively compares whether `target` satisfies the `pattern`.
pub fn compare_nbt(pattern: &NbtTag, target: &NbtTag) -> bool {
    if pattern == target {
        return true;
    }
    match (pattern, target) {
        (NbtTag::Compound(pattern_compound), NbtTag::Compound(target_compound)) => {
            for (key, pattern_value) in &pattern_compound.child_tags {
                match target_compound.child_tags.get(key) {
                    Some(target_value) => {
                        if !compare_nbt(pattern_value, target_value) {
                            return false;
                        }
                    }
                    None => return false,
                }
            }
            true
        }
        (NbtTag::List(pattern_list), NbtTag::List(target_list)) => {
            if pattern_list.is_empty() {
                return target_list.is_empty();
            }
            if target_list.len() < pattern_list.len() {
                return false;
            }
            for pattern_elem in pattern_list {
                let mut matched = false;
                for target_elem in target_list {
                    if compare_nbt(pattern_elem, target_elem) {
                        matched = true;
                        break;
                    }
                }
                if !matched {
                    return false;
                }
            }
            true
        }
        _ => pattern == target,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum NbtPathNode {
    AllElements,
    CompoundChild(String),
    IndexedElement(i32),
    MatchElement(NbtTag),
    MatchObject(String, NbtTag),
    MatchRootObject(NbtTag),
}

/// The number of elements of a list or an array.
fn collection_len(tag: &NbtTag) -> Option<usize> {
    match tag {
        NbtTag::List(list) => Some(list.len()),
        NbtTag::ByteArray(array) => Some(array.len()),
        NbtTag::IntArray(array) => Some(array.len()),
        NbtTag::LongArray(array) => Some(array.len()),
        _ => None,
    }
}

fn collection_elements(tag: &NbtTag) -> Vec<NbtTag> {
    match tag {
        NbtTag::List(list) => list.clone(),
        NbtTag::ByteArray(array) => array.iter().map(|&v| NbtTag::Byte(v)).collect(),
        NbtTag::IntArray(array) => array.iter().map(|&v| NbtTag::Int(v)).collect(),
        NbtTag::LongArray(array) => array.iter().map(|&v| NbtTag::Long(v)).collect(),
        _ => Vec::new(),
    }
}

/// A number as the integer types of arrays hold it.
fn as_long(tag: &NbtTag) -> Option<i64> {
    match *tag {
        NbtTag::Byte(v) => Some(v.into()),
        NbtTag::Short(v) => Some(v.into()),
        NbtTag::Int(v) => Some(v.into()),
        NbtTag::Long(v) => Some(v),
        NbtTag::Float(v) => Some(v.floor() as i32 as i64),
        NbtTag::Double(v) => Some(v.floor() as i64),
        _ => None,
    }
}

/// Changes a list or an array. Arrays take only numbers: `false` if one of them is none.
fn set_collection_elements(tag: &mut NbtTag, elements: Vec<NbtTag>) -> bool {
    if let NbtTag::List(list) = tag {
        *list = elements;
        return true;
    }
    let Some(values) = elements.iter().map(as_long).collect::<Option<Vec<_>>>() else {
        return false;
    };
    match tag {
        NbtTag::ByteArray(array) => *array = values.iter().map(|&v| v as i8).collect(),
        NbtTag::IntArray(array) => *array = values.iter().map(|&v| v as i32).collect(),
        NbtTag::LongArray(array) => *array = values,
        _ => return false,
    }
    true
}

fn element_index(index: i32, len: usize) -> Option<usize> {
    let index = if index < 0 {
        i64::from(index) + len as i64
    } else {
        index.into()
    };
    usize::try_from(index).ok().filter(|&index| index < len)
}

impl NbtPathNode {
    pub fn get_tag(&self, parent: &NbtTag, output: &mut Vec<NbtTag>) {
        match (self, parent) {
            (Self::AllElements, _) => output.extend(collection_elements(parent)),
            (Self::CompoundChild(name), NbtTag::Compound(compound)) => {
                output.extend(compound.child_tags.get(name.as_str()).cloned());
            }
            (Self::IndexedElement(index), _) => {
                let Some(index) = collection_len(parent).and_then(|len| element_index(*index, len))
                else {
                    return;
                };
                match parent {
                    NbtTag::List(list) => output.push(list[index].clone()),
                    _ => output.push(collection_elements(parent).swap_remove(index)),
                }
            }
            (Self::MatchElement(pattern), NbtTag::List(list)) => output.extend(
                list.iter()
                    .filter(|element| compare_nbt(pattern, element))
                    .cloned(),
            ),
            (Self::MatchObject(name, pattern), NbtTag::Compound(compound)) => output.extend(
                compound
                    .child_tags
                    .get(name.as_str())
                    .filter(|tag| compare_nbt(pattern, tag))
                    .cloned(),
            ),
            (Self::MatchRootObject(pattern), NbtTag::Compound(_))
                if compare_nbt(pattern, parent) =>
            {
                output.push(parent.clone());
            }
            _ => {}
        }
    }

    /// The tags that this node selects. With `create` missing ones are added. Elements of arrays
    /// are no tags of their own and left out.
    fn select<'a>(
        &self,
        parent: &'a mut NbtTag,
        create: Option<&dyn Fn() -> NbtTag>,
        output: &mut Vec<&'a mut NbtTag>,
    ) {
        match self {
            Self::AllElements => {
                if let (Some(0), Some(create)) = (collection_len(parent), create) {
                    set_collection_elements(parent, vec![create()]);
                }
                if let NbtTag::List(list) = parent {
                    output.extend(list);
                }
            }
            Self::CompoundChild(name) => {
                if let NbtTag::Compound(compound) = parent {
                    if let Some(create) = create {
                        output.push(
                            compound
                                .child_tags
                                .entry(name.as_str().into())
                                .or_insert_with(create),
                        );
                    } else {
                        output.extend(compound.child_tags.get_mut(name.as_str()));
                    }
                }
            }
            Self::IndexedElement(index) => {
                if let NbtTag::List(list) = parent
                    && let Some(index) = element_index(*index, list.len())
                {
                    output.push(&mut list[index]);
                }
            }
            Self::MatchElement(pattern) => {
                if let NbtTag::List(list) = parent {
                    if create.is_some() && !list.iter().any(|tag| compare_nbt(pattern, tag)) {
                        list.push(pattern.clone());
                    }
                    output.extend(list.iter_mut().filter(|tag| compare_nbt(pattern, tag)));
                }
            }
            Self::MatchObject(name, pattern) => {
                if let NbtTag::Compound(compound) = parent {
                    if create.is_some() && !compound.child_tags.contains_key(name.as_str()) {
                        compound
                            .child_tags
                            .insert(name.as_str().into(), pattern.clone());
                    }
                    output.extend(
                        compound
                            .child_tags
                            .get_mut(name.as_str())
                            .filter(|tag| compare_nbt(pattern, tag)),
                    );
                }
            }
            Self::MatchRootObject(pattern) => {
                if matches!(parent, NbtTag::Compound(_)) && compare_nbt(pattern, parent) {
                    output.push(parent);
                }
            }
        }
    }

    #[must_use]
    pub fn create_preferred_parent_tag(&self) -> NbtTag {
        match self {
            Self::AllElements | Self::IndexedElement(_) | Self::MatchElement(_) => {
                NbtTag::List(Vec::new())
            }
            Self::CompoundChild(_) | Self::MatchObject(..) | Self::MatchRootObject(_) => {
                NbtTag::Compound(NbtCompound::new())
            }
        }
    }

    /// Sets what this node selects in `parent` and returns how many tags that changed.
    fn set_tag(&self, parent: &mut NbtTag, value: &NbtTag) -> i32 {
        match self {
            Self::AllElements => {
                let Some(len) = collection_len(parent) else {
                    return 0;
                };
                if len == 0 {
                    set_collection_elements(parent, vec![value.clone()]);
                    return 1;
                }
                let elements = collection_elements(parent);
                let changed = elements.iter().filter(|&element| element != value).count();
                if changed == 0 {
                    return 0;
                }
                if set_collection_elements(parent, vec![value.clone(); len]) {
                    changed as i32
                } else {
                    set_collection_elements(parent, Vec::new());
                    0
                }
            }
            Self::CompoundChild(name) => {
                let NbtTag::Compound(compound) = parent else {
                    return 0;
                };
                let previous = compound
                    .child_tags
                    .insert(name.as_str().into(), value.clone());
                i32::from(previous.as_ref() != Some(value))
            }
            Self::IndexedElement(index) => {
                let mut elements = collection_elements(parent);
                let Some(index) = element_index(*index, elements.len()) else {
                    return 0;
                };
                if elements[index] == *value {
                    return 0;
                }
                elements[index] = value.clone();
                i32::from(set_collection_elements(parent, elements))
            }
            Self::MatchElement(pattern) => {
                let NbtTag::List(list) = parent else {
                    return 0;
                };
                if list.is_empty() {
                    list.push(value.clone());
                    return 1;
                }
                let mut changed = 0;
                for element in list {
                    if compare_nbt(pattern, element) && element != value {
                        *element = value.clone();
                        changed += 1;
                    }
                }
                changed
            }
            Self::MatchObject(name, pattern) => {
                if let NbtTag::Compound(compound) = parent
                    && let Some(current) = compound.child_tags.get_mut(name.as_str())
                    && compare_nbt(pattern, current)
                    && current != value
                {
                    *current = value.clone();
                    return 1;
                }
                0
            }
            Self::MatchRootObject(_) => 0,
        }
    }

    fn remove_tag(&self, parent: &mut NbtTag) -> i32 {
        match self {
            Self::AllElements => {
                let len = collection_len(parent).unwrap_or(0);
                if len > 0 {
                    set_collection_elements(parent, Vec::new());
                }
                len as i32
            }
            Self::CompoundChild(name) => match parent {
                NbtTag::Compound(compound) => {
                    i32::from(compound.child_tags.remove(name.as_str()).is_some())
                }
                _ => 0,
            },
            Self::IndexedElement(index) => {
                let mut elements = collection_elements(parent);
                let Some(index) = element_index(*index, elements.len()) else {
                    return 0;
                };
                elements.remove(index);
                i32::from(set_collection_elements(parent, elements))
            }
            Self::MatchElement(pattern) => {
                let NbtTag::List(list) = parent else {
                    return 0;
                };
                let len = list.len();
                list.retain(|element| !compare_nbt(pattern, element));
                (len - list.len()) as i32
            }
            Self::MatchObject(name, pattern) => {
                if let NbtTag::Compound(compound) = parent
                    && compound
                        .child_tags
                        .get(name.as_str())
                        .is_some_and(|tag| compare_nbt(pattern, tag))
                {
                    compound.child_tags.remove(name.as_str());
                    return 1;
                }
                0
            }
            Self::MatchRootObject(_) => 0,
        }
    }
}

/// Represents a parsed NBT path.
#[derive(Clone, Debug, PartialEq)]
pub struct NbtPath {
    original: String,
    nodes: Vec<NbtPathNode>,
    node_to_original_position: Vec<usize>,
}

impl NbtPath {
    #[must_use]
    pub const fn new(
        original: String,
        nodes: Vec<NbtPathNode>,
        node_to_original_position: Vec<usize>,
    ) -> Self {
        Self {
            original,
            nodes,
            node_to_original_position,
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.original
    }

    #[must_use]
    pub fn nodes(&self) -> &[NbtPathNode] {
        &self.nodes
    }

    fn create_not_found_exception(&self, node_index: usize) -> CommandSyntaxError {
        let index = self
            .node_to_original_position
            .get(node_index)
            .copied()
            .unwrap_or(self.original.len());
        ERROR_NOTHING_FOUND
            .create_without_context(TextComponent::text(self.original[..index].to_string()))
    }

    /// Gets matching tags from the given root tag.
    pub fn get(&self, tag: &NbtTag) -> Result<Vec<NbtTag>, CommandSyntaxError> {
        let mut current = vec![tag.clone()];
        for (i, node) in self.nodes.iter().enumerate() {
            let mut next = Vec::new();
            for parent in &current {
                node.get_tag(parent, &mut next);
            }
            if next.is_empty() {
                return Err(self.create_not_found_exception(i));
            }
            current = next;
        }
        Ok(current)
    }

    /// Counts how many elements match the path.
    pub fn count_matching(&self, tag: &NbtTag) -> usize {
        let mut current = vec![tag.clone()];
        for node in &self.nodes {
            let mut next = Vec::new();
            for parent in &current {
                node.get_tag(parent, &mut next);
            }
            if next.is_empty() {
                return 0;
            }
            current = next;
        }
        current.len()
    }

    /// The tags that the path selects. Missing ones are created with `new_tag`.
    pub fn get_or_create<'a>(
        &self,
        tag: &'a mut NbtTag,
        new_tag: &dyn Fn() -> NbtTag,
    ) -> Result<Vec<&'a mut NbtTag>, CommandSyntaxError> {
        let Some(last) = self.nodes.last() else {
            return Ok(Vec::new());
        };
        let mut output = Vec::new();
        for parent in self.get_or_create_parents(tag)? {
            last.select(parent, Some(new_tag), &mut output);
        }
        Ok(output)
    }

    fn get_or_create_parents<'a>(
        &self,
        tag: &'a mut NbtTag,
    ) -> Result<Vec<&'a mut NbtTag>, CommandSyntaxError> {
        let mut current = vec![tag];
        for (i, nodes) in self.nodes.windows(2).enumerate() {
            let mut next = Vec::new();
            for parent in current {
                nodes[0].select(
                    parent,
                    Some(&|| nodes[1].create_preferred_parent_tag()),
                    &mut next,
                );
            }
            if next.is_empty() {
                return Err(self.create_not_found_exception(i));
            }
            current = next;
        }
        Ok(current)
    }

    /// Sets the value at this path and returns how many tags that changed.
    pub fn set(&self, tag: &mut NbtTag, to_add: &NbtTag) -> Result<i32, CommandSyntaxError> {
        if is_too_deep(to_add, self.nodes.len()) {
            return Err(ERROR_DATA_TOO_DEEP.create_without_context());
        }
        let Some(last) = self.nodes.last() else {
            return Ok(0);
        };
        Ok(self
            .get_or_create_parents(tag)?
            .into_iter()
            .map(|parent| last.set_tag(parent, to_add))
            .sum())
    }

    /// Inserts elements into the lists at this path and returns how many lists that changed.
    pub fn insert(
        &self,
        index: i32,
        target: &mut NbtTag,
        to_insert: &[NbtTag],
    ) -> Result<i32, CommandSyntaxError> {
        if to_insert
            .iter()
            .any(|tag| is_too_deep(tag, self.nodes.len()))
        {
            return Err(ERROR_DATA_TOO_DEEP.create_without_context());
        }
        let mut modified_count = 0;
        for target in self.get_or_create(target, &|| NbtTag::List(Vec::new()))? {
            let Some(len) = collection_len(target) else {
                return Err(ERROR_EXPECTED_LIST
                    .create_without_context(TextComponent::text(target.to_string())));
            };
            let is_array = !matches!(target, NbtTag::List(_));
            let mut elements = collection_elements(target);
            let mut index = if index < 0 {
                len as i32 + index + 1
            } else {
                index
            };
            let mut modified = false;
            for tag in to_insert {
                let Some(at) = usize::try_from(index).ok().filter(|&i| i <= elements.len()) else {
                    return Err(ERROR_INVALID_INDEX
                        .create_without_context(TextComponent::text(index.to_string())));
                };
                if is_array && as_long(tag).is_none() {
                    continue;
                }
                elements.insert(at, tag.clone());
                index += 1;
                modified = true;
            }
            set_collection_elements(target, elements);
            modified_count += i32::from(modified);
        }
        Ok(modified_count)
    }

    /// Removes the tags at this path and returns how many there were.
    pub fn remove(&self, tag: &mut NbtTag) -> i32 {
        let Some((last, parents)) = self.nodes.split_last() else {
            return 0;
        };
        let mut current = vec![tag];
        for node in parents {
            let mut next = Vec::new();
            for parent in current {
                node.select(parent, None, &mut next);
            }
            current = next;
        }
        current
            .into_iter()
            .map(|parent| last.remove_tag(parent))
            .sum()
    }
}

impl std::fmt::Display for NbtPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.original)
    }
}

/// Argument type for parsing NBT Paths.
pub struct NbtPathArgumentType;

impl<S: crate::source::CommandSource> ArgumentType<S> for NbtPathArgumentType {
    type Item = NbtPath;

    fn parse(&self, reader: &mut StringReader) -> Result<Self::Item, CommandSyntaxError> {
        let mut nodes = Vec::new();
        let start = reader.cursor();
        let mut node_to_original_position = Vec::new();
        let mut first_node = true;

        while reader.can_read_char() && reader.peek() != Some(' ') {
            let node = parse_node(reader, first_node)?;
            nodes.push(node);
            node_to_original_position.push(reader.cursor() - start);
            first_node = false;
            if reader.can_read_char() {
                let next = reader.peek().unwrap();
                if next != ' ' && next != '[' && next != '{' {
                    reader.expect('.')?;
                }
            }
        }

        if nodes.is_empty() {
            return Err(ERROR_INVALID_NODE.create(reader));
        }

        let original = reader.string()[start..reader.cursor()].to_string();
        Ok(NbtPath::new(original, nodes, node_to_original_position))
    }

    fn client_side_parser(&'_ self) -> JavaClientArgumentType {
        JavaClientArgumentType::NbtPath
    }

    fn examples(&self) -> Vec<String> {
        examples!("foo", "foo.bar", "foo[0]", "[0]", "[]", "{foo:\"bar\"}")
    }
}

impl NbtPathArgumentType {
    pub fn get<'a, S: crate::source::CommandSource>(
        context: &'a CommandContext<S>,
        name: &'_ str,
    ) -> Result<&'a NbtPath, CommandSyntaxError> {
        context.get_argument(name)
    }
}

fn parse_node(
    reader: &mut StringReader,
    first_node: bool,
) -> Result<NbtPathNode, CommandSyntaxError> {
    let Some(peek) = reader.peek() else {
        return Err(ERROR_INVALID_NODE.create(reader));
    };
    match peek {
        '"' | '\'' => {
            let name = reader.read_string()?;
            read_object_node(reader, name)
        }
        '[' => {
            reader.skip();
            let Some(next) = reader.peek() else {
                return Err(ERROR_INVALID_NODE.create(reader));
            };
            if next == '{' {
                let pattern = parse_compound_pattern(reader)?;
                reader.expect(']')?;
                Ok(NbtPathNode::MatchElement(pattern))
            } else if next == ']' {
                reader.skip();
                Ok(NbtPathNode::AllElements)
            } else {
                let index = reader.read_int()?;
                reader.expect(']')?;
                Ok(NbtPathNode::IndexedElement(index))
            }
        }
        '{' => {
            if !first_node {
                return Err(ERROR_INVALID_NODE.create(reader));
            }
            let pattern = parse_compound_pattern(reader)?;
            Ok(NbtPathNode::MatchRootObject(pattern))
        }
        _ => {
            let name = read_unquoted_name(reader)?;
            read_object_node(reader, name)
        }
    }
}

fn read_object_node(
    reader: &mut StringReader,
    name: String,
) -> Result<NbtPathNode, CommandSyntaxError> {
    if name.is_empty() {
        return Err(ERROR_INVALID_NODE.create(reader));
    }
    if reader.peek() == Some('{') {
        let pattern = parse_compound_pattern(reader)?;
        Ok(NbtPathNode::MatchObject(name, pattern))
    } else {
        Ok(NbtPathNode::CompoundChild(name))
    }
}

fn read_unquoted_name(reader: &mut StringReader) -> Result<String, CommandSyntaxError> {
    let start = reader.cursor();
    while let Some(c) = reader.peek() {
        if is_allowed_in_unquoted_name(c) {
            reader.skip();
        } else {
            break;
        }
    }
    if reader.cursor() == start {
        return Err(ERROR_INVALID_NODE.create(reader));
    }
    Ok(reader.string()[start..reader.cursor()].to_string())
}

const fn is_allowed_in_unquoted_name(c: char) -> bool {
    !matches!(c, ' ' | '"' | '\'' | '[' | ']' | '.' | '{' | '}')
}

fn parse_compound_pattern(reader: &mut StringReader) -> Result<NbtTag, CommandSyntaxError> {
    match SnbtParser::parse_for_commands(reader)? {
        compound @ NbtTag::Compound(_) => Ok(compound),
        _ => Err(ERROR_INVALID_NODE.create(reader)),
    }
}
