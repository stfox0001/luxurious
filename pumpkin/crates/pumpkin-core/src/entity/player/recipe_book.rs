use super::Player;
use super::advancement::trigger::AdvancementTrigger;
use crate::net::ClientPlatform;
use crate::plugin::api::events::player::player_recipe_discover::PlayerRecipeDiscoverEvent;
use crate::server::Server;
use pumpkin_data::Advancement;
use pumpkin_data::advancement_data::AdvancementCondition;
use pumpkin_data::recipe_ids::{
    CRAFTING_RECIPE_IDS, SMITHING_TRANSFORM_RECIPE_IDS, SMITHING_TRIM_RECIPE_IDS,
    STONECUTTING_RECIPE_IDS,
};
use pumpkin_data::recipes::{
    CookingRecipeType, CraftingRecipeTypes, RECIPES_COOKING, RECIPES_CRAFTING,
    SpecialCraftingRecipe,
};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::play::{
    CPlayerRecipeBookAdd, CRecipeBookRemove, CRecipeBookSettings, displayed_recipes,
};
use pumpkin_util::version::JavaMinecraftVersion;
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, LazyLock, PoisonError};

const NBT_KEY: &str = "recipeBook";
/// The names of the open and the filter setting of each `RecipeBookType`, in their network order.
const SETTINGS: [(&str, &str); 4] = [
    ("isGuiOpen", "isFilteringCraftable"),
    ("isFurnaceGuiOpen", "isFurnaceFilteringCraftable"),
    (
        "isBlastingFurnaceGuiOpen",
        "isBlastingFurnaceFilteringCraftable",
    ),
    ("isSmokerGuiOpen", "isSmokerFilteringCraftable"),
];

/// The recipes a player can know: all but those with vanilla `Recipe.isSpecial`.
static VANILLA_RECIPES: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    let crafting = CRAFTING_RECIPE_IDS
        .iter()
        .zip(RECIPES_CRAFTING)
        .filter(|(_, recipe)| match recipe {
            CraftingRecipeTypes::CraftingDecoratedPot { .. } => false,
            CraftingRecipeTypes::CraftingSpecial(recipe) => matches!(
                recipe,
                SpecialCraftingRecipe::Dye { .. } | SpecialCraftingRecipe::Imbue { .. }
            ),
            _ => true,
        })
        .map(|(id, _)| *id);
    let cooking = RECIPES_COOKING.iter().map(|recipe| match recipe {
        CookingRecipeType::Blasting(recipe)
        | CookingRecipeType::Smelting(recipe)
        | CookingRecipeType::Smoking(recipe)
        | CookingRecipeType::CampfireCooking(recipe) => recipe.recipe_id,
    });
    crafting
        .chain(cooking)
        .chain(STONECUTTING_RECIPE_IDS)
        .chain(SMITHING_TRIM_RECIPE_IDS)
        .chain(SMITHING_TRANSFORM_RECIPE_IDS)
        .collect()
});

pub(super) fn is_special(recipe: &str) -> bool {
    !VANILLA_RECIPES.contains(recipe) && CRAFTING_RECIPE_IDS.contains(&recipe)
}

/// The id of every recipe that players can know, including those of data packs and plugins.
#[must_use]
pub fn knowable_recipes(server: &Server) -> Vec<String> {
    let dynamic = server.recipe_manager.get_dynamic_recipes_internal();
    let mut recipes: Vec<String> = VANILLA_RECIPES.iter().map(|id| (*id).to_owned()).collect();
    recipes.extend(
        dynamic
            .iter()
            .filter_map(|recipe| recipe.recipe_id())
            .filter(|id| !VANILLA_RECIPES.contains(id))
            .map(str::to_owned),
    );
    recipes
}

/// The recipe that completing `advancement` unlocks.
fn unlocked_recipe(advancement: &Advancement) -> Option<&'static str> {
    if !advancement.id.path().starts_with("recipes/") {
        return None;
    }
    // Every recipe advancement of Minecraft also completes with the recipe that it unlocks
    advancement
        .criteria_definitions
        .iter()
        .find_map(|criterion| match criterion.conditions {
            AdvancementCondition::RecipeUnlocked(recipe) => Some(recipe),
            _ => None,
        })
}

/// The recipes a player knows and the state of the recipe books. Vanilla `ServerRecipeBook`.
#[derive(Default)]
pub struct RecipeBook {
    /// Known recipes and whether they are still highlighted as new.
    known: BTreeMap<String, bool>,
    settings: [(bool, bool); 4],
    loaded: bool,
}

impl RecipeBook {
    pub(super) fn write_nbt(&self, nbt: &mut NbtCompound) {
        let mut book = NbtCompound::new();
        for ((open, filtering), (open_key, filtering_key)) in self.settings.iter().zip(SETTINGS) {
            book.put_bool(open_key, *open);
            book.put_bool(filtering_key, *filtering);
        }
        let ids = |only_highlighted: bool| {
            NbtTag::List(
                self.known
                    .iter()
                    .filter(|(_, highlighted)| **highlighted || !only_highlighted)
                    .map(|(id, _)| NbtTag::String(id.as_str().into()))
                    .collect(),
            )
        };
        book.put("recipes", ids(false));
        book.put("toBeDisplayed", ids(true));
        nbt.put_compound(NBT_KEY, book);
    }

    pub(super) fn read_nbt(&mut self, nbt: &NbtCompound) {
        let Some(book) = nbt.get_compound(NBT_KEY) else {
            return;
        };
        self.loaded = true;
        for ((open, filtering), (open_key, filtering_key)) in self.settings.iter_mut().zip(SETTINGS)
        {
            *open = book.get_bool(open_key).unwrap_or(false);
            *filtering = book.get_bool(filtering_key).unwrap_or(false);
        }
        let ids = |key| {
            book.get_list(key)
                .unwrap_or_default()
                .iter()
                .filter_map(|id| id.extract_string().map(str::to_owned))
        };
        self.known = ids("recipes").map(|id| (id, false)).collect();
        for id in ids("toBeDisplayed") {
            if let Some(highlighted) = self.known.get_mut(&id) {
                *highlighted = true;
            }
        }
    }

    #[must_use]
    pub fn knows(&self, recipe: &str) -> bool {
        self.known.contains_key(recipe)
    }

    pub fn known(&self) -> impl Iterator<Item = &String> {
        self.known.keys()
    }

    pub fn set_settings(&mut self, book: usize, open: bool, filtering: bool) {
        if let Some(settings) = self.settings.get_mut(book) {
            *settings = (open, filtering);
        }
    }
}

impl Player {
    fn book(&self) -> std::sync::MutexGuard<'_, RecipeBook> {
        self.recipe_book
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn shows_recipe_book(&self, server: &Server) -> bool {
        server.advanced_config.recipe.send_recipes
            && matches!(self.client.as_ref(), ClientPlatform::Java(client)
                if client.encoding_version() >= JavaMinecraftVersion::V_1_21_2)
    }

    /// Gives a player whose data has no recipe book yet the recipes of their advancements.
    pub fn restore_recipes_from_advancements(&self) {
        if self.book().loaded {
            return;
        }
        let recipes: Vec<(String, bool)> = self
            .advancements
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .progress
            .map
            .iter()
            .filter(|(_, progress)| progress.is_done())
            .filter_map(|(advancement, _)| unlocked_recipe(advancement))
            .map(|id| (id.to_owned(), false))
            .collect();
        let mut book = self.book();
        book.loaded = true;
        book.known.extend(recipes);
    }

    /// Vanilla `ServerRecipeBook.sendInitialRecipeBook`.
    pub fn send_recipe_book(&self, server: &Server) {
        if !self.shows_recipe_book(server) {
            return;
        }
        let dynamic_recipes = server.recipe_manager.get_dynamic_recipes_internal();
        let (known, [crafting, furnace, blast_furnace, smoker]) = {
            let book = self.book();
            (book.known.clone(), book.settings)
        };
        self.try_send_client_packet(&CRecipeBookSettings {
            crafting_open: crafting.0,
            crafting_filtering: crafting.1,
            furnace_open: furnace.0,
            furnace_filtering: furnace.1,
            blast_furnace_open: blast_furnace.0,
            blast_furnace_filtering: blast_furnace.1,
            smoker_open: smoker.0,
            smoker_filtering: smoker.1,
        });
        self.try_send_client_packet(&CPlayerRecipeBookAdd {
            replace: true,
            dynamic_recipes: &dynamic_recipes,
            recipes: &known,
        });
    }

    /// Unlocks recipes the player does not know yet and returns their number. Vanilla
    /// `ServerRecipeBook.addRecipes`.
    pub fn award_recipes(self: &Arc<Self>, recipes: &[String]) -> usize {
        let Some(server) = self.world().server.upgrade() else {
            return 0;
        };
        let mut added = BTreeMap::new();
        for recipe in recipes {
            if self.book().knows(recipe) || is_special(recipe) {
                continue;
            }
            if server
                .plugin_manager
                .has_handlers::<PlayerRecipeDiscoverEvent>()
            {
                let event = PlayerRecipeDiscoverEvent::new(self.clone(), recipe.clone());
                if server
                    .plugin_manager
                    .fire_blocking(&server, event)
                    .cancelled
                {
                    continue;
                }
            }
            if self.book().known.insert(recipe.clone(), true).is_none() {
                added.insert(recipe.clone(), true);
            }
        }
        for recipe in added.keys() {
            self.trigger_advancement(AdvancementTrigger::RecipeUnlocked {
                recipe_id: recipe.clone(),
            });
        }
        if !added.is_empty() && self.shows_recipe_book(&server) {
            let dynamic_recipes = server.recipe_manager.get_dynamic_recipes_internal();
            self.try_send_client_packet(&CPlayerRecipeBookAdd {
                replace: false,
                dynamic_recipes: &dynamic_recipes,
                recipes: &added,
            });
        }
        added.len()
    }

    /// Awards the recipes of the items the player crafted. Vanilla
    /// `RecipeCraftingHolder.awardUsedRecipes`. Call it after a click, without holding the screen.
    pub fn award_used_recipes(self: &Arc<Self>) {
        let mut recipes = std::mem::take(
            &mut *self
                .used_recipes
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        recipes.dedup();
        for recipe in &recipes {
            self.trigger_advancement(AdvancementTrigger::RecipeCrafted {
                recipe_id: recipe.clone(),
            });
        }
        self.award_recipes(&recipes);
    }

    /// Takes recipes away and returns how many the player knew. Vanilla
    /// `ServerRecipeBook.removeRecipes`.
    pub fn reset_recipes(&self, recipes: &[String]) -> usize {
        let removed: HashSet<&str> = {
            let mut book = self.book();
            recipes
                .iter()
                .filter(|recipe| book.known.remove(*recipe).is_some())
                .map(String::as_str)
                .collect()
        };
        if !removed.is_empty()
            && let Some(server) = self.world().server.upgrade()
            && self.shows_recipe_book(&server)
        {
            let dynamic_recipes = server.recipe_manager.get_dynamic_recipes_internal();
            let displays: Vec<VarInt> = displayed_recipes(&dynamic_recipes)
                .enumerate()
                .filter(|(_, id)| removed.contains(id))
                .map(|(display, _)| VarInt(display as i32))
                .collect();
            self.try_send_client_packet(&CRecipeBookRemove::new(&displays));
        }
        removed.len()
    }

    /// The player has looked at a new recipe in the book.
    pub fn see_recipe(&self, server: &Server, display: i32) {
        let dynamic_recipes = server.recipe_manager.get_dynamic_recipes_internal();
        if let Ok(display) = usize::try_from(display)
            && let Some(id) = displayed_recipes(&dynamic_recipes).nth(display)
            && let Some(highlighted) = self.book().known.get_mut(id)
        {
            *highlighted = false;
        }
    }

    pub(super) fn award_recipe_of(self: &Arc<Self>, advancement: &Advancement) {
        if let Some(recipe) = unlocked_recipe(advancement) {
            self.award_recipes(&[recipe.to_owned()]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_data::ADVANCEMENT_TREE;

    #[test]
    fn recipe_advancements_unlock_existing_recipes() {
        let unlocked: Vec<&str> = ADVANCEMENT_TREE
            .nodes_vector
            .iter()
            .filter_map(|node| unlocked_recipe(node.value))
            .collect();
        assert!(unlocked.len() > 1000);
        for recipe in unlocked {
            assert!(VANILLA_RECIPES.contains(recipe), "{recipe}");
        }
    }

    #[test]
    fn book_round_trips_in_minecraft_form() {
        let ids = |ids: &[&str]| {
            NbtTag::List(ids.iter().map(|id| NbtTag::String((*id).into())).collect())
        };
        let mut book = NbtCompound::new();
        book.put_bool("isFurnaceGuiOpen", true);
        book.put("recipes", ids(&["minecraft:chest", "pack:thing"]));
        book.put("toBeDisplayed", ids(&["pack:thing"]));
        let mut nbt = NbtCompound::new();
        nbt.put_compound(NBT_KEY, book);

        let mut book = RecipeBook::default();
        book.read_nbt(&nbt);
        assert_eq!(book.settings[1], (true, false));
        let mut written = NbtCompound::new();
        book.write_nbt(&mut written);
        let written = written.get_compound(NBT_KEY).unwrap();
        assert_eq!(written.get_bool("isFurnaceGuiOpen"), Some(true));
        assert_eq!(written.get_list("recipes").unwrap().len(), 2);
        assert_eq!(written.get_list("toBeDisplayed").unwrap().len(), 1);
    }
}
