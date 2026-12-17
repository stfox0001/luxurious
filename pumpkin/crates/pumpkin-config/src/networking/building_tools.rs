use serde::{Deserialize, Serialize};

/// How a schematic mod hides the wanted block state in the click position. Both ways use the
/// same numbers, so the server cannot see which one a client means.
#[derive(
    Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Debug, Default, toml_spanner::Toml,
)]
#[serde(rename_all = "lowercase")]
#[toml(rename_all = "lowercase")]
pub enum PlacementProtocol {
    /// What Litematica's "Auto" and "Version 2" settings send to this server, and what Tweakeroo
    /// sends.
    #[default]
    V2,
    /// Litematica's "Version 3" setting. Every player has to select it by hand.
    V3,
}

/// Support for schematic mods such as Litematica, Litematica Printer and Tweakeroo.
#[derive(Deserialize, Serialize, Clone, Debug, toml_spanner::Toml)]
#[serde(default)]
#[toml(ignore_unknown_fields, recoverable)]
pub struct BuildingToolsConfig {
    /// Easy place puts blocks exactly as they are in the schematic: facing, axis, upper or lower
    /// half, repeater delay, comparator mode. Normal clicks are not affected. `false` = blocks
    /// only follow the player's look, as without the mod.
    #[serde(alias = "accurate-placement")]
    #[toml(default = Self::default().accurate_placement, alias = "accurate-placement")]
    pub accurate_placement: bool,
    /// The way players' mods send the block state: `v2` (right for Litematica's "Auto" setting)
    /// or `v3`.
    #[toml(default = Self::default().protocol)]
    pub protocol: PlacementProtocol,
    /// Understands the old names that mods for older Minecraft versions put into pasted
    /// commands: `grass`, `chain` and `gamerule sendCommandFeedback`.
    #[serde(alias = "old-command-names")]
    #[toml(default = Self::default().old_command_names, alias = "old-command-names")]
    pub old_command_names: bool,
    /// While a mod pastes a schematic with commands, its `setblock`, `fill` and `clone` work like
    /// with `strict`: no block reacts to the half finished build, so machines arrive as they were
    /// saved. `false` = every pasted block updates its neighbours, as in vanilla.
    #[serde(alias = "paste-without-updates")]
    #[toml(default = Self::default().paste_without_updates, alias = "paste-without-updates")]
    pub paste_without_updates: bool,
    /// Answers PCA sync requests from mods such as `MasaGadget` and Tweakeroo so they can inspect
    /// nearby containers and entities. `false` = nothing is announced or answered.
    #[serde(alias = "pca-sync")]
    #[toml(default = Self::default().pca_sync, alias = "pca-sync")]
    pub pca_sync: bool,
    /// Answers Servux requests from mods such as `MiniHUD` for structure bounding boxes, HUD data
    /// and nearby entity or block entity NBT. `false` = nothing is announced or answered.
    #[toml(default = Self::default().servux)]
    pub servux: bool,
}

impl Default for BuildingToolsConfig {
    fn default() -> Self {
        Self {
            accurate_placement: true,
            protocol: PlacementProtocol::V2,
            old_command_names: true,
            paste_without_updates: true,
            pca_sync: true,
            servux: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_is_on_by_default() {
        let config: BuildingToolsConfig = toml::from_str("").unwrap();
        assert!(config.accurate_placement && config.old_command_names);
        assert!(config.paste_without_updates);
        assert!(config.pca_sync && config.servux);
        assert_eq!(config.protocol, PlacementProtocol::V2);
    }

    #[test]
    fn toml_parsing() {
        let config: BuildingToolsConfig = toml::from_str(
            "accurate_placement = false\npca-sync = false\nservux = false\nprotocol = \"v3\"",
        )
        .unwrap();
        assert!(!config.accurate_placement);
        assert!(!config.pca_sync);
        assert!(!config.servux);
        assert_eq!(config.protocol, PlacementProtocol::V3);
    }
}
