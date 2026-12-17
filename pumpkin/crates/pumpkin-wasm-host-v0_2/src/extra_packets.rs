//! Packets of `java-packets` that the generator cannot convert. Used by the hosts of both
//! interface versions.

use std::collections::HashSet;
use std::mem::{Discriminant, discriminant};
use std::sync::{LazyLock, Mutex, PoisonError};

use bytes::Bytes;
use pumpkin_core::net::java::JavaClient;
use pumpkin_protocol::codec::var_int::VarInt;
use pumpkin_protocol::java::client::{config, login, play};
use pumpkin_protocol::{ClientPacket, java::client::play::PlayerInfoFlags};
use pumpkin_util::identifier::Identifier;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;
use pumpkin_util::version::JavaMinecraftVersion;

use crate::pumpkin::plugin::java_packets::{
    CPlayerInfoUpdate, CSetPlayerTeam, ClientboundPacket, PlayerAction, TeamMethod,
};
use crate::pumpkin::plugin::uuid::Uuid as WitUuid;
use crate::uuid::UuidExt;

/// The packets whose loss has been logged.
static REPORTED: LazyLock<Mutex<HashSet<Discriminant<ClientboundPacket>>>> =
    LazyLock::new(Mutex::default);

/// The bytes of a packet a plugin sends, or `None` with a warning in the log when the interface
/// cannot say everything the packet needs.
#[must_use]
pub fn serialize_plugin_packet(
    packet: &ClientboundPacket,
    version: JavaMinecraftVersion,
) -> Option<Bytes> {
    let bytes = crate::generated_packets::serialize_java_packet(packet, version)
        .or_else(|| serialize_extra_packet(packet, version));
    if bytes.is_none()
        && REPORTED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(discriminant(packet))
    {
        let text = format!("{packet:?}");
        let name = text.split_once('(').map_or(text.as_str(), |(name, _)| {
            name.rsplit("::").next().unwrap_or(name)
        });
        tracing::warn!(
            "A plugin sent the packet {name} with fields the plugin interface cannot express; it \
             was not sent. The plugin can use send-raw-packet. Further packets of this type are \
             dropped without a message."
        );
    }
    bytes
}

fn write<P: ClientPacket>(packet: &P, version: JavaMinecraftVersion) -> Option<Bytes> {
    let mut buf = Vec::new();
    JavaClient::write_packet_for_version(packet, version, &mut buf).ok()?;
    Some(buf.into())
}

fn text(content: &str) -> TextComponent {
    TextComponent::text(content.to_owned())
}

fn pairs(details: &[(String, String)]) -> Vec<(&str, &str)> {
    details
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect()
}

#[expect(clippy::too_many_lines, reason = "One arm per packet")]
fn serialize_extra_packet(
    packet: &ClientboundPacket,
    version: JavaMinecraftVersion,
) -> Option<Bytes> {
    match packet {
        ClientboundPacket::LoginCLoginCookieRequest(data) => {
            write(&login::CLoginCookieRequest::new(&data.key), version)
        }
        ClientboundPacket::ConfigCCookieRequest(data) => {
            write(&config::CCookieRequest::new(&data.key), version)
        }
        ClientboundPacket::CPlayCookieRequest(data) => {
            write(&play::CPlayCookieRequest::new(&data.key), version)
        }
        ClientboundPacket::ConfigCStoreCookie(data) => write(
            &config::CStoreCookie::new(&data.key, &data.payload),
            version,
        ),
        ClientboundPacket::CStoreCookie(data) => {
            write(&play::CStoreCookie::new(&data.key, &data.payload), version)
        }
        ClientboundPacket::ConfigCConfigCustomReportDetails(data) => write(
            &config::CConfigCustomReportDetails::new(&pairs(&data.details)),
            version,
        ),
        ClientboundPacket::CPlayCustomReportDetails(data) => write(
            &play::CPlayCustomReportDetails::new(&pairs(&data.details)),
            version,
        ),
        ClientboundPacket::CGameRuleValues(data) => {
            write(&play::CGameRuleValues::new(&pairs(&data.rules)), version)
        }
        ClientboundPacket::ConfigCConfigAddResourcePack(data) => write(
            &config::CConfigAddResourcePack::new(
                &WitUuid::from_wit(&data.uuid),
                &data.url,
                &data.hash,
                data.forced,
                data.prompt_message.as_deref().map(text),
            ),
            version,
        ),
        ClientboundPacket::CAddResourcePack(data) => write(
            &play::CAddResourcePack::new(
                &WitUuid::from_wit(&data.uuid),
                &data.url,
                &data.hash,
                data.forced,
                data.prompt_message.as_deref().map(text),
            ),
            version,
        ),
        ClientboundPacket::ConfigCConfigRemoveResourcePack(data) => {
            let uuid = data.uuid.as_ref().map(WitUuid::from_wit);
            write(
                &config::CConfigRemoveResourcePack::new(uuid.as_ref()),
                version,
            )
        }
        ClientboundPacket::CRemoveResourcePack(data) => {
            let uuid = data.uuid.as_ref().map(WitUuid::from_wit);
            write(&play::CRemoveResourcePack::new(uuid.as_ref()), version)
        }
        ClientboundPacket::CDamageEvent(data) => write(
            &play::CDamageEvent {
                entity_id: VarInt(data.entity_id),
                source_type_id: VarInt(data.source_type_id),
                source_cause_id: VarInt(data.source_cause_id),
                source_direct_id: VarInt(data.source_direct_id),
                source_position: data.source_position.map(|(x, y, z)| Vector3::new(x, y, z)),
            },
            version,
        ),
        ClientboundPacket::CDeleteChat(data) => write(
            &play::CDeleteChat {
                signature_id: VarInt(data.signature_id),
                signature: data.signature.as_deref(),
            },
            version,
        ),
        ClientboundPacket::CDisguisedChatMessage(data) => write(
            &play::CDisguisedChatMessage::new(
                &text(&data.message),
                VarInt(data.chat_type),
                &text(&data.sender_name),
                data.target_name.as_deref().map(text).as_ref(),
            ),
            version,
        ),
        ClientboundPacket::CCommandSuggestions(data) => write(
            &play::CCommandSuggestions::new(
                VarInt(data.id),
                VarInt(data.start),
                VarInt(data.length),
                data.matches
                    .iter()
                    .map(|entry| {
                        play::CommandSuggestion::new(
                            entry.suggestion.clone(),
                            entry.tooltip.as_deref().map(text),
                        )
                    })
                    .collect(),
            ),
            version,
        ),
        ClientboundPacket::CPlayerLookAt(data) => write(
            &play::CPlayerLookAt {
                from_anchor: VarInt(data.from_anchor),
                target_x: data.target_x,
                target_y: data.target_y,
                target_z: data.target_z,
                entity: data.entity.map(|(id, anchor)| (VarInt(id), VarInt(anchor))),
            },
            version,
        ),
        ClientboundPacket::CSelectAdvancementsTab(data) => {
            let tab = match &data.tab_id {
                Some(id) => Some(Identifier::parse(id).ok()?),
                None => None,
            };
            write(&play::CSelectAdvancementsTab::new(tab), version)
        }
        ClientboundPacket::CServerData(data) => write(
            &play::CServerData::new(&text(&data.motd), data.icon_base64.as_deref()),
            version,
        ),
        ClientboundPacket::CUpdateTime(data) => write(
            &play::CUpdateTime {
                game_time: data.game_time,
                clock_updates: data.clock_updates.clone(),
            },
            version,
        ),
        ClientboundPacket::CStopSound(data) if data.category.is_none() => {
            write(&play::CStopSound::new(data.sound_id.clone(), None), version)
        }
        ClientboundPacket::CResetScore(data) => write(
            &play::CResetScore::new(data.entity_name.clone(), data.objective_name.clone()),
            version,
        ),
        ClientboundPacket::CUpdateScore(data) if data.number_format.is_none() => write(
            &play::CUpdateScore::new(
                data.entity_name.clone(),
                data.objective_name.clone(),
                VarInt(data.value),
                data.display_name.as_deref().map(text),
                None,
            ),
            version,
        ),
        ClientboundPacket::CUpdateObjectives(data)
            if data.number_format.is_none() && data.mode <= 2 =>
        {
            write(
                &play::CUpdateObjectives {
                    objective_name: data.objective_name.clone(),
                    mode: data.mode,
                    display_name: text(&data.display_name),
                    render_type: VarInt(data.render_type),
                    number_format: None,
                },
                version,
            )
        }
        ClientboundPacket::CSetPlayerTeam(data) => team(data, version),
        ClientboundPacket::CPlayerInfoUpdate(data) => player_info(data, version),
        _ => None,
    }
}

fn team(data: &CSetPlayerTeam, version: JavaMinecraftVersion) -> Option<Bytes> {
    let texts = data.parameters.as_ref().map(|parameters| {
        (
            text(&parameters.display_name),
            text(&parameters.player_prefix),
            text(&parameters.player_suffix),
        )
    });
    let parameters = data.parameters.as_ref().zip(texts.as_ref()).map(
        |(parameters, (display_name, player_prefix, player_suffix))| play::TeamParameters {
            display_name,
            // Unsigned in interface 0.1
            options: i8::from_ne_bytes(parameters.options.to_ne_bytes()),
            nametag_visibility: &parameters.nametag_visibility,
            collision_rule: &parameters.collision_rule,
            color: parameters.color,
            player_prefix,
            player_suffix,
        },
    );
    write(
        &play::CSetPlayerTeam {
            team_name: data.team_name.clone(),
            method: match data.method {
                TeamMethod::Create => play::TeamMethod::Create,
                TeamMethod::Remove => play::TeamMethod::Remove,
                TeamMethod::Update => play::TeamMethod::Update,
                TeamMethod::AddPlayers => play::TeamMethod::AddPlayers,
                TeamMethod::RemovePlayers => play::TeamMethod::RemovePlayers,
            },
            parameters,
            players: data.players.clone().into_boxed_slice(),
        },
        version,
    )
}

const fn action_flag(action: &PlayerAction) -> PlayerInfoFlags {
    match action {
        PlayerAction::AddPlayer(_) => PlayerInfoFlags::ADD_PLAYER,
        PlayerAction::InitializeChat(_) => PlayerInfoFlags::INITIALIZE_CHAT,
        PlayerAction::UpdateGameMode(_) => PlayerInfoFlags::UPDATE_GAME_MODE,
        PlayerAction::UpdateListed(_) => PlayerInfoFlags::UPDATE_LISTED,
        PlayerAction::UpdateLatency(_) => PlayerInfoFlags::UPDATE_LATENCY,
        PlayerAction::UpdateDisplayName(_) => PlayerInfoFlags::UPDATE_DISPLAY_NAME,
        PlayerAction::UpdateListOrder(_) => PlayerInfoFlags::UPDATE_LIST_PRIORITY,
        PlayerAction::UpdateHat(_) => PlayerInfoFlags::UPDATE_HAT,
    }
}

/// The client reads exactly one value per bit of the mask, in the order of the bits, for every
/// player. Anything else would disconnect it, so the values are sorted and checked.
///
/// The properties of `add-player` are attributes in the interface, not the textures a profile
/// needs; `send-tab-list-entries` of interface 0.2 takes those.
fn player_info(data: &CPlayerInfoUpdate, version: JavaMinecraftVersion) -> Option<Bytes> {
    let mut names = Vec::new();
    let mut sorted = Vec::new();
    for player in &data.players {
        let mut actions: Vec<_> = player.actions.iter().collect();
        actions.sort_by_key(|action| action_flag(action).bits());
        let mask = actions
            .iter()
            .try_fold(0, |mask, action| match action_flag(action).bits() {
                bit if mask & bit == 0 => Some(mask | bit),
                _ => None,
            })?;
        if mask != data.actions {
            return None;
        }
        names.push(actions.iter().find_map(|action| match action {
            PlayerAction::UpdateDisplayName(Some(name)) => Some(text(name)),
            _ => None,
        }));
        sorted.push(actions);
    }
    let mut converted = Vec::new();
    for (actions, name) in sorted.into_iter().zip(&names) {
        let actions: Option<Vec<_>> = actions
            .into_iter()
            .map(|action| {
                Some(match action {
                    PlayerAction::AddPlayer(add) if add.properties.is_empty() => {
                        play::PlayerAction::AddPlayer {
                            name: &add.name,
                            properties: &[],
                        }
                    }
                    PlayerAction::AddPlayer(_) => return None,
                    PlayerAction::InitializeChat(chat) => {
                        play::PlayerAction::InitializeChat(chat.as_ref().map(|chat| {
                            play::InitChat {
                                session_id: WitUuid::from_wit(&chat.session_id),
                                expires_at: chat.expires_at,
                                public_key: chat.public_key.clone().into_boxed_slice(),
                                signature: chat.signature.clone().into_boxed_slice(),
                            }
                        }))
                    }
                    PlayerAction::UpdateGameMode(mode) => {
                        play::PlayerAction::UpdateGameMode(VarInt(*mode))
                    }
                    PlayerAction::UpdateListed(listed) => play::PlayerAction::UpdateListed(*listed),
                    PlayerAction::UpdateLatency(latency) => {
                        play::PlayerAction::UpdateLatency(VarInt(*latency))
                    }
                    PlayerAction::UpdateDisplayName(_) => {
                        play::PlayerAction::UpdateDisplayName(name.as_ref())
                    }
                    PlayerAction::UpdateListOrder(order) => {
                        play::PlayerAction::UpdateListOrder(VarInt(*order))
                    }
                    PlayerAction::UpdateHat(hat) => play::PlayerAction::UpdateHat(*hat),
                })
            })
            .collect();
        converted.push(actions?);
    }
    let players: Vec<_> = data
        .players
        .iter()
        .zip(&converted)
        .map(|(player, actions)| play::Player {
            uuid: WitUuid::from_wit(&player.uuid),
            actions,
        })
        .collect();
    write(
        &play::CPlayerInfoUpdate::new(data.actions, &players),
        version,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pumpkin::plugin::java_packets::{CResetScore, CUpdateScore, Player, TeamParameters};
    use pumpkin_data::packet::CURRENT_MC_VERSION;

    fn sent(packet: &ClientboundPacket) -> Option<Bytes> {
        serialize_plugin_packet(packet, CURRENT_MC_VERSION)
    }

    /// Issues 4300 and 4317: these packets were dropped without a word.
    #[test]
    fn scoreboard_packets_are_written() {
        let reset = ClientboundPacket::CResetScore(CResetScore {
            entity_name: "Alex".into(),
            objective_name: Some("kills".into()),
        });
        assert!(sent(&reset).unwrap().ends_with(b"\x04Alex\x01\x05kills"));

        let score = ClientboundPacket::CUpdateScore(CUpdateScore {
            entity_name: "Alex".into(),
            objective_name: "kills".into(),
            value: 7,
            display_name: None,
            number_format: None,
        });
        assert!(
            sent(&score)
                .unwrap()
                .ends_with(b"\x04Alex\x05kills\x07\x00\x00")
        );

        let team = ClientboundPacket::CSetPlayerTeam(CSetPlayerTeam {
            team_name: "red".into(),
            method: TeamMethod::Create,
            parameters: Some(TeamParameters {
                display_name: "Red".into(),
                options: 3,
                nametag_visibility: "never".into(),
                collision_rule: "always".into(),
                color: 12,
                player_prefix: String::new(),
                player_suffix: String::new(),
            }),
            players: vec!["Alex".into()],
        });
        // never, always, a colour, its id, the options, and one player
        assert!(
            sent(&team)
                .unwrap()
                .ends_with(b"\x01\x00\x01\x0c\x03\x01\x04Alex")
        );
    }

    #[test]
    fn player_info_must_match_its_mask() {
        let packet = |actions, listed_first: bool| {
            let mut list = vec![
                PlayerAction::UpdateLatency(5),
                PlayerAction::UpdateListed(true),
            ];
            if listed_first {
                list.reverse();
            }
            ClientboundPacket::CPlayerInfoUpdate(CPlayerInfoUpdate {
                actions,
                players: vec![Player {
                    uuid: WitUuid::to_wit(&uuid::Uuid::from_u128(1)),
                    actions: list,
                }],
            })
        };
        let bytes = sent(&packet(0x18, false)).unwrap();
        assert!(bytes.ends_with(&[1, 1, 5]));
        assert_eq!(sent(&packet(0x18, true)).unwrap(), bytes);
        assert!(sent(&packet(0x08, true)).is_none());
    }
}
