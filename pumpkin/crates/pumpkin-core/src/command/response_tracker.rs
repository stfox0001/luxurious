use pumpkin_data::data_component_impl::{ItemNameImpl, Rarity, RarityImpl};
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::translation;
use pumpkin_util::text::TextComponent;
use pumpkin_util::text::color::NamedColor;
use pumpkin_util::text::hover::{HoverEvent, ItemComponents};

use crate::command::argument_types::loot_resource::nbt_to_json;
use crate::command::context::command_source::CommandSource;
use crate::entity::EntityBase;

/// Vanilla's `CommandResponseTracker`: counts what a command changed, and whether a single target
/// was concerned.
pub struct ResponseTracker<T> {
    total: i32,
    elements: Tracked<T>,
    non_zero: Tracked<T>,
}

struct Tracked<T> {
    count: i32,
    only: Option<T>,
}

impl<T> Tracked<T> {
    const fn new() -> Self {
        Self {
            count: 0,
            only: None,
        }
    }

    fn add(&mut self, element: T) {
        self.count += 1;
        self.only = (self.count == 1).then_some(element);
    }
}

/// What the message is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Response<'a, T> {
    None,
    Single(&'a T),
    Multiple(i32),
}

impl<T> Response<'_, T> {
    #[must_use]
    pub const fn count(&self) -> usize {
        match self {
            Self::None => 0,
            Self::Single(_) => 1,
            Self::Multiple(count) => *count as usize,
        }
    }
}

impl<T: Clone> ResponseTracker<T> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            total: 0,
            elements: Tracked::new(),
            non_zero: Tracked::new(),
        }
    }

    pub fn track(&mut self, element: T, value: i32) {
        self.total = self.total.wrapping_add(value);
        if value != 0 {
            self.non_zero.add(element.clone());
        }
        self.elements.add(element);
    }

    #[must_use]
    pub const fn total(&self) -> i32 {
        self.total
    }

    const fn response(tracked: &Tracked<T>) -> Response<'_, T> {
        match (&tracked.only, tracked.count) {
            (_, 0) => Response::None,
            (Some(element), _) => Response::Single(element),
            (None, count) => Response::Multiple(count),
        }
    }

    /// All elements.
    #[must_use]
    pub const fn any(&self) -> Response<'_, T> {
        Self::response(&self.elements)
    }

    /// The elements whose value is not zero.
    #[must_use]
    pub const fn non_zero(&self) -> Response<'_, T> {
        Self::response(&self.non_zero)
    }
}

impl<T: Clone> Default for ResponseTracker<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E: EntityBase + ?Sized> ResponseTracker<&E> {
    /// Vanilla `sendFeedback`: the first key is for a single entity and the second for several,
    /// `arguments` gets the name of the entity or the number of them.
    pub fn send_feedback(
        &self,
        source: &CommandSource,
        broadcast: bool,
        [single, multiple]: [&'static str; 2],
        arguments: impl FnOnce(TextComponent) -> Vec<TextComponent>,
    ) -> i32 {
        let (key, who) = match self.non_zero() {
            Response::Single(entity) => (single, entity.get_display_name()),
            response => (multiple, TextComponent::text(response.count().to_string())),
        };
        source.send_feedback(
            TextComponent::translate_cross(key, key, arguments(who)),
            broadcast,
        );
        self.total()
    }
}

/// Vanilla `ItemStack.getItemName`.
#[must_use]
pub fn item_name(stack: &ItemStack) -> TextComponent {
    stack
        .get_data_component::<ItemNameImpl>()
        .map_or_else(|| stack.item.translated_name(), ItemNameImpl::component)
}

/// Vanilla `ItemStack.getDisplayName`.
#[must_use]
pub fn item_display_name(stack: &ItemStack) -> TextComponent {
    let name = stack.get_custom_name().map_or_else(
        || item_name(stack),
        |name| TextComponent::text("").add_child(name.clone()).italic(),
    );
    let name = TextComponent::translate_cross(
        translation::java::CHAT_SQUARE_BRACKETS,
        translation::java::CHAT_SQUARE_BRACKETS,
        [name],
    );
    if stack.is_empty() {
        return name;
    }
    let color = match stack.get_data_component::<RarityImpl>().map(|r| r.rarity) {
        Some(Rarity::Uncommon) => NamedColor::Yellow,
        Some(Rarity::Rare) => NamedColor::Aqua,
        Some(Rarity::Epic) => NamedColor::LightPurple,
        Some(Rarity::Common) | None => NamedColor::White,
    };
    let components = stack
        .to_nbt()
        .and_then(|nbt| nbt.get("components").map(nbt_to_json))
        .map(ItemComponents);
    name.color_named(color).hover_event(HoverEvent::ShowItem {
        id: format!("minecraft:{}", stack.item.registry_key).into(),
        count: Some(i32::from(stack.item_count)),
        components,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_changed_target_is_named() {
        let mut tracker = ResponseTracker::new();
        assert_eq!(tracker.any(), Response::None);
        tracker.track("a", 0);
        assert_eq!(tracker.any(), Response::Single(&"a"));
        assert_eq!(tracker.non_zero(), Response::None);
        tracker.track("b", 3);
        assert_eq!(tracker.any(), Response::Multiple(2));
        assert_eq!(tracker.non_zero(), Response::Single(&"b"));
        tracker.track("c", 1);
        assert_eq!(tracker.non_zero(), Response::Multiple(2));
        assert_eq!(tracker.total(), 4);
    }
}
