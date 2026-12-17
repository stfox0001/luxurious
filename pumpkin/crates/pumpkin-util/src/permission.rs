use dashmap::DashMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Cow;
use std::collections::HashMap;

/// What the server's own command permissions were called before; existing permission setups
/// still use these names.
const OLD_COMMAND_NODES: &str = "pumpkin:command.";
/// The server's own command permissions.
const LUXURIOUS_COMMAND_NODES: &str = "luxurious:command.";

/// The other name of one of the server's own command permissions.
///
/// `pumpkin:command.tps` and `luxurious:command.tps` are the same permission. `/luxurious` is
/// upstream's `/pumpkin`, so its nodes are `luxurious:command.luxurious` and `pumpkin:command.pumpkin`.
#[must_use]
pub fn equivalent_node(node: &str) -> Option<String> {
    if let Some(command) = node.strip_prefix(OLD_COMMAND_NODES) {
        let command = if command == "pumpkin" {
            "luxurious"
        } else {
            command
        };
        return Some(format!("{LUXURIOUS_COMMAND_NODES}{command}"));
    }
    let command = node.strip_prefix(LUXURIOUS_COMMAND_NODES)?;
    let command = if command == "luxurious" {
        "pumpkin"
    } else {
        command
    };
    Some(format!("{OLD_COMMAND_NODES}{command}"))
}

/// The name a node is registered under: the old name of a server command node stands for the
/// new one.
fn registered_node(node: &str) -> Cow<'_, str> {
    if node.starts_with(OLD_COMMAND_NODES)
        && let Some(node) = equivalent_node(node)
    {
        return Cow::Owned(node);
    }
    Cow::Borrowed(node)
}

/// Describes the default behaviour for permissions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PermissionDefault {
    /// Permission is not granted by default.
    Deny,
    /// Permission is granted by default.
    Allow,
    /// Permission is granted by default to operators.
    Op(PermissionLvl),
}

/// Defines a permission node in the system.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Permission {
    /// The full node name (e.g., "minecraft:command.gamemode").
    pub node: String,
    /// Description of what this permission does.
    pub description: String,
    /// The default value of this permission.
    pub default: PermissionDefault,
    /// Children nodes that are affected by this permission.
    pub children: HashMap<String, bool>,
}

impl Permission {
    /// Creates a new `Permission` instance.
    ///
    /// # Parameters
    /// - `node`: The full permission node string (e.g., `"minecraft:command.gamemode"`).
    /// - `description`: A human-readable description of what this permission does.
    /// - `default`: The default behaviour of the permission (`PermissionDefault`).
    ///
    /// # Returns
    /// A new `Permission` with an empty set of children.
    #[must_use]
    pub fn new(node: &str, description: &str, default: PermissionDefault) -> Self {
        Self {
            node: node.to_string(),
            description: description.to_string(),
            default,
            children: HashMap::new(),
        }
    }

    /// Adds a child permission node to this permission.
    ///
    /// # Arguments
    /// * `child` - Child node name.
    /// * `value` - Whether the child is allowed by default.
    ///
    /// # Returns
    /// Mutable reference to self for chaining.
    pub fn add_child(&mut self, child: &str, value: bool) -> &mut Self {
        self.children.insert(child.to_string(), value);
        self
    }
}

/// Repository for all registered permissions in the server.
#[derive(Default)]
pub struct PermissionRegistry {
    /// All registered permissions.
    permissions: DashMap<String, Permission>,
}

impl PermissionRegistry {
    /// Creates a new empty `PermissionRegistry`.
    ///
    /// # Returns
    /// A `PermissionRegistry` with no permissions registered.
    #[must_use]
    pub fn new() -> Self {
        Self {
            permissions: DashMap::new(),
        }
    }

    /// Registers a new permission in the registry.
    ///
    /// # Parameters
    /// - `permission`: The `Permission` instance to add.
    ///
    /// # Returns
    /// - `Ok(())` if the permission was successfully registered.
    /// - `Err(String)` if a permission with the same node already exists.
    pub fn register_permission(&self, mut permission: Permission) -> Result<(), String> {
        if let Cow::Owned(node) = registered_node(&permission.node) {
            permission.node = node;
        }
        if self.permissions.contains_key(&permission.node) {
            return Err(format!(
                "Permission {} is already registered",
                permission.node
            ));
        }
        self.permissions.insert(permission.node.clone(), permission);
        Ok(())
    }

    /// Registers a new permission in the registry and expects it to be registered.
    ///
    /// # Panics
    ///
    /// Panics if the permission could not be registered (if one with the same node already exists).
    ///
    /// # Parameters
    /// - `permission`: The `Permission` instance to add.
    #[allow(clippy::expect_used)]
    pub fn register_permission_or_panic(&self, permission: Permission) {
        self.register_permission(permission)
            .expect("Permission should have been registered successfully");
    }

    /// Retrieves a permission node by its name.
    ///
    /// # Parameters
    /// - `node`: The full permission node string to look up.
    ///
    /// # Returns
    /// `Some(Ref<'_, String, Permission>)` if the node exists, or `None` otherwise.
    #[must_use]
    pub fn get_permission(
        &self,
        node: &str,
    ) -> Option<dashmap::mapref::one::Ref<'_, String, Permission>> {
        self.permissions.get(registered_node(node).as_ref())
    }

    /// Returns a copy of every registered permission, in no particular order.
    #[must_use]
    pub fn get_permissions(&self) -> Vec<Permission> {
        self.permissions
            .iter()
            .map(|entry| entry.value().clone())
            .collect()
    }

    /// Overrides the default behaviour of an already-registered permission.
    ///
    /// Used to apply per-command permission overrides from the server
    /// configuration after the built-in permissions have been registered.
    ///
    /// # Parameters
    /// - `node`: The full permission node string to update.
    /// - `default`: The new default behaviour to apply.
    ///
    /// # Returns
    /// - `true` if the node existed and its default was updated.
    /// - `false` if no permission with that node is registered.
    #[must_use]
    pub fn set_default(&self, node: &str, default: PermissionDefault) -> bool {
        if let Some(mut permission) = self.permissions.get_mut(registered_node(node).as_ref()) {
            permission.default = default;
            true
        } else {
            false
        }
    }

    /// Checks whether a permission node exists in the registry.
    ///
    /// # Parameters
    /// - `node`: The permission node string to check.
    ///
    /// # Returns
    /// `true` if the node exists, `false` otherwise.
    #[must_use]
    pub fn has_permission(&self, node: &str) -> bool {
        self.permissions
            .contains_key(registered_node(node).as_ref())
    }

    /// Removes every permission node in a namespace, e.g. a plugin's own nodes on unload.
    ///
    /// Lets a plugin re-register the same nodes on reload instead of hitting
    /// "already registered".
    pub fn unregister_namespace(&self, namespace: &str) {
        let prefix = format!("{namespace}:");
        self.permissions
            .retain(|node, _| !node.starts_with(&prefix));
    }
}

/// Storage for player permissions.
#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct PermissionAttachment {
    /// Directly assigned permissions.
    pub permissions: HashMap<String, bool>,
}

impl PermissionAttachment {
    /// Creates a new empty `PermissionAttachment`.
    ///
    /// # Returns
    /// A `PermissionAttachment` with no permissions set.
    #[must_use]
    pub fn new() -> Self {
        Self {
            permissions: HashMap::new(),
        }
    }

    /// Sets a permission value for a specific node.
    ///
    /// # Parameters
    /// - `node`: The permission node string.
    /// - `value`: Whether the permission is granted (`true`) or denied (`false`).
    pub fn set_permission(&mut self, node: &str, value: bool) {
        self.permissions.insert(node.to_string(), value);
    }

    /// Removes a permission from this attachment.
    ///
    /// # Parameters
    /// - `node`: The permission node string to remove.
    pub fn unset_permission(&mut self, node: &str) {
        self.permissions.remove(node);
    }

    /// Checks if a permission is explicitly set.
    ///
    /// # Parameters
    /// - `node`: The permission node string to query.
    ///
    /// # Returns
    /// `Some(true)` if granted, `Some(false)` if denied, or `None` if not set.
    #[must_use]
    pub fn has_permission_set(&self, node: &str) -> Option<bool> {
        self.permissions.get(node).copied()
    }

    /// Returns a reference to all set permissions.
    ///
    /// # Returns
    /// A `&HashMap<String, bool>` containing all permission nodes and their values.
    #[must_use]
    pub const fn get_permissions(&self) -> &HashMap<String, bool> {
        &self.permissions
    }
}

/// Manager for player and server permissions.
#[derive(Default)]
pub struct PermissionManager {
    /// Global registry of permissions.
    pub registry: PermissionRegistry,
    /// Player permission attachments keyed by player UUID.
    pub attachments: DashMap<uuid::Uuid, DashMap<String, bool>>,
}

impl PermissionManager {
    /// Creates a new empty `PermissionManager`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            registry: PermissionRegistry::new(),
            attachments: DashMap::new(),
        }
    }

    /// Creates a new `PermissionManager` with an existing `PermissionRegistry`.
    #[must_use]
    pub fn with_registry(registry: PermissionRegistry) -> Self {
        Self {
            registry,
            attachments: DashMap::new(),
        }
    }

    /// Registers a new permission node in the global registry.
    pub fn register_permission(&self, permission: Permission) -> Result<(), String> {
        self.registry.register_permission(permission)
    }

    /// Registers a new permission node in the global registry or panics if already registered.
    pub fn register_permission_or_panic(&self, permission: Permission) {
        self.registry.register_permission_or_panic(permission);
    }

    /// Removes every permission node in a namespace, e.g. a plugin's own nodes on unload.
    pub fn unregister_namespace(&self, namespace: &str) {
        self.registry.unregister_namespace(namespace);
    }

    /// Retrieves a permission node by its name from the registry.
    #[must_use]
    pub fn get_permission(
        &self,
        node: &str,
    ) -> Option<dashmap::mapref::one::Ref<'_, String, Permission>> {
        self.registry.get_permission(node)
    }

    /// Overrides the default behaviour of an already-registered permission in the registry.
    #[must_use]
    pub fn set_default(&self, node: &str, default: PermissionDefault) -> bool {
        self.registry.set_default(node, default)
    }

    /// Checks whether a permission node exists in the registry.
    #[must_use]
    pub fn has_registered_permission(&self, node: &str) -> bool {
        self.registry.has_permission(node)
    }

    /// Sets a player's explicit permission.
    pub fn set_permission(&self, player_id: uuid::Uuid, node: impl Into<String>, value: bool) {
        self.attachments
            .entry(player_id)
            .or_default()
            .insert(node.into(), value);
    }

    /// Unsets a player's explicit permission.
    pub fn unset_permission(&self, player_id: &uuid::Uuid, node: &str) {
        if let Some(player_perms) = self.attachments.get(player_id) {
            player_perms.remove(node);
        }
    }

    /// Checks if a permission is explicitly set for a player.
    #[must_use]
    pub fn has_permission_set(&self, player_id: &uuid::Uuid, node: &str) -> Option<bool> {
        self.attachments
            .get(player_id)
            .and_then(|p| p.get(node).as_deref().copied())
    }

    /// Removes all permission attachments for a player.
    pub fn remove_attachment(&self, player_id: &uuid::Uuid) {
        self.attachments.remove(player_id);
    }

    /// Retrieves all explicitly assigned permissions for a player.
    #[must_use]
    pub fn get_player_permissions(&self, player_id: &uuid::Uuid) -> Option<HashMap<String, bool>> {
        self.attachments.get(player_id).map(|p| {
            p.iter()
                .map(|item| (item.key().clone(), *item.value()))
                .collect()
        })
    }

    /// What the player's own permissions say about a node: the node itself, then a parent or
    /// wildcard, then a permission it is a child of. Each is looked up under the node's
    /// [`equivalent_node`] too.
    fn explicit_permission(&self, player_id: &uuid::Uuid, permission_node: &str) -> Option<bool> {
        let attachment = self.attachments.get(player_id)?;
        let equivalent = equivalent_node(permission_node);
        let names = || std::iter::once(permission_node).chain(equivalent.as_deref());

        names()
            .find_map(|node| attachment.get(node).map(|value| *value))
            .or_else(|| names().find_map(|node| parent_permission(&attachment, node)))
            .or_else(|| {
                names().find_map(|node| {
                    attachment.iter().find_map(|item| {
                        let permission = self.registry.get_permission(item.key())?;
                        let child = permission.children.get(node)?;
                        Some(*item.value() && *child)
                    })
                })
            })
    }

    /// Checks if a player has a specific permission.
    ///
    /// # Parameters
    /// - `player_id`: The UUID of the player.
    /// - `permission_node`: The permission node string to check (e.g., "minecraft:command.gamemode").
    /// - `player_op_level`: The operator level of the player (`PermissionLvl`).
    ///
    /// # Returns
    /// `true` if the player has the permission, `false` otherwise.
    #[must_use]
    pub fn has_permission(
        &self,
        player_id: &uuid::Uuid,
        permission_node: &str,
        player_op_level: PermissionLvl,
    ) -> bool {
        if let Some(value) = self.explicit_permission(player_id, permission_node) {
            return value;
        }

        // Fall back to the default permission value
        self.registry
            .get_permission(permission_node)
            .is_some_and(|permission| match permission.default {
                PermissionDefault::Allow => true,
                PermissionDefault::Deny => false,
                PermissionDefault::Op(required_level) => player_op_level >= required_level,
            })
    }
}

/// What a parent node or wildcard (`a:*`, `a:b`, `a:b.*`) of `node` says about it.
fn parent_permission(attachment: &DashMap<String, bool>, node: &str) -> Option<bool> {
    let (namespace, key) = node.split_once(':')?;
    if key.contains(':') {
        return None;
    }
    let get = |node: &str| attachment.get(node).map(|value| *value);
    if let Some(value) = get(&format!("{namespace}:*")) {
        return Some(value);
    }

    let mut current_node = format!("{namespace}:");
    let mut parts = key.split('.').peekable();
    while let Some(part) = parts.next() {
        current_node.push_str(part);
        if let Some(value) = get(&current_node) {
            return Some(value);
        }
        if parts.peek().is_some() {
            if let Some(value) = get(&format!("{current_node}.*")) {
                return Some(value);
            }
            current_node.push('.');
        }
    }
    None
}

/// Represents the player's permission level
///
/// Permission levels determine the player's access to commands and server operations.
/// Each numeric level corresponds to a specific role:
/// - `Zero`: `normal`: Player can use basic commands.
/// - `One`: `moderator`: Player can bypass spawn protection.
/// - `Two`: `gamemaster`: Player or executor can use more commands and player can use command blocks.
/// - `Three`:  `admin`: Player or executor can use commands related to multiplayer management.
/// - `Four`: `owner`: Player or executor can use all of the commands, including commands related to server management.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PermissionLvl {
    /// Normal player. Can use basic commands.
    #[default]
    Zero = 0,
    /// Moderator. Can bypass spawn protection.
    One = 1,
    /// Gamemaster. Can use additional commands, including command blocks.
    Two = 2,
    /// Admin. Can manage multiplayer commands and moderate players.
    Three = 3,
    /// Owner. Full access to all commands and server management.
    Four = 4,
}

impl PartialOrd for PermissionLvl {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PermissionLvl {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (*self as u8).cmp(&(*other as u8))
    }
}

impl Serialize for PermissionLvl {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<<S as Serializer>::Ok, <S as Serializer>::Error> {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for PermissionLvl {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = u8::deserialize(deserializer)?;
        match value {
            0 => Ok(Self::Zero),
            1 => Ok(Self::One),
            2 => Ok(Self::Two),
            3 => Ok(Self::Three),
            4 => Ok(Self::Four),
            _ => Err(serde::de::Error::custom(format!(
                "Invalid value for OpLevel: {value}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> PermissionManager {
        let manager = PermissionManager::new();
        for (node, level) in [
            ("pumpkin:command.tps", PermissionLvl::Two),
            ("pumpkin:command.pumpkin", PermissionLvl::Zero),
            ("minecraft:command.kill", PermissionLvl::Two),
        ] {
            manager.register_permission_or_panic(Permission::new(
                node,
                "",
                PermissionDefault::Op(level),
            ));
        }
        manager
    }

    #[test]
    fn both_names_of_a_server_permission_are_one() {
        const NAMES: [&str; 2] = ["pumpkin:command.tps", "luxurious:command.tps"];
        let player = uuid::Uuid::from_u128(1);
        for granted in [
            "pumpkin:command.tps",
            "luxurious:command.tps",
            "pumpkin:*",
            "luxurious:*",
            "pumpkin:command.*",
            "luxurious:command.*",
        ] {
            // Each value is the opposite of what the default gives at its level.
            for (value, level) in [(true, PermissionLvl::Zero), (false, PermissionLvl::Four)] {
                let manager = manager();
                manager.set_permission(player, granted, value);
                for asked in NAMES {
                    assert_eq!(
                        manager.has_permission(&player, asked, level),
                        value,
                        "{granted} = {value}, asked for {asked}"
                    );
                }
            }
        }

        // A node beats a wildcard of the other name.
        let manager = manager();
        manager.set_permission(player, "pumpkin:*", true);
        manager.set_permission(player, "luxurious:command.tps", false);
        for asked in NAMES {
            assert!(!manager.has_permission(&player, asked, PermissionLvl::Four));
        }
    }

    #[test]
    fn a_new_default_counts_for_both_names() {
        for changed in ["pumpkin:command.tps", "luxurious:command.tps"] {
            let manager = manager();
            assert!(manager.set_default(changed, PermissionDefault::Allow));
            for asked in ["pumpkin:command.tps", "luxurious:command.tps"] {
                assert!(manager.has_permission(&uuid::Uuid::nil(), asked, PermissionLvl::Zero));
            }
        }
    }

    #[test]
    fn only_the_servers_own_commands_have_a_second_name() {
        let manager = manager();
        assert!(manager.has_registered_permission("luxurious:command.luxurious"));
        assert!(manager.has_registered_permission("pumpkin:command.pumpkin"));
        let listed = manager.registry.get_permissions();
        assert_eq!(listed.len(), 3, "one name each");
        assert!(listed.iter().all(|p| !p.node.contains("pumpkin")));
        assert!(!manager.has_registered_permission("luxurious:command.kill"));
        let player = uuid::Uuid::from_u128(1);
        manager.set_permission(player, "luxurious:*", true);
        assert!(!manager.has_permission(&player, "minecraft:command.kill", PermissionLvl::Zero));
    }
}
