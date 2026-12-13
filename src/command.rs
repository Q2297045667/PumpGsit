//! Brigadier command trees, Bukkit permission mappings, and player preference writes.
mod prefs;

use pumpkin_plugin_api::{
    Context, Player, Server,
    command::{
        Arg, ArgumentType, Command, CommandError, CommandNode, CommandSender, ConsumedArgs,
        StringType,
    },
    command_wit::CommandSenderType,
    commands::CommandHandler,
    permission::{Permission, PermissionChild, PermissionDefault, PermissionLevel},
    uuid,
};

use crate::{
    config,
    gameplay::{
        crawl,
        pose::{self, Pose},
        seat::{self, Activity},
    },
    hint, message, preferences,
    storage::Preference,
};

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Sit,
    Lay,
    LegsUp,
    BellyFlop,
    Spin,
    Crawl,
    Reload,
}

// Brigadier consumes literals before invoking the handler. Keep them for Bukkit parsing.
#[derive(Clone, Copy)]
struct Route {
    action: Action,
    subcommand: &'static str,
    mode: &'static str,
}

const GROUPS: &[(&str, &[&str])] = &[
    ("sit.*", &["sit", "sitclick", "sittoggle"]),
    ("playersit.*", &["playersit", "playersittoggle"]),
    ("pose.*", &["lay", "legsup", "bellyflop", "spin"]),
    ("crawl.*", &["crawl", "crawlsneak", "crawltoggle"]),
    ("kick.*", &["kick.sit", "kick.pose"]),
    ("bypass.*", &["bypass.command", "bypass.world"]),
    (
        "*",
        &[
            "sit.*",
            "playersit.*",
            "pose.*",
            "crawl.*",
            "kick.*",
            "bypass.*",
            "reload",
            "prefs",
        ],
    ),
];

/// Registers a permission, mapping Bukkit's GSit prefix into Pumpkin's required namespace.
fn permission(ctx: &Context, key: &str, operator: bool, children: &[&str]) -> Result<(), String> {
    let node = format!("PumpGsit:{key}");
    let registered = ctx.register_permission(&Permission {
        node: node.clone(),
        description: format!("PumpGsit {key}"),
        default: if operator {
            PermissionDefault::Op(PermissionLevel::Two)
        } else {
            PermissionDefault::Allow
        },
        children: children
            .iter()
            .map(|name| PermissionChild {
                node: format!("PumpGsit:{name}"),
                value: true,
            })
            .collect(),
    });
    // Pumpkin retains this registry across binary unload/load in the same server.
    match registered {
        Err(error) if error == format!("Permission {node} is already registered") => Ok(()),
        result => result,
    }
}

/// Keeps the remaining Bukkit words intact, including unrecognized or extra arguments.
fn tail(route: Route) -> CommandNode {
    CommandNode::argument("args", &ArgumentType::String(StringType::Greedy)).execute(route)
}

/// Builds a native Brigadier literal that accepts and forwards any remaining text.
fn literal(word: &str, route: Route) -> CommandNode {
    CommandNode::literal(word).execute(route).then(tail(route))
}

/// Publishes native on/off completions in both the player and console argument positions.
fn toggle_branch(action: Action, subcommand: &'static str) -> CommandNode {
    let route = Route {
        action,
        subcommand,
        mode: "",
    };
    let mut node = CommandNode::literal(subcommand).execute(route);
    let mut target = CommandNode::argument("target", &ArgumentType::String(StringType::SingleWord))
        .execute(route);
    for mode in ["on", "off"] {
        let toggle = Route { mode, ..route };
        node = node.then(literal(mode, toggle));
        target = target.then(literal(mode, toggle));
    }
    node.then(target.then(tail(route))).then(tail(route))
}

/// Registers seven command trees, including their original GSit aliases and permission groups.
pub async fn register(ctx: &Context) -> Result<(), String> {
    for &(group, children) in GROUPS {
        if group != "*" {
            for leaf in children {
                permission(ctx, leaf, group == "kick.*" || group == "bypass.*", &[])?
            }
        }
        permission(ctx, group, true, children)?;
    }
    permission(ctx, "reload", true, &[])?;
    permission(ctx, "command", false, &[])?;
    permission(ctx, "prefs", false, &[])?;
    prefs::register(ctx).await;
    let commands = [
        (
            Action::Sit,
            &["pumpgsit", "gsit", "sit"][..],
            "Sit down or set sitting preferences",
            "command",
        ),
        (
            Action::Lay,
            &["glay", "lay", "glayback", "layback"],
            "Lie down",
            "lay",
        ),
        (
            Action::LegsUp,
            &["glegsup", "legsup"],
            "Rest with legs up",
            "legsup",
        ),
        (
            Action::BellyFlop,
            &["gbellyflop", "bellyflop"],
            "Lie face down",
            "bellyflop",
        ),
        (Action::Spin, &["gspin", "spin"], "Spin in place", "spin"),
        (
            Action::Crawl,
            &["gcrawl", "crawl"],
            "Crawl or set crawling preferences",
            "command",
        ),
        (
            Action::Reload,
            &["pumpgsitreload", "gsitreload", "gsitrl"],
            "Reload PumpGsit settings",
            "reload",
        ),
    ];
    for (action, names, description, perm) in commands {
        let root = Route {
            action,
            subcommand: "",
            mode: "",
        };
        let mut cmd = Command::new(
            &names.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            description,
        )
        .execute(root);
        if action == Action::Sit {
            let help = Route {
                subcommand: "help",
                ..root
            };
            cmd = cmd
                .then(literal("help", help))
                .then(toggle_branch(action, "toggle"));
            if config().player_sit.allow_sit {
                cmd = cmd.then(toggle_branch(action, "playertoggle"));
            }
        } else if action == Action::Crawl
            && (config().crawl.corridor_crawl || config().crawl.double_sneak)
        {
            cmd = cmd.then(toggle_branch(action, "toggle"));
        }
        ctx.register_command(cmd.then(tail(root)), format!("PumpGsit:{perm}"))
            .await;
    }
    Ok(())
}

/// Matches a preference subcommand with its Bukkit command's case rules.
fn preference(action: Action, word: &str) -> Option<Preference> {
    match action {
        Action::Sit if word == "toggle" => Some(Preference::Sit),
        Action::Sit if word == "playertoggle" => Some(Preference::PlayerSit),
        Action::Crawl if word.eq_ignore_ascii_case("toggle") => Some(Preference::Crawl),
        _ => None,
    }
}

/// Checks the current gameplay switches and sender permissions before changing a preference.
async fn can_toggle(pref: Preference, sender: &CommandSender) -> bool {
    let cfg = config();
    let node = match pref {
        Preference::Sit => "PumpGsit:sittoggle",
        Preference::PlayerSit if cfg.player_sit.allow_sit => "PumpGsit:playersittoggle",
        Preference::Crawl if cfg.crawl.corridor_crawl || cfg.crawl.double_sneak => {
            "PumpGsit:crawltoggle"
        }
        _ => return false,
    };
    sender.has_permission(node.into()).await
}

/// Reads stored server identities available through the Wasm API, including offline entries.
fn known_profiles(server: &Server) -> impl Iterator<Item = (String, uuid::Uuid)> {
    let ops = server
        .get_op_manager()
        .list_ops()
        .into_iter()
        .map(|p| (p.name, p.uuid));
    let whitelist = server
        .get_whitelist_manager()
        .list_entries()
        .into_iter()
        .map(|p| (p.name, p.uuid));
    let bans = server
        .get_ban_manager()
        .list_player_bans()
        .into_iter()
        .map(|p| (p.name, p.uuid));
    ops.chain(whitelist).chain(bans)
}

/// Resolves a console target by UUID, connected player or an unambiguous stored profile.
fn target_id(name: &str, server: &Server) -> Option<uuid::Uuid> {
    if let Some(id) = uuid::parse(name) {
        return Some(id);
    }
    if let Some(player) = server.get_player_by_name(name) {
        return Some(player.get_id());
    }
    let mut ids = known_profiles(server)
        .filter(|(profile, _)| profile.eq_ignore_ascii_case(name))
        .map(|(_, id)| id);
    let id = ids.next()?;
    ids.all(|other| (other.high, other.low) == (id.high, id.low))
        .then_some(id)
}

/// Commits the preference before acknowledging it and invalidating cached gameplay state.
fn preferences(
    pref: Preference,
    target: uuid::Uuid,
    mode: Option<&str>,
) -> Result<&'static str, &'static str> {
    let desired = match mode {
        Some(word) if word.eq_ignore_ascii_case("on") => Some(true),
        Some(word) if word.eq_ignore_ascii_case("off") => Some(false),
        _ => None,
    };
    match preferences::change(target, pref, desired) {
        Ok(value) => Ok(match (pref, value) {
            (Preference::Sit, true) => "command-gsit-toggle-on",
            (Preference::Sit, false) => "command-gsit-toggle-off",
            (Preference::PlayerSit, true) => "command-gsit-playertoggle-on",
            (Preference::PlayerSit, false) => "command-gsit-playertoggle-off",
            (Preference::Crawl, true) => "command-gcrawl-toggle-on",
            (Preference::Crawl, false) => "command-gcrawl-toggle-off",
        }),
        Err(error) => {
            crate::warn(&error);
            Err("db")
        }
    }
}

/// Toggles a player posture after checking permission, current activity, world and server acceptance.
async fn posture(action: Action, player: &Player, server: &Server) -> Result<(), &'static str> {
    let (activity, perm, pose) = match action {
        Action::Sit => (Activity::Sit, "PumpGsit:sit", None),
        Action::Lay => (Activity::Lay, "PumpGsit:lay", Some(Pose::Lay)),
        Action::LegsUp => (Activity::LegsUp, "PumpGsit:legsup", Some(Pose::LegsUp)),
        Action::BellyFlop => (
            Activity::BellyFlop,
            "PumpGsit:bellyflop",
            Some(Pose::BellyFlop),
        ),
        Action::Spin => (Activity::Spin, "PumpGsit:spin", Some(Pose::Spin)),
        Action::Crawl => {
            if !player.has_permission("PumpGsit:crawl".into()).await {
                return Err("command-permission-error");
            }
            if crawl::active(player) {
                crawl::stop(player).await;
                return Ok(());
            }
            if !seat::allowed(player).await {
                return Err("action-crawl-world-error");
            }
            crawl::start(player)
                .await
                .map_err(|_| "action-crawl-now-error")?;
            hint(player, "action-crawl-info");
            return Ok(());
        }
        Action::Reload => return Err("state"),
    };
    if !player.has_permission(perm.into()).await {
        return Err("command-permission-error");
    }
    if seat::activity(player) == Some(activity) {
        seat::stop(player, server, true).await;
        return Ok(());
    }
    if pose.is_some() && player.as_java().is_none() {
        return Err("edition");
    }
    let surface = seat::start(player, server, activity, None)
        .await
        .map_err(|reason| match (pose.is_some(), reason) {
            (false, "state") => "action-sit-now-error",
            (false, "world") => "action-sit-world-error",
            (false, "location") => "action-sit-location-error",
            (false, "occupied") => "action-sit-kick-error",
            (false, _) => "action-sit-error",
            (true, "state") => "action-pose-now-error",
            (true, "world") => "action-pose-world-error",
            (true, "location") => "action-pose-location-error",
            (true, "occupied") => "action-pose-kick-error",
            (true, _) => "action-pose-error",
        })?;
    if let Some(kind) = pose
        && let Err(error) = pose::start_at(player, kind, server, surface).await
    {
        crate::warn(&error);
        seat::stop(player, server, true).await;
        return Err("action-pose-error");
    }
    hint(
        player,
        if pose.is_some() {
            "action-pose-info"
        } else {
            "action-sit-info"
        },
    );
    Ok(())
}

/// Handles preference arguments before falling back to the original command's posture checks.
async fn execute<'a>(
    action: Action,
    sender: &CommandSender,
    player: Option<&Player>,
    server: &Server,
    mut words: impl Iterator<Item = &'a str>,
) -> Result<Option<&'static str>, &'static str> {
    let first = words.next();
    if action == Action::Sit && first == Some("help") {
        return Ok(Some("help"));
    }
    if action == Action::Reload {
        if !matches!(
            sender.get_command_sender_type(),
            CommandSenderType::Rcon | CommandSenderType::Console | CommandSenderType::Player(_)
        ) {
            return Err("command-sender-error");
        }
        if !sender.has_permission("PumpGsit:reload".into()).await {
            return Err("command-permission-error");
        }
        return crate::reload(server)
            .await
            .map(|()| Some("plugin-reload"))
            .map_err(|err| {
                crate::warn(&err);
                "bad_config"
            });
    }
    if let Some(pref) = first.and_then(|word| preference(action, word))
        && can_toggle(pref, sender).await
    {
        if let Some(player) = player {
            return preferences(pref, player.get_id(), words.next()).map(Some);
        }
        if let Some(name) = words.next() {
            let target = target_id(name, server).ok_or("target")?;
            return preferences(pref, target, words.next()).map(Some);
        }
    }
    posture(action, player.ok_or("command-sender-error")?, server).await?;
    Ok(None)
}

impl CommandHandler for Route {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let player = sender.as_player();
        let (Arg::Simple(target), Arg::Simple(args)) =
            (args.get_value("target"), args.get_value("args"))
        else {
            return Ok(0);
        };
        let words = [self.subcommand, target.as_str(), self.mode]
            .into_iter()
            .filter(|word| !word.is_empty())
            .chain(args.split_ascii_whitespace());
        match execute(self.action, &sender, player.as_ref(), &server, words).await {
            Ok(Some(key)) => {
                sender.send_message(message(player.as_ref(), key));
                Ok(1)
            }
            Ok(None) => Ok(1),
            Err(key) => {
                sender.send_error(message(player.as_ref(), key));
                Ok(0)
            }
        }
    }
}
