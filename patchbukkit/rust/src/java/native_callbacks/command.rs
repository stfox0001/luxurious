use std::sync::{LazyLock, Mutex};

use crate::{
    commands::register_java_wit_command,
    proto::patchbukkit::command::{
        ExecuteBuiltinCommandRequest, ExecuteBuiltinCommandResponse, RegisterCommandRequest,
    },
    wit::{WitPermission, WitPermissionDefault, WitServerCommandSender, to_wit_uuid},
};

static COMMAND_REGISTER_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

pub fn ffi_native_bridge_register_command_impl(request: RegisterCommandRequest) -> Option<()> {
    let Some(context) = super::CALLBACK_CONTEXT.get() else {
        tracing::warn!(
            "Failed to register command '{}': CALLBACK_CONTEXT is not initialized",
            request.cmd_name
        );
        return None;
    };

    let cmd_name = request.cmd_name;
    let aliases = request.aliases;
    let description = request.description;
    let plugin_name = request.plugin_name;
    let command_tx = context.command_tx.clone();
    let plugin_context = context.plugin_context.clone();

    tracing::info!(
        "Registering Bukkit command '{}' from plugin '{}' (aliases: {:?})",
        cmd_name,
        plugin_name,
        aliases
    );

    let clean_perm = cmd_name.trim_start_matches('/');
    let permission = format!("patchbukkit:command.{clean_perm}");

    if let Err(e) = plugin_context.register_permission(&WitPermission {
        node: permission.clone(),
        description: format!("Allows running command `{cmd_name}` from `{plugin_name}`"),
        default: WitPermissionDefault::Allow,
        children: Vec::new(),
    }) {
        tracing::debug!("Permission '{}' registration notice: {}", permission, e);
    }

    {
        let _guard = COMMAND_REGISTER_LOCK.lock().unwrap();
        // Plugins get the label the player typed, so every alias needs a handler of its own.
        for name in std::iter::once(&cmd_name).chain(&aliases) {
            register_java_wit_command(
                &plugin_context,
                name.clone(),
                &description,
                &permission,
                command_tx.clone(),
            );
        }
    }

    tracing::info!(
        "Successfully registered command '{cmd_name}' with aliases {aliases:?} and permission '{permission}'"
    );

    Some(())
}

pub fn ffi_native_bridge_execute_builtin_command_impl(
    request: ExecuteBuiltinCommandRequest,
) -> Option<ExecuteBuiltinCommandResponse> {
    let server = &super::CALLBACK_CONTEXT.get()?.server;
    let sender = match request.player_uuid {
        Some(uuid) => WitServerCommandSender::Player(
            server.get_player_by_uuid(to_wit_uuid(uuid::Uuid::parse_str(&uuid.value).ok()?))?,
        ),
        None => WitServerCommandSender::Console,
    };
    Some(ExecuteBuiltinCommandResponse {
        found: server.execute_builtin_command(&request.command, sender),
    })
}
