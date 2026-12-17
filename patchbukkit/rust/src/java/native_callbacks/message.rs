use crate::{
    java::native_callbacks::utils::with_player, proto::patchbukkit::message::SendMessageRequest,
    wit::WitTextComponent,
};

pub fn ffi_native_bridge_send_message_impl(request: SendMessageRequest) -> Option<()> {
    with_player(request.uuid.as_ref(), |player| {
        if request.bedrock_only && player.as_java().is_some() {
            return;
        }
        let comp = WitTextComponent::from_legacy_string(&request.message);
        player.send_system_message(comp, false);
    });

    Some(())
}
