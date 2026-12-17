/// Creates a [`Vec<String>`] of examples from
/// the given string literals.
#[macro_export]
macro_rules! examples {
    ( $( $example:literal ),* ) => {
        vec! [
            $( $example.to_string(), )*
        ]
    };
}

pub use pumpkin_command::argument_types::*;

pub mod component;
pub mod dialog;
pub mod entity;
pub mod entity_anchor;
pub mod entity_selector;
pub mod function;
pub mod game_profile;
pub mod heightmap;
pub mod item_predicate;
pub mod loot_resource;
pub mod loot_table;
pub mod message;
pub mod named;
pub mod objective;
pub mod objective_criteria;
pub mod operation;
pub mod particle;
pub mod resource_key;
pub mod score_holder;
pub mod scoreboard_slot;
pub mod style;
pub mod team;
pub mod template;
