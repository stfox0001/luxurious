//! Folia API phase 2 (Luxurious `regions` mode): the Java `FoliaBridge` asks Pumpkin's regions to
//! run region and entity tasks, and whether the current region owns a chunk box or an entity.
//! A task comes back through the export `handle-task`
//! ([`crate::java::jvm::worker::run_folia_task_direct`]).

use crate::{
    proto::patchbukkit::folia::{
        EntityScheduleRequest, FoliaResponse, OwnedAreaRequest, OwnedEntityRequest,
        RegionScheduleRequest,
    },
    wit::{WitUuid, pumpkin::plugin::scheduler},
};

use super::CALLBACK_CONTEXT;

/// The WIT UUID of a Java UUID's two halves.
const fn uuid_of(most: u64, least: u64) -> WitUuid {
    WitUuid {
        high: most,
        low: least,
    }
}

/// The host's `option<bool>` as the Java answer: `none` (`regions` false) means "without
/// regions": for a schedule the server runs `global`, for an ownership question Paper's own
/// answer stands. Otherwise `accepted` is the answer: queued, or owned.
const fn response_of(answer: Option<bool>) -> FoliaResponse {
    match answer {
        Some(accepted) => FoliaResponse {
            regions: true,
            accepted,
        },
        None => FoliaResponse {
            regions: false,
            accepted: false,
        },
    }
}

pub fn ffi_native_bridge_region_schedule_impl(
    request: RegionScheduleRequest,
) -> Option<FoliaResponse> {
    CALLBACK_CONTEXT.get()?;
    Some(response_of(scheduler::region_schedule(
        uuid_of(request.world_most, request.world_least),
        request.chunk_x,
        request.chunk_z,
        request.task_id,
        request.delay_ticks,
    )))
}

pub fn ffi_native_bridge_entity_schedule_impl(
    request: EntityScheduleRequest,
) -> Option<FoliaResponse> {
    CALLBACK_CONTEXT.get()?;
    Some(response_of(scheduler::entity_schedule(
        uuid_of(request.entity_most, request.entity_least),
        request.task_id,
        request.retired_task_id,
        request.delay_ticks,
    )))
}

pub fn ffi_native_bridge_is_owned_by_current_region_impl(
    request: OwnedAreaRequest,
) -> Option<FoliaResponse> {
    CALLBACK_CONTEXT.get()?;
    Some(response_of(scheduler::is_owned_by_current_region(
        uuid_of(request.world_most, request.world_least),
        request.min_chunk_x,
        request.min_chunk_z,
        request.max_chunk_x,
        request.max_chunk_z,
    )))
}

pub fn ffi_native_bridge_is_entity_owned_by_current_region_impl(
    request: OwnedEntityRequest,
) -> Option<FoliaResponse> {
    CALLBACK_CONTEXT.get()?;
    Some(response_of(scheduler::is_entity_owned_by_current_region(
        uuid_of(request.entity_most, request.entity_least),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_uuid_halves_are_the_wit_uuid() {
        let id = uuid::Uuid::parse_str("01234567-89ab-cdef-fedc-ba9876543210").expect("uuid");
        let (most, least) = id.as_u64_pair();
        assert_eq!(crate::wit::from_wit_uuid(uuid_of(most, least)), id);
    }

    #[test]
    fn answers_map_to_the_java_response() {
        assert_eq!(
            response_of(None),
            FoliaResponse {
                regions: false,
                accepted: false
            }
        );
        assert_eq!(
            response_of(Some(false)),
            FoliaResponse {
                regions: true,
                accepted: false
            }
        );
        assert_eq!(
            response_of(Some(true)),
            FoliaResponse {
                regions: true,
                accepted: true
            }
        );
    }

    #[test]
    fn no_host_no_answer() {
        // Outside a server (no callback context) Java gets null and uses the fallback.
        if CALLBACK_CONTEXT.get().is_none() {
            assert!(
                ffi_native_bridge_is_entity_owned_by_current_region_impl(OwnedEntityRequest {
                    entity_most: 1,
                    entity_least: 2,
                })
                .is_none()
            );
        }
    }
}
