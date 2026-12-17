use crate::context::string_range::StringRange;
use crate::errors::command_syntax_error::CommandSyntaxError;
use crate::errors::error_types::DISPATCHER_PARSE_EXCEPTION;
use crate::node::attached::NodeId;
use crate::node::dispatcher::CommandDispatcher;
use crate::node::tree::Tree;
use crate::node::{Command, RedirectModifier};
use crate::source::{CommandSource, DummySource};
use pumpkin_util::text::TextComponent;
use rustc_hash::FxHashMap;
use std::any::Any;
use std::sync::Arc;

/// Represents the current stage of the chain.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Stage {
    MODIFY,
    EXECUTE,
}

/// Represents a parsed node.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct ParsedNode {
    pub node: NodeId,
    pub range: StringRange,
}

/// Represents a suggestional context involving a node.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct SuggestionContext {
    pub parent: NodeId,
    pub starting_position: usize,
}

/// Represents a parsed argument of any type.
pub struct ParsedArgument {
    /// The range of this parsed argument.
    pub range: StringRange,

    /// The result of this parsed argument.
    pub result: Box<dyn Any + Send + Sync>,
}

impl ParsedArgument {
    /// Creates a new [`ParsedArgument`] from its range and resultant value.
    #[must_use]
    pub fn new(range: StringRange, result: Box<dyn Any + Send + Sync>) -> Self {
        Self { range, result }
    }
}

/// What was parsed for a part of a command, without the source that runs it.
pub struct ParsedContext<S: CommandSource = DummySource> {
    /// The input string ran as the command.
    pub input: Arc<str>,

    /// Arguments which have been parsed and
    /// can be fetched for command execution.
    pub arguments: FxHashMap<String, Arc<ParsedArgument>>,

    /// The tree this context is related to.
    pub tree: Arc<Tree<S>>,

    /// The root that this context will use, bound to the tree.
    /// Not necessarily the root node of the tree, however.
    pub root: NodeId,

    /// All the parsed nodes of the command.
    pub nodes: Vec<ParsedNode>,

    /// The string range of input.
    pub range: StringRange,

    /// The child context of this context.
    pub child: Option<Arc<Self>>,

    /// The redirect modifier of this context.
    pub modifier: RedirectModifier<S>,

    /// Whether this context forks or not.
    pub forks: bool,

    /// The command stored in this context which
    /// is run to get a command result.
    pub command: Option<Command<S>>,
}

impl<S: CommandSource> Drop for ParsedContext<S> {
    /// Unlinks the children one by one instead of dropping them recursively.
    fn drop(&mut self) {
        let mut next = self.child.take();
        while let Some(child) = next {
            next = Arc::into_inner(child).and_then(|mut child| child.child.take());
        }
    }
}

/// Represents the context used when commands are run.
#[derive(Clone)]
pub struct CommandContext<S: CommandSource = DummySource> {
    /// The source running the commands.
    pub source: Arc<S>,

    /// The parsed command. Contexts of different sources can share it.
    pub parsed: Arc<ParsedContext<S>>,
}

impl<S: CommandSource> std::ops::Deref for CommandContext<S> {
    type Target = S;

    fn deref(&self) -> &Self::Target {
        &self.source
    }
}

impl<S: CommandSource> CommandContext<S> {
    /// Returns a reference to a particular argument with type `T`.
    /// If it fails, an error with the appropriate message is returned.
    ///
    /// Ideally should be used with the `?` operator.
    ///
    /// # Example
    /// A simple example that takes two arguments specified from the node
    /// and returns their sum as the status output of the `Executor`:
    /// ```
    /// use pumpkin_command::context::command_context::CommandContext;
    /// use pumpkin_command::node::{CommandExecutor, CommandExecutorResult};
    ///
    /// struct Executor;
    /// impl CommandExecutor for Executor {
    ///     fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
    ///         // The `get_argument` method returns a `Result<&i32, CommandSyntaxError>`.
    ///         // We apply the `?` operator first, propagating the `CommandSyntaxError` if contained.
    ///         // Finally, we dereference the `&i32`, as `i32` implements Copy.
    ///         let operand1: i32 = *context.get_argument("operand1")?;
    ///         let operand2: i32 = *context.get_argument("operand2")?;
    ///         Ok(operand1 + operand2)
    ///     }
    /// }
    /// ```
    pub fn get_argument<T: 'static>(&self, name: &str) -> Result<&T, CommandSyntaxError> {
        // The errors below should never happen due to user input.
        // If an error below this comment is returned, that means the command was
        // improperly defined.
        //
        // Still, we provide helpful errors instead of panicking.

        let arg = self.parsed.arguments.get(name).ok_or_else(|| {
            DISPATCHER_PARSE_EXCEPTION.create_without_context(TextComponent::text(format!(
                "Could not find argument with name '{name}'"
            )))
        })?;
        let dyn_ref = &*arg.result;
        dyn_ref.downcast_ref::<T>().ok_or_else(|| {
            DISPATCHER_PARSE_EXCEPTION.create_without_context(TextComponent::text(format!(
                "Could not downcast argument '{name}'"
            )))
        })
    }
}

/// The contexts of a command, one for each redirect and the last one to execute.
#[derive(Clone)]
pub struct ContextChain<S: CommandSource = DummySource> {
    contexts: Arc<[Arc<ParsedContext<S>>]>,
    stage: usize,
}

impl<S: CommandSource> ContextChain<S> {
    /// Tries to flatten a [`CommandContext`]. If no command
    /// is available at the end of chain, [`None`] is returned.
    #[must_use]
    pub fn try_flatten(root: &CommandContext<S>) -> Option<Self> {
        let mut contexts = vec![root.parsed.clone()];
        while let Some(child) = contexts.last().and_then(|context| context.child.clone()) {
            contexts.push(child);
        }
        contexts.last()?.command.as_ref()?;
        Some(Self {
            contexts: contexts.into(),
            stage: 0,
        })
    }

    /// Gets the current stage of this context.
    #[must_use]
    pub fn get_stage(&self) -> Stage {
        if self.stage + 1 == self.contexts.len() {
            Stage::EXECUTE
        } else {
            Stage::MODIFY
        }
    }

    /// Gets a reference to the top context of this chain.
    #[must_use]
    pub fn get_top_context(&self) -> &Arc<ParsedContext<S>> {
        &self.contexts[self.stage]
    }

    /// Gets the next stage of this chain.
    #[must_use]
    pub fn next_stage(&self) -> Option<Self> {
        (self.get_stage() == Stage::MODIFY).then(|| Self {
            contexts: self.contexts.clone(),
            stage: self.stage + 1,
        })
    }
}

/// A builder that helps to create a [`CommandContext`].
///
/// This builder's lifetime is bound to the dispatcher provided to it.
#[derive(Clone)]
pub struct CommandContextBuilder<'a, S: CommandSource = DummySource> {
    /// The dispatcher this builder is related to.
    pub dispatcher: &'a CommandDispatcher<S>,

    /// The source running the commands.
    pub source: Arc<S>,

    /// Arguments which have been parsed and
    /// can be fetched for command execution.
    pub arguments: FxHashMap<String, Arc<ParsedArgument>>,

    /// The root that this context will use, bound to the tree
    /// Not necessarily the root node of the tree, however.
    pub root: NodeId,

    /// All the parsed nodes of the command.
    pub nodes: Vec<ParsedNode>,

    /// The string range of input.
    pub range: StringRange,

    /// The child context of this context.
    pub child: Option<Box<Self>>,

    /// The redirect modifier of this context.
    pub modifier: RedirectModifier<S>,

    /// Whether this context forks or not.
    pub forks: bool,

    /// The command stored in this context which
    /// is run to get a command result.
    pub command: Option<Command<S>>,
}

impl<'a, S: CommandSource> CommandContextBuilder<'a, S> {
    /// Creates a new [`CommandContextBuilder`] from the properties required to initialize one.
    ///
    /// Note that builder's lifetime is bound to the dispatcher provided to it.
    #[must_use]
    pub fn new(
        dispatcher: &'a CommandDispatcher<S>,
        source: Arc<S>,
        root: NodeId,
        start: usize,
    ) -> Self {
        CommandContextBuilder {
            dispatcher,
            source,
            arguments: FxHashMap::default(),
            root,
            nodes: Vec::new(),
            range: StringRange::at(start),
            child: None,
            modifier: RedirectModifier::KeepSource,
            forks: false,
            command: None,
        }
    }

    /// Builds the required [`CommandContext`], consuming itself in the process.
    #[must_use]
    pub fn build(self, input: &str) -> CommandContext<S> {
        CommandContext {
            source: self.source.clone(),
            parsed: Arc::new(self.build_parsed(&input.into())),
        }
    }

    /// Builds the deepest child first: a command can nest thousands of contexts, too many to
    /// recurse through.
    fn build_parsed(mut self, input: &Arc<str>) -> ParsedContext<S> {
        let mut builders = Vec::new();
        let mut next = self.child.take();
        while let Some(mut builder) = next {
            next = builder.child.take();
            builders.push(builder);
        }
        let child = builders.into_iter().rev().fold(None, |child, builder| {
            Some(Arc::new(builder.build_one(input, child)))
        });
        self.build_one(input, child)
    }

    fn build_one(self, input: &Arc<str>, child: Option<Arc<ParsedContext<S>>>) -> ParsedContext<S> {
        ParsedContext {
            input: input.clone(),
            arguments: self.arguments,
            tree: self.dispatcher.tree.clone(),
            root: self.root,
            nodes: self.nodes,
            range: self.range,
            child,
            modifier: self.modifier,
            forks: self.forks,
            command: self.command,
        }
    }

    /// Mutates itself with the new source set.
    pub fn with_source(&mut self, source: Arc<S>) {
        self.source = source;
    }

    /// Mutates itself with a new argument added.
    pub fn with_argument(&mut self, name: String, argument: Arc<ParsedArgument>) {
        self.arguments.insert(name, argument);
    }

    /// Mutates itself with the new command set.
    pub fn with_command(&mut self, command: Option<Command<S>>) {
        self.command = command;
    }

    /// Mutates itself with a new node added to this builder.
    pub fn with_node(&mut self, node: NodeId, range: StringRange) {
        self.nodes.push(ParsedNode { node, range });
        self.range = StringRange::encompass(self.range, range);
        self.modifier = self.dispatcher.tree[node].modifier().clone();
        self.forks = self.dispatcher.tree[node].forks();
    }

    /// Mutates itself with the new child set.
    pub fn with_child(&mut self, child: Self) {
        self.child = Some(Box::new(child));
    }

    /// Mutates the last child of this builder.
    #[must_use]
    pub fn last_child(&self) -> &Self {
        let mut result = self;
        while let Some(child) = &result.child {
            result = child;
        }
        result
    }

    /// Creates a [`SuggestionContext`] from the provided cursor position.
    ///
    /// # Panics
    ///
    /// Panics if the node couldn't be found before the cursor.
    #[must_use]
    pub fn find_suggestion_context(&self, cursor: usize) -> SuggestionContext {
        assert!(
            self.range.start <= cursor,
            "Could not find node before cursor"
        );
        if self.range.end < cursor {
            self.child.as_ref().map_or_else(
                || {
                    self.nodes.last().as_ref().map_or_else(
                        || SuggestionContext {
                            parent: self.root,
                            starting_position: self.range.start,
                        },
                        |last_node| SuggestionContext {
                            parent: last_node.node,
                            starting_position: last_node.range.end + 1,
                        },
                    )
                },
                |child| child.find_suggestion_context(cursor),
            )
        } else {
            let mut previous = self.root;
            for node in &self.nodes {
                let node_range = node.range;
                if (node_range.start..=node_range.end).contains(&cursor) {
                    return SuggestionContext {
                        parent: previous,
                        starting_position: node_range.start,
                    };
                }
                previous = node.node;
            }
            SuggestionContext {
                parent: previous,
                starting_position: self.range.start,
            }
        }
    }
}

#[cfg(test)]
mod test {
    use crate::argument_builder::{ArgumentBuilder, CommandArgumentBuilder};
    use crate::context::command_context::{
        CommandContext, CommandContextBuilder, ContextChain, ParsedArgument, Stage,
    };
    use crate::context::string_range::StringRange;
    use crate::errors::command_syntax_error::CommandSyntaxError;
    use crate::node::dispatcher::CommandDispatcher;
    use crate::node::tree::ROOT_NODE_ID;
    use crate::node::{CommandExecutor, CommandExecutorResult, RedirectModifier, Redirection};
    use crate::source::DummySource;
    use pumpkin_util::math::vector3::Vector3;
    use std::sync::Arc;

    struct TenExecutor;
    impl CommandExecutor for TenExecutor {
        fn execute(&self, _context: &CommandContext) -> CommandExecutorResult {
            Ok(10)
        }
    }

    // For testing purposes
    fn builder(dispatcher: &'_ CommandDispatcher) -> CommandContextBuilder<'_> {
        let mut builder =
            CommandContextBuilder::new(dispatcher, Arc::new(DummySource::dummy()), ROOT_NODE_ID, 0);

        let parsed_argument = ParsedArgument::new(StringRange::between(0, 1), Box::new(6789i32));

        builder.with_argument("foo".to_string(), Arc::new(parsed_argument));

        builder
    }

    #[test]
    fn get_argument() -> Result<(), CommandSyntaxError> {
        let dispatcher = CommandDispatcher::new();
        let builder = builder(&dispatcher);

        let context = builder.build("6789");
        assert_eq!(context.get_argument::<i32>("foo")?, &6789);

        Ok(())
    }

    #[test]
    fn get_nonexistent_argument() {
        let dispatcher = CommandDispatcher::new();
        let builder = builder(&dispatcher);

        let context = builder.build("6789");
        assert!(context.get_argument::<i32>("bar").is_err());
    }

    #[test]
    fn get_different_type_argument() {
        let dispatcher = CommandDispatcher::new();
        let builder = builder(&dispatcher);

        let context = builder.build("6789");
        assert!(context.get_argument::<f32>("foo").is_err());
    }

    #[test]
    fn execute_single_command_chain() {
        let mut dispatcher = CommandDispatcher::new();
        dispatcher
            .register(CommandArgumentBuilder::new("foo", "A test command").executes(TenExecutor));

        assert_eq!(
            dispatcher.execute_input("foo", &DummySource::dummy()),
            Ok(10)
        );
    }

    #[test]
    fn execute_redirected_command_chain() {
        let mut dispatcher = CommandDispatcher::new();
        dispatcher
            .register(CommandArgumentBuilder::new("foo", "A test command").executes(TenExecutor));
        dispatcher.register(
            CommandArgumentBuilder::new("bar", "Another test command").redirect(Redirection::Root),
        );

        assert_eq!(
            dispatcher.execute_input("bar foo", &DummySource::dummy()),
            Ok(10)
        );
    }

    #[test]
    fn single_stage_execution() {
        let mut dispatcher = CommandDispatcher::new();
        dispatcher
            .register(CommandArgumentBuilder::new("foo", "A test command").executes(TenExecutor));

        let source = Arc::new(DummySource::dummy());
        let result = dispatcher.parse_input("foo", &source);
        let top_context = result.context.build("foo");
        let chain = ContextChain::try_flatten(&top_context)
            .expect("The context should have properly flattened, as it has a command to execute");

        assert_eq!(chain.get_stage(), Stage::EXECUTE);
        assert!(chain.next_stage().is_none());
    }

    #[test]
    fn multi_stage_execution() {
        let mut dispatcher = CommandDispatcher::new();
        dispatcher
            .register(CommandArgumentBuilder::new("foo", "A test command").executes(TenExecutor));
        dispatcher.register(
            CommandArgumentBuilder::new("bar", "Another test command").redirect(Redirection::Root),
        );
        dispatcher.register(
            CommandArgumentBuilder::new("qux", "Yet another test command")
                .redirect(Redirection::Root),
        );

        let source = Arc::new(DummySource::dummy());
        let result = dispatcher.parse_input("bar qux foo", &source);
        let top_context = result.context.build("bar qux foo");
        let chain = ContextChain::try_flatten(&top_context)
            .expect("The context should have properly flattened, as it has a command to execute");
        assert_eq!(chain.get_stage(), Stage::MODIFY);

        let chain2 = chain
            .next_stage()
            .expect("There should have been the next stage");
        assert_eq!(chain2.get_stage(), Stage::MODIFY);

        let chain3 = chain2
            .next_stage()
            .expect("There should have been the next stage");
        assert_eq!(chain3.get_stage(), Stage::EXECUTE);
        assert!(chain3.next_stage().is_none());
    }

    #[test]
    fn missing_command() {
        let mut dispatcher = CommandDispatcher::new();
        dispatcher.register(CommandArgumentBuilder::new("foo", "A test command"));

        let source = DummySource::dummy();
        let result = dispatcher.parse_input("foo", &source);
        let top_context = result.context.build("foo");

        assert!(ContextChain::try_flatten(&top_context).is_none());
    }

    struct CustomExecutor;
    impl CommandExecutor for CustomExecutor {
        fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
            let source = &context.source;
            assert_eq!(source.position, Vector3::new(0f64, 10f64, 0f64));
            Ok(1)
        }
    }

    #[test]
    fn multi_stage_modifier_execution() {
        let mut dispatcher = CommandDispatcher::new();
        dispatcher.register(
            CommandArgumentBuilder::new("foo", "A test command").executes(CustomExecutor),
        );
        dispatcher.register(
            CommandArgumentBuilder::new("bar", "Another test command").redirect_with_modifier(
                Redirection::Root,
                RedirectModifier::Custom(Arc::new(|context: &CommandContext<DummySource>| {
                    let mut new_source = context.source.as_ref().clone();
                    new_source.position = Vector3::new(0f64, 10f64, 0f64);
                    Ok(vec![Arc::new(new_source)])
                })),
            ),
        );
        assert_eq!(
            dispatcher.execute_input("bar foo", &DummySource::dummy()),
            Ok(1)
        );
    }
}
