use crate::RequireServer;
use crate::pumpkin::plugin::scheduler;
use crate::pumpkin::plugin::server::Server as WitServer;
use crate::pumpkin::plugin::uuid::Uuid as WitUuid;
use crate::uuid::UuidExt;
use pumpkin_core::plugin::PluginManager;
use pumpkin_core::server::Server;
use pumpkin_core::server::regions::plugin_tasks::{
    self, Check, EntitySchedule, Outcome, PluginCall, PluginRun,
};
use pumpkin_util::math::vector2::Vector2;
use pumpkin_wasm_host_common::plugin::WasmPlugin;
use pumpkin_wasm_host_common::state::PluginHostState;
use std::sync::{Arc, Weak, atomic::Ordering};
use wasmtime::component::Resource;

impl scheduler::Host for PluginHostState {
    fn schedule_delayed_task(&mut self, handler_id: u32, delay: u64) -> wasmtime::Result<u32> {
        let plugin = self
            .plugin
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| wasmtime::Error::msg("Plugin not found"))?;
        let server = self
            .server
            .as_ref()
            .ok_or_else(|| wasmtime::Error::msg("Server not found"))?;
        let tick_count = server.tick_count.load(Ordering::Relaxed) as u64;
        let task_scheduler = Arc::clone(&plugin.task_scheduler);
        let task_id = task_scheduler.schedule_delayed_task(plugin, handler_id, delay, tick_count);
        Ok(task_id)
    }

    fn schedule_repeating_task(
        &mut self,
        handler_id: u32,
        delay: u64,
        period: u64,
    ) -> wasmtime::Result<u32> {
        let plugin = self
            .plugin
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| wasmtime::Error::msg("Plugin not found"))?;
        let server = self
            .server
            .as_ref()
            .ok_or_else(|| wasmtime::Error::msg("Server not found"))?;
        let tick_count = server.tick_count.load(Ordering::Relaxed) as u64;
        let task_scheduler = Arc::clone(&plugin.task_scheduler);
        let task_id =
            task_scheduler.schedule_repeating_task(plugin, handler_id, delay, period, tick_count);
        Ok(task_id)
    }

    fn cancel_task(&mut self, task_id: u32) -> wasmtime::Result<()> {
        let plugin = self
            .plugin
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| wasmtime::Error::msg("Plugin not found"))?;
        plugin.task_scheduler.cancel_task(task_id);
        Ok(())
    }

    fn region_schedule(
        &mut self,
        world_id: WitUuid,
        chunk_x: i32,
        chunk_z: i32,
        task_id: u32,
        delay_ticks: u64,
    ) -> wasmtime::Result<Option<bool>> {
        let server = self.require_server()?;
        if server.plugin_manager.core_roots().is_none() {
            return Ok(None);
        }
        if task_id & RELEASE_BIT != 0 {
            return Ok(Some(false));
        }
        let world_id = WitUuid::from_wit(&world_id);
        let Some(world) = server
            .worlds
            .load()
            .iter()
            .find(|world| world.uuid == world_id)
            .cloned()
        else {
            return Ok(Some(false));
        };
        let task = folia_task(self, server, task_id)?;
        Ok(Some(plugin_tasks::schedule_location(
            &world,
            Vector2::new(chunk_x, chunk_z),
            delay_ticks,
            task,
        )))
    }

    fn entity_schedule(
        &mut self,
        entity_id: WitUuid,
        task_id: u32,
        retired_task_id: u32,
        delay_ticks: u64,
    ) -> wasmtime::Result<Option<bool>> {
        let server = self.require_server()?;
        if server.plugin_manager.core_roots().is_none() {
            return Ok(None);
        }
        if (task_id | retired_task_id) & RELEASE_BIT != 0 {
            return Ok(Some(false));
        }
        let run = folia_task(self, server, task_id)?;
        // 0: no retired task (Folia's `retired` may be null).
        let retired = if retired_task_id == 0 {
            None
        } else {
            Some(folia_task(self, server, retired_task_id)?)
        };
        Ok(Some(
            plugin_tasks::schedule_entity(
                server,
                WitUuid::from_wit(&entity_id),
                delay_ticks,
                run,
                retired,
            ) == EntitySchedule::Queued,
        ))
    }

    fn is_owned_by_current_region(
        &mut self,
        world_id: WitUuid,
        min_chunk_x: i32,
        min_chunk_z: i32,
        max_chunk_x: i32,
        max_chunk_z: i32,
    ) -> wasmtime::Result<Option<bool>> {
        let server = self.require_server()?;
        if server.plugin_manager.core_roots().is_none() {
            return Ok(None);
        }
        let world_id = WitUuid::from_wit(&world_id);
        let worlds = server.worlds.load();
        let Some(world) = worlds.iter().find(|world| world.uuid == world_id) else {
            return Ok(None);
        };
        Ok(plugin_tasks::owns_area(
            world,
            Vector2::new(min_chunk_x, min_chunk_z),
            Vector2::new(max_chunk_x, max_chunk_z),
        ))
    }

    fn is_entity_owned_by_current_region(
        &mut self,
        entity_id: WitUuid,
    ) -> wasmtime::Result<Option<bool>> {
        let server = self.require_server()?;
        if server.plugin_manager.core_roots().is_none() {
            return Ok(None);
        }
        Ok(plugin_tasks::owns_entity(
            server,
            WitUuid::from_wit(&entity_id),
        ))
    }
}

/// `handle-task(task-id + RELEASE_BIT)`: the host dropped the region task `task-id` without
/// running it (its world went away); the plugin releases it.
pub const RELEASE_BIT: u32 = 1 << 31;

/// A Folia region or entity task of a plugin: the plugin's `handle-task(task-id)`, called as one
/// core root by the region that runs it (`impl_folia2.md`).
struct FoliaTask {
    plugin: Weak<WasmPlugin>,
    server: Weak<Server>,
    task_id: u32,
}

fn folia_task(
    state: &PluginHostState,
    server: &Arc<Server>,
    task_id: u32,
) -> wasmtime::Result<PluginRun> {
    let plugin = state
        .plugin
        .clone()
        .ok_or_else(|| wasmtime::Error::msg("Plugin not found"))?;
    Ok(Box::new(FoliaTask {
        plugin,
        server: Arc::downgrade(server),
        task_id,
    }))
}

impl PluginCall for FoliaTask {
    fn call(&mut self, check: Check) -> Outcome {
        let (Some(plugin), Some(server)) = (self.plugin.upgrade(), self.server.upgrade()) else {
            return Outcome::Dropped;
        };
        if plugin.task_scheduler.is_disabled(&plugin) {
            return Outcome::Dropped;
        }
        if plugin.would_deadlock() {
            // The plugin waits for the host call that runs this region: next tick.
            return Outcome::Kept;
        }
        server
            .plugin_manager
            .run_plugin_task(
                &server,
                call_handle_task(Arc::clone(&server), plugin, self.task_id, Some(check)),
            )
            .unwrap_or(Outcome::Dropped)
    }

    fn release(self: Box<Self>) {
        let (Some(plugin), Some(server)) = (self.plugin.upgrade(), self.server.upgrade()) else {
            return;
        };
        if plugin.task_scheduler.is_disabled(&plugin) {
            return;
        }
        let id = self.task_id | RELEASE_BIT;
        let guest_server = Arc::clone(&server);
        server.spawn_task(async move {
            call_handle_task(guest_server, plugin, id, None).await;
        });
    }
}

/// Calls the plugin's `handle-task(task_id)` if `check` (asked here, inside the core root)
/// allows it. A native plugin (`PatchBukkit`) runs it on this thread, the region's, as Folia runs
/// region tasks; a Wasm plugin on its store.
async fn call_handle_task(
    server: Arc<Server>,
    plugin: Arc<WasmPlugin>,
    task_id: u32,
    check: Option<Check>,
) -> Outcome {
    if let Some(check) = &check
        && !check()
    {
        return Outcome::Kept;
    }
    if let crate::Plugin::Native(native) = plugin.instance::<crate::Plugin>()
        && PluginManager::can_run_native_plugin_here()
        && plugin.store.can_call_native_here()
    {
        let native = Arc::clone(native);
        let result = plugin
            .store
            .call_native_here(
                move |state| state.add::<WitServer>(server),
                |server| native.call_handle_task(task_id, Resource::new_own(server.rep())),
                |_, _| Ok(()),
            )
            .await;
        if let Err(error) = result {
            pumpkin_wasm_host_common::concurrent_store::log_plugin_failure(
                "Region task of a plugin failed",
                "",
                task_id,
                &error,
            );
        }
        return Outcome::Ran;
    }
    let plugin_instance = plugin.plugin_instance.clone();
    let result = plugin
        .store
        .call_guest(move |mut guest| {
            Box::pin(async move {
                let instance =
                    plugin_instance
                        .downcast_ref::<crate::Plugin>()
                        .ok_or_else(|| {
                            wasmtime::Error::msg("Plugin exports do not match its API version")
                        })?;
                let (server_resource, server_rep) = guest.with(|mut store| {
                    let resource = store.data_mut().add(server)?;
                    let rep = resource.rep();
                    Ok::<_, wasmtime::Error>((resource, rep))
                })?;
                let result = instance
                    .call_handle_task(&mut guest, task_id, server_resource)
                    .await;
                guest.with(|mut store| {
                    let _ = store
                        .data_mut()
                        .resource_table
                        .delete::<Arc<Server>>(Resource::new_own(server_rep));
                });
                result
            })
        })
        .await;
    if let Err(error) = result {
        pumpkin_wasm_host_common::concurrent_store::log_plugin_failure(
            "Region task of a plugin failed",
            "",
            task_id,
            &error,
        );
    }
    Outcome::Ran
}
