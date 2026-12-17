use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use pumpkin_command::context::command_context::ContextChain;
use pumpkin_command::execution::InstantiatedFunction;
use pumpkin_data::translation;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::text::TextComponent;
use rayon::prelude::*;
use tracing::error;

use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::{CommandSender, CommandSource};
use crate::server::Server;

const MAX_LINE_LENGTH: usize = 2_000_000;
const MAX_CACHED_INSTANCES: usize = 8;

type Instance = Arc<InstantiatedFunction<CommandSource>>;

/// An entry of a function tag file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionTagEntry {
    pub id: String,
    pub is_tag: bool,
    pub required: bool,
}

/// A command with `$(variable)`s.
#[derive(Debug, PartialEq, Eq)]
struct MacroTemplate {
    segments: Vec<String>,
    variables: Vec<String>,
}

impl MacroTemplate {
    fn parse(input: &str) -> Result<Self, String> {
        let mut segments = Vec::new();
        let mut variables = Vec::new();
        let mut rest = input;
        while let Some((segment, after)) = rest.split_once("$(") {
            let Some((variable, after)) = after.split_once(')') else {
                return Err("Unterminated macro variable".to_owned());
            };
            if !variable.chars().all(|c| c.is_alphanumeric() || c == '_') {
                return Err(format!("Invalid macro variable name '{variable}'"));
            }
            segments.push(segment.to_owned());
            variables.push(variable.to_owned());
            rest = after;
        }
        if variables.is_empty() {
            return Err("No variables in macro".to_owned());
        }
        segments.push(rest.to_owned());
        Ok(Self {
            segments,
            variables,
        })
    }

    fn substitute(&self, value: impl Fn(&str) -> String) -> String {
        let mut result = String::new();
        for (i, segment) in self.segments.iter().enumerate() {
            result.push_str(segment);
            if let Some(variable) = self.variables.get(i) {
                result.push_str(&value(variable));
            }
        }
        result
    }
}

enum Line {
    Command(ContextChain<CommandSource>),
    Macro(MacroTemplate),
}

pub struct CommandFunction {
    pub id: Arc<str>,
    lines: Vec<Line>,
    /// The variables of the macros, in the order they first appear.
    parameters: Vec<String>,
    /// What the function runs, for each of the last arguments. Without macros there is one.
    instances: Mutex<VecDeque<(Vec<String>, Instance)>>,
}

/// A value as macros insert it.
fn macro_value(tag: &NbtTag) -> String {
    match tag {
        NbtTag::Float(value) => format_decimal(f64::from(*value)),
        NbtTag::Double(value) => format_decimal(*value),
        NbtTag::Byte(value) => value.to_string(),
        NbtTag::Short(value) => value.to_string(),
        NbtTag::Long(value) => value.to_string(),
        NbtTag::String(value) => value.to_string(),
        _ => tag.to_string(),
    }
}

/// `DecimalFormat("#")` with up to 15 fraction digits: there is no zero before the point.
fn format_decimal(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_owned();
    }
    let sign = if value.is_sign_negative() { "-" } else { "" };
    let value = value.abs();
    if value.is_infinite() {
        return format!("{sign}\u{221e}");
    }
    let shortest = value.to_string();
    let digits = match shortest.split_once('.') {
        Some((_, fraction)) if fraction.len() > 15 => format!("{value:.15}"),
        _ => shortest,
    };
    let digits = match digits.split_once('.') {
        Some((integer, fraction)) => {
            let fraction = fraction.trim_end_matches('0');
            if fraction.is_empty() {
                integer.to_owned()
            } else {
                format!("{}.{fraction}", integer.trim_start_matches('0'))
            }
        }
        None => digits,
    };
    format!("{sign}{digits}")
}

/// The lines that contain commands with their numbers. A backslash continues a line.
fn join_lines(text: &str) -> Result<Vec<(usize, String)>, String> {
    let mut result = Vec::new();
    let mut lines = text.lines().enumerate();
    while let Some((i, line)) = lines.next() {
        let mut line = line.trim().to_owned();
        while line.ends_with('\\') {
            let Some((_, next)) = lines.next() else {
                return Err("Line continuation at end of file".to_owned());
            };
            line.pop();
            line.push_str(next.trim());
            check_length(&line)?;
        }
        check_length(&line)?;
        if !line.is_empty() && !line.starts_with('#') {
            result.push((i + 1, line));
        }
    }
    Ok(result)
}

fn check_length(line: &str) -> Result<(), String> {
    if line.len() > MAX_LINE_LENGTH {
        let start: String = line.chars().take(512).collect();
        return Err(format!(
            "Command too long: {} characters, contents: {start}...",
            line.len()
        ));
    }
    Ok(())
}

impl CommandFunction {
    fn compile(
        id: &str,
        text: &str,
        dispatcher: &CommandDispatcher,
        source: &CommandSource,
    ) -> Result<Self, String> {
        let mut parameters: Vec<String> = Vec::new();
        let mut lines = Vec::new();
        for (number, line) in join_lines(text)? {
            if let Some(command) = line.strip_prefix('/') {
                if command.starts_with('/') {
                    return Err(format!(
                        "Unknown or invalid command '{line}' on line {number} (if you intended to make a comment, use '#' not '//')"
                    ));
                }
                let name = command.split(|c: char| !is_unquoted(c)).next();
                return Err(format!(
                    "Unknown or invalid command '{line}' on line {number} (did you mean '{}'? Do not use a preceding forwards slash.)",
                    name.unwrap_or_default()
                ));
            }
            if let Some(template) = line.strip_prefix('$') {
                let template = MacroTemplate::parse(template).map_err(|error| {
                    format!("Can't parse function line {number}: '{template}': {error}")
                })?;
                for variable in &template.variables {
                    if !parameters.contains(variable) {
                        parameters.push(variable.clone());
                    }
                }
                lines.push(Line::Macro(template));
            } else {
                let command = dispatcher.parse_command(&line, source).map_err(|error| {
                    format!(
                        "Whilst parsing command on line {number}: {}",
                        error_text(&error)
                    )
                })?;
                lines.push(Line::Command(command));
            }
        }
        Ok(Self {
            id: id.into(),
            lines,
            parameters,
            instances: Mutex::default(),
        })
    }

    #[must_use]
    pub const fn is_macro(&self) -> bool {
        !self.parameters.is_empty()
    }

    /// The commands of the function with the macros filled in.
    pub fn instantiate(
        &self,
        arguments: Option<&NbtCompound>,
        server: &Arc<Server>,
    ) -> Result<Instance, TextComponent> {
        let id = || TextComponent::text(self.id.to_string());
        let mut values = Vec::with_capacity(self.parameters.len());
        if !self.parameters.is_empty() {
            let Some(arguments) = arguments else {
                return Err(TextComponent::translate_cross(
                    translation::java::COMMANDS_FUNCTION_ERROR_MISSING_ARGUMENTS,
                    translation::java::COMMANDS_FUNCTION_ERROR_MISSING_ARGUMENTS,
                    [id()],
                ));
            };
            for parameter in &self.parameters {
                let Some(value) = arguments.child_tags.get(parameter.as_str()) else {
                    return Err(TextComponent::translate_cross(
                        translation::java::COMMANDS_FUNCTION_ERROR_MISSING_ARGUMENT,
                        translation::java::COMMANDS_FUNCTION_ERROR_MISSING_ARGUMENT,
                        [id(), TextComponent::text(parameter.clone())],
                    ));
                };
                values.push(macro_value(value));
            }
        }

        let mut instances = self
            .instances
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = instances.iter().position(|(key, _)| *key == values) {
            if index + 1 != instances.len()
                && let Some(instance) = instances.remove(index)
            {
                instances.push_back(instance);
            }
            return Ok(instances[instances.len() - 1].1.clone());
        }

        let dispatcher = server.command_dispatcher.load();
        let source = CommandSender::Dummy.into_source(server);
        let mut commands = Vec::with_capacity(self.lines.len());
        for line in &self.lines {
            commands.push(match line {
                Line::Command(command) => command.clone(),
                Line::Macro(template) => {
                    let command = template.substitute(|variable| {
                        self.parameters
                            .iter()
                            .position(|parameter| parameter == variable)
                            .map_or_else(String::new, |index| values[index].clone())
                    });
                    check_length(&command)
                        .and_then(|()| {
                            dispatcher
                                .parse_command(&command, &source)
                                .map_err(|error| error_text(&error))
                        })
                        .map_err(|error| {
                            TextComponent::translate_cross(
                                translation::java::COMMANDS_FUNCTION_ERROR_PARSE,
                                translation::java::COMMANDS_FUNCTION_ERROR_PARSE,
                                [
                                    id(),
                                    TextComponent::text(command.clone()),
                                    TextComponent::text(error),
                                ],
                            )
                        })?
                }
            });
        }
        let instance = Arc::new(InstantiatedFunction {
            id: self.id.clone(),
            commands,
        });
        if instances.len() >= MAX_CACHED_INSTANCES {
            instances.pop_front();
        }
        instances.push_back((values, instance.clone()));
        Ok(instance)
    }
}

const fn is_unquoted(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+')
}

/// The message of a command error with the place in the command.
fn error_text(error: &CommandSyntaxError) -> String {
    let message = error.message.clone().get_text();
    let Some(context) = &error.context else {
        return message;
    };
    let before = &context.input[..context.cursor.min(context.input.len())];
    let mut start = before.len().saturating_sub(10);
    while !before.is_char_boundary(start) {
        start += 1;
    }
    let dots = if start > 0 { "..." } else { "" };
    format!(
        "{message} at position {}: {dots}{}<--[HERE]",
        before.chars().count(),
        &before[start..]
    )
}

#[derive(Default)]
struct Compiled {
    functions: HashMap<String, Arc<CommandFunction>>,
    tags: HashMap<String, Vec<Arc<CommandFunction>>>,
}

/// The functions of all data packs. They are compiled when the first one is needed, so that the
/// commands of plugins are known.
#[derive(Default)]
pub struct FunctionLibrary {
    texts: HashMap<String, String>,
    tags: HashMap<String, Vec<FunctionTagEntry>>,
    compiled: OnceLock<Compiled>,
}

impl FunctionLibrary {
    #[must_use]
    pub const fn new(
        texts: HashMap<String, String>,
        tags: HashMap<String, Vec<FunctionTagEntry>>,
    ) -> Self {
        Self {
            texts,
            tags,
            compiled: OnceLock::new(),
        }
    }

    #[must_use]
    pub const fn texts(&self) -> &HashMap<String, String> {
        &self.texts
    }

    fn compiled(&self, server: &Arc<Server>) -> &Compiled {
        self.compiled.get_or_init(|| {
            if self.texts.is_empty() && self.tags.is_empty() {
                return Compiled::default();
            }
            let dispatcher = server.command_dispatcher.load();
            let source = CommandSender::Dummy.into_source(server);
            let compile = |(id, text): (&String, &String)| {
                let compiled = CommandFunction::compile(id, text, &dispatcher, &source);
                match compiled {
                    Ok(function) => Some((id.clone(), Arc::new(function))),
                    Err(error) => {
                        error!("Failed to load function {id}: {error}");
                        None
                    }
                }
            };
            // The first use may come from a chain (`/function`, `/reload`) or a region element
            // running on a region pool thread: a rayon join there could wait for a stolen region
            // job (FINAL R2, R4; B1). Those compile serially, and so does any rayon worker: while
            // it waits in its join it could steal a region turn that waits at a gate, and an
            // element that reads the library meanwhile waits for this `OnceLock` (a wait the gate
            // cannot see). Only a thread outside every pool (the first `tick_functions` on G, a
            // load) compiles in parallel; it only waits for the compile's own pure jobs.
            let parallel = rayon::current_thread_index().is_none()
                && crate::server::regions::access::parallel_allowed_here();
            let functions: HashMap<_, _> = if parallel {
                self.texts.par_iter().filter_map(compile).collect()
            } else {
                self.texts.iter().filter_map(compile).collect()
            };
            let tags = resolve_tags(&self.tags, &functions);
            Compiled { functions, tags }
        })
    }

    #[must_use]
    pub fn get(&self, server: &Arc<Server>, id: &str) -> Option<Arc<CommandFunction>> {
        self.compiled(server).functions.get(id).cloned()
    }

    #[must_use]
    pub fn get_tag(&self, server: &Arc<Server>, id: &str) -> Option<Vec<Arc<CommandFunction>>> {
        self.compiled(server).tags.get(id).cloned()
    }

    #[must_use]
    pub fn has_tag(&self, server: &Arc<Server>, id: &str) -> bool {
        self.compiled(server).tags.contains_key(id)
    }

    /// The names of all functions, and of all tags with a `#`.
    #[must_use]
    pub fn names(&self, server: &Arc<Server>) -> Vec<String> {
        let compiled = self.compiled(server);
        let tags = compiled.tags.keys().map(|tag| format!("#{tag}"));
        tags.chain(compiled.functions.keys().cloned()).collect()
    }
}

/// Replaces the references in tags. A tag with a missing required entry is left out.
fn resolve_tags<T: Clone>(
    tags: &HashMap<String, Vec<FunctionTagEntry>>,
    functions: &HashMap<String, T>,
) -> HashMap<String, Vec<T>> {
    fn resolve<'a>(
        id: &'a str,
        tags: &'a HashMap<String, Vec<FunctionTagEntry>>,
        is_function: &dyn Fn(&str) -> bool,
        resolved: &mut HashMap<&'a str, Option<Vec<&'a str>>>,
    ) {
        if resolved.contains_key(id) {
            return;
        }
        // A tag that contains itself does not find itself.
        resolved.insert(id, None);
        let mut seen = HashSet::new();
        let mut result = Vec::new();
        let mut missing = Vec::new();
        for entry in &tags[id] {
            let mut add = |function| {
                if seen.insert(function) {
                    result.push(function);
                }
            };
            if entry.is_tag {
                let tag = tags.get_key_value(&entry.id).and_then(|(tag, _)| {
                    resolve(tag, tags, is_function, resolved);
                    resolved[tag.as_str()].as_ref()
                });
                if let Some(functions) = tag {
                    functions.iter().copied().for_each(add);
                } else if entry.required {
                    missing.push(format!("#{}", entry.id));
                }
            } else if is_function(&entry.id) {
                add(entry.id.as_str());
            } else if entry.required {
                missing.push(entry.id.clone());
            }
        }
        if missing.is_empty() {
            resolved.insert(id, Some(result));
        } else {
            error!(
                "Couldn't load tag {id} as it is missing following references: {}",
                missing.join(", ")
            );
        }
    }

    let mut resolved = HashMap::new();
    for id in tags.keys() {
        resolve(id, tags, &|id| functions.contains_key(id), &mut resolved);
    }
    resolved
        .into_iter()
        .filter_map(|(id, entries)| {
            let functions = entries?.into_iter().map(|id| functions[id].clone());
            Some((id.to_owned(), functions.collect()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_joined_and_comments_left_out() {
        let text = "# comment\n  say a \\\n   b\\\n  c\r\n\n#x\\\ny\nsay d";
        assert_eq!(
            join_lines(text),
            Ok(vec![(2, "say a bc".to_owned()), (8, "say d".to_owned())])
        );
        assert!(join_lines("say a\\").is_err());
    }

    #[test]
    fn macros_replace_their_variables() {
        let template = MacroTemplate::parse("say $(a) $ $b $(b_1)$(a)!").unwrap();
        assert_eq!(template.variables, ["a", "b_1", "a"]);
        assert_eq!(
            template.substitute(|v| format!("<{v}>")),
            "say <a> $ $b <b_1><a>!"
        );
        assert!(MacroTemplate::parse("say a").is_err());
        assert!(MacroTemplate::parse("say $(a").is_err());
        assert!(MacroTemplate::parse("say $(a b)").is_err());
    }

    #[test]
    fn macro_numbers_have_no_type_and_no_leading_zero() {
        for (tag, text) in [
            (NbtTag::Double(0.0), "0"),
            (NbtTag::Double(-0.5), "-.5"),
            (NbtTag::Double(1.5), "1.5"),
            (NbtTag::Float(0.1), ".100000001490116"),
            (NbtTag::Double(1.2345e22), "12345000000000000000000"),
            (NbtTag::Double(1.0e-16), "0"),
            (NbtTag::Double(6.0e-16), ".000000000000001"),
            (NbtTag::Double(0.1 + 0.2), ".3"),
            (NbtTag::Byte(1), "1"),
            (NbtTag::String("a b".into()), "a b"),
            (NbtTag::List(vec![NbtTag::Byte(1)]), "[1b]"),
        ] {
            assert_eq!(macro_value(&tag), text);
        }
    }

    #[test]
    fn tags_resolve_references() {
        let entry = |id: &str, required| FunctionTagEntry {
            id: id.trim_start_matches('#').to_owned(),
            is_tag: id.starts_with('#'),
            required,
        };
        let functions = HashMap::from([("a".to_owned(), 'a'), ("b".to_owned(), 'b')]);
        let tags = HashMap::from([
            (
                "all".to_owned(),
                vec![
                    entry("b", true),
                    entry("#some", true),
                    entry("x", false),
                    entry("#y", false),
                ],
            ),
            ("some".to_owned(), vec![entry("a", true), entry("b", true)]),
            (
                "broken".to_owned(),
                vec![entry("a", true), entry("x", true)],
            ),
        ]);
        let resolved = resolve_tags(&tags, &functions);
        assert_eq!(resolved["all"], ['b', 'a']);
        assert_eq!(resolved["some"], ['a', 'b']);
        assert!(!resolved.contains_key("broken"));
    }
}
