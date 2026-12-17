use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use pumpkin_command::execution::{ChainModifiers, ExecutionControl, QueuedExecutor};
use pumpkin_command::source::{ResultValueTaker, ReturnValue};
use pumpkin_data::translation;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::PermissionLvl;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

use crate::command::CommandSource;
use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::function::FunctionArgumentType;
use crate::command::argument_types::nbt::NbtCompoundArgumentType;
use crate::command::argument_types::nbt_path::{NbtPath, NbtPathArgumentType};
use crate::command::commands::data::{TargetKind, get_single_tag};
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::suggestion::provider::{SuggestionProvider, SuggestionProviderResult};
use crate::command::suggestion::suggestions::SuggestionsBuilder;
use crate::data::datapack::function_library::CommandFunction;

const DESCRIPTION: &str = "Runs commands found in the corresponding function files.";
const PERMISSION: &str = "minecraft:command.function";

const ERROR_NO_FUNCTIONS: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_FUNCTION_SCHEDULED_NO_FUNCTIONS,
    translation::java::COMMANDS_FUNCTION_SCHEDULED_NO_FUNCTIONS,
);

const ERROR_INSTANTIATION_FAILURE: CommandErrorType<2> = CommandErrorType::new(
    translation::java::COMMANDS_FUNCTION_INSTANTIATIONFAILURE,
    translation::java::COMMANDS_FUNCTION_INSTANTIATIONFAILURE,
);

const ERROR_ARGUMENT_NOT_COMPOUND: CommandErrorType<1> = CommandErrorType::new(
    translation::java::COMMANDS_FUNCTION_ERROR_ARGUMENT_NOT_COMPOUND,
    translation::java::COMMANDS_FUNCTION_ERROR_ARGUMENT_NOT_COMPOUND,
);

/// Suggests the functions and the function tags.
pub struct FunctionSuggestionProvider;

impl SuggestionProvider for FunctionSuggestionProvider {
    fn suggest(
        &self,
        context: &CommandContext,
        builder: SuggestionsBuilder,
    ) -> SuggestionProviderResult {
        let server = context.server();
        builder
            .filter_and_suggest_iter(server.datapack_manager.functions().names(server))
            .build()
    }
}

/// The arguments for the macros of a function.
#[derive(Clone, Copy)]
enum Arguments {
    None,
    Inline,
    Data(TargetKind),
    DataPath(TargetKind),
}

impl Arguments {
    fn get(self, context: &CommandContext) -> Result<Option<NbtCompound>, CommandSyntaxError> {
        Ok(Some(match self {
            Self::None => return Ok(None),
            Self::Inline => NbtCompoundArgumentType::get(context, "arguments")?.clone(),
            Self::Data(target) => target.access(context, "source")?.get_data()?,
            Self::DataPath(target) => {
                let path = context.get_argument::<NbtPath>("path")?;
                match get_single_tag(path, &*target.access(context, "source")?)? {
                    NbtTag::Compound(compound) => compound,
                    tag => {
                        return Err(ERROR_ARGUMENT_NOT_COMPOUND
                            .create_without_context(TextComponent::text(type_name(&tag))));
                    }
                }
            }
        }))
    }
}

const fn type_name(tag: &NbtTag) -> &'static str {
    match tag {
        NbtTag::End => "END",
        NbtTag::Byte(_) => "BYTE",
        NbtTag::Short(_) => "SHORT",
        NbtTag::Int(_) => "INT",
        NbtTag::Long(_) => "LONG",
        NbtTag::Float(_) => "FLOAT",
        NbtTag::Double(_) => "DOUBLE",
        NbtTag::ByteArray(_) => "BYTE[]",
        NbtTag::String(_) => "STRING",
        NbtTag::List(_) => "LIST",
        NbtTag::Compound(_) => "COMPOUND",
        NbtTag::IntArray(_) => "INT[]",
        NbtTag::LongArray(_) => "LONG[]",
    }
}

struct FunctionExecutor(Arguments);

impl QueuedExecutor<CommandSource> for FunctionExecutor {
    fn run(
        &self,
        context: &CommandContext,
        modifiers: ChainModifiers,
        control: &mut ExecutionControl<'_, CommandSource>,
    ) -> Result<(), CommandSyntaxError> {
        let functions = FunctionArgumentType::get_functions(context, "name")?;
        if functions.is_empty() {
            let name = FunctionArgumentType::get(context, "name")?;
            let id = name.strip_prefix('#').unwrap_or(name);
            return Err(
                ERROR_NO_FUNCTIONS.create_without_context(TextComponent::text(id.to_owned()))
            );
        }
        let arguments = self.0.get(context)?;

        let (key, names) = if let [function] = functions.as_slice() {
            (
                translation::java::COMMANDS_FUNCTION_SCHEDULED_SINGLE,
                TextComponent::text(function.id.to_string()),
            )
        } else {
            (
                translation::java::COMMANDS_FUNCTION_SCHEDULED_MULTIPLE,
                format_ids(&functions),
            )
        };
        context
            .source
            .send_feedback(TextComponent::translate_cross(key, key, [names]), true);

        queue_functions(&functions, arguments.as_ref(), context, modifiers, control)
    }
}

/// `ComponentUtils.formatList`: gray commas between the names.
fn format_ids(functions: &[Arc<CommandFunction>]) -> TextComponent {
    let mut result = TextComponent::empty();
    for (i, function) in functions.iter().enumerate() {
        if i != 0 {
            result = result.add_child(
                TextComponent::text(", ").color_named(pumpkin_util::text::color::NamedColor::Gray),
            );
        }
        result = result.add_text(function.id.to_string());
    }
    result
}

/// Reports the result of a function to a source that is not silent.
fn report_result(
    source: &Arc<CommandSource>,
    function: &CommandFunction,
    taker: &ResultValueTaker,
) -> ResultValueTaker {
    if source.silent {
        return taker.clone();
    }
    let source = source.clone();
    let id = function.id.clone();
    let report = ResultValueTaker(vec![Arc::new(move |value: ReturnValue| {
        source.send_feedback(
            TextComponent::translate_cross(
                translation::java::COMMANDS_FUNCTION_RESULT,
                translation::java::COMMANDS_FUNCTION_RESULT,
                [
                    TextComponent::text(id.to_string()),
                    TextComponent::text(value.result_value().to_string()),
                ],
            ),
            true,
        );
    })]);
    ResultValueTaker::merge(&report, taker)
}

fn queue_functions(
    functions: &[Arc<CommandFunction>],
    arguments: Option<&NbtCompound>,
    context: &CommandContext,
    modifiers: ChainModifiers,
    control: &mut ExecutionControl<'_, CommandSource>,
) -> Result<(), CommandSyntaxError> {
    let source = &context.source;
    let function_source = Arc::new(source.as_ref().clone().into_function_source());
    let original = &source.command_result_taker;

    let sum = Arc::new((AtomicBool::new(false), AtomicI32::new(0)));
    let is_summed = !modifiers.returns && functions.len() > 1 && !original.0.is_empty();
    let taker = if modifiers.returns {
        ResultValueTaker::merge(original, control.current_frame().return_value_consumer())
    } else if is_summed {
        let sum = sum.clone();
        ResultValueTaker(vec![Arc::new(move |value: ReturnValue| {
            sum.0.store(true, Ordering::Relaxed);
            sum.1.fetch_add(value.result_value(), Ordering::Relaxed);
        })])
    } else {
        original.clone()
    };

    for function in functions {
        let instance = function
            .instantiate(arguments, context.server())
            .map_err(|reason| {
                ERROR_INSTANTIATION_FAILURE
                    .create_without_context(TextComponent::text(function.id.to_string()), reason)
            })?;
        control.queue_function(
            instance,
            function_source.clone(),
            report_result(source, function, &taker),
            modifiers.returns,
        );
    }

    if modifiers.returns {
        control.queue_fallthrough();
    } else if is_summed {
        let original = original.clone();
        control.queue_task(move |_| {
            if sum.0.load(Ordering::Relaxed) {
                original.call(ReturnValue::Success(sum.1.load(Ordering::Relaxed)));
            }
        });
    }
    Ok(())
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let mut with = literal("with");
    for target in TargetKind::ALL {
        with = with.then(target.branch("source", |source| {
            source
                .executes_queued(FunctionExecutor(Arguments::Data(target)))
                .then(
                    argument("path", NbtPathArgumentType)
                        .executes_queued(FunctionExecutor(Arguments::DataPath(target))),
                )
        }));
    }
    dispatcher.register(
        command("function", DESCRIPTION).requires(PERMISSION).then(
            argument("name", FunctionArgumentType)
                .suggests(FunctionSuggestionProvider)
                .executes_queued(FunctionExecutor(Arguments::None))
                .then(
                    argument("arguments", NbtCompoundArgumentType)
                        .executes_queued(FunctionExecutor(Arguments::Inline)),
                )
                .then(with),
        ),
    );
}
