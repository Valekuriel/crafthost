//! One test per role × action for the access rules finished in Step 2.
//!
//! Every action that changes server content, schedules, migrations, presets,
//! tunnels or Test join is exercised with four accounts:
//! - Owner role (not the server owner): allowed everywhere.
//! - Admin role without a share: refused everywhere.
//! - User role with a View share: refused everywhere.
//! - User role with a Control share: allowed for server actions, but not for
//!   the account-wide playit relink, which stays Owner-role only.
//!
//! A missing permission check makes a refused case succeed and fail the test.
//! A check that is too strict makes an allowed case fail.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

static MATRIX_SERIAL: Mutex<()> = Mutex::new(());
static MATRIX_DATA: OnceLock<PathBuf> = OnceLock::new();
static MATRIX_NEXT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatrixActor {
    OwnerRole,
    AdminNoShare,
    UserView,
    UserControl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatrixAction {
    StartFileInstall,
    StartContentInstall,
    SetContentEnabled,
    ApplyPreset,
    MigrateServer,
    StartMultiworldSetup,
    StartTunnel,
    SetTunnelEnabled,
    SetTunnelProvider,
    SetTunnelFallback,
    SetPlayitTunnel,
    SetBedrockPort,
    SetPlayitBedrock,
    RelinkPlayit,
    OpenJoin,
    CheckJoinStatus,
    LaunchJoin,
    StartServerAndJoin,
    RetryJoinProvision,
    DeleteJoinClient,
    SetSchedules,
}

impl MatrixActor {
    fn id(self) -> &'static str {
        match self {
            Self::OwnerRole => "matrix-owner",
            Self::AdminNoShare => "matrix-admin",
            Self::UserView => "matrix-view",
            Self::UserControl => "matrix-control",
        }
    }

    fn role(self) -> Role {
        match self {
            Self::OwnerRole => Role::Owner,
            Self::AdminNoShare => Role::Admin,
            Self::UserView | Self::UserControl => Role::User,
        }
    }

    fn allows(self, action: MatrixAction) -> bool {
        match self {
            Self::OwnerRole => true,
            Self::AdminNoShare | Self::UserView => false,
            Self::UserControl => action != MatrixAction::RelinkPlayit,
        }
    }
}

fn matrix_data_dir() -> &'static PathBuf {
    MATRIX_DATA.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-permission-matrix-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        std::env::set_var("CRAFTHOST_DATA_DIR", &dir);
        dir
    })
}

fn matrix_app(actor: MatrixActor) -> (App, String, PathBuf) {
    let serial = MATRIX_NEXT.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "crafthost-matrix-case-{}-{serial}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let server_dir = root.join("server");
    fs::create_dir_all(&server_dir).unwrap();
    fs::write(
        server_dir.join("server.properties"),
        "server-port=25599\nonline-mode=true\n",
    )
    .unwrap();

    let mut config = ServerConfig::new("Matrix Server", server_dir);
    config.software = "Paper".to_string();
    config.version = "1.21.4".to_string();
    config.owner = "matrix-server-owner".to_string();
    let matrix_server_id = config.id.clone();

    let mut app = App::with_config(
        &egui::Context::default(),
        AppConfig {
            servers: vec![config],
            shares: match actor {
                MatrixActor::UserView => vec![users::ServerShare {
                    server_id: matrix_server_id.clone(),
                    user_id: actor.id().to_string(),
                    access: ShareLevel::View,
                }],
                MatrixActor::UserControl => vec![users::ServerShare {
                    server_id: matrix_server_id.clone(),
                    user_id: actor.id().to_string(),
                    access: ShareLevel::Control,
                }],
                MatrixActor::OwnerRole | MatrixActor::AdminNoShare => Vec::new(),
            },
            ..Default::default()
        },
    );
    let server_id = app.cfg.servers[0].id.clone();
    app.cfg.servers[0].owner = "matrix-server-owner".to_string();
    app.users = UserStore {
        users: vec![
            UserAccount {
                id: actor.id().to_string(),
                username: actor.id().to_string(),
                role: actor.role(),
                password_hash: String::new(),
                created_at: 0,
                disabled: false,
                totp_secret: String::new(),
                must_change_password: false,
                recovery_code_hashes: Vec::new(),
            },
            UserAccount {
                id: "matrix-server-owner".to_string(),
                username: "server-owner".to_string(),
                role: Role::User,
                password_hash: String::new(),
                created_at: 0,
                disabled: false,
                totp_secret: String::new(),
                must_change_password: false,
                recovery_code_hashes: Vec::new(),
            },
        ],
    };
    app.session = Some(actor.id().to_string());
    app.selected = Some(server_id.clone());
    app.java_auto_download = false;
    app.schedule_clock_fixed = true;
    app.schedule_now = 1_700_000_000;
    app.tunnel_launcher = Arc::new(|_| Err("test tunnel launcher".to_string()));
    let mut paths = crate::playit::Paths::at(root.join("playit"));
    paths.release_api = "http://127.0.0.1:1/releases".to_string();
    app.playit = crate::playit::Playit::new(paths, crate::playit::Api::at("http://127.0.0.1:1"));
    app.join.server = Some(server_id.clone());
    (app, server_id, root)
}

fn carries_permission_refusal(text: &str) -> bool {
    text.contains("view-only") || text.contains("owner-role")
}

fn exercise(app: &mut App, id: &str, action: MatrixAction) -> bool {
    app.toasts.clear();
    app.action_error = None;
    let result: Result<(), String> = match action {
        MatrixAction::StartFileInstall => {
            let plan = files::InstallPlan {
                root: app
                    .cfg
                    .find(id)
                    .map(|cfg| cfg.dir.clone())
                    .unwrap_or_default(),
                source: std::env::temp_dir().join("crafthost-matrix-missing.jar"),
                relative: PathBuf::from("plugins/missing.jar"),
                destination_kind: files::InstallDestination::Plugins,
                overwrite: false,
            };
            app.start_file_install(id, plan);
            Ok(())
        }
        MatrixAction::StartContentInstall => {
            let plan = ContentInstallPlan {
                url: "http://127.0.0.1:1/missing.jar".to_string(),
                kind: InstallContentKind::Shaders,
                world: "world".to_string(),
                overwrite: false,
                record: InstallRecord {
                    project_id: "p".to_string(),
                    slug: "p".to_string(),
                    title: "Matrix content".to_string(),
                    version_id: "v".to_string(),
                    version_number: "1".to_string(),
                    game_version: "1.21.4".to_string(),
                    loader: "paper".to_string(),
                    kind: InstallContentKind::Shaders,
                    file_name: "missing.jar".to_string(),
                    installed_at_unix: 0,
                    required_dependencies: Vec::new(),
                },
                extra_files: Vec::new(),
            };
            app.start_content_install(id, plan);
            Ok(())
        }
        MatrixAction::SetContentEnabled => {
            let file = crate::mods::InstalledFile {
                name: "missing.jar".to_string(),
                base_name: "missing.jar".to_string(),
                disabled: false,
                size: 0,
            };
            app.set_content_enabled(id, files::InstallDestination::Plugins, &file, false)
        }
        MatrixAction::ApplyPreset => {
            app.apply_preset(id, ServerPreset::Smp);
            Ok(())
        }
        MatrixAction::MigrateServer => {
            app.migrate_server(id, "missing-target".to_string(), Software::Vanilla);
            Ok(())
        }
        MatrixAction::StartMultiworldSetup => {
            app.start_multiworld_setup(id, Vec::new());
            Ok(())
        }
        MatrixAction::StartTunnel => {
            app.start_tunnel(id);
            Ok(())
        }
        MatrixAction::SetTunnelEnabled => {
            app.set_tunnel_enabled(id, true);
            Ok(())
        }
        MatrixAction::SetTunnelProvider => {
            app.set_tunnel_provider(id, TunnelProvider::Playit);
            Ok(())
        }
        MatrixAction::SetTunnelFallback => {
            app.set_tunnel_fallback(id, true);
            Ok(())
        }
        MatrixAction::SetPlayitTunnel => {
            app.set_playit_tunnel(id, PlayitTunnel::RawTcp);
            Ok(())
        }
        MatrixAction::SetBedrockPort => {
            app.set_bedrock_port(id, 20000);
            Ok(())
        }
        MatrixAction::SetPlayitBedrock => {
            app.set_playit_bedrock(id, true);
            Ok(())
        }
        MatrixAction::RelinkPlayit => {
            app.relink_playit();
            Ok(())
        }
        MatrixAction::OpenJoin => {
            app.open_join(id);
            Ok(())
        }
        MatrixAction::CheckJoinStatus => {
            app.check_join_status(id);
            Ok(())
        }
        MatrixAction::LaunchJoin => {
            app.launch_join(id);
            Ok(())
        }
        MatrixAction::StartServerAndJoin => {
            app.start_server_and_join(id);
            Ok(())
        }
        MatrixAction::RetryJoinProvision => {
            app.join.version.clear();
            app.retry_join_provision();
            Ok(())
        }
        MatrixAction::DeleteJoinClient => app.delete_join_client("1.20.1"),
        MatrixAction::SetSchedules => {
            let mut schedules = app.cfg.schedules(id);
            schedules.commands.push(schedule::CommandTask {
                id: 1,
                command: "say matrix".to_string(),
                mode: schedule::CommandMode::EveryMinutes { minutes: 60 },
                next_run: None,
                last_run: None,
            });
            app.set_schedules(id, schedules);
            Ok(())
        }
    };
    if let Err(error) = result {
        return carries_permission_refusal(&error);
    }
    let toast_refused = app
        .toasts
        .iter()
        .any(|toast| carries_permission_refusal(&toast.text));
    let action_refused = app
        .action_error
        .as_deref()
        .is_some_and(carries_permission_refusal);
    toast_refused || action_refused
}

fn check_permission_case(actor: MatrixActor, action: MatrixAction) {
    let _serial = MATRIX_SERIAL
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _ = matrix_data_dir();
    let (mut app, id, root) = matrix_app(actor);
    let refused = exercise(&mut app, &id, action);
    let expected_refused = !actor.allows(action);
    assert_eq!(
        refused, expected_refused,
        "{actor:?} on {action:?}: expected refused={expected_refused}, got refused={refused} (toasts: {:?}, action_error: {:?})",
        app.toasts.iter().map(|toast| toast.text.as_str()).collect::<Vec<_>>(),
        app.action_error
    );
    // Stop any worker that a successful action started before the folder goes
    // away. The test never opens a network or listening socket.
    app.stop_tunnel(&id);
    let _ = fs::remove_dir_all(root);
}

macro_rules! permission_case {
    ($name:ident, $actor:expr, $action:expr) => {
        #[test]
        fn $name() {
            check_permission_case($actor, $action);
        }
    };
}

// Start file install
permission_case!(
    permission_matrix_owner_role_start_file_install,
    MatrixActor::OwnerRole,
    MatrixAction::StartFileInstall
);
permission_case!(
    permission_matrix_admin_no_share_start_file_install,
    MatrixActor::AdminNoShare,
    MatrixAction::StartFileInstall
);
permission_case!(
    permission_matrix_user_view_start_file_install,
    MatrixActor::UserView,
    MatrixAction::StartFileInstall
);
permission_case!(
    permission_matrix_user_control_start_file_install,
    MatrixActor::UserControl,
    MatrixAction::StartFileInstall
);
// Start content install
permission_case!(
    permission_matrix_owner_role_start_content_install,
    MatrixActor::OwnerRole,
    MatrixAction::StartContentInstall
);
permission_case!(
    permission_matrix_admin_no_share_start_content_install,
    MatrixActor::AdminNoShare,
    MatrixAction::StartContentInstall
);
permission_case!(
    permission_matrix_user_view_start_content_install,
    MatrixActor::UserView,
    MatrixAction::StartContentInstall
);
permission_case!(
    permission_matrix_user_control_start_content_install,
    MatrixActor::UserControl,
    MatrixAction::StartContentInstall
);
// Enable or disable installed content
permission_case!(
    permission_matrix_owner_role_set_content_enabled,
    MatrixActor::OwnerRole,
    MatrixAction::SetContentEnabled
);
permission_case!(
    permission_matrix_admin_no_share_set_content_enabled,
    MatrixActor::AdminNoShare,
    MatrixAction::SetContentEnabled
);
permission_case!(
    permission_matrix_user_view_set_content_enabled,
    MatrixActor::UserView,
    MatrixAction::SetContentEnabled
);
permission_case!(
    permission_matrix_user_control_set_content_enabled,
    MatrixActor::UserControl,
    MatrixAction::SetContentEnabled
);
// Presets
permission_case!(
    permission_matrix_owner_role_apply_preset,
    MatrixActor::OwnerRole,
    MatrixAction::ApplyPreset
);
permission_case!(
    permission_matrix_admin_no_share_apply_preset,
    MatrixActor::AdminNoShare,
    MatrixAction::ApplyPreset
);
permission_case!(
    permission_matrix_user_view_apply_preset,
    MatrixActor::UserView,
    MatrixAction::ApplyPreset
);
permission_case!(
    permission_matrix_user_control_apply_preset,
    MatrixActor::UserControl,
    MatrixAction::ApplyPreset
);
// Version and loader migration
permission_case!(
    permission_matrix_owner_role_migrate_server,
    MatrixActor::OwnerRole,
    MatrixAction::MigrateServer
);
permission_case!(
    permission_matrix_admin_no_share_migrate_server,
    MatrixActor::AdminNoShare,
    MatrixAction::MigrateServer
);
permission_case!(
    permission_matrix_user_view_migrate_server,
    MatrixActor::UserView,
    MatrixAction::MigrateServer
);
permission_case!(
    permission_matrix_user_control_migrate_server,
    MatrixActor::UserControl,
    MatrixAction::MigrateServer
);
// Multiworld setup
permission_case!(
    permission_matrix_owner_role_start_multiworld_setup,
    MatrixActor::OwnerRole,
    MatrixAction::StartMultiworldSetup
);
permission_case!(
    permission_matrix_admin_no_share_start_multiworld_setup,
    MatrixActor::AdminNoShare,
    MatrixAction::StartMultiworldSetup
);
permission_case!(
    permission_matrix_user_view_start_multiworld_setup,
    MatrixActor::UserView,
    MatrixAction::StartMultiworldSetup
);
permission_case!(
    permission_matrix_user_control_start_multiworld_setup,
    MatrixActor::UserControl,
    MatrixAction::StartMultiworldSetup
);
// Tunnels
permission_case!(
    permission_matrix_owner_role_start_tunnel,
    MatrixActor::OwnerRole,
    MatrixAction::StartTunnel
);
permission_case!(
    permission_matrix_admin_no_share_start_tunnel,
    MatrixActor::AdminNoShare,
    MatrixAction::StartTunnel
);
permission_case!(
    permission_matrix_user_view_start_tunnel,
    MatrixActor::UserView,
    MatrixAction::StartTunnel
);
permission_case!(
    permission_matrix_user_control_start_tunnel,
    MatrixActor::UserControl,
    MatrixAction::StartTunnel
);
permission_case!(
    permission_matrix_owner_role_set_tunnel_enabled,
    MatrixActor::OwnerRole,
    MatrixAction::SetTunnelEnabled
);
permission_case!(
    permission_matrix_admin_no_share_set_tunnel_enabled,
    MatrixActor::AdminNoShare,
    MatrixAction::SetTunnelEnabled
);
permission_case!(
    permission_matrix_user_view_set_tunnel_enabled,
    MatrixActor::UserView,
    MatrixAction::SetTunnelEnabled
);
permission_case!(
    permission_matrix_user_control_set_tunnel_enabled,
    MatrixActor::UserControl,
    MatrixAction::SetTunnelEnabled
);
permission_case!(
    permission_matrix_owner_role_set_tunnel_provider,
    MatrixActor::OwnerRole,
    MatrixAction::SetTunnelProvider
);
permission_case!(
    permission_matrix_admin_no_share_set_tunnel_provider,
    MatrixActor::AdminNoShare,
    MatrixAction::SetTunnelProvider
);
permission_case!(
    permission_matrix_user_view_set_tunnel_provider,
    MatrixActor::UserView,
    MatrixAction::SetTunnelProvider
);
permission_case!(
    permission_matrix_user_control_set_tunnel_provider,
    MatrixActor::UserControl,
    MatrixAction::SetTunnelProvider
);
permission_case!(
    permission_matrix_owner_role_set_tunnel_fallback,
    MatrixActor::OwnerRole,
    MatrixAction::SetTunnelFallback
);
permission_case!(
    permission_matrix_admin_no_share_set_tunnel_fallback,
    MatrixActor::AdminNoShare,
    MatrixAction::SetTunnelFallback
);
permission_case!(
    permission_matrix_user_view_set_tunnel_fallback,
    MatrixActor::UserView,
    MatrixAction::SetTunnelFallback
);
permission_case!(
    permission_matrix_user_control_set_tunnel_fallback,
    MatrixActor::UserControl,
    MatrixAction::SetTunnelFallback
);
permission_case!(
    permission_matrix_owner_role_set_playit_tunnel,
    MatrixActor::OwnerRole,
    MatrixAction::SetPlayitTunnel
);
permission_case!(
    permission_matrix_admin_no_share_set_playit_tunnel,
    MatrixActor::AdminNoShare,
    MatrixAction::SetPlayitTunnel
);
permission_case!(
    permission_matrix_user_view_set_playit_tunnel,
    MatrixActor::UserView,
    MatrixAction::SetPlayitTunnel
);
permission_case!(
    permission_matrix_user_control_set_playit_tunnel,
    MatrixActor::UserControl,
    MatrixAction::SetPlayitTunnel
);
permission_case!(
    permission_matrix_owner_role_set_bedrock_port,
    MatrixActor::OwnerRole,
    MatrixAction::SetBedrockPort
);
permission_case!(
    permission_matrix_admin_no_share_set_bedrock_port,
    MatrixActor::AdminNoShare,
    MatrixAction::SetBedrockPort
);
permission_case!(
    permission_matrix_user_view_set_bedrock_port,
    MatrixActor::UserView,
    MatrixAction::SetBedrockPort
);
permission_case!(
    permission_matrix_user_control_set_bedrock_port,
    MatrixActor::UserControl,
    MatrixAction::SetBedrockPort
);
permission_case!(
    permission_matrix_owner_role_set_playit_bedrock,
    MatrixActor::OwnerRole,
    MatrixAction::SetPlayitBedrock
);
permission_case!(
    permission_matrix_admin_no_share_set_playit_bedrock,
    MatrixActor::AdminNoShare,
    MatrixAction::SetPlayitBedrock
);
permission_case!(
    permission_matrix_user_view_set_playit_bedrock,
    MatrixActor::UserView,
    MatrixAction::SetPlayitBedrock
);
permission_case!(
    permission_matrix_user_control_set_playit_bedrock,
    MatrixActor::UserControl,
    MatrixAction::SetPlayitBedrock
);
permission_case!(
    permission_matrix_owner_role_relink_playit,
    MatrixActor::OwnerRole,
    MatrixAction::RelinkPlayit
);
permission_case!(
    permission_matrix_admin_no_share_relink_playit,
    MatrixActor::AdminNoShare,
    MatrixAction::RelinkPlayit
);
permission_case!(
    permission_matrix_user_view_relink_playit,
    MatrixActor::UserView,
    MatrixAction::RelinkPlayit
);
permission_case!(
    permission_matrix_user_control_relink_playit,
    MatrixActor::UserControl,
    MatrixAction::RelinkPlayit
);
// Test join
permission_case!(
    permission_matrix_owner_role_open_join,
    MatrixActor::OwnerRole,
    MatrixAction::OpenJoin
);
permission_case!(
    permission_matrix_admin_no_share_open_join,
    MatrixActor::AdminNoShare,
    MatrixAction::OpenJoin
);
permission_case!(
    permission_matrix_user_view_open_join,
    MatrixActor::UserView,
    MatrixAction::OpenJoin
);
permission_case!(
    permission_matrix_user_control_open_join,
    MatrixActor::UserControl,
    MatrixAction::OpenJoin
);
permission_case!(
    permission_matrix_owner_role_check_join_status,
    MatrixActor::OwnerRole,
    MatrixAction::CheckJoinStatus
);
permission_case!(
    permission_matrix_admin_no_share_check_join_status,
    MatrixActor::AdminNoShare,
    MatrixAction::CheckJoinStatus
);
permission_case!(
    permission_matrix_user_view_check_join_status,
    MatrixActor::UserView,
    MatrixAction::CheckJoinStatus
);
permission_case!(
    permission_matrix_user_control_check_join_status,
    MatrixActor::UserControl,
    MatrixAction::CheckJoinStatus
);
permission_case!(
    permission_matrix_owner_role_launch_join,
    MatrixActor::OwnerRole,
    MatrixAction::LaunchJoin
);
permission_case!(
    permission_matrix_admin_no_share_launch_join,
    MatrixActor::AdminNoShare,
    MatrixAction::LaunchJoin
);
permission_case!(
    permission_matrix_user_view_launch_join,
    MatrixActor::UserView,
    MatrixAction::LaunchJoin
);
permission_case!(
    permission_matrix_user_control_launch_join,
    MatrixActor::UserControl,
    MatrixAction::LaunchJoin
);
permission_case!(
    permission_matrix_owner_role_start_server_and_join,
    MatrixActor::OwnerRole,
    MatrixAction::StartServerAndJoin
);
permission_case!(
    permission_matrix_admin_no_share_start_server_and_join,
    MatrixActor::AdminNoShare,
    MatrixAction::StartServerAndJoin
);
permission_case!(
    permission_matrix_user_view_start_server_and_join,
    MatrixActor::UserView,
    MatrixAction::StartServerAndJoin
);
permission_case!(
    permission_matrix_user_control_start_server_and_join,
    MatrixActor::UserControl,
    MatrixAction::StartServerAndJoin
);
permission_case!(
    permission_matrix_owner_role_retry_join_provision,
    MatrixActor::OwnerRole,
    MatrixAction::RetryJoinProvision
);
permission_case!(
    permission_matrix_admin_no_share_retry_join_provision,
    MatrixActor::AdminNoShare,
    MatrixAction::RetryJoinProvision
);
permission_case!(
    permission_matrix_user_view_retry_join_provision,
    MatrixActor::UserView,
    MatrixAction::RetryJoinProvision
);
permission_case!(
    permission_matrix_user_control_retry_join_provision,
    MatrixActor::UserControl,
    MatrixAction::RetryJoinProvision
);
permission_case!(
    permission_matrix_owner_role_delete_join_client,
    MatrixActor::OwnerRole,
    MatrixAction::DeleteJoinClient
);
permission_case!(
    permission_matrix_admin_no_share_delete_join_client,
    MatrixActor::AdminNoShare,
    MatrixAction::DeleteJoinClient
);
permission_case!(
    permission_matrix_user_view_delete_join_client,
    MatrixActor::UserView,
    MatrixAction::DeleteJoinClient
);
permission_case!(
    permission_matrix_user_control_delete_join_client,
    MatrixActor::UserControl,
    MatrixAction::DeleteJoinClient
);
// Scheduled commands
permission_case!(
    permission_matrix_owner_role_set_schedules,
    MatrixActor::OwnerRole,
    MatrixAction::SetSchedules
);
permission_case!(
    permission_matrix_admin_no_share_set_schedules,
    MatrixActor::AdminNoShare,
    MatrixAction::SetSchedules
);
permission_case!(
    permission_matrix_user_view_set_schedules,
    MatrixActor::UserView,
    MatrixAction::SetSchedules
);
permission_case!(
    permission_matrix_user_control_set_schedules,
    MatrixActor::UserControl,
    MatrixAction::SetSchedules
);
