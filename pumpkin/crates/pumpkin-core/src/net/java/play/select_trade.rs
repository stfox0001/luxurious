#[allow(clippy::wildcard_imports)]
use super::*;

impl JavaClient {
    pub fn handle_select_trade(&self, player: &Arc<Player>, packet: &SSelectTrade) {
        let screen_handler = player
            .current_screen_handler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        // Paper fires `TradeSelectEvent` only while a merchant menu is open, and on a cancel sends the
        // whole menu again.
        if !screen_handler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_any_mut()
            .is::<MerchantScreenHandler>()
        {
            return;
        }
        let mut event = crate::plugin::api::events::inventory::trade_select::TradeSelectEvent::new(
            player.clone(),
            packet.selected_slot.0 as u8,
        );
        if let Some(server) = player.world().server.upgrade() {
            event = server.plugin_manager.fire_blocking(&server, event);
        }
        if event.cancelled {
            screen_handler
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .sync_state();
            return;
        }

        let mut screen_handler = screen_handler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !screen_handler.can_use(player.as_ref()) {
            return;
        }
        if let Some(merchant) = screen_handler
            .as_any_mut()
            .downcast_mut::<MerchantScreenHandler>()
        {
            merchant.set_selected_offer(packet.selected_slot.0 as usize);
        }
    }
}
