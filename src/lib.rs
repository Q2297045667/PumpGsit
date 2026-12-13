//! Seats, poses and crawling for the Pumpkin Wasm 0.2 SDK.
mod command;
mod config;
mod gameplay;
mod integrations;
mod language;
mod preferences;
mod state;
mod storage;

use gameplay::{events, pose, seat};
use integrations::pumpkin_pie;
use pumpkin_plugin_api::{
    Context, IpcMessage, Player, Plugin, PluginId, PluginMetadata, Server, TextComponent,
    host::logging::{self, Level},
    permissions, scheduler,
};
use state::State;
use std::{path::PathBuf, sync::Arc};

static SETTINGS: State<Option<Arc<config::Config>>> = State::new(None);
static HOST: State<Option<Arc<Context>>> = State::new(None);
static TASK: State<Option<u32>> = State::new(None);

/// Returns a settings snapshot without holding a guest borrow through a host callback.
fn config() -> Arc<config::Config> {
    SETTINGS.with_borrow(|cfg| cfg.as_ref().expect("PumpGsit loaded").clone())
}

/// Gets the loaded context without holding the state lock during a host call.
fn context() -> Arc<Context> {
    HOST.with_borrow(|ctx| ctx.as_ref().expect("PumpGsit loaded").clone())
}

/// Returns the plugin's WASI preopened data directory.
fn data_dir() -> PathBuf {
    PathBuf::from(context().get_data_folder())
}

/// Gets the server for an IPC callback while the plugin context is available.
fn server() -> Option<Server> {
    let ctx = HOST.with_borrow(Clone::clone)?;
    Some(ctx.get_server())
}

/// Reports operational errors to the server console.
fn warn(error: &str) {
    logging::log(Level::Warn, &format!("PumpGsit: {error}"))
}

/// Resolves a message using the recipient's locale and the configured fallback.
fn message(player: Option<&Player>, key: &str) -> TextComponent {
    let cfg = config();
    let client = player
        .filter(|_| cfg.client_language)
        .map(Player::get_locale);
    language::message(client, &cfg.language, key)
}

/// Sends the appropriate upstream action-bar message after the host accepts a posture.
fn hint(player: &Player, key: &str) {
    if config().custom_message {
        player.send_system_message(message(Some(player), key), true);
    }
}

/// Loads and validates the new file before touching running sessions.
async fn reload(server: &Server) -> Result<(), String> {
    let config = config::read(&data_dir())?;
    let translations = language::read(&data_dir())?;
    storage::initialize(&config.database, &data_dir())?;
    gameplay::cleanup_all(server).await;
    preferences::clear();
    language::install(translations, &config.language);
    SETTINGS.set(Some(Arc::new(config)));
    Ok(())
}

/// Reconciles server-initiated dismounts and refreshes viewers of active poses.
async fn tick(server: Server) {
    seat::reconcile(&server).await;
    pose::tick(&server).await;
    pumpkin_pie::refresh().await;
}

struct PumpGsit;

impl Plugin for PumpGsit {
    fn new() -> Self {
        Self
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: env!("CARGO_PKG_NAME").into(),
            version: option_env!("PUMPKIN_PLUGIN_VERSION")
                .unwrap_or(env!("CARGO_PKG_VERSION"))
                .into(),
            authors: vec!["PumpGsit contributors (based on GSit by Gecolay)".into()],
            description: env!("CARGO_PKG_DESCRIPTION").into(),
            dependencies: vec![],
            permissions: vec![
                permissions::FS_READ_DATA.into(),
                permissions::FS_WRITE_DATA.into(),
                permissions::NETWORK_TCP_CONNECT.into(),
                permissions::NETWORK_DNS.into(),
            ],
        }
    }

    /// Opens settings and storage, then publishes commands, translations and listeners.
    async fn on_load(&self, ctx: Context) -> pumpkin_plugin_api::Result<()> {
        let dir = PathBuf::from(ctx.get_data_folder());
        let cfg = config::read(&dir)?;
        storage::initialize(&cfg.database, &dir)?;
        language::install(language::read(&dir)?, &cfg.language);
        SETTINGS.set(Some(Arc::new(cfg)));
        let ctx = Arc::new(ctx);
        HOST.set(Some(Arc::clone(&ctx)));
        command::register(&ctx).await?;
        events::register(&ctx);
        for world in ctx.get_server().get_all_worlds() {
            seat::cleanup_entities(world.get_entities())
        }
        TASK.set(Some(scheduler::schedule_repeating_task(1, 1, tick)));
        Ok(())
    }

    /// Cancels the tick task and removes owned entities before the component disappears.
    async fn on_unload(&self, ctx: Context) -> pumpkin_plugin_api::Result<()> {
        if let Some(task) = TASK.take() {
            scheduler::cancel_task(task)
        }
        gameplay::cleanup_all(&ctx.get_server()).await;
        HOST.take();
        Ok(())
    }

    async fn handle_ipc_message(
        &self,
        sender: PluginId,
        msg: IpcMessage,
    ) -> pumpkin_plugin_api::Result<IpcMessage> {
        pumpkin_pie::handle(sender, msg)
    }
}

pumpkin_plugin_api::register_plugin!(PumpGsit);
