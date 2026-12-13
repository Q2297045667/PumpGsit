//! Gameplay listeners registered with Pumpkin and the event cancellation rules they enforce.
use super::{
    cleanup, crawl, pose,
    seat::{self, Activity},
};
use crate::{config, hint, message, preferences, warn};
use pumpkin_plugin_api::{
    Context, DamageType, EventHandler, EventPriority, EventRef, Player, Server,
    common::GameMode,
    events,
    events_wit::{EntityInteractionAction, InteractAction},
};

/// Checks whether this player's active seat currently renders a PumpGsit pose.
fn posing(player: &Player) -> bool {
    seat::activity(player).is_some_and(Activity::is_pose)
}

struct Gameplay;

// Observe both final outcomes separately from the blocking dismount veto.
struct DismountResult;

impl EventHandler<events::EntityDismountEvent> for DismountResult {
    async fn handle(&self, _: Server, event: EventRef<'_, events::EntityDismountEvent>) {
        if let Ok(e) = event.get() {
            seat::dismount_result(
                e.entity_id as u32,
                e.dismounted_id as u32,
                e.cancelled,
                false,
            );
        }
    }
}

impl EventHandler<events::VehicleExitEvent> for DismountResult {
    async fn handle(&self, _: Server, event: EventRef<'_, events::VehicleExitEvent>) {
        if let Ok(e) = event.get() {
            seat::dismount_result(e.exited_id as u32, e.vehicle_id as u32, e.cancelled, true);
        }
    }
}

macro_rules! listeners {
    ($($mode:ident $kind:ident: |$server:tt, $data:ident| $body:block)+) => {
        pub(crate) fn register(ctx: &Context) {
            $(ctx.register_event_handler::<events::$kind, _>(Gameplay, EventPriority::Highest, true);)+
            ctx.register_event_handler::<events::EntityDismountEvent, _>(DismountResult, EventPriority::Highest, false);
            ctx.register_event_handler::<events::VehicleExitEvent, _>(DismountResult, EventPriority::Highest, false);
        }

        $(impl EventHandler<events::$kind> for Gameplay {
            async fn handle(&self, $server: Server, event: EventRef<'_, events::$kind>) {
                let Ok($data) = event.get() else {
                    warn(concat!("Could not read ", stringify!($kind)));
                    return;
                };
                listeners!(@handle $mode, $kind, event, $data, $body);
            }
        })+
    };
    (@handle on, $kind:ident, $event:ident, $data:ident, $body:block) => {
        $body
    };
    (@handle cancel_if, $kind:ident, $event:ident, $data:ident, $body:block) => {
        if !$data.cancelled && $body {
            let mut $data = $data;
            $data.cancelled = true;
            if $event.set($data).is_err() {
                warn(concat!("Could not cancel ", stringify!($kind)));
            }
        }
    };
}

listeners! {
    cancel_if PlayerInteractEvent: |server, e| {
        if posing(&e.player) && !config().pose.interact {
            true
        } else if matches!(e.action, InteractAction::RightClickBlock)
            && let Some(pos) = e.clicked_pos
            && seat::start(&e.player, &server, Activity::Sit, Some(pos)).await.is_ok()
        {
            hint(&e.player, "action-sit-info");
            true
        } else {
            false
        }
    }
    cancel_if PlayerInteractEntityEvent: |server, e| {
        if posing(&e.player)
            && (!matches!(e.action, EntityInteractionAction::Attack) || !config().pose.interact)
        {
            true
        } else if !e.sneaking
            && matches!(e.action, EntityInteractionAction::InteractAt)
            && seat::stack(&e.player, e.entity_id as u32, &server).await
        {
            hint(&e.player, "action-playersit-info");
            true
        } else {
            false
        }
    }
    on PlayerToggleSneakEvent: |server, e| {
        // Reconcile the ride after Pumpkin processes accepted sneak input and dismounts.
        if !e.cancelled && e.is_sneaking && seat::activity(&e.player).is_none() {
            if config().player_sit.sneak_ejects
                && !e.player.is_flying()
                && e.player.as_entity().get_vehicle().is_none()
            {
                seat::eject(&e.player, &server).await;
            }
            crawl::sneak(&e.player).await;
        }
    }
    cancel_if EntityToggleSwimEvent: |_, e| {
        !e.is_swimming && crawl::prevent_swim_stop(e.entity_id)
    }
    cancel_if EntityDismountEvent: |_, e| {
        seat::veto_dismount(e.entity_id as u32, e.dismounted_id as u32)
    }
    on PlayerMoveEvent: |_, e| {
        if !e.cancelled {
            seat::accepted_move(&e.player);
            crawl::moved(&e.player, e.to_position).await;
        }
    }
    on PlayerLeaveEvent: |server, e| {
        preferences::forget(e.player.get_id());
        crawl::cleanup(&e.player).await;
        seat::disconnect(&e.player, &server).await;
    }
    on PlayerDeathEvent: |server, e| {
        if !e.cancelled {
            cleanup(&e.player, &server).await;
        }
    }
    cancel_if PlayerTeleportEvent: |server, e| {
        if seat::before_teleport(&e.player, &server).await {
            cleanup(&e.player, &server).await;
            false
        } else {
            true
        }
    }
    on EntitiesLoadEvent: |server, e| {
        if !e.cancelled && e.entity_count > 0 {
            for world in server.get_all_worlds() {
                if let Some(chunk) = world.get_chunk(e.chunk_x, e.chunk_z) {
                    seat::cleanup_entities(chunk.get_entities());
                }
            }
        }
    }
    on PlayerChangeWorldEvent: |server, e| {
        if !e.cancelled {
            cleanup(&e.player, &server).await;
        }
    }
    on PlayerGamemodeChangeEvent: |server, e| {
        if !e.cancelled && matches!(e.new_gamemode, GameMode::Spectator) {
            cleanup(&e.player, &server).await;
        }
    }
    on PlayerToggleFlightEvent: |_, e| {
        if !e.cancelled && e.is_flying {
            crawl::cleanup(&e.player).await;
        }
    }
    on PlayerAnimationEvent: |server, e| {
        if !e.cancelled && posing(&e.player) && e.animation_type.starts_with("ArmSwing") {
            pose::swing(&e.player, e.animation_type == "ArmSwingOff", &server);
        }
    }
    cancel_if EntityDamageEvent: |server, e| {
        let rider = seat::rider(e.entity_id as u32);
        if let Some((Activity::PlayerSit, _)) = rider {
            matches!(e.damage_type, DamageType::Fall)
        } else {
            if let Some((activity, uuid)) = rider
                && activity.is_pose()
            {
                pose::hurt(uuid, &server).await;
            }
            if config().get_up_damage
                && e.damage > 0.0
                && let Some(uuid) = rider
                    .map(|(_, uuid)| uuid)
                    .or_else(|| crawl::owner(e.entity_id))
                && let Some(player) = server.get_player_by_uuid(uuid)
            {
                crawl::stop(&player).await;
                seat::stop(&player, &server, true).await;
            }
            false
        }
    }
    cancel_if EntityDamageByEntityEvent: |_, e| {
        !config().pose.interact && seat::activity_by_id(e.damager_id as u32).is_some_and(Activity::is_pose)
    }
    cancel_if ProjectileLaunchEvent: |_, e| {
        !config().pose.interact
            && e.shooter_id
                .and_then(|id| seat::activity_by_id(id as u32))
                .is_some_and(Activity::is_pose)
    }
    cancel_if InventoryClickEvent: |_, e| {
        posing(&e.player) && matches!(e.player.get_gamemode(), GameMode::Creative)
    }
    cancel_if InventoryCreativeEvent: |_, e| {
        posing(&e.player)
    }
    cancel_if PlayerDropItemEvent: |_, e| {
        posing(&e.player) && matches!(e.player.get_gamemode(), GameMode::Creative)
    }
    cancel_if PlayerCommandPreprocessEvent: |_, e| {
        blocked(&e.player, &e.command).await
    }
}

/// Applies the command blacklist during active PumpGsit actions with the upstream bypass.
async fn blocked(player: &Player, command: &str) -> bool {
    let name = command
        .trim_start_matches('/')
        .split_whitespace()
        .next()
        .unwrap_or_default();
    let denied = config()
        .command_blacklist
        .iter()
        .any(|cmd| name.eq_ignore_ascii_case(cmd.trim_start_matches('/')));
    if denied
        && seat::uses_command_blacklist(player)
        && !player
            .has_permission("PumpGsit:bypass.command".into())
            .await
    {
        player.send_system_message(message(Some(player), "action-blocked-error"), false);
        true
    } else {
        false
    }
}
