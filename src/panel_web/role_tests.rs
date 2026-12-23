use super::*;
use crate::panel_service::PanelStore;

#[test]
fn server_roles_enforce_and_manage_members_in_web_panel() {
    let fx = fixture("server-roles");
    let hash = hash_password("secret-pass").unwrap();
    fx.store
        .update(&mut |data| {
            for (id, username, role) in [
                ("u-op", "op", Role::User),
                ("u-admin2", "admin2", Role::User),
                ("u-owner2", "owner2", Role::User),
                ("u-target", "target", Role::User),
                ("u-exp", "exp", Role::User),
                ("u-boss", "boss", Role::Owner),
            ] {
                data.users.push(UserAccount {
                    id: id.to_string(),
                    username: username.to_string(),
                    role,
                    password_hash: hash.clone(),
                    created_at: 1,
                    disabled: false,
                    totp_secret: String::new(),
                    must_change_password: false,
                    recovery_code_hashes: Vec::new(),
                });
            }
            for (user_id, role) in [
                ("u-op", crate::users::ServerRole::Operator),
                ("u-admin2", crate::users::ServerRole::Admin),
            ] {
                data.config.members.push(crate::users::ServerMember {
                    server_id: "s1".to_string(),
                    user_id: user_id.to_string(),
                    role,
                    added_at: 0,
                    added_by: "test".to_string(),
                });
            }
            Ok(())
        })
        .unwrap();

    let owner = login_at(&fx.web, "owner", 1_000);
    let viewer = login_at(&fx.web, "viewer", 1_000);
    let operator = login_at(&fx.web, "op", 1_000);
    let admin = login_at(&fx.web, "admin2", 1_000);
    let target = login_at(&fx.web, "target", 1_000);
    let exp = login_at(&fx.web, "exp", 1_000);
    let owner2 = login_at(&fx.web, "owner2", 1_000);
    let boss = login_at(&fx.web, "boss", 1_000);

    // Viewer: can look at the server and the member list, cannot change anything.
    let servers = fx.web.handle_at(&get("/api/servers", &viewer), 1_010);
    let body = servers.json_value().unwrap();
    assert_eq!(body["servers"][0]["access"], "viewer");
    assert_eq!(body["servers"][0]["can_control"], false);
    assert_eq!(body["servers"][0]["can_settings"], false);
    let members = fx
        .web
        .handle_at(&get("/api/servers/s1/members", &viewer), 1_010);
    assert_eq!(members.status, 200);
    let view = members.json_value().unwrap();
    assert_eq!(view["can_manage_users"], false);
    assert!(view["members"]
        .as_array()
        .unwrap()
        .iter()
        .any(|member| member["username"] == "owner" && member["role"] == "owner"));
    assert_eq!(
        fx.web
            .handle_at(&post("/api/servers/s1/start", &viewer, json!({})), 1_011)
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(&get("/api/servers/s1/files?path=", &viewer), 1_011)
            .status,
        200
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers/s1/properties",
                    &viewer,
                    json!({ "motd": "no" })
                ),
                1_011
            )
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers/s1/members/invite",
                    &viewer,
                    json!({ "username": "target", "role": "viewer" })
                ),
                1_011
            )
            .status,
        403
    );

    // Operator: start/stop, commands and files; no settings, tasks or users.
    let servers = fx.web.handle_at(&get("/api/servers", &operator), 1_020);
    let body = servers.json_value().unwrap();
    assert_eq!(body["servers"][0]["access"], "operator");
    assert_eq!(body["servers"][0]["can_control"], true);
    assert_eq!(body["servers"][0]["can_settings"], false);
    assert_eq!(
        fx.web
            .handle_at(&post("/api/servers/s1/start", &operator, json!({})), 1_021)
            .status,
        200
    );
    assert_eq!(
        fx.web
            .handle_at(&get("/api/servers/s1/files?path=", &operator), 1_021)
            .status,
        200
    );
    assert_eq!(
        fx.web
            .handle_at(&get("/api/servers/s1/tasks", &operator), 1_021)
            .status,
        200
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers/s1/properties",
                    &operator,
                    json!({ "motd": "no" })
                ),
                1_022
            )
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post("/api/servers/s1/tasks", &operator, json!({ "tasks": [] })),
                1_022
            )
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post("/api/servers/s1/name", &operator, json!({ "name": "Nope" })),
                1_022
            )
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers/s1/members/invite",
                    &operator,
                    json!({ "username": "target", "role": "viewer" })
                ),
                1_022
            )
            .status,
        403
    );

    // Admin: settings and user management for operators/viewers only.
    let servers = fx.web.handle_at(&get("/api/servers", &admin), 1_030);
    let body = servers.json_value().unwrap();
    assert_eq!(body["servers"][0]["access"], "admin");
    assert_eq!(body["servers"][0]["can_control"], true);
    assert_eq!(body["servers"][0]["can_settings"], true);
    assert_eq!(body["servers"][0]["can_manage"], false);
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers/s1/properties",
                    &admin,
                    json!({ "motd": "Admin MOTD" })
                ),
                1_031
            )
            .status,
        200
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post("/api/servers/s1/tasks", &admin, json!({ "tasks": [] })),
                1_031
            )
            .status,
        200
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers/s1/name",
                    &admin,
                    json!({ "name": "Admin Name" })
                ),
                1_031
            )
            .status,
        200
    );
    let view = fx
        .web
        .handle_at(&get("/api/servers/s1/members", &admin), 1_032)
        .json_value()
        .unwrap();
    assert_eq!(view["can_manage_users"], true);
    let roles = view["roles"].as_array().unwrap();
    assert!(roles
        .iter()
        .any(|role| role["role"] == "viewer" && role["can_settings"] == false));
    assert!(roles
        .iter()
        .any(|role| role["role"] == "operator" && role["can_files"] == true));
    assert!(roles
        .iter()
        .any(|role| role["role"] == "admin" && role["can_settings"] == true));
    assert!(roles
        .iter()
        .any(|role| role["role"] == "owner" && role["can_manage_users"] == true));
    for forbidden_role in ["admin", "owner"] {
        let response = fx.web.handle_at(
            &post(
                "/api/servers/s1/members/invite",
                &admin,
                json!({ "username": "target", "role": forbidden_role }),
            ),
            1_032,
        );
        assert_ne!(
            response.status,
            200,
            "{forbidden_role}: {}",
            response.body_text()
        );
    }
    let invite = fx.web.handle_at(
        &post(
            "/api/servers/s1/members/invite",
            &admin,
            json!({ "username": "target", "role": "viewer", "expires_in_minutes": 60 }),
        ),
        1_033,
    );
    assert_eq!(invite.status, 200, "{}", invite.body_text());
    let invite_body = invite.json_value().unwrap();
    let target_code = invite_body["code"].as_str().unwrap().to_string();
    assert_eq!(invite_body["invite"]["username"], "target");
    assert_eq!(invite_body["invite"]["role"], "viewer");
    let accepted = fx.web.handle_at(
        &post(
            "/api/invites/accept",
            &target,
            json!({ "code": target_code }),
        ),
        1_034,
    );
    assert_eq!(accepted.status, 200, "{}", accepted.body_text());
    let accepted_body = accepted.json_value().unwrap();
    assert_eq!(accepted_body["server_name"], "Admin Name");
    assert_eq!(accepted_body["role"], "viewer");
    let replay = fx.web.handle_at(
        &post(
            "/api/invites/accept",
            &target,
            json!({ "code": target_code }),
        ),
        1_034,
    );
    assert_ne!(replay.status, 200);
    let role_change = fx.web.handle_at(
        &post(
            "/api/servers/s1/members/role",
            &admin,
            json!({ "user_id": "u-op", "role": "viewer" }),
        ),
        1_035,
    );
    assert_eq!(role_change.status, 200, "{}", role_change.body_text());
    assert_eq!(
        role_change.json_value().unwrap()["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|member| member["user_id"] == "u-op")
            .unwrap()["role"],
        "viewer"
    );
    let promote = fx.web.handle_at(
        &post(
            "/api/servers/s1/members/role",
            &admin,
            json!({ "user_id": "u-target", "role": "admin" }),
        ),
        1_035,
    );
    assert_ne!(promote.status, 200);
    let removed = fx.web.handle_at(
        &post(
            "/api/servers/s1/members/remove",
            &admin,
            json!({ "user_id": "u-target" }),
        ),
        1_036,
    );
    assert_eq!(removed.status, 200, "{}", removed.body_text());
    assert!(!removed.json_value().unwrap()["members"]
        .as_array()
        .unwrap()
        .iter()
        .any(|member| member["user_id"] == "u-target"));

    // Owner: any role, expiry, last owner cannot be removed or demoted.
    let expired = fx
        .web
        .handle_at(
            &post(
                "/api/servers/s1/members/invite",
                &owner,
                json!({ "username": "exp", "role": "operator", "expires_in_minutes": 5 }),
            ),
            1_040,
        )
        .json_value()
        .unwrap();
    let expired_code = expired["code"].as_str().unwrap().to_string();
    let raw_code_stored = fx
        .store
        .load()
        .unwrap()
        .config
        .invites
        .iter()
        .any(|invite| invite.code_hash == expired_code || invite.code_hash.contains(&expired_code));
    assert!(!raw_code_stored);
    fx.store
        .update(&mut |data| {
            for invite in &mut data.config.invites {
                if crate::node::token::hash_matches(&invite.code_hash, &expired_code) {
                    invite.expires_at = 1_039;
                }
            }
            Ok(())
        })
        .unwrap();
    let expired_response = fx.web.handle_at(
        &post("/api/invites/accept", &exp, json!({ "code": expired_code })),
        1_041,
    );
    assert_eq!(expired_response.status, 400);

    let owner_invite = fx
        .web
        .handle_at(
            &post(
                "/api/servers/s1/members/invite",
                &owner,
                json!({ "username": "target", "role": "operator" }),
            ),
            1_042,
        )
        .json_value()
        .unwrap();
    let owner_code = owner_invite["code"].as_str().unwrap().to_string();
    let accepted = fx.web.handle_at(
        &post(
            "/api/invites/accept",
            &target,
            json!({ "code": owner_code }),
        ),
        1_043,
    );
    assert_eq!(accepted.status, 200, "{}", accepted.body_text());
    assert_eq!(accepted.json_value().unwrap()["role"], "operator");

    let owner2_invite = fx
        .web
        .handle_at(
            &post(
                "/api/servers/s1/members/invite",
                &owner,
                json!({ "username": "owner2", "role": "owner" }),
            ),
            1_044,
        )
        .json_value()
        .unwrap();
    let owner2_code = owner2_invite["code"].as_str().unwrap().to_string();
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/invites/accept",
                    &owner2,
                    json!({ "code": owner2_code })
                ),
                1_045
            )
            .status,
        200
    );
    let demote_extra = fx.web.handle_at(
        &post(
            "/api/servers/s1/members/role",
            &owner,
            json!({ "user_id": "u-owner2", "role": "admin" }),
        ),
        1_046,
    );
    assert_eq!(demote_extra.status, 200, "{}", demote_extra.body_text());

    let last_owner_remove = fx.web.handle_at(
        &post(
            "/api/servers/s1/members/remove",
            &boss,
            json!({ "user_id": "u-owner" }),
        ),
        1_047,
    );
    assert_ne!(last_owner_remove.status, 200);
    assert!(
        last_owner_remove.body_text().contains("last owner"),
        "{}",
        last_owner_remove.body_text()
    );
    let last_owner_demote = fx.web.handle_at(
        &post(
            "/api/servers/s1/members/role",
            &boss,
            json!({ "user_id": "u-owner", "role": "admin" }),
        ),
        1_047,
    );
    assert_ne!(last_owner_demote.status, 200);
    assert!(
        last_owner_demote.body_text().contains("last owner"),
        "{}",
        last_owner_demote.body_text()
    );

    let actions = audit_actions(&fx.web);
    for expected in [
        audit::action::MEMBER_INVITE,
        audit::action::MEMBER_ACCEPT,
        audit::action::MEMBER_ROLE,
        audit::action::MEMBER_REMOVE,
    ] {
        assert!(
            actions.iter().any(|action| action == expected),
            "{actions:?}"
        );
    }
}

#[test]
fn resource_limits_respect_roles_and_show_usage_warnings_in_web_panel() {
    let fx = fixture("resource-limits");
    let hash = hash_password("secret-pass").unwrap();
    fx.store
        .update(&mut |data| {
            for (id, username) in [("u-op", "op"), ("u-admin2", "admin2")] {
                data.users.push(UserAccount {
                    id: id.to_string(),
                    username: username.to_string(),
                    role: Role::User,
                    password_hash: hash.clone(),
                    created_at: 1,
                    disabled: false,
                    totp_secret: String::new(),
                    must_change_password: false,
                    recovery_code_hashes: Vec::new(),
                });
            }
            for (user_id, role) in [
                ("u-op", crate::users::ServerRole::Operator),
                ("u-admin2", crate::users::ServerRole::Admin),
            ] {
                data.config.members.push(crate::users::ServerMember {
                    server_id: "s1".to_string(),
                    user_id: user_id.to_string(),
                    role,
                    added_at: 0,
                    added_by: "test".to_string(),
                });
            }
            Ok(())
        })
        .unwrap();
    let owner = login_at(&fx.web, "owner", 1_000);
    let operator = login_at(&fx.web, "op", 1_000);
    let admin = login_at(&fx.web, "admin2", 1_000);

    // Operator can read startup limits but cannot change them.
    assert_eq!(
        fx.web
            .handle_at(&get("/api/servers/s1/startup", &operator), 1_010)
            .status,
        200
    );
    let refused = fx.web.handle_at(
        &post(
            "/api/servers/s1/startup",
            &operator,
            json!({ "memory_max_mb": 2048, "cpu_cores": 3, "disk_limit_mb": 1024 }),
        ),
        1_011,
    );
    assert_eq!(refused.status, 403, "{}", refused.body_text());

    // Admin can change the limits.
    let saved = fx.web.handle_at(
        &post(
            "/api/servers/s1/startup",
            &admin,
            json!({
                "memory_min_mb": 512,
                "memory_max_mb": 2048,
                "cpu_cores": 3,
                "disk_limit_mb": 1024
            }),
        ),
        1_020,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    let saved_body = saved.json_value().unwrap();
    assert_eq!(saved_body["memory_max_mb"], 2048);
    assert_eq!(saved_body["cpu_cores"], 3);
    assert_eq!(saved_body["disk_limit_mb"], 1024);

    // Invalid values are rejected; very high values save with warnings.
    for bad in [
        json!({ "cpu_cores": 65 }),
        json!({ "disk_limit_mb": 64 }),
        json!({ "memory_max_mb": 100_000 }),
    ] {
        let response = fx
            .web
            .handle_at(&post("/api/servers/s1/startup", &admin, bad.clone()), 1_021);
        assert_eq!(response.status, 400, "{bad}: {}", response.body_text());
    }
    let high = fx.web.handle_at(
        &post(
            "/api/servers/s1/startup",
            &admin,
            json!({ "memory_max_mb": 65_536 }),
        ),
        1_022,
    );
    assert_eq!(high.status, 200, "{}", high.body_text());
    let high_body = high.json_value().unwrap();
    assert!(
        !high_body["limit_warnings"].as_array().unwrap().is_empty(),
        "{high_body}"
    );

    // Start the server so the fake node reports RAM, then set limits that put
    // RAM and disk usage above 85%.
    let started = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &admin, json!({})), 1_023);
    assert_eq!(started.status, 200, "{}", started.body_text());
    let warn = fx.web.handle_at(
        &post(
            "/api/servers/s1/startup",
            &admin,
            json!({
                "memory_min_mb": 512,
                "memory_max_mb": 1024,
                "cpu_cores": 2,
                "disk_limit_mb": 128
            }),
        ),
        1_024,
    );
    assert_eq!(warn.status, 200, "{}", warn.body_text());

    let overview = fx
        .web
        .handle_at(&get("/api/servers/s1/overview", &operator), 1_025)
        .json_value()
        .unwrap();
    assert_eq!(overview["cpu_cores"], 2);
    assert_eq!(overview["disk_limit_mb"], 128);
    assert_eq!(overview["resource"]["ram_limit_mb"], 1024);
    assert_eq!(overview["resource"]["ram_warning"], true);
    assert_eq!(overview["resource"]["disk_warning"], true);
    assert_eq!(overview["resource"]["disk_near_limit"], true);
    let ram_percent = overview["resource"]["ram_percent"].as_f64().unwrap();
    assert!((ram_percent - 87.89).abs() < 0.2, "{ram_percent}");
    let disk_percent = overview["resource"]["disk_percent"].as_f64().unwrap();
    assert!((disk_percent - 93.75).abs() < 0.2, "{disk_percent}");

    // Node overview aggregates the servers assigned to a node against limits.
    let nodes = fx
        .web
        .handle_at(&get("/api/nodes", &owner), 1_026)
        .json_value()
        .unwrap();
    let usage = &nodes["nodes"][0]["server_usage"];
    assert_eq!(usage["ram_warning"], true, "{usage}");
    assert_eq!(usage["disk_warning"], true, "{usage}");
    assert_eq!(usage["resource_warning"], true);
    assert_eq!(usage["ram_limit_bytes"], 1024u64 * 1024 * 1024);
    assert_eq!(usage["disk_limit_bytes"], 128u64 * 1024 * 1024);
}
