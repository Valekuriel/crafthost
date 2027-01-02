use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::schedule::{Scheduler, ServerSchedules};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TunnelProvider {
    /// playit.gg's persistent relay. The default for newly created servers.
    #[default]
    Playit,
    /// Pinggy's free, temporary SSH relay (about 60 minutes).
    Pinggy,
}

/// Which playit.gg tunnel type a server should use.
///
/// `Auto` is the default for existing and newly created servers: a Minecraft
/// Java game server gets playit's free dedicated Java tunnel, while anything
/// Crafthost cannot prove is a Java game server must explicitly opt into raw
/// TCP/UDP (plan-checked by playit) or use Pinggy. It must never silently use a
/// Java tunnel for a proxy, Bedrock server or arbitrary port.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayitTunnel {
    #[default]
    Auto,
    /// playit.gg's free `minecraft-java` tunnel type.
    MinecraftJava,
    /// A raw TCP port; playit.gg requires Premium for this type.
    RawTcp,
    /// A raw UDP port, for a Bedrock/Geyser listener or another UDP service.
    RawUdp,
}

impl TunnelProvider {
    pub fn label(self) -> &'static str {
        match self {
            Self::Playit => "playit.gg",
            Self::Pinggy => "Pinggy",
        }
    }
}

pub fn data_dir() -> PathBuf {
    // Library unit tests always use one scratch folder per test process so
    // they never read or write the real app data folder, even in parallel.
    #[cfg(test)]
    {
        use std::sync::OnceLock;
        static TEST_DIR: OnceLock<PathBuf> = OnceLock::new();
        TEST_DIR
            .get_or_init(|| {
                let dir = std::env::temp_dir()
                    .join(format!("crafthost-lib-tests-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                let _ = std::fs::create_dir_all(&dir);
                dir
            })
            .clone()
    }
    // The UI tests point this at a scratch folder so they never touch real settings.
    #[cfg(not(test))]
    {
        if let Some(dir) = std::env::var_os("CRAFTHOST_DATA_DIR") {
            return PathBuf::from(dir);
        }
        crate::platform::app_data_dir()
    }
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn java_cache_dir() -> PathBuf {
    data_dir().join("java")
}

/// Small, bounded cache of 8x8 Minecraft player faces.
pub fn player_faces_dir() -> PathBuf {
    data_dir().join("player-faces")
}

pub fn new_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("s{millis}")
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct ServerConfig {
    pub id: String,
    /// Account id of the server's owner. Empty in configs from before local
    /// accounts existed; the app assigns those servers to the first owner.
    pub owner: String,
    /// Node that runs this server. Empty means the local node; a server with
    /// the local node id also stays local and keeps the existing folder path.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub node_id: String,
    pub name: String,
    pub dir: PathBuf,
    pub jar: String,
    /// Forge/NeoForge's generated `win_args.txt`/`unix_args.txt`, relative to
    /// the server folder. Empty means the normal `-jar <jar>` launch.
    pub launch_args: String,
    pub version: String,
    /// "Vanilla", "Paper", or a detected software name. Empty/unknown is fine
    /// for an imported folder with a custom jar.
    pub software: String,
    pub memory_min_mb: u32,
    pub memory_max_mb: u32,
    /// Java CPU limit (`-XX:ActiveProcessorCount`). Zero means all cores.
    pub cpu_cores: u32,
    /// Maximum disk space for this server folder in MB. Zero means no limit.
    pub disk_limit_mb: u64,
    pub java_path: String,
    /// Java executables this server has used and for which Crafthost added a
    /// firewall rule. Keeping the history lets deletion remove rules left by an
    /// earlier automatic Java switch instead of only the current runtime.
    pub firewall_java_paths: Vec<String>,
    pub jvm_args: String,
    pub server_args: String,
    /// Per-server manual mode. When on, Crafthost does not replace this
    /// server's jar or edit its files on its own; it only starts, stops and
    /// observes what the user configured. One-click remains the default.
    pub pro_mode: bool,
    /// Pro-only full launch arguments after the Java executable. Empty uses
    /// the normal computed memory/JVM/jar/server arguments. When set, it is
    /// parsed into an argument list and never handed to a shell.
    pub pro_launch_override: String,
    pub auto_restart: bool,
    /// Opt-in public relay. Off by default; the app never exposes a server
    /// publicly without this explicit choice.
    pub tunnel_enabled: bool,
    /// Which relay to use for this server. Desktop uses playit.gg, Android
    /// uses Pinggy (the only relay available there). Older configs are
    /// normalised on load by `AppConfig::load`.
    pub tunnel_provider: TunnelProvider,
    /// Ask playit.gg for a second address to the same local port.
    pub tunnel_fallback: bool,
    /// playit tunnel type. `Auto` selects the free Minecraft Java tunnel for a
    /// proven Java game server and requires an explicit raw TCP choice for
    /// anything else.
    pub playit_tunnel: PlayitTunnel,
    /// Whether Geyser was installed during creation, so the Bedrock companion
    /// tunnel can be offered in Test join. Existing imported Geyser servers can
    /// still opt in from Test join.
    pub geyser: bool,
    /// Local UDP port Geyser listens on. Only used by the explicit Bedrock
    /// companion tunnel; the Java tunnel keeps using the server port.
    pub bedrock_port: u16,
    /// Explicit opt-in to add a plan-checked raw UDP tunnel for a Bedrock/Geyser
    /// listener alongside the normal Java/raw primary tunnel.
    pub playit_bedrock: bool,
    /// Prism/MultiMC launcher last used for *Test join* (`prism` or
    /// `multimc`). Empty means choose the first launcher with instances.
    pub join_launcher: String,
    /// Prism/MultiMC instance last used for *Test join*. Empty means choose
    /// the instance matching this server's version (or the first one).
    pub join_instance: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            id: new_id(),
            owner: String::new(),
            node_id: String::new(),
            name: "Minecraft server".to_string(),
            dir: PathBuf::new(),
            jar: "server.jar".to_string(),
            launch_args: String::new(),
            version: String::new(),
            software: "Vanilla".to_string(),
            memory_min_mb: 1024,
            memory_max_mb: 4096,
            cpu_cores: 0,
            disk_limit_mb: 0,
            java_path: String::new(),
            firewall_java_paths: Vec::new(),
            jvm_args: "-XX:+UseG1GC -XX:+ParallelRefProcEnabled -XX:MaxGCPauseMillis=200"
                .to_string(),
            server_args: "--nogui".to_string(),
            pro_mode: false,
            pro_launch_override: String::new(),
            auto_restart: false,
            tunnel_enabled: false,
            tunnel_provider: TunnelProvider::Playit,
            tunnel_fallback: false,
            playit_tunnel: PlayitTunnel::Auto,
            geyser: false,
            bedrock_port: 19132,
            playit_bedrock: false,
            join_launcher: String::new(),
            join_instance: String::new(),
        }
    }
}

impl ServerConfig {
    pub fn new(name: &str, dir: PathBuf) -> Self {
        Self {
            id: new_id(),
            name: name.trim().to_string(),
            dir,
            // A newly created server gets playit.gg where its agent exists,
            // and Pinggy on Android where playit has no agent.
            tunnel_provider: if crate::tunnel::playit_supported() {
                TunnelProvider::Playit
            } else {
                TunnelProvider::Pinggy
            },
            // Old configs keep unlimited CPU/disk; new servers get modest
            // defaults that are easy to raise in Settings.
            cpu_cores: crate::limits::DEFAULT_CPU_CORES,
            disk_limit_mb: crate::limits::DEFAULT_DISK_LIMIT_MB,
            ..Default::default()
        }
    }

    /// True when this server runs on this panel's local node. An empty node
    /// id and the literal local id both keep the old local behaviour.
    pub fn is_local_node(&self, local_node_id: &str) -> bool {
        let node = self.node_id.trim();
        node.is_empty() || node == crate::node::LOCAL_NODE_ID || node == local_node_id
    }

    /// Node id used for routing; local servers report the literal local id.
    pub fn routing_node_id(&self, local_node_id: &str) -> String {
        if self.is_local_node(local_node_id) {
            crate::node::LOCAL_NODE_ID.to_string()
        } else {
            self.node_id.trim().to_string()
        }
    }

    pub fn jar_path(&self) -> PathBuf {
        let jar = Path::new(self.jar.trim());
        if jar.is_absolute() {
            jar.to_path_buf()
        } else {
            self.dir.join(jar)
        }
    }

    pub fn has_jar(&self) -> bool {
        !self.jar.trim().is_empty() && self.jar_path().is_file()
    }

    /// A modern Forge/NeoForge server has libraries and an args file instead of
    /// a single launch jar. Start checks whichever target this config uses.
    pub fn has_launch_target(&self) -> bool {
        if self.pro_mode && !self.pro_launch_override.trim().is_empty() {
            // A Pro command may use -cp or another entry point instead of a jar.
            // It is checked (and reported) by the Pro preflight before launch;
            // never advertise a missing configured jar for a custom command.
            true
        } else if !self.launch_args.trim().is_empty() {
            self.dir.join(&self.launch_args).is_file()
        } else {
            self.has_jar()
        }
    }

    pub fn launch_description(&self) -> String {
        if self.pro_mode && !self.pro_launch_override.trim().is_empty() {
            "the custom Pro launch arguments".to_string()
        } else if self.launch_args.trim().is_empty() {
            self.jar.clone()
        } else {
            format!("@{}", self.launch_args)
        }
    }

    /// Switch to a plain `-jar` launch after a download or migration. Clearing
    /// `launch_args` here is what prevents a Forge/NeoForge server from keeping
    /// its old `@args.txt` command after it has been turned into Vanilla/Paper.
    pub fn adopt_jar_launch(&mut self, jar: impl Into<String>, software: impl Into<String>) {
        self.adopt_launch(jar, String::new(), software);
    }

    /// Adopt a jar or a Forge/NeoForge args-file launch after a switch. The
    /// Pro-mode guard is the same as `adopt_jar_launch`.
    pub fn adopt_launch(
        &mut self,
        jar: impl Into<String>,
        launch_args: impl Into<String>,
        software: impl Into<String>,
    ) {
        // A Pro server's chosen jar and launch are the user's. Downloads and
        // migrations must ask before changing them, so a background completion
        // can never overwrite a manual setup here.
        if self.pro_mode {
            return;
        }
        self.jar = jar.into();
        self.launch_args = launch_args.into();
        self.software = software.into();
    }
}

/// On/off switch for the anonymous instance heartbeat. It defaults to on,
/// including for configs written before the field existed. The JSON value is a
/// plain bool, not an object.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(transparent)]
pub struct AnonymousUsage(pub bool);

impl Default for AnonymousUsage {
    fn default() -> Self {
        Self(true)
    }
}

/// On/off switch for the start chooser. It defaults to on, including for
/// configs written before the field existed, so existing installs are asked
/// once what they want to use.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(transparent)]
pub struct AskOnStart(pub bool);

impl Default for AskOnStart {
    fn default() -> Self {
        Self(true)
    }
}

/// Master switch for optional automatic seasonal themes. On by default, also
/// for older configs that do not carry the field yet. The forced winter period
/// stays on in any case.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(transparent)]
pub struct AutoThemes(pub bool);

impl Default for AutoThemes {
    fn default() -> Self {
        Self(true)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct AppConfig {
    pub servers: Vec<ServerConfig>,
    /// Desktop and terminal colour scheme. Missing in older configs, which
    /// defaults to Amber; the choice is app-wide, not per server.
    pub color_scheme: crate::theme::ColorScheme,
    /// Automatic seasonal themes the user turned off. The normal saved
    /// `color_scheme` stays unchanged, so it returns when the period ends.
    #[serde(default)]
    pub disabled_auto_themes: Vec<crate::theme::ColorScheme>,
    /// Master switch for optional automatic themes. Off keeps only the saved
    /// `color_scheme`; the forced winter period still applies.
    #[serde(default)]
    pub auto_themes: AutoThemes,
    /// Minutes of inactivity before the local session locks and asks for the
    /// account password again. Zero disables the lock (the default).
    pub idle_lock_minutes: u32,
    /// Scheduling policy lives outside `ServerConfig`, so Settings drafts can
    /// never overwrite a schedule edited in another tab.
    pub schedules: Scheduler,
    /// Server shares granted to other local accounts. Each server's owner is
    /// stored on the server itself; access is derived from the role, ownership
    /// and this list.
    pub shares: Vec<crate::users::ServerShare>,
    /// Explicit per-server roles (Owner, Admin, Operator, Viewer). Kept next to
    /// the legacy shares; effective access uses the higher of both.
    pub members: Vec<crate::users::ServerMember>,
    /// Pending one-time server invites. Only the code hash is stored.
    pub invites: Vec<crate::users::ServerInvite>,
    /// Optional executable used by Test join, for owners who want their own
    /// signed-in client. Empty uses Crafthost's provisioned test client. This
    /// is never guessed from another launcher's install folder.
    pub join_client_path: String,
    /// Arguments for `join_client_path`. Supports `{server}`, `{port}`,
    /// `{address}`, `{version}` and `{player}`.
    pub join_client_args: String,
    /// Detected clients the owner switched off. Keys are stable client names
    /// (`lunar`, `norisk`), so moving a launcher folder does not turn it back on.
    pub join_disabled_clients: Vec<String>,
    /// Optional CurseForge API key entered by the owner. Empty by default and
    /// never shipped. It is stored only in this local config file and is sent
    /// only to the CurseForge API.
    pub curseforge_api_key: String,
    /// Share a random install ID, the version, the OS and the number of
    /// running Minecraft servers for the live count. On by default; no server
    /// names, folders, ports or player data are sent.
    pub share_anonymous_usage: AnonymousUsage,
    /// Ask on launch which Crafthost view to use. On by default.
    pub ask_on_start: AskOnStart,
    /// Last used start view: `desktop`, `panel` or `cli`. Empty means desktop.
    pub start_mode: String,
    /// The version the app last ran. Written once per version at startup, so a
    /// first start after an update can show the new release notes once. Empty
    /// on a fresh install, which has no previous version.
    pub last_version: String,
    /// The app version whose automatic Java cleanup finished. Kept separate
    /// from `last_version` so a cleanup interrupted by closing the app runs
    /// again on the next start, and a manual run also counts as done.
    pub java_cleanup_version: String,
    /// The version of the Terms of Use and Privacy Policy the user accepted.
    /// Kept for older configs; the hashes below decide whether the window
    /// returns.
    pub accepted_terms_version: String,
    /// SHA-256 of the Terms text the user accepted. Empty until accepted.
    pub accepted_terms_hash: String,
    /// SHA-256 of the Privacy text the user accepted. Empty until accepted.
    pub accepted_privacy_hash: String,
    /// Days of audit history to keep. Zero keeps every entry.
    pub audit_retention_days: u32,
    /// Update channel chosen in Crafthost settings, shared by the desktop app,
    /// Android and the web panel. Missing in files written before 0.4.8-beta.2:
    /// the desktop app then takes the channel from update-state.json (where
    /// 0.4.8-beta.1 saved it) and the web panel uses Stable.
    #[serde(default)]
    pub update_channel: Option<crate::update::Channel>,
    /// Notification switches shared by the desktop app and the web panel.
    /// In-app notifications are on by default; Discord and e-mail are
    /// prepared switches and do not send messages yet.
    #[serde(default)]
    pub notifications: crate::notify::NotificationSettings,
    /// The newest in-app notifications shown in the desktop app and the web
    /// panel. Kept short (`notify::MAX_NOTIFICATIONS`).
    #[serde(default)]
    pub notification_log: Vec<crate::notify::Notification>,
    /// Discord bot preferences. The bot token is never stored here; it lives
    /// in the platform secret store.
    #[serde(default)]
    pub discord_bot: crate::discord::DiscordBotSettings,
    /// True after the one-time notice about the Linux Secret Service fallback
    /// was shown, so later starts do not repeat it.
    #[serde(default)]
    pub secret_fallback_notice_seen: bool,
}

#[derive(Deserialize)]
struct LegacyRoot {
    #[serde(default)]
    servers: Vec<LegacyServer>,
}

#[derive(Deserialize)]
struct LegacyServer {
    id: String,
    #[serde(default)]
    backup_interval_minutes: u32,
    #[serde(default)]
    backup_retention: u32,
}

pub(crate) fn migrate_legacy_backup_fields(text: &str, config: &mut AppConfig) {
    let Ok(legacy) = serde_json::from_str::<LegacyRoot>(text) else {
        return;
    };
    for server in legacy.servers {
        if config.schedules.contains(&server.id) {
            continue;
        }
        if server.backup_interval_minutes > 0
            || (server.backup_retention > 0 && server.backup_retention != 5)
        {
            let mut schedule = ServerSchedules::default();
            schedule.backup.interval_minutes = server.backup_interval_minutes;
            // Older configs from before the field existed have no retention
            // value; keep the old default of five rather than turning it into 1.
            schedule.backup.retention = if server.backup_retention == 0 {
                5
            } else {
                server.backup_retention
            };
            config.schedules.insert_loaded(server.id, schedule);
        }
    }
}

/// On Android the only reliably writable place is the app's private data
/// folder. A config from an older build can still point at a relative folder
/// such as `./Crafthost servers` or an external folder that the app cannot
/// write. Move every local server with such a path into the app server folder
/// and return true when anything changed.
pub fn repair_unwritable_server_dirs(
    config: &mut AppConfig,
    app_data_dir: &Path,
    servers_dir: &Path,
    android: bool,
) -> bool {
    if !android {
        return false;
    }
    let is_local = |server: &ServerConfig| {
        let node = server.node_id.trim();
        node.is_empty() || node == crate::node::LOCAL_NODE_ID
    };
    let is_usable = |dir: &Path| dir.is_absolute() && dir.starts_with(app_data_dir);
    let mut used: Vec<String> = config
        .servers
        .iter()
        .filter(|server| is_local(server) && is_usable(&server.dir))
        .map(|server| server.dir.to_string_lossy().to_ascii_lowercase())
        .collect();
    let mut changed = false;
    for server in config.servers.iter_mut() {
        if !is_local(server) || is_usable(&server.dir) {
            continue;
        }
        let old_name = server
            .dir
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| server.name.clone());
        let stem = crate::wizard::folder_name(&old_name);
        let mut candidate = servers_dir.join(&stem);
        let mut number = 2;
        while used.contains(&candidate.to_string_lossy().to_ascii_lowercase()) {
            candidate = servers_dir.join(format!("{stem}-{number}"));
            number += 1;
        }
        used.push(candidate.to_string_lossy().to_ascii_lowercase());
        server.dir = candidate;
        changed = true;
    }
    changed
}

/// Pinggy is Android-only; playit.gg is the default on every desktop. Returns
/// whether any server changed so the caller can persist the migration.
fn normalize_tunnel_providers(config: &mut AppConfig, playit_available: bool) -> bool {
    let wanted = if playit_available {
        TunnelProvider::Playit
    } else {
        TunnelProvider::Pinggy
    };
    let mut changed = false;
    for server in &mut config.servers {
        if server.tunnel_provider != wanted {
            server.tunnel_provider = wanted;
            changed = true;
        }
    }
    changed
}

impl AppConfig {
    /// Loads the settings section of the central panel store. A legacy
    /// `config.json` and its side files are migrated on this first read.
    pub fn load() -> Self {
        let mut config = match crate::panel::load_config_from(&data_dir()) {
            Ok(config) => config,
            Err(error) => {
                crate::applog::info(&format!("Could not load panel settings: {error}"));
                Self::default()
            }
        };
        let data = data_dir();
        let servers = crate::platform::default_servers_dir();
        let mut changed = repair_unwritable_server_dirs(
            &mut config,
            &data,
            &servers,
            cfg!(target_os = "android"),
        );
        changed |= normalize_tunnel_providers(&mut config, crate::tunnel::playit_supported());
        if changed {
            if let Err(error) = crate::panel::save_config_to(&data, &config) {
                crate::applog::info(&format!("Could not save repaired settings: {error}"));
            }
        }
        config
    }

    pub fn save(&self) {
        let _ = self.try_save();
    }

    /// Saves settings through the central panel store's atomic temp-swap and
    /// reports failures. Deletion uses this before removing any files so a
    /// failed write cannot resurrect the server after its folder is gone.
    pub fn try_save(&self) -> Result<(), String> {
        crate::panel::save_config_to(&data_dir(), self)
    }

    pub fn find(&self, id: &str) -> Option<&ServerConfig> {
        self.servers.iter().find(|s| s.id == id)
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut ServerConfig> {
        self.servers.iter_mut().find(|s| s.id == id)
    }

    pub fn schedules(&self, id: &str) -> ServerSchedules {
        self.schedules.get(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_id_defaults_to_local_and_old_records_keep_working() {
        let old: ServerConfig = serde_json::from_str(
            r#"{"id":"s","name":"Server","dir":"C:\\srv","jar":"server.jar"}"#,
        )
        .unwrap();
        assert!(old.node_id.is_empty());
        assert!(old.is_local_node("local"));
        assert_eq!(old.routing_node_id("local"), "local");

        let remote: ServerConfig = serde_json::from_str(
            r#"{"id":"r","name":"Remote","dir":"/srv/r","jar":"server.jar","node_id":"node-1"}"#,
        )
        .unwrap();
        assert_eq!(remote.node_id, "node-1");
        assert!(!remote.is_local_node("local"));
        assert_eq!(remote.routing_node_id("local"), "node-1");
        assert_eq!(remote.routing_node_id("node-1"), "local");
        assert!(remote.is_local_node("node-1"));

        let json = serde_json::to_string(&remote).unwrap();
        let round: ServerConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(round.node_id, "node-1");
    }

    #[test]
    fn old_configs_without_software_still_load() {
        let json = r#"{
            "servers": [{
                "id": "old",
                "name": "Old server",
                "dir": "C:\\servers\\old",
                "jar": "server.jar",
                "version": "1.21.4",
                "memory_min_mb": 1024,
                "memory_max_mb": 2048,
                "java_path": "",
                "jvm_args": "",
                "server_args": "--nogui",
                "auto_restart": false
            }]
        }"#;
        let config: AppConfig = serde_json::from_str(json).expect("old config must deserialize");
        assert_eq!(config.servers[0].software, "Vanilla");
        assert!(config.servers[0].owner.is_empty());
        assert!(config.shares.is_empty());
        assert!(!config.servers[0].pro_mode);
        assert!(config.servers[0].pro_launch_override.is_empty());
        assert_eq!(config.schedules("old"), ServerSchedules::default());
    }

    #[test]
    fn old_backup_fields_migrate_into_the_schedule_map() {
        let text = r#"{
            "servers": [{
                "id": "old",
                "name": "Old server",
                "dir": "C:\\servers\\old",
                "jar": "server.jar",
                "backup_interval_minutes": 30,
                "backup_retention": 3
            }]
        }"#;
        let mut config: AppConfig = serde_json::from_str(text).unwrap();
        migrate_legacy_backup_fields(text, &mut config);
        let schedule = config.schedules("old").backup;
        assert_eq!(schedule.interval_minutes, 30);
        assert_eq!(schedule.retention, 3);
    }

    #[test]
    fn adopting_a_downloaded_or_migrated_jar_clears_forge_launch_arguments() {
        let mut config = ServerConfig {
            jar: String::new(),
            launch_args: "libraries/net/minecraftforge/forge/1.21.4-54.0.0/win_args.txt"
                .to_string(),
            software: "Forge".to_string(),
            ..Default::default()
        };
        config.adopt_jar_launch("server.jar", "Vanilla");
        assert_eq!(config.jar, "server.jar");
        assert_eq!(config.software, "Vanilla");
        assert!(config.launch_args.is_empty());
    }

    #[test]
    fn pro_values_survive_a_round_trip_and_downloads_cannot_overwrite_them() {
        let mut config = ServerConfig {
            jar: "C:\\servers\\custom\\paper.jar".to_string(),
            software: "Paper".to_string(),
            pro_mode: true,
            pro_launch_override: "-Xmx6G -jar paper.jar nogui".to_string(),
            ..Default::default()
        };
        config.adopt_jar_launch("server.jar", "Vanilla");
        assert_eq!(config.jar, "C:\\servers\\custom\\paper.jar");
        assert_eq!(config.software, "Paper");
        assert_eq!(config.pro_launch_override, "-Xmx6G -jar paper.jar nogui");

        let json = serde_json::to_string(&config).unwrap();
        let restored: ServerConfig = serde_json::from_str(&json).unwrap();
        assert!(restored.pro_mode);
        assert_eq!(restored.pro_launch_override, config.pro_launch_override);
        assert_eq!(restored.jar_path().to_string_lossy(), config.jar);
    }

    #[test]
    fn color_scheme_and_tunnel_options_survive_a_config_round_trip() {
        let config = AppConfig {
            color_scheme: crate::theme::ColorScheme::Classic,
            servers: vec![ServerConfig {
                tunnel_enabled: true,
                tunnel_provider: TunnelProvider::Playit,
                tunnel_fallback: true,
                playit_tunnel: PlayitTunnel::RawTcp,
                playit_bedrock: true,
                bedrock_port: 19134,
                ..Default::default()
            }],
            ..Default::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        let restored: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.color_scheme, crate::theme::ColorScheme::Classic);
        let server = &restored.servers[0];
        assert!(server.tunnel_enabled);
        assert_eq!(server.tunnel_provider, TunnelProvider::Playit);
        assert!(server.tunnel_fallback);
        assert_eq!(server.playit_tunnel, PlayitTunnel::RawTcp);
        assert!(server.playit_bedrock);
        assert_eq!(server.bedrock_port, 19134);
    }

    #[test]
    fn tunnel_provider_migrates_to_playit_on_desktop_and_pinggy_on_android() {
        let mut config = AppConfig {
            servers: vec![ServerConfig {
                tunnel_provider: TunnelProvider::Pinggy,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(normalize_tunnel_providers(&mut config, true));
        assert_eq!(config.servers[0].tunnel_provider, TunnelProvider::Playit);
        assert!(!normalize_tunnel_providers(&mut config, true));
        assert!(normalize_tunnel_providers(&mut config, false));
        assert_eq!(config.servers[0].tunnel_provider, TunnelProvider::Pinggy);
        assert!(!normalize_tunnel_providers(&mut config, false));
    }

    #[test]
    fn older_configs_ask_on_start_and_keep_an_empty_start_mode() {
        let old: AppConfig = serde_json::from_str(
            r#"{"servers":[],"accepted_terms_hash":"kept","color_scheme":"classic"}"#,
        )
        .unwrap();
        assert!(old.ask_on_start.0, "existing installs see the chooser once");
        assert_eq!(old.start_mode, "");
        assert_eq!(old.accepted_terms_hash, "kept");

        let off: AppConfig =
            serde_json::from_str(r#"{"ask_on_start":false,"start_mode":"panel"}"#).unwrap();
        assert!(!off.ask_on_start.0);
        assert_eq!(off.start_mode, "panel");
    }

    #[test]
    fn disabled_automatic_themes_round_trip_and_missing_field_defaults_empty() {
        let config = AppConfig {
            color_scheme: crate::theme::ColorScheme::Classic,
            disabled_auto_themes: vec![
                crate::theme::ColorScheme::Pride,
                crate::theme::ColorScheme::Halloween,
            ],
            ..Default::default()
        };
        let restored: AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(
            restored.disabled_auto_themes,
            vec![
                crate::theme::ColorScheme::Pride,
                crate::theme::ColorScheme::Halloween
            ]
        );
        let old: AppConfig = serde_json::from_str(r#"{"color_scheme":"classic"}"#).unwrap();
        assert!(old.disabled_auto_themes.is_empty());
        assert!(old.auto_themes.0, "automatic themes are on for old configs");
    }

    #[test]
    fn automatic_theme_switch_round_trips_and_defaults_on() {
        assert!(AppConfig::default().auto_themes.0);
        let config = AppConfig {
            auto_themes: AutoThemes(false),
            disabled_auto_themes: vec![crate::theme::ColorScheme::Easter],
            ..Default::default()
        };
        let restored: AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert!(!restored.auto_themes.0);
        assert_eq!(
            restored.disabled_auto_themes,
            vec![crate::theme::ColorScheme::Easter]
        );
        let old: AppConfig = serde_json::from_str(r#"{"servers":[]}"#).unwrap();
        assert!(old.auto_themes.0);
    }

    #[test]
    fn a_curseforge_key_stays_local_and_empty_by_default() {
        assert!(AppConfig::default().curseforge_api_key.is_empty());
        let config = AppConfig {
            curseforge_api_key: "local-test-key".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        let restored: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.curseforge_api_key, "local-test-key");
    }

    #[test]
    fn android_relative_and_external_server_dirs_are_moved_into_the_app_folder() {
        let data = if cfg!(windows) {
            PathBuf::from(r"C:\data\user\0\com.crafthost.android\files\crafthost")
        } else {
            PathBuf::from("/data/user/0/com.crafthost.android/files/crafthost")
        };
        let servers = data.join("servers");
        let kept = servers.join("kept");
        let relative = PathBuf::from(".")
            .join("Crafthost servers")
            .join("My Minecraft server");
        let external = if cfg!(windows) {
            PathBuf::from(r"C:\storage\emulated\0\Crafthost servers\external")
        } else {
            PathBuf::from("/storage/emulated/0/Crafthost servers/external")
        };
        let mut config = AppConfig {
            servers: vec![
                ServerConfig {
                    id: "old".to_string(),
                    name: "My Minecraft server".to_string(),
                    dir: relative.clone(),
                    ..Default::default()
                },
                ServerConfig {
                    id: "same".to_string(),
                    name: "Same name".to_string(),
                    dir: relative.clone(),
                    ..Default::default()
                },
                ServerConfig {
                    id: "external".to_string(),
                    name: "External".to_string(),
                    dir: external,
                    ..Default::default()
                },
                ServerConfig {
                    id: "kept".to_string(),
                    name: "Kept".to_string(),
                    dir: kept.clone(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert!(
            repair_unwritable_server_dirs(&mut config, &data, &servers, true),
            "the relative and external paths must be repaired"
        );
        assert_eq!(
            config.servers[0].dir,
            servers.join("My-Minecraft-server"),
            "a relative default folder must land in the app server folder"
        );
        assert_eq!(
            config.servers[1].dir,
            servers.join("My-Minecraft-server-2"),
            "a second server with the same folder name must not collide"
        );
        assert_eq!(config.servers[2].dir, servers.join("external"));
        assert_eq!(config.servers[3].dir, kept, "an app folder stays unchanged");
        assert!(
            !repair_unwritable_server_dirs(&mut config, &data, &servers, true),
            "a second repair pass must find nothing left to change"
        );

        let desktop_relative = PathBuf::from(".").join("Crafthost servers").join("desktop");
        let mut desktop = AppConfig {
            servers: vec![ServerConfig {
                id: "desktop".to_string(),
                name: "Desktop".to_string(),
                dir: desktop_relative.clone(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(!repair_unwritable_server_dirs(
            &mut desktop,
            &data,
            &servers,
            false
        ));
        assert_eq!(
            desktop.servers[0].dir, desktop_relative,
            "desktop configs keep their stored paths"
        );
    }

    #[test]
    fn future_next_run_and_last_outcome_survive_a_config_round_trip() {
        let mut config = AppConfig::default();
        let mut schedule = ServerSchedules::default();
        schedule.backup.interval_minutes = 15;
        schedule.backup.retention = 2;
        schedule.backup.next_run = Some(1_000_000);
        schedule.backup.last_run = Some(crate::schedule::LastRun {
            at: 999_000,
            outcome: crate::schedule::RunOutcome::Success,
            detail: "Automatic backup saved".to_string(),
        });
        schedule.restart.mode = crate::schedule::RestartMode::Daily { hour: 4, minute: 0 };
        schedule.restart.next_run = Some(2_000_000);
        config
            .schedules
            .insert_loaded("server".to_string(), schedule.clone());

        let json = serde_json::to_string(&config).unwrap();
        let restored: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.schedules("server"), schedule);
    }
}
