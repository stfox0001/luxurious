use std::sync::{Arc, Mutex};

use pumpkin_data::dimension::Dimension;

use crate::entity::ai::test_support::{java_sound_recipient, server};
use crate::net::ClientPlatform;
use crate::plugin::{
    BoxFuture, EventRwHandler, api::events::EventPriority, server::packet::PacketSentEvent,
};
use crate::server::Server;

/// The packet ids it was told about, and whether the chunk sender was free then.
#[derive(Default)]
struct Listener(Mutex<Vec<(i32, bool)>>);

impl EventRwHandler<PacketSentEvent> for Listener {
    fn handle<'a>(
        &'a self,
        _server: &'a Arc<Server>,
        event: &'a mut PacketSentEvent,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let free = event.player.chunk_sender.try_lock().is_ok();
            self.0.lock().unwrap().push((event.packet_id, free));
        })
    }
}

/// A plugin's `damage` waited for the chunk sender, whose owner waited for the plugin to be
/// told about a packet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugins_are_told_about_packets_after_the_lock_is_released()
-> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let (player, _peer) = java_sound_recipient(&server, &world, "HoldTest")?;
    let ClientPlatform::Java(java) = player.client.as_ref() else {
        return Err("Expected a Java client".into());
    };
    let listener = Arc::new(Listener::default());
    server
        .plugin_manager
        .register_blocking(listener.clone(), EventPriority::Normal, None);
    let seen = || std::mem::take(&mut *listener.0.lock().unwrap());

    java.try_enqueue_packet_data(vec![1].into());
    assert_eq!(seen(), [(1, true)]);

    let sender = player.chunk_sender.lock_ignore_poison();
    assert!(java.try_enqueue_packet_data(vec![2].into()));
    assert!(java.try_enqueue_packet_data(vec![3].into()));
    assert!(seen().is_empty());
    drop(sender);
    assert_eq!(seen(), [(2, true), (3, true)]);

    server.shutdown().await;
    Ok(())
}
