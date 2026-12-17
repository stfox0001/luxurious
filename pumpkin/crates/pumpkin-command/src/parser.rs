use std::borrow::Cow;

use crate::{
    errors::error_types::{AnyCommandErrorType, CommandErrorType},
    string_reader::StringReader,
};

/// How many levels a recursive parser goes deeper before it continues on a new stack.
pub(crate) const LEVELS_PER_STACK: usize = 64;

/// Runs a deep part of a recursive parser on a new thread with a large stack, so that deeply
/// nested input cannot overflow the stack of the calling thread. `None` if no thread could start.
pub(crate) fn on_new_stack<T: Send>(parse: impl FnOnce() -> T + Send) -> Option<T> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn_scoped(scope, parse)
            .ok()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
    })
}

/// A delayed version of `CommandSyntaxError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelayedCommandSyntaxError {
    pub error_type: &'static dyn AnyCommandErrorType,
    pub java_translation_key: &'static str,
    pub bedrock_translation_key: &'static str,
    pub arguments: Vec<Cow<'static, str>>,
}

#[derive(Debug, Default)]
pub struct ParserErrors {
    pub cursor: usize,
    pub command_error: Option<DelayedCommandSyntaxError>,
    pub suggestions: Vec<Cow<'static, str>>,
}

/// A trait so that a parser specializing
/// to keep track of errors don't need to keep track
/// of suggestions, and vice versa.
impl ParserErrors {
    pub fn simple_static(
        &mut self,
        reader: &StringReader,
        error_type: &'static CommandErrorType<0>,
        suggestions: &[&'static str],
    ) {
        self.store(
            reader,
            || DelayedCommandSyntaxError {
                error_type,
                java_translation_key: error_type.java_translation_key,
                bedrock_translation_key: error_type.bedrock_translation_key,
                arguments: vec![],
            },
            |entries| {
                for suggestion in suggestions {
                    entries.push(Cow::Borrowed(*suggestion));
                }
            },
        );
    }

    pub fn dynamic_static<A: Into<Cow<'static, str>>>(
        &mut self,
        reader: &StringReader,
        error_type: &'static CommandErrorType<1>,
        arg1: A,
        suggestions: &[&'static str],
    ) {
        self.store(
            reader,
            || DelayedCommandSyntaxError {
                error_type,
                java_translation_key: error_type.java_translation_key,
                bedrock_translation_key: error_type.bedrock_translation_key,
                arguments: vec![arg1.into()],
            },
            |entries| {
                for suggestion in suggestions {
                    entries.push(Cow::Borrowed(*suggestion));
                }
            },
        );
    }

    pub fn simple(
        &mut self,
        reader: &StringReader,
        error_type: &'static CommandErrorType<0>,
        suggestions: Vec<String>,
    ) {
        self.store(
            reader,
            || DelayedCommandSyntaxError {
                error_type,
                java_translation_key: error_type.java_translation_key,
                bedrock_translation_key: error_type.bedrock_translation_key,
                arguments: vec![],
            },
            |entries| {
                for suggestion in suggestions {
                    entries.push(Cow::Owned(suggestion));
                }
            },
        );
    }

    pub fn dynamic<A: Into<Cow<'static, str>>>(
        &mut self,
        reader: &StringReader,
        error_type: &'static CommandErrorType<1>,
        arg1: A,
        suggestions: Vec<String>,
    ) {
        self.store(
            reader,
            || DelayedCommandSyntaxError {
                error_type,
                java_translation_key: error_type.java_translation_key,
                bedrock_translation_key: error_type.bedrock_translation_key,
                arguments: vec![arg1.into()],
            },
            |entries| {
                for suggestion in suggestions {
                    entries.push(Cow::Owned(suggestion));
                }
            },
        );
    }

    #[inline]
    fn store(
        &mut self,
        reader: &StringReader,
        error: impl FnOnce() -> DelayedCommandSyntaxError,
        suggestions: impl FnOnce(&mut Vec<Cow<'static, str>>),
    ) {
        let current = self.cursor;
        let new = reader.cursor();

        if self.command_error.is_none() || new > current {
            self.command_error = Some(error());
            self.cursor = new;
            self.suggestions.clear();
            suggestions(&mut self.suggestions);
        } else if new == current {
            suggestions(&mut self.suggestions);
        }
    }
}

/// A trait that rule-like parsers like `SnbtParser` implement.
pub trait Parser<'r, 's> {
    fn state_mut(&mut self) -> (&mut StringReader<'s>, &mut ParserErrors);

    /// Records that a simple error occurred while parsing, and adds suggestions to counteract it.
    fn store_simple_error_and_suggest(
        &mut self,
        error_type: &'static CommandErrorType<0>,
        suggestions: &[&'static str],
    ) {
        let (reader, errors) = self.state_mut();
        errors.simple_static(reader, error_type, suggestions);
    }

    /// Records that a dynamic error occurred while parsing, and adds suggestions to counteract it.
    fn store_dynamic_error_and_suggest(
        &mut self,
        error_type: &'static CommandErrorType<1>,
        arg1: impl Into<Cow<'static, str>>,
        suggestions: &[&'static str],
    ) {
        let (reader, errors) = self.state_mut();
        errors.dynamic_static(reader, error_type, arg1, suggestions);
    }

    /// Records that a simple error occurred while parsing.
    fn store_simple_error(&mut self, error_type: &'static CommandErrorType<0>) {
        let (reader, errors) = self.state_mut();
        errors.simple(reader, error_type, Vec::new());
    }

    /// Records that a dynamic error occurred while parsing.
    fn store_dynamic_error(
        &mut self,
        error_type: &'static CommandErrorType<1>,
        arg1: impl Into<Cow<'static, str>>,
    ) {
        let (reader, errors) = self.state_mut();
        errors.dynamic(reader, error_type, arg1, Vec::new());
    }
}
