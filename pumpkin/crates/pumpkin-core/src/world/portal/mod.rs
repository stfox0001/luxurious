use std::sync::Arc;

use pumpkin_data::BlockStateId;
use pumpkin_data::block_properties::HorizontalAxis;
use pumpkin_data::dimension::Dimension;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::chunk::ChunkHeightmapType;

use super::{World, spawn_finder};
use crate::{
    entity::EntityBase,
    plugin::api::events::{
        entity::{entity_portal::EntityPortalEvent, entity_portal_ready::EntityPortalReadyEvent},
        player::player_portal::PlayerPortalEvent,
        world::portal_create::{self, PortalCreateEvent, PortalCreateReason},
    },
};

pub mod end;
mod end_platform;
pub mod nether;
pub mod poi;
pub mod ticket;

pub use nether::{NetherPortal, PortalSearchResult};
pub use poi::PortalPoiStorage;

#[derive(Clone)]
pub struct SourcePortalInfo {
    pub lower_corner: BlockPos,
    pub axis: HorizontalAxis,
    pub width: u32,
    pub height: u32,
}

impl From<&PortalSearchResult> for SourcePortalInfo {
    fn from(result: &PortalSearchResult) -> Self {
        Self {
            lower_corner: result.lower_corner,
            axis: result.axis,
            width: result.width,
            height: result.height,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortalType {
    Nether,
    End,
    /// An end gateway: it leads within its own world, and
    /// `entity::portal_exit::travel_through_end_gateway` takes the entity there (vanilla
    /// `EndGatewayBlock.getPortalDestination`).
    EndGateway,
}

impl PortalType {
    pub fn get_portal_transition_time(
        &self,
        current_world: &World,
        entity: &dyn crate::entity::EntityBase,
    ) -> u32 {
        match self {
            // Vanilla `Portal.getPortalTransitionTime` default, which `EndGatewayBlock` keeps.
            Self::End | Self::EndGateway => 0,
            // Vanilla `NetherPortalBlock.getPortalTransitionTime`: players wait the creative
            // delay while their abilities make them invulnerable (creative and spectator), else
            // the default delay, at least 0; every other entity 0.
            Self::Nether => entity.get_player().map_or(0, |player| {
                let invulnerable = player
                    .abilities
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .invulnerable;
                let rules = &current_world.level_info.load().game_rules;
                let delay = if invulnerable {
                    rules.players_nether_portal_creative_delay
                } else {
                    rules.players_nether_portal_default_delay
                };
                u32::try_from(delay.max(0)).unwrap_or(u32::MAX)
            }),
        }
    }

    /// `defer_platform`: the end platform is only planned here and made by
    /// [`TeleportTransition::create_end_platform`], which the arrival calls (vpsand: a falling
    /// block's copy enters the End once its source level ticked, and the platform is made then,
    /// as vanilla makes it right before `addDuringTeleport`; on free region loops the arrival
    /// owns the destination, this search does not). A `PortalCreateEvent` handler still sees and
    /// edits the planned blocks here.
    #[expect(clippy::too_many_lines)]
    pub async fn get_portal_destination(
        &self,
        current_level: &World,
        dest_world: Arc<World>,
        caller: &dyn crate::entity::EntityBase,
        source_portal: Option<&SourcePortalInfo>,
        defer_platform: bool,
    ) -> Option<TeleportTransition> {
        match self {
            Self::End => {
                let is_end_portal = dest_world.dimension == Dimension::THE_END
                    || current_level.dimension == Dimension::THE_END;

                if is_end_portal {
                    if dest_world.dimension == Dimension::THE_END {
                        // Entering the End: spawn on the obsidian platform at (100, 49, 0) for players, or (100, 50, 0) for other entities
                        let is_player = caller
                            .get_living_entity()
                            .is_some_and(crate::entity::living::LivingEntity::is_player);
                        let y = if is_player { 49.0 } else { 50.0 };

                        let platform_pos = BlockPos::new(100, 49, 0);

                        // Ensure chunks covering the platform are loaded/generated
                        for corner in [platform_pos.add(-2, 0, -2), platform_pos.add(2, 0, 2)] {
                            dest_world
                                .level
                                .get_or_fetch_chunk(corner.chunk_position(), |_| ())
                                .await;
                        }

                        // EndPlatformFeature.createEndPlatform(level, pos, dropResources = true, entity)
                        let listened = current_level.server.upgrade().is_some_and(|server| {
                            server.plugin_manager.has_handlers::<PortalCreateEvent>()
                        });
                        let deferred = if defer_platform && !listened {
                            Some(EndPlatform::At(platform_pos))
                        } else {
                            let platform =
                                end_platform::platform_changes(&dest_world, platform_pos);
                            let allowed = allowed_portal_blocks(
                                current_level,
                                &dest_world,
                                platform_pos,
                                caller,
                                PortalCreateReason::EndPlatform,
                                platform,
                            )
                            .await;
                            if defer_platform {
                                allowed.map(EndPlatform::Blocks)
                            } else {
                                if let Some(blocks) = allowed {
                                    end_platform::place_platform(&dest_world, blocks);
                                }
                                None
                            }
                        };

                        let travel = Travel {
                            world: dest_world,
                            position: Vector3::new(100.5, y, 0.5),
                            yaw: 90.0,
                            pitch: caller.get_entity().pitch.load(),
                            search_radius: 0,
                            can_create_portal: true,
                            creation_radius: 0,
                        };
                        let travel = travel.ask(*self, current_level, caller).await?;
                        let mut transition = travel.into_transition();
                        transition.end_platform = deferred;
                        Some(transition)
                    } else {
                        // Leaving the End through the exit portal: return to overworld spawn
                        if let Some(player) =
                            current_level.get_player_by_id(caller.get_entity().entity_id)
                        {
                            match player.client.as_ref() {
                                crate::net::ClientPlatform::Java(client) => {
                                    if let Ok(data) = client.serialize_packet(&pumpkin_protocol::java::client::play::CGameEvent::new(
                                        pumpkin_protocol::java::client::play::GameEvent::WinGame,
                                        1.0,
                                    )) {
                                        client.try_enqueue_packet(data);
                                    }
                                }
                                crate::net::ClientPlatform::Bedrock(client) => {
                                    if let Ok(data) = client.serialize_packet(
                                        &pumpkin_protocol::bedrock::client::CShowCredits {
                                            player_runtime_id: (caller.get_entity().entity_id
                                                as u64)
                                                .into(),
                                            credits_state: 0.into(),
                                        },
                                    ) {
                                        client.try_enqueue_packet(data);
                                    }
                                }
                                crate::net::ClientPlatform::SimulatedPlayer(_) => {},
                            }
                        }

                        let entity = caller.get_entity();
                        if current_level.get_player_by_id(entity.entity_id).is_some() {
                            // Vanilla `findRespawnPositionAndUseSpawnBlock` without a spawn block.
                            let position = spawn_finder::find_spawn(&dest_world).await;
                            return Some(TeleportTransition {
                                new_world: dest_world,
                                position,
                                yaw: None,
                                pitch: None,
                                // Vanilla `TeleportTransition.DO_NOTHING`.
                                portal_ticket: PortalTicketAt::Nowhere,
                                end_platform: None,
                            });
                        }
                        // Vanilla `getHeightmapPos(MOTION_BLOCKING_NO_LEAVES, spawn)`.
                        let (position, yaw, pitch) = {
                            let info = dest_world.level_info.load_full();
                            let chunk = Vector2::new(info.spawn_x >> 4, info.spawn_z >> 4);
                            dest_world.level.get_or_fetch_chunk(chunk, |_| ()).await;
                            let height = dest_world.get_heightmap_height(
                                ChunkHeightmapType::MotionBlockingNoLeaves,
                                info.spawn_x,
                                info.spawn_z,
                            );
                            (
                                Vector3::new(
                                    f64::from(info.spawn_x) + 0.5,
                                    f64::from(height + 1),
                                    f64::from(info.spawn_z) + 0.5,
                                ),
                                info.spawn_yaw,
                                info.spawn_pitch,
                            )
                        };
                        let (yaw, pitch) =
                            end_exit_rotation(entity.yaw.load(), entity.pitch.load(), yaw, pitch);
                        let travel = Travel {
                            world: dest_world,
                            position,
                            yaw,
                            pitch,
                            search_radius: 0,
                            can_create_portal: true,
                            creation_radius: 0,
                        };
                        let travel = travel.ask(*self, current_level, caller).await?;
                        Some(travel.into_transition())
                    }
                } else {
                    None
                }
            }
            Self::Nether => {
                let dest_world = portal_target(current_level, dest_world, caller).await?;
                let pos = caller.get_entity().pos.load();
                let current_yaw = caller.get_entity().yaw.load();
                let dimensions = caller.get_entity().entity_dimension.load();
                let scale_factor_new = dest_world.dimension.coordinate_scale;
                let scale_factor_current = current_level.dimension.coordinate_scale;

                let teleportation_scale = scale_factor_current / scale_factor_new;
                let (clamped_x, clamped_z) = {
                    let worldborder = dest_world
                        .worldborder
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    worldborder.clamp_block(
                        (pos.x * teleportation_scale).floor() as i32,
                        (pos.z * teleportation_scale).floor() as i32,
                    )
                };

                let approximate_exit_pos =
                    BlockPos::new(clamped_x, pos.y.floor() as i32, clamped_z);
                let travel = Travel {
                    search_radius: NetherPortal::search_radius(&dest_world),
                    world: dest_world,
                    position: approximate_exit_pos.0.to_f64(),
                    yaw: 0.0,
                    pitch: 0.0,
                    can_create_portal: true,
                    creation_radius: 16,
                };
                let travel = travel.ask(*self, current_level, caller).await?;
                let dest_world = travel.world;
                let approximate_exit_pos = travel.position.to_block_pos();
                let (clamped_x, clamped_z) = dest_world
                    .worldborder
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clamp_block(approximate_exit_pos.0.x, approximate_exit_pos.0.z);
                let approximate_exit_pos =
                    BlockPos::new(clamped_x, approximate_exit_pos.0.y, clamped_z);
                let source_portal_axis = source_portal.map_or(HorizontalAxis::X, |p| p.axis);

                let found = NetherPortal::search_for_portal_at(
                    &dest_world,
                    approximate_exit_pos,
                    travel.search_radius,
                )
                .await;
                // Vanilla `getExitPortal`: at the closest portal POI, else where the entity arrives.
                let portal_ticket = found.as_ref().map_or(PortalTicketAt::Arrival, |(_, poi)| {
                    PortalTicketAt::Block(*poi)
                });
                let mut exit_portal = found.map(|(result, _)| result);

                if exit_portal.is_none() {
                    if !travel.can_create_portal {
                        return None;
                    }
                    let center_chunk =
                        Vector2::new(approximate_exit_pos.0.x >> 4, approximate_exit_pos.0.z >> 4);
                    for dx in -1..=1 {
                        for dz in -1..=1 {
                            let chunk_pos = Vector2::new(center_chunk.x + dx, center_chunk.y + dz);
                            dest_world.level.get_or_fetch_chunk(chunk_pos, |_| ()).await;
                        }
                    }

                    if let Some((build_pos, axis, is_fallback)) = NetherPortal::find_safe_location(
                        &dest_world,
                        approximate_exit_pos,
                        source_portal_axis,
                        travel.creation_radius,
                    ) {
                        let blocks = allowed_portal_blocks(
                            current_level,
                            &dest_world,
                            build_pos,
                            caller,
                            PortalCreateReason::NetherPair,
                            NetherPortal::new_portal_blocks(build_pos, axis, is_fallback),
                        )
                        .await?;
                        NetherPortal::place_portal(&dest_world, &blocks);
                        exit_portal = Some(PortalSearchResult {
                            lower_corner: build_pos,
                            axis,
                            width: 2,
                            height: 3,
                        });
                    }
                }

                let (final_pos, yaw) = exit_portal.map_or_else(
                    || (approximate_exit_pos.0.to_f64(), None),
                    |exit_portal| {
                        let relative_offset = source_portal.map_or_else(
                            || Vector3::new(0.5, 0.0, 0.0),
                            |source| {
                                let source_result = PortalSearchResult {
                                    lower_corner: source.lower_corner,
                                    axis: source.axis,
                                    width: source.width,
                                    height: source.height,
                                };
                                source_result.entity_pos_in_portal(pos, &dimensions)
                            },
                        );
                        let target_pos =
                            exit_portal.calculate_exit_position(relative_offset, &dimensions);
                        let collision_free_pos =
                            exit_portal.find_open_position(&dest_world, target_pos, &dimensions);
                        let yaw = exit_portal
                            .calculate_teleport_yaw(current_yaw, source_portal.map(|p| p.axis));
                        (collision_free_pos, Some(yaw))
                    },
                );

                Some(TeleportTransition {
                    new_world: dest_world,
                    position: final_pos,
                    yaw,
                    pitch: None,
                    portal_ticket,
                    end_platform: None,
                })
            }
            // Its destination is the gateway's (`entity::portal_exit::travel_through_end_gateway`).
            Self::EndGateway => None,
        }
    }
}

/// Where a portal leads to, as plugins can change it.
struct Travel {
    world: Arc<World>,
    position: Vector3<f64>,
    yaw: f32,
    pitch: f32,
    search_radius: i32,
    can_create_portal: bool,
    creation_radius: i32,
}

impl Travel {
    fn into_transition(self) -> TeleportTransition {
        TeleportTransition {
            new_world: self.world,
            position: self.position,
            yaw: Some(self.yaw),
            pitch: Some(self.pitch),
            portal_ticket: PortalTicketAt::Arrival,
            end_platform: None,
        }
    }

    /// Fires `PlayerPortalEvent` or `EntityPortalEvent`. Returns `None` if a plugin cancelled it.
    async fn ask(
        self,
        portal_type: PortalType,
        current_level: &World,
        traveller: &dyn EntityBase,
    ) -> Option<Self> {
        let Some(server) = current_level.server.upgrade() else {
            return Some(self);
        };
        let entity = traveller.get_entity();
        macro_rules! fire {
            ($event:ident { $($field:ident: $value:expr),* }) => {{
                if !server.plugin_manager.has_handlers::<$event>() {
                    return Some(self);
                }
                let event = $event {
                    $($field: $value,)*
                    to_world: self.world,
                    to_position: self.position,
                    yaw: self.yaw,
                    pitch: self.pitch,
                    search_radius: self.search_radius,
                    can_create_portal: self.can_create_portal,
                    creation_radius: self.creation_radius,
                    cancelled: false,
                };
                let event = server.plugin_manager.fire(&server, event).await;
                (!event.cancelled && entity.is_alive()).then(|| Self {
                    world: event.to_world,
                    position: event.to_position,
                    yaw: event.yaw,
                    pitch: event.pitch,
                    search_radius: event.search_radius,
                    can_create_portal: event.can_create_portal,
                    creation_radius: event.creation_radius,
                })
            }};
        }
        if let Some(player) = current_level.get_player_by_id(entity.entity_id) {
            fire!(PlayerPortalEvent {
                player: player,
                from_pos: entity.block_pos.load(),
                cause: match portal_type {
                    PortalType::Nether => "NETHER_PORTAL",
                    PortalType::End => "END_PORTAL",
                    PortalType::EndGateway => "END_GATEWAY",
                }
            })
        } else {
            fire!(EntityPortalEvent {
                entity_id: entity.entity_id,
                portal_pos: entity.block_pos.load(),
                portal_type: match portal_type {
                    PortalType::Nether => "NETHER",
                    PortalType::End => "ENDER",
                    PortalType::EndGateway => "END_GATEWAY",
                }
            })
        }
    }
}

/// Fires `EntityPortalReadyEvent` and returns the world the nether portal leads to.
async fn portal_target(
    current_level: &World,
    target: Arc<World>,
    traveller: &dyn EntityBase,
) -> Option<Arc<World>> {
    let Some(server) = current_level.server.upgrade() else {
        return Some(target);
    };
    if !server
        .plugin_manager
        .has_handlers::<EntityPortalReadyEvent>()
    {
        return Some(target);
    }
    let entity = traveller.get_entity();
    let event = EntityPortalReadyEvent {
        entity_id: entity.entity_id,
        target,
        portal_type: "NETHER",
        cancelled: false,
    };
    let event = server.plugin_manager.fire(&server, event).await;
    if event.cancelled {
        *entity
            .portal_manager
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        return None;
    }
    Some(event.target)
}

/// Asks the plugins about a portal `traveller` needs on the other side. Returns the blocks to
/// place, `None` if a plugin forbids the portal.
async fn allowed_portal_blocks(
    current_level: &World,
    dest_world: &Arc<World>,
    pos: BlockPos,
    traveller: &dyn EntityBase,
    reason: PortalCreateReason,
    blocks: Vec<(BlockPos, BlockStateId)>,
) -> Option<Vec<(BlockPos, BlockStateId)>> {
    let Some(server) = dest_world.server.upgrade() else {
        return Some(blocks);
    };
    if !server.plugin_manager.has_handlers::<PortalCreateEvent>() {
        return Some(blocks);
    }
    let portal_type = match reason {
        PortalCreateReason::EndPlatform => portal_create::PortalType::End,
        PortalCreateReason::Fire | PortalCreateReason::NetherPair => {
            portal_create::PortalType::Nether
        }
    };
    let event = PortalCreateEvent::new(
        dest_world.clone(),
        pos,
        portal_type,
        reason,
        current_level.get_entity_by_id(traveller.get_entity().entity_id),
        blocks,
    );
    let event = server.plugin_manager.fire(&server, event).await;
    (!event.cancelled).then_some(event.blocks)
}

pub struct TeleportTransition {
    pub new_world: Arc<World>,
    pub position: Vector3<f64>,
    pub yaw: Option<f32>,
    pub pitch: Option<f32>,
    pub portal_ticket: PortalTicketAt,
    /// The end platform still to be made on arrival (see `defer_platform` of
    /// [`PortalType::get_portal_destination`]); `None` once made or for other trips.
    pub end_platform: Option<EndPlatform>,
}

/// A deferred end platform ([`TeleportTransition::end_platform`]).
pub enum EndPlatform {
    /// Vanilla `createEndPlatform` at this origin, with the blocks found on arrival.
    At(BlockPos),
    /// The blocks a `PortalCreateEvent` allowed (planned during the search).
    Blocks(Vec<(BlockPos, BlockStateId)>),
}

impl EndPlatform {
    /// The x/z corners of the platform area (for the arrival's borrow of their chunks).
    #[must_use]
    pub fn corners(&self) -> Vec<(f64, f64)> {
        match self {
            Self::At(origin) => [(-2, -2), (2, 2)]
                .iter()
                .map(|&(dx, dz)| {
                    (
                        f64::from(origin.0.x + dx) + 0.5,
                        f64::from(origin.0.z + dz) + 0.5,
                    )
                })
                .collect(),
            Self::Blocks(blocks) => blocks
                .iter()
                .map(|(pos, _)| (f64::from(pos.0.x) + 0.5, f64::from(pos.0.z) + 0.5))
                .collect(),
        }
    }
}

/// Where the vanilla post-teleport transition places its `TicketType.PORTAL`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PortalTicketAt {
    Nowhere,
    /// Vanilla `TeleportTransition.PLACE_PORTAL_TICKET`: at the entity's new position.
    Arrival,
    /// At the exit portal that was found.
    Block(BlockPos),
}

/// Vanilla `PositionMoveRotation.calculateAbsolute` for the velocity of a portal trip.
///
/// Every vanilla portal transition (end portal both ways, nether portal, end gateway) has
/// `Relative.DELTA` (with `ROTATE_DELTA`) and a zero velocity change, so the velocity is turned
/// by the rotation the trip gives: first `xRot(from_pitch - to_pitch)`, then
/// `yRot(from_yaw - to_yaw)`, with the float angles and the `Mth` sine table as vanilla.
/// A falling block (yaw 0) entering the End (yaw WEST, 90) is turned by -90 degrees.
#[must_use]
pub fn rotate_portal_velocity(
    velocity: Vector3<f64>,
    from_yaw: f32,
    from_pitch: f32,
    to_yaw: f32,
    to_pitch: f32,
) -> Vector3<f64> {
    // Vanilla `(float)Math.toRadians(diff)` of the float difference.
    let radians = |diff: f32| f64::from(diff).to_radians() as f32;
    // Vanilla `Vec3.xRot`.
    let angle = radians(from_pitch - to_pitch);
    let (cos, sin) = (
        f64::from(pumpkin_util::math::cos(angle)),
        f64::from(pumpkin_util::math::sin(angle)),
    );
    let pitched = Vector3::new(
        velocity.x,
        velocity.y * cos + velocity.z * sin,
        velocity.z * cos - velocity.y * sin,
    );
    // Vanilla `Vec3.yRot`.
    let angle = radians(from_yaw - to_yaw);
    let (cos, sin) = (
        f64::from(pumpkin_util::math::cos(angle)),
        f64::from(pumpkin_util::math::sin(angle)),
    );
    Vector3::new(
        pitched.x * cos + pitched.z * sin,
        pitched.y,
        pitched.z * cos - pitched.x * sin,
    )
}

impl TeleportTransition {
    /// Vanilla `EndPlatformFeature.createEndPlatform(level, pos, true)` of a deferred platform,
    /// with the blocks as they are now; once.
    pub fn create_end_platform(&mut self) {
        match self.end_platform.take() {
            Some(EndPlatform::At(origin)) => {
                let blocks = end_platform::platform_changes(&self.new_world, origin);
                end_platform::place_platform(&self.new_world, blocks);
            }
            Some(EndPlatform::Blocks(mut blocks)) => {
                // sandfix: planned during the search; an earlier arrival (several copies sent
                // before the destination ticked) may have made some of them already. Vanilla's
                // sequential `createEndPlatform` leaves a block that already is what it wants
                // (no break, no drop), so those are left out here.
                let world = &self.new_world;
                blocks.retain(|(pos, state)| {
                    world.get_block(pos) != pumpkin_data::Block::from_state_id(*state)
                });
                end_platform::place_platform(world, blocks);
            }
            None => {}
        }
    }

    /// Vanilla `Entity.placePortalTicket` after the teleport.
    pub fn place_portal_ticket(&self) {
        let pos = match self.portal_ticket {
            PortalTicketAt::Nowhere => return,
            PortalTicketAt::Arrival => self.position.to_block_pos(),
            PortalTicketAt::Block(pos) => pos,
        };
        self.new_world
            .portal_tickets
            .place(&self.new_world.level, pos);
    }
}

pub struct PortalProcessor {
    pub portal_type: PortalType,
    pub entry_position: BlockPos,
    pub portal_time: u32,
    pub inside_portal_this_tick: bool,
    pub destination_world: Arc<World>,
    pub source_portal: Option<SourcePortalInfo>,
}

impl PortalProcessor {
    pub const fn new(
        portal_type: PortalType,
        entry_position: BlockPos,
        destination_world: Arc<World>,
    ) -> Self {
        Self {
            portal_type,
            entry_position,
            portal_time: 0,
            inside_portal_this_tick: true,
            destination_world,
            source_portal: None,
        }
    }

    pub const fn set_source_portal(&mut self, info: SourcePortalInfo) {
        self.source_portal = Some(info);
    }

    pub fn process_portal_teleportation(
        &mut self,
        current_world: &World,
        entity: &dyn crate::entity::EntityBase,
        allowed_to_teleport: bool,
    ) -> bool {
        let portal_type = self.portal_type;
        advance_portal_time(
            &mut self.portal_time,
            &mut self.inside_portal_this_tick,
            allowed_to_teleport,
            || portal_type.get_portal_transition_time(current_world, entity),
        )
    }

    pub const fn decay_tick(&mut self) {
        self.portal_time = self.portal_time.saturating_sub(4);
    }

    #[must_use]
    pub const fn has_expired(&self) -> bool {
        self.portal_time == 0
    }
}

/// Vanilla `PortalProcessor.processPortalTeleportation` on the processor's time and flag:
/// outside the portal this tick it decays (`max(time - 4, 0)`); inside, the flag clears and
/// with `allowed` it fires when `portalTime++ >= transitionTime`, so the time before this
/// tick counts (a player waits the delay plus one tick, a 0 delay fires on the first tick).
fn advance_portal_time(
    portal_time: &mut u32,
    inside_this_tick: &mut bool,
    allowed: bool,
    transition_time: impl FnOnce() -> u32,
) -> bool {
    if !*inside_this_tick {
        *portal_time = portal_time.saturating_sub(4);
        return false;
    }
    *inside_this_tick = false;
    if !allowed {
        return false;
    }
    let before = *portal_time;
    *portal_time += 1;
    before >= transition_time()
}

/// Vanilla leaving the End (non-player): the respawn yaw and pitch are relative
/// (`Relative.ROTATION`), the pitch clamped to +-90 (`PositionMoveRotation.calculateAbsolute`).
fn end_exit_rotation(yaw: f32, pitch: f32, spawn_yaw: f32, spawn_pitch: f32) -> (f32, f32) {
    (yaw + spawn_yaw, (pitch + spawn_pitch).clamp(-90.0, 90.0))
}

#[cfg(test)]
mod end_exit_rotation_tests {
    use super::end_exit_rotation;

    /// The pitch is the entity's plus the respawn pitch, clamped at both ends; the yaw is not
    /// clamped.
    #[test]
    fn end_exit_pitch_is_relative_and_clamped() {
        assert_eq!(end_exit_rotation(10.0, 20.0, 170.0, 15.0), (180.0, 35.0));
        assert_eq!(end_exit_rotation(-200.0, 80.0, 90.0, 15.0), (-110.0, 90.0));
        assert_eq!(end_exit_rotation(0.0, -80.0, 0.0, -15.0), (0.0, -90.0));
        assert_eq!(end_exit_rotation(0.0, 90.0, 0.0, 0.0), (0.0, 90.0));
    }
}

#[cfg(test)]
mod portal_velocity_tests {
    use super::rotate_portal_velocity;
    use pumpkin_util::math::vector3::Vector3;

    /// `PositionMoveRotation.calculateAbsolute` of the local vanilla 26.3 server jar
    /// (`pk/sandtest/jrot/Rot.java`): velocity, yaw, pitch before; yaw, pitch after; the
    /// resulting velocity as raw `f64` bits.
    #[expect(clippy::type_complexity)]
    const VANILLA: &[(&str, [f64; 3], f32, f32, f32, f32, [u64; 3])] = &[
        // Into the End: absolute yaw WEST (90), pitch kept.
        (
            "end_sand_north",
            [0.0, -0.5, -0.3],
            0.0,
            0.0,
            90.0,
            0.0,
            [4_599_075_939_470_750_515, 13_826_050_856_027_422_720, 0],
        ),
        (
            "end_sand_east",
            [0.25, -1.2, 0.0],
            0.0,
            0.0,
            90.0,
            0.0,
            [0, 13_831_455_175_580_267_315, 4_598_175_219_545_276_416],
        ),
        (
            "end_yaw_37_pitch_12",
            [0.1, -0.2, 0.3],
            37.5,
            12.0,
            90.0,
            12.0,
            [
                13_818_921_805_383_781_580,
                13_819_745_816_549_104_026,
                4_598_390_430_370_680_013,
            ],
        ),
        (
            "end_yaw_neg",
            [-0.4, 0.05, 0.123_456_789],
            -123.25,
            -30.0,
            90.0,
            -30.0,
            [
                4_600_917_296_922_237_754,
                4_587_366_580_439_587_226,
                4_593_025_579_679_719_584,
            ],
        ),
        (
            "end_already_west",
            [0.3, -0.1, 0.2],
            90.0,
            0.0,
            90.0,
            0.0,
            [
                4_599_075_939_470_750_515,
                13_815_242_216_921_733_530,
                4_596_373_779_694_328_218,
            ],
        ),
        // Out of the End (respawn yaw 45, pitch 10 relative) and a nether portal of the other
        // axis (+90).
        (
            "back_spawn",
            [0.3, -0.1, 0.2],
            90.0,
            5.0,
            135.0,
            15.0,
            [
                4_590_797_673_169_876_810,
                13_817_339_132_269_035_520,
                4_599_780_583_151_584_218,
            ],
        ),
        (
            "nether_cross",
            [0.3, -0.1, 0.2],
            10.0,
            0.0,
            100.0,
            0.0,
            [
                13_819_745_816_549_104_026,
                13_815_242_216_921_733_530,
                4_599_075_939_470_750_515,
            ],
        ),
    ];

    #[test]
    fn portal_velocity_is_turned_as_vanilla() {
        for &(name, v, from_yaw, from_pitch, to_yaw, to_pitch, bits) in VANILLA {
            let out = rotate_portal_velocity(
                Vector3::new(v[0], v[1], v[2]),
                from_yaw,
                from_pitch,
                to_yaw,
                to_pitch,
            );
            assert_eq!(
                [out.x.to_bits(), out.y.to_bits(), out.z.to_bits()],
                bits,
                "{name}: {out:?}"
            );
        }
    }
}

#[cfg(test)]
mod portal_time_tests {
    use super::advance_portal_time;

    /// Ticks inside the portal until it fires; the call number that fired.
    fn fires_after(transition: u32) -> u32 {
        let (mut time, mut inside) = (0, true);
        for call in 1..=1000 {
            let fired = advance_portal_time(&mut time, &mut inside, true, || transition);
            if fired {
                return call;
            }
            inside = true;
        }
        panic!("never fired");
    }

    #[test]
    fn a_zero_delay_fires_on_the_first_tick() {
        assert_eq!(fires_after(0), 1);
    }

    #[test]
    fn an_80_tick_delay_fires_on_the_81st_tick() {
        assert_eq!(fires_after(80), 81);
    }

    #[test]
    fn not_allowed_counts_nothing_and_leaving_decays_by_four() {
        let (mut time, mut inside) = (10, true);
        assert!(!advance_portal_time(&mut time, &mut inside, false, || 0));
        assert_eq!((time, inside), (10, false));
        assert!(!advance_portal_time(&mut time, &mut inside, true, || 0));
        assert_eq!(time, 6);
        assert!(!advance_portal_time(&mut time, &mut inside, true, || 0));
        assert!(!advance_portal_time(&mut time, &mut inside, true, || 0));
        assert_eq!(time, 0, "never below zero");
    }
}
