//! Pumpkin's clickable overview of the three GSit interaction preferences.
use pumpkin_plugin_api::{
    Context, Player, Server,
    command::{
        Arg, ArgumentType, Command, CommandError, CommandNode, CommandSender, ConsumedArgs,
        StringType,
    },
    command_wit::CommandSenderType,
    commands::CommandHandler,
    uuid,
};

use super::{can_toggle, target_id};
use crate::{
    message, preferences,
    storage::{FEATURES, Preference},
};

struct Show;

impl CommandHandler for Show {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let player = sender.as_player();
        match show(&sender, player.as_ref(), &server, &args).await {
            Ok(()) => Ok(1),
            Err(key) => {
                sender.send_error(message(player.as_ref(), key));
                Ok(0)
            }
        }
    }
}

/// Registers a standalone command so that existing GSit arguments keep their Bukkit behavior.
pub(super) async fn register(ctx: &Context) {
    let target = CommandNode::argument("target", &ArgumentType::String(StringType::SingleWord))
        .execute(Show);
    let cmd = Command::new(&["gsitprefs".into()], "Show GSit interaction preferences")
        .then(target)
        .execute(Show);
    ctx.register_command(cmd, "PumpGsit:prefs".into()).await;
}

/// Shows a player's own settings or a read-only console lookup of a known name or UUID.
/// Click actions go through the same permissions and command events as typed commands.
async fn show(
    sender: &CommandSender,
    player: Option<&Player>,
    server: &Server,
    args: &ConsumedArgs,
) -> Result<(), &'static str> {
    let Arg::Simple(name) = args.get_value("target") else {
        return Err("target");
    };
    let id = match player {
        Some(player) if name.is_empty() => player.get_id(),
        Some(_) => return Err("prefs-self"),
        None if matches!(
            sender.get_command_sender_type(),
            CommandSenderType::Console | CommandSenderType::Rcon
        ) =>
        {
            if name.is_empty() {
                return Err("target");
            }
            target_id(&name, server).ok_or("target")?
        }
        None => return Err("command-sender-error"),
    };
    let online = player.is_some() || server.get_player_by_uuid(id).is_some();
    let values = preferences::snapshot(id, online).map_err(|error| {
        crate::warn(&error);
        "db"
    })?;

    let mut heading = message(player, "prefs-title");
    if player.is_none() {
        heading = heading.add_text(&format!(" ({})", uuid::to_string(id)));
    }
    sender.send_message(heading);
    let may_run_commands =
        player.is_some() && sender.has_permission("PumpGsit:command".into()).await;
    for feature in FEATURES {
        let enabled = values[feature as usize];
        let (label, command) = match feature {
            Preference::Sit => ("prefs-sit", "/sit toggle"),
            Preference::PlayerSit => ("prefs-playersit", "/sit playertoggle"),
            Preference::Crawl => ("prefs-crawl", "/crawl toggle"),
        };
        let mut line = message(player, label).add_text("  ").add_child(message(
            player,
            if enabled { "prefs-on" } else { "prefs-off" },
        ));
        if may_run_commands && can_toggle(feature, sender).await {
            line = line
                .click_run_command(&format!("{command} {}", if enabled { "off" } else { "on" }))
                .hover_show_text(message(player, "prefs-click"));
        }
        sender.send_message(line);
    }
    Ok(())
}
