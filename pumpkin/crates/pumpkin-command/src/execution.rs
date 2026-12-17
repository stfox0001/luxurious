//! Runs commands and functions the way vanilla does: everything that has to run stands in a
//! queue, so that functions can call each other without using the stack.

use crate::context::command_context::{CommandContext, ContextChain, ParsedContext, Stage};
use crate::errors::command_syntax_error::CommandSyntaxError;
use crate::errors::error_types::CommandErrorType;
use crate::node::RedirectModifier;
use crate::source::{CommandSource, DummySource, ResultValueTaker, ReturnValue};
use pumpkin_data::translation::java::COMMAND_FORKLIMIT;
use pumpkin_util::text::TextComponent;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use tracing::{error, info};

const MAX_QUEUE_DEPTH: usize = 10_000_000;

const ERROR_FORK_LIMIT_REACHED: CommandErrorType<1> =
    CommandErrorType::new(COMMAND_FORKLIMIT, COMMAND_FORKLIMIT);

/// How the rest of a command is run.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct ChainModifiers {
    /// The command may run for several sources: errors are not reported.
    pub forked: bool,
    /// The result of the command is the result of the running function (`return run`).
    pub returns: bool,
}

/// The commands of a function, ready to run.
pub struct InstantiatedFunction<S: CommandSource = DummySource> {
    pub id: Arc<str>,
    pub commands: Vec<ContextChain<S>>,
}

#[derive(Clone, Copy)]
enum Discard {
    All,
    AtDepth(usize),
}

/// The function call, or the typed command, that an entry of the queue belongs to.
pub struct Frame {
    depth: usize,
    return_value: ResultValueTaker,
    discard: Discard,
}

impl Frame {
    #[must_use]
    pub const fn return_value_consumer(&self) -> &ResultValueTaker {
        &self.return_value
    }
}

type Task<S> = Box<dyn FnOnce(&mut ExecutionControl<'_, S>)>;

enum Action<S: CommandSource> {
    /// Runs the redirects of a command and queues the command itself.
    BuildContexts {
        command: ContextChain<S>,
        modifiers: ChainModifiers,
        original_source: Arc<S>,
        sources: Vec<Arc<S>>,
    },
    /// Runs a command for `sources[index]` and the sources after it.
    Execute {
        context: Arc<ParsedContext<S>>,
        modifiers: ChainModifiers,
        sources: Arc<[Arc<S>]>,
        index: usize,
    },
    CallFunction {
        function: Arc<InstantiatedFunction<S>>,
        source: Arc<S>,
        result: ResultValueTaker,
        return_parent_frame: bool,
    },
    /// Runs the commands of a function from `index` on.
    ContinueFunction {
        function: Arc<InstantiatedFunction<S>>,
        source: Arc<S>,
        index: usize,
    },
    /// Ends the frame as failed, when no function before has returned.
    Fallthrough,
    Task(Task<S>),
}

struct Entry<S: CommandSource> {
    frame: Arc<Frame>,
    action: Action<S>,
}

/// A command that queues further work, such as `function` and `return`, instead of giving its
/// result at once. An error is reported to the source, and its callbacks get a failure.
pub trait QueuedExecutor<S: CommandSource = DummySource>: Send + Sync {
    fn run(
        &self,
        context: &CommandContext<S>,
        modifiers: ChainModifiers,
        control: &mut ExecutionControl<'_, S>,
    ) -> Result<(), CommandSyntaxError>;
}

/// Everything that a [`QueuedModifier`] works with.
pub struct ModifierStep<S: CommandSource = DummySource> {
    /// The command with the redirect of the modifier on top.
    pub chain: ContextChain<S>,
    pub modifiers: ChainModifiers,
    pub original_source: Arc<S>,
    pub sources: Vec<Arc<S>>,
}

/// A redirect that queues the rest of its command itself, such as `return run`.
pub trait QueuedModifier<S: CommandSource = DummySource>: Send + Sync {
    fn apply(&self, step: ModifierStep<S>, control: &mut ExecutionControl<'_, S>);
}

/// The queue together with the frame of the entry that runs.
pub struct ExecutionControl<'a, S: CommandSource = DummySource> {
    context: &'a mut ExecutionContext<S>,
    frame: Arc<Frame>,
}

impl<S: CommandSource> ExecutionControl<'_, S> {
    #[must_use]
    pub fn current_frame(&self) -> &Frame {
        &self.frame
    }

    /// Reports an error, unless the command is forked.
    pub fn handle_error(&mut self, source: &S, error: CommandSyntaxError, forked: bool) {
        self.context.handle_error(source, error, forked);
    }

    fn queue(&mut self, action: Action<S>) {
        self.context.queue_next(Entry {
            frame: self.frame.clone(),
            action,
        });
    }

    pub fn queue_task(&mut self, task: impl FnOnce(&mut ExecutionControl<'_, S>) + 'static) {
        self.queue(Action::Task(Box::new(task)));
    }

    pub fn queue_fallthrough(&mut self) {
        self.queue(Action::Fallthrough);
    }

    /// Queues a function. With `return_parent_frame` a `return` in it also ends this frame.
    pub fn queue_function(
        &mut self,
        function: Arc<InstantiatedFunction<S>>,
        source: Arc<S>,
        result: ResultValueTaker,
        return_parent_frame: bool,
    ) {
        self.queue(Action::CallFunction {
            function,
            source,
            result,
            return_parent_frame,
        });
    }

    /// Queues the rest of a command, after the redirect on top of `step`.
    pub fn queue_continuation(&mut self, step: ModifierStep<S>) {
        let Some(command) = step.chain.next_stage() else {
            return;
        };
        self.queue(Action::BuildContexts {
            command,
            modifiers: step.modifiers,
            original_source: step.original_source,
            sources: step.sources,
        });
    }

    /// Queues a call in a frame of its own, whose return value goes to `output`.
    pub fn queue_isolated(
        &mut self,
        output: ResultValueTaker,
        task: impl FnOnce(&mut ExecutionControl<'_, S>) + 'static,
    ) {
        self.queue_task(move |control| {
            let depth = control.frame.depth + 1;
            task(&mut ExecutionControl {
                frame: Arc::new(Frame {
                    depth,
                    return_value: output,
                    discard: Discard::AtDepth(depth),
                }),
                context: &mut *control.context,
            });
        });
    }

    /// Removes everything of the current frame that has not run yet.
    pub fn discard_frame(&mut self) {
        match self.frame.discard {
            Discard::All => self.context.queue.clear(),
            Discard::AtDepth(depth) => {
                while self
                    .context
                    .queue
                    .front()
                    .is_some_and(|entry| entry.frame.depth >= depth)
                {
                    self.context.queue.pop_front();
                }
            }
        }
    }

    /// Ends the current frame with a value.
    pub fn return_from_frame(&mut self, value: ReturnValue) {
        self.frame.return_value.call(value);
        self.discard_frame();
    }
}

/// The queue of one typed command, or of one function that the server runs.
pub struct ExecutionContext<S: CommandSource = DummySource> {
    command_limit: usize,
    fork_limit: usize,
    quota: usize,
    queue: VecDeque<Entry<S>>,
    new_entries: Vec<Entry<S>>,
    overflow: bool,
    /// Set when the caller wants the error of the typed command instead of the source.
    captured: Option<Arc<Mutex<Captured>>>,
}

#[derive(Default)]
struct Captured {
    value: i32,
    error: Option<CommandSyntaxError>,
}

impl<S: CommandSource> ExecutionContext<S> {
    fn new(source: &S) -> Self {
        let (command_limit, fork_limit) = source.execution_limits();
        Self {
            command_limit,
            fork_limit,
            quota: command_limit,
            queue: VecDeque::new(),
            new_entries: Vec::new(),
            overflow: false,
            captured: None,
        }
    }

    /// Runs a command. Errors go to the source.
    pub fn run_command(command: ContextChain<S>, source: Arc<S>) {
        Self::new(&source).run_top_level(command, source);
    }

    /// Runs a command and gives its result, or the first error, to the caller. The result of a
    /// forked command is the number of sources it was successful for.
    pub fn run_command_captured(
        command: ContextChain<S>,
        source: Arc<S>,
    ) -> Result<i32, CommandSyntaxError> {
        let mut context = Self::new(&source);
        let captured = Arc::new(Mutex::new(Captured::default()));
        context.captured = Some(captured.clone());
        context.run_top_level(command, source);
        let captured =
            std::mem::take(&mut *captured.lock().unwrap_or_else(PoisonError::into_inner));
        captured.error.map_or(Ok(captured.value), Err)
    }

    /// Runs a function that no command has called.
    pub fn run_function(function: Arc<InstantiatedFunction<S>>, source: Arc<S>) {
        let mut context = Self::new(&source);
        let result = source.result_taker().clone();
        context.queue_top_level(Action::CallFunction {
            function,
            source,
            result,
            return_parent_frame: false,
        });
        context.run();
    }

    fn run_top_level(&mut self, command: ContextChain<S>, source: Arc<S>) {
        self.queue_top_level(Action::BuildContexts {
            command,
            modifiers: ChainModifiers::default(),
            original_source: source.clone(),
            sources: vec![source],
        });
        self.run();
    }

    fn queue_top_level(&mut self, action: Action<S>) {
        self.queue_next(Entry {
            frame: Arc::new(Frame {
                depth: 0,
                return_value: ResultValueTaker::new(),
                discard: Discard::All,
            }),
            action,
        });
    }

    fn queue_next(&mut self, entry: Entry<S>) {
        if self.new_entries.len() + self.queue.len() > MAX_QUEUE_DEPTH {
            self.overflow = true;
            self.new_entries.clear();
            self.queue.clear();
        }
        if !self.overflow {
            self.new_entries.push(entry);
        }
    }

    const fn increment_cost(&mut self) {
        self.quota = self.quota.saturating_sub(1);
    }

    fn handle_error(&self, source: &S, error: CommandSyntaxError, forked: bool) {
        if forked {
            return;
        }
        if let Some(captured) = &self.captured {
            captured
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .error
                .get_or_insert(error);
        } else {
            source.send_error(error.message);
        }
    }

    fn run(&mut self) {
        loop {
            for entry in self.new_entries.drain(..).rev() {
                self.queue.push_front(entry);
            }
            if self.quota == 0 {
                info!(
                    "Command execution stopped due to limit (executed {} commands)",
                    self.command_limit
                );
                break;
            }
            let Some(entry) = self.queue.pop_front() else {
                break;
            };
            self.run_entry(entry);
            if self.overflow {
                error!(
                    "Command execution stopped due to command queue overflow (max {MAX_QUEUE_DEPTH})"
                );
                break;
            }
        }
    }

    fn run_entry(&mut self, entry: Entry<S>) {
        let frame = entry.frame;
        match entry.action {
            Action::BuildContexts {
                command,
                modifiers,
                original_source,
                sources,
            } => self.build_contexts(&frame, command, modifiers, original_source, sources),
            Action::Execute {
                context,
                modifiers,
                sources,
                index,
            } => {
                let source = sources[index].clone();
                if index + 1 < sources.len() {
                    self.new_entries.push(Entry {
                        frame: frame.clone(),
                        action: Action::Execute {
                            context: context.clone(),
                            modifiers,
                            sources,
                            index: index + 1,
                        },
                    });
                }
                self.execute(&frame, context, modifiers, source);
            }
            Action::CallFunction {
                function,
                source,
                result,
                return_parent_frame,
            } => {
                self.increment_cost();
                let depth = frame.depth + 1;
                let frame = Arc::new(Frame {
                    depth,
                    return_value: result,
                    discard: if return_parent_frame {
                        frame.discard
                    } else {
                        Discard::AtDepth(depth)
                    },
                });
                if !function.commands.is_empty() {
                    self.queue_next(Entry {
                        frame,
                        action: Action::ContinueFunction {
                            function,
                            source,
                            index: 0,
                        },
                    });
                }
            }
            Action::ContinueFunction {
                function,
                source,
                index,
            } => {
                self.queue_next(Entry {
                    frame: frame.clone(),
                    action: Action::BuildContexts {
                        command: function.commands[index].clone(),
                        modifiers: ChainModifiers::default(),
                        original_source: source.clone(),
                        sources: vec![source.clone()],
                    },
                });
                if index + 1 < function.commands.len() {
                    self.queue_next(Entry {
                        frame,
                        action: Action::ContinueFunction {
                            function,
                            source,
                            index: index + 1,
                        },
                    });
                }
            }
            Action::Fallthrough => ExecutionControl {
                context: self,
                frame,
            }
            .return_from_frame(ReturnValue::Failure),
            Action::Task(task) => task(&mut ExecutionControl {
                context: self,
                frame,
            }),
        }
    }

    #[expect(clippy::too_many_lines)]
    fn build_contexts(
        &mut self,
        frame: &Arc<Frame>,
        mut command: ContextChain<S>,
        mut modifiers: ChainModifiers,
        original_source: Arc<S>,
        mut sources: Vec<Arc<S>>,
    ) {
        while command.get_stage() == Stage::MODIFY {
            let context = command.get_top_context().clone();
            modifiers.forked |= context.forks;

            match &context.modifier {
                RedirectModifier::KeepSource => {}
                RedirectModifier::Queued(modifier) => {
                    modifier.apply(
                        ModifierStep {
                            chain: command,
                            modifiers,
                            original_source,
                            sources,
                        },
                        &mut ExecutionControl {
                            context: self,
                            frame: frame.clone(),
                        },
                    );
                    return;
                }
                RedirectModifier::Custom(modifier) => {
                    self.increment_cost();
                    let mut next_sources = Vec::new();
                    for source in sources {
                        let context = CommandContext {
                            source,
                            parsed: context.clone(),
                        };
                        match modifier(&context) {
                            Ok(new_sources) => {
                                if next_sources.len() + new_sources.len() >= self.fork_limit {
                                    self.handle_error(
                                        &original_source,
                                        ERROR_FORK_LIMIT_REACHED.create_without_context(
                                            TextComponent::text(self.fork_limit.to_string()),
                                        ),
                                        modifiers.forked,
                                    );
                                    return;
                                }
                                next_sources.extend(new_sources);
                            }
                            Err(error) => {
                                self.handle_error(&context.source, error, modifiers.forked);
                                if !modifiers.forked {
                                    return;
                                }
                            }
                        }
                    }
                    sources = next_sources;
                }
            }

            let Some(next) = command.next_stage() else {
                return;
            };
            command = next;
        }

        if sources.is_empty() {
            if modifiers.returns {
                self.queue_next(Entry {
                    frame: frame.clone(),
                    action: Action::Fallthrough,
                });
            }
            return;
        }

        let context = command.get_top_context().clone();
        if let Some(executor) = context
            .command
            .as_ref()
            .and_then(|command| command.queued())
        {
            for source in sources {
                let context = CommandContext {
                    source,
                    parsed: context.clone(),
                };
                let mut control = ExecutionControl {
                    context: self,
                    frame: frame.clone(),
                };
                if let Err(error) = executor.run(&context, modifiers, &mut control) {
                    self.handle_error(&context.source, error, modifiers.forked);
                    context.source.result_taker().call(ReturnValue::Failure);
                }
            }
            return;
        }

        if modifiers.returns {
            sources.truncate(1);
            let source = &sources[0];
            let taker = ResultValueTaker::merge(source.result_taker(), &frame.return_value);
            sources[0] = Arc::new((**source).with_result_taker(taker));
        }
        self.queue_next(Entry {
            frame: frame.clone(),
            action: Action::Execute {
                context,
                modifiers,
                sources: sources.into(),
                index: 0,
            },
        });
    }

    fn execute(
        &mut self,
        frame: &Frame,
        parsed: Arc<ParsedContext<S>>,
        modifiers: ChainModifiers,
        source: Arc<S>,
    ) {
        self.increment_cost();
        let context = CommandContext { source, parsed };
        let Some(command) = &context.parsed.command else {
            return;
        };
        match command.execute(&context) {
            Ok(value) => {
                context
                    .source
                    .result_taker()
                    .call(ReturnValue::Success(value));
                if frame.depth == 0
                    && let Some(captured) = &self.captured
                {
                    let mut captured = captured.lock().unwrap_or_else(PoisonError::into_inner);
                    let value = if modifiers.forked { 1 } else { value };
                    captured.value = captured.value.wrapping_add(value);
                }
            }
            Err(error) => {
                context.source.result_taker().call(ReturnValue::Failure);
                self.handle_error(&context.source, error, modifiers.forked);
            }
        }
    }
}
