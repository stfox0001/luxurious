use crate::command::argument_builder::{ArgumentBuilder, argument, command, literal};
use crate::command::argument_types::entity::EntityArgumentType;
use crate::command::argument_types::registry_id::RegistryIdArgumentType;
use crate::command::context::command_context::CommandContext;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::command::errors::error_types::CommandErrorType;
use crate::command::node::dispatcher::CommandDispatcher;
use crate::command::node::{CommandExecutor, CommandExecutorResult};
use crate::command::response_tracker::ResponseTracker;
use crate::command::suggestion::provider::{SuggestionProvider, SuggestionProviderResult};
use crate::command::suggestion::suggestions::SuggestionsBuilder;
use crate::entity::player::recipe_book::knowable_recipes;
use pumpkin_data::translation;
use pumpkin_util::PermissionLvl;
use pumpkin_util::identifier::Identifier;
use pumpkin_util::permission::{Permission, PermissionDefault, PermissionRegistry};
use pumpkin_util::text::TextComponent;

const DESCRIPTION: &str = "Gives or takes player recipes.";
const PERMISSION: &str = "minecraft:command.recipe";

static ERROR_RECIPE_NOT_FOUND: CommandErrorType<1> =
    CommandErrorType::new(translation::java::RECIPE_NOTFOUND, "Unknown recipe: %s");

static ERROR_GIVE_FAILED: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_RECIPE_GIVE_FAILED,
    translation::java::COMMANDS_RECIPE_GIVE_FAILED,
);
static ERROR_TAKE_FAILED: CommandErrorType<0> = CommandErrorType::new(
    translation::java::COMMANDS_RECIPE_TAKE_FAILED,
    translation::java::COMMANDS_RECIPE_TAKE_FAILED,
);

/// The recipes the command is about.
fn get_recipes(context: &CommandContext, all: bool) -> Result<Vec<String>, CommandSyntaxError> {
    let mut recipes = context
        .source
        .server
        .as_ref()
        .map(|server| knowable_recipes(server))
        .unwrap_or_default();
    if !all {
        let recipe = context.get_argument::<Identifier>("recipe")?.to_string();
        recipes.retain(|id| *id == recipe);
        if recipes.is_empty() {
            return Err(ERROR_RECIPE_NOT_FOUND.create_without_context(TextComponent::text(recipe)));
        }
    }
    Ok(recipes)
}

struct RecipeSuggestionProvider;

impl SuggestionProvider for RecipeSuggestionProvider {
    fn suggest(
        &self,
        context: &CommandContext,
        mut builder: SuggestionsBuilder,
    ) -> SuggestionProviderResult {
        if let Some(server) = &context.source.server {
            for id in knowable_recipes(server) {
                builder = builder.filter_and_suggest_one(id);
            }
        }
        builder.build()
    }
}

struct RecipeExecutor {
    gives: bool,
    all: bool,
}

impl CommandExecutor for RecipeExecutor {
    fn execute(&self, context: &CommandContext) -> CommandExecutorResult {
        let targets = EntityArgumentType::get_players(context, "targets")?;
        let recipes = get_recipes(context, self.all)?;
        let mut tracker = ResponseTracker::new();
        for player in &targets {
            let changed = if self.gives {
                player.award_recipes(&recipes)
            } else {
                player.reset_recipes(&recipes)
            };
            tracker.track(player.as_ref(), changed as i32);
        }
        let (error, keys) = if self.gives {
            (
                &ERROR_GIVE_FAILED,
                [
                    translation::java::COMMANDS_RECIPE_GIVE_SUCCESS_SINGLE,
                    translation::java::COMMANDS_RECIPE_GIVE_SUCCESS_MULTIPLE,
                ],
            )
        } else {
            (
                &ERROR_TAKE_FAILED,
                [
                    translation::java::COMMANDS_RECIPE_TAKE_SUCCESS_SINGLE,
                    translation::java::COMMANDS_RECIPE_TAKE_SUCCESS_MULTIPLE,
                ],
            )
        };
        if tracker.total() == 0 {
            return Err(error.create_without_context());
        }
        let total = TextComponent::text(tracker.total().to_string());
        Ok(tracker.send_feedback(&context.source, true, keys, |who| vec![total, who]))
    }
}

pub fn register(dispatcher: &mut CommandDispatcher, registry: &PermissionRegistry) {
    registry.register_permission_or_panic(Permission::new(
        PERMISSION,
        DESCRIPTION,
        PermissionDefault::Op(PermissionLvl::Two),
    ));

    let builder = command("recipe", DESCRIPTION)
        .requires(PERMISSION)
        .then(
            literal("give").then(
                argument("targets", EntityArgumentType::Players)
                    .then(literal("*").executes(RecipeExecutor {
                        gives: true,
                        all: true,
                    }))
                    .then(
                        argument(
                            "recipe",
                            RegistryIdArgumentType::resource_key(Identifier::vanilla_static(
                                "recipe",
                            )),
                        )
                        .suggests(RecipeSuggestionProvider)
                        .executes(RecipeExecutor {
                            gives: true,
                            all: false,
                        }),
                    ),
            ),
        )
        .then(
            literal("take").then(
                argument("targets", EntityArgumentType::Players)
                    .then(literal("*").executes(RecipeExecutor {
                        gives: false,
                        all: true,
                    }))
                    .then(
                        argument(
                            "recipe",
                            RegistryIdArgumentType::resource_key(Identifier::vanilla_static(
                                "recipe",
                            )),
                        )
                        .suggests(RecipeSuggestionProvider)
                        .executes(RecipeExecutor {
                            gives: false,
                            all: false,
                        }),
                    ),
            ),
        );

    dispatcher.register(builder);
}
