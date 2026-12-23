//! Local users, roles, password hashes, local sessions and server sharing.
//!
//! Accounts live in the `users` section of the central panel store
//! (`config.json`). Passwords are stored only as Argon2id PHC strings. The
//! desktop and CLI sessions are separate fields in the same document; no
//! listener, token service or network session exists.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use serde::{Deserialize, Serialize};

/// Legacy file names kept for the one-time panel import.
pub const USERS_FILE: &str = "users.json";
pub const SESSION_FILE: &str = "session.json";
/// The command-line session is separate from the desktop session so a CLI
/// login or logout never signs the desktop app in or out.
pub const CLI_SESSION_FILE: &str = "cli_session.json";
pub const MIN_USERNAME_CHARS: usize = 3;
pub const MAX_USERNAME_CHARS: usize = 32;
pub const MIN_PASSWORD_CHARS: usize = 8;
pub const MAX_PASSWORD_CHARS: usize = 256;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    #[default]
    User,
    Admin,
    Owner,
}

impl Role {
    /// Order shown in pickers: the highest role first.
    pub const ALL: [Self; 3] = [Self::Owner, Self::Admin, Self::User];

    pub fn label(self) -> &'static str {
        match self {
            Self::Owner => "Owner",
            Self::Admin => "Admin",
            Self::User => "User",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Owner => "Manages every user and every server.",
            Self::Admin => "Manages normal user accounts. Servers follow ownership and shares.",
            Self::User => "Sees only servers it owns or that are shared with it.",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ShareLevel {
    #[default]
    View,
    Control,
}

impl ShareLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::View => "View",
            Self::Control => "Control",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::View => "Can see status, console and files, but cannot change anything.",
            Self::Control => "Can start and stop, send commands, edit files, settings and backups.",
        }
    }

    fn access(self) -> ServerAccess {
        match self {
            Self::View => ServerAccess::View,
            Self::Control => ServerAccess::Control,
        }
    }
}

/// What one signed-in account may do with one server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ServerAccess {
    None,
    View,
    Control,
    /// The server's own owner, or a user with the Owner role. Sharing and
    /// deletion need this level.
    Owner,
}

impl ServerAccess {
    pub fn can_view(self) -> bool {
        self >= Self::View
    }

    pub fn can_control(self) -> bool {
        self >= Self::Control
    }

    pub fn can_manage(self) -> bool {
        self >= Self::Owner
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UserAccount {
    pub id: String,
    pub username: String,
    pub role: Role,
    /// Argon2id PHC string. Empty only for the auto-created first local owner
    /// until that owner sets a password. New accounts always have a hash.
    pub password_hash: String,
    pub created_at: i64,
    /// Disabled accounts keep their data but cannot sign in anywhere.
    #[serde(default)]
    pub disabled: bool,
    /// Optional TOTP secret for web panel two-factor sign-in. Empty means off.
    #[serde(default)]
    pub totp_secret: String,
    /// Set by an admin password reset. The user must change the password at
    /// the next Desktop or web panel sign-in.
    #[serde(default)]
    pub must_change_password: bool,
    /// SHA-256 hashes of unused TOTP recovery codes. The plaintext codes are
    /// shown once when two-factor setup is confirmed.
    #[serde(default)]
    pub recovery_code_hashes: Vec<String>,
}

impl UserAccount {
    pub fn has_password(&self) -> bool {
        !self.password_hash.trim().is_empty()
    }

    pub fn is_enabled(&self) -> bool {
        !self.disabled
    }

    pub fn has_totp(&self) -> bool {
        !self.totp_secret.trim().is_empty()
    }

    pub fn needs_password_change(&self) -> bool {
        self.must_change_password
    }
}

/// One account's access to a server owned by another account.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ServerShare {
    pub server_id: String,
    pub user_id: String,
    pub access: ShareLevel,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct UserStore {
    pub users: Vec<UserAccount>,
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn new_user_id(users: &[UserAccount]) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let mut candidate = format!("u{nanos}");
    let mut suffix = 2;
    while users.iter().any(|user| user.id == candidate) {
        candidate = format!("u{nanos}-{suffix}");
        suffix += 1;
    }
    candidate
}

/// The operating-system user name, cleaned for use as the first owner's name.
/// Falls back to `owner` when no name is present or it is not valid.
pub fn local_username() -> String {
    let raw = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_default();
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        .take(MAX_USERNAME_CHARS)
        .collect();
    if cleaned.chars().count() >= MIN_USERNAME_CHARS {
        cleaned
    } else {
        "owner".to_string()
    }
}

/// Legacy paths kept for the one-time panel import.
pub fn users_path(dir: &Path) -> PathBuf {
    dir.join(USERS_FILE)
}

pub fn session_path(dir: &Path) -> PathBuf {
    dir.join(SESSION_FILE)
}

pub fn cli_session_path(dir: &Path) -> PathBuf {
    dir.join(CLI_SESSION_FILE)
}

pub fn validate_username(username: &str) -> Result<String, String> {
    let name = username.trim();
    let count = name.chars().count();
    if count < MIN_USERNAME_CHARS {
        return Err(format!(
            "The user name needs at least {MIN_USERNAME_CHARS} characters."
        ));
    }
    if count > MAX_USERNAME_CHARS {
        return Err(format!(
            "The user name can have at most {MAX_USERNAME_CHARS} characters."
        ));
    }
    if !name
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        return Err(
            "Use letters, numbers, dots, dashes or underscores in the user name.".to_string(),
        );
    }
    Ok(name.to_string())
}

pub fn validate_password(password: &str) -> Result<(), String> {
    let count = password.chars().count();
    if count < MIN_PASSWORD_CHARS {
        return Err(format!(
            "The password needs at least {MIN_PASSWORD_CHARS} characters."
        ));
    }
    if count > MAX_PASSWORD_CHARS {
        return Err(format!(
            "The password can have at most {MAX_PASSWORD_CHARS} characters."
        ));
    }
    Ok(())
}

/// Hashes one password with Argon2id and a fresh random salt.
pub fn hash_password(password: &str) -> Result<String, String> {
    validate_password(password)?;
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| format!("could not hash the password: {error}"))
}

/// Checks a password against a stored Argon2id PHC string.
pub fn verify_password(hash: &str, password: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

impl UserStore {
    /// The first-run store: one owner named after the local OS user. The owner
    /// starts without a password so an existing single-user install keeps
    /// opening straight into its servers. The owner can set a password before
    /// any other account is added.
    pub fn bootstrap_local() -> Self {
        let mut store = Self::default();
        let username = local_username();
        let user = UserAccount {
            id: new_user_id(&store.users),
            username,
            role: Role::Owner,
            password_hash: String::new(),
            created_at: unix_now(),
            disabled: false,
            totp_secret: String::new(),
            must_change_password: false,
            recovery_code_hashes: Vec::new(),
        };
        store.users.push(user);
        store
    }

    pub fn len(&self) -> usize {
        self.users.len()
    }

    pub fn is_empty(&self) -> bool {
        self.users.is_empty()
    }

    pub fn find(&self, id: &str) -> Option<&UserAccount> {
        self.users.iter().find(|user| user.id == id)
    }

    pub fn find_by_name(&self, username: &str) -> Option<&UserAccount> {
        let wanted = username.trim();
        self.users
            .iter()
            .find(|user| user.username.eq_ignore_ascii_case(wanted))
    }

    pub fn owners(&self) -> usize {
        self.users
            .iter()
            .filter(|user| user.role == Role::Owner)
            .count()
    }

    /// The first account with the Owner role. Existing servers go to it.
    pub fn first_owner(&self) -> Option<&UserAccount> {
        self.users
            .iter()
            .find(|user| user.role == Role::Owner)
            .or_else(|| self.users.first())
    }

    /// The first account without a password, used only to enter the local
    /// single-user bootstrap owner. New accounts always have a password.
    pub fn passwordless_account(&self) -> Option<&UserAccount> {
        self.users.iter().find(|user| !user.has_password())
    }

    /// Loads the accounts section. No accounts yet is `None`; unreadable
    /// panel data is an error and is never overwritten.
    pub fn load_from(dir: &Path) -> Result<Option<Self>, String> {
        crate::panel::load_users_from(dir)
    }

    pub fn save_to(&self, dir: &Path) -> Result<(), String> {
        crate::panel::save_users_to(dir, self)
    }

    /// Adds an account. The caller still decides whether the actor may create
    /// this role; see [`can_create_role`].
    pub fn add_user(
        &mut self,
        username: &str,
        role: Role,
        password: &str,
    ) -> Result<UserAccount, String> {
        let username = validate_username(username)?;
        if self.find_by_name(&username).is_some() {
            return Err(format!("The user name {username} is already in use."));
        }
        let password_hash = hash_password(password)?;
        let user = UserAccount {
            id: new_user_id(&self.users),
            username,
            role,
            password_hash,
            created_at: unix_now(),
            disabled: false,
            totp_secret: String::new(),
            must_change_password: false,
            recovery_code_hashes: Vec::new(),
        };
        self.users.push(user.clone());
        Ok(user)
    }

    /// Sets a new password for the account itself, for the owner's first
    /// password and for normal own password changes. This clears the forced
    /// password change flag.
    pub fn set_password(&mut self, user_id: &str, password: &str) -> Result<(), String> {
        let hash = hash_password(password)?;
        let user = self
            .users
            .iter_mut()
            .find(|user| user.id == user_id)
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        user.password_hash = hash;
        user.must_change_password = false;
        Ok(())
    }

    /// Resets another account's password. The target must change the new
    /// password at the next sign-in.
    pub fn reset_password(
        &mut self,
        actor_id: &str,
        target_id: &str,
        password: &str,
    ) -> Result<(), String> {
        let actor = self
            .find(actor_id)
            .cloned()
            .ok_or_else(|| "You are not signed in to a valid account.".to_string())?;
        if !actor.is_enabled() {
            return Err("Sign in first.".to_string());
        }
        let target = self
            .find(target_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        if !can_manage_user(&actor, &target) {
            return Err("You cannot change that account's password.".to_string());
        }
        let hash = hash_password(password)?;
        let user = self
            .users
            .iter_mut()
            .find(|user| user.id == target_id)
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        user.password_hash = hash;
        user.must_change_password = true;
        Ok(())
    }

    /// Checks a user name and password. An auto-created local owner without a
    /// password can enter with an empty password; every other account needs
    /// its real password.
    pub fn authenticate(&self, username: &str, password: &str) -> Option<UserAccount> {
        let user = self.find_by_name(username)?;
        if user.disabled {
            return None;
        }
        if !user.has_password() {
            return password.is_empty().then(|| user.clone());
        }
        verify_password(&user.password_hash, password).then(|| user.clone())
    }

    /// Disables or enables one account. The actor follows the normal account
    /// management rules, cannot change itself, and the last enabled owner
    /// cannot be disabled.
    pub fn set_disabled(
        &mut self,
        actor_id: &str,
        target_id: &str,
        disabled: bool,
    ) -> Result<(), String> {
        let actor = self
            .find(actor_id)
            .cloned()
            .ok_or_else(|| "You are not signed in to a valid account.".to_string())?;
        let target = self
            .find(target_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        if actor.id == target.id {
            return Err("You cannot disable your own account.".to_string());
        }
        if !can_manage_user(&actor, &target) {
            return Err("You cannot change that account.".to_string());
        }
        if disabled
            && target.role == Role::Owner
            && self
                .users
                .iter()
                .filter(|user| user.role == Role::Owner && !user.disabled && user.id != target.id)
                .count()
                == 0
        {
            return Err("Crafthost needs at least one enabled owner.".to_string());
        }
        if let Some(user) = self.users.iter_mut().find(|user| user.id == target_id) {
            user.disabled = disabled;
        }
        Ok(())
    }

    /// Stores or clears the TOTP secret for one account. Callers check access.
    /// Clearing the secret also removes any recovery codes.
    pub fn set_totp_secret(&mut self, user_id: &str, secret: &str) -> Result<(), String> {
        let user = self
            .users
            .iter_mut()
            .find(|user| user.id == user_id)
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        user.totp_secret = secret.trim().to_string();
        if user.totp_secret.is_empty() {
            user.recovery_code_hashes.clear();
        }
        Ok(())
    }

    /// Replaces the hashed one-time TOTP recovery codes for one account.
    pub fn set_recovery_code_hashes(
        &mut self,
        user_id: &str,
        hashes: &[String],
    ) -> Result<(), String> {
        let user = self
            .users
            .iter_mut()
            .find(|user| user.id == user_id)
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        user.recovery_code_hashes = hashes.to_vec();
        Ok(())
    }

    /// Changes a user's role. Only an owner can do this, and the last owner
    /// cannot be demoted.
    pub fn set_role(
        &mut self,
        actor_id: &str,
        target_id: &str,
        role: Role,
    ) -> Result<Role, String> {
        let actor = self
            .find(actor_id)
            .cloned()
            .ok_or_else(|| "You are not signed in to a valid account.".to_string())?;
        if actor.role != Role::Owner {
            return Err("Only an owner can change roles.".to_string());
        }
        if actor.id == target_id {
            return Err("You cannot change your own role.".to_string());
        }
        let target = self
            .find(target_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        if target.role == role {
            return Ok(role);
        }
        if target.role == Role::Owner && self.owners() <= 1 {
            return Err("Crafthost needs at least one owner.".to_string());
        }
        if let Some(user) = self.users.iter_mut().find(|user| user.id == target_id) {
            user.role = role;
        }
        Ok(target.role)
    }

    /// Removes an account. An owner can remove admins and users; an admin can
    /// remove normal users. Nobody can remove the last owner or themselves.
    pub fn remove_user(&mut self, actor_id: &str, target_id: &str) -> Result<UserAccount, String> {
        let actor = self
            .find(actor_id)
            .cloned()
            .ok_or_else(|| "You are not signed in to a valid account.".to_string())?;
        let target = self
            .find(target_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        if actor.id == target.id {
            return Err("You cannot delete your own account.".to_string());
        }
        if !can_manage_user(&actor, &target) {
            return Err("You cannot delete that account.".to_string());
        }
        if target.role == Role::Owner && self.owners() <= 1 {
            return Err("Crafthost needs at least one owner.".to_string());
        }
        self.users.retain(|user| user.id != target_id);
        Ok(target)
    }

    /// Renames an account. Every signed-in account can rename itself; an owner
    /// can rename any other account and an admin can rename normal users,
    /// following [`can_manage_user`]. The new name follows the same rules as
    /// a new account and must not match another account, ignoring case.
    pub fn rename_user(
        &mut self,
        actor_id: &str,
        target_id: &str,
        new_username: &str,
    ) -> Result<String, String> {
        let actor = self
            .find(actor_id)
            .cloned()
            .ok_or_else(|| "You are not signed in to a valid account.".to_string())?;
        let target = self
            .find(target_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        if actor.id != target.id && !can_manage_user(&actor, &target) {
            return Err("You cannot rename that account.".to_string());
        }
        let username = validate_username(new_username)?;
        if self
            .users
            .iter()
            .any(|user| user.id != target_id && user.username.eq_ignore_ascii_case(&username))
        {
            return Err(format!("The user name {username} is already in use."));
        }
        if target.username == username {
            return Ok(username);
        }
        if let Some(user) = self.users.iter_mut().find(|user| user.id == target_id) {
            user.username = username.clone();
        }
        Ok(username)
    }
}

/// Owners and admins manage nodes and enroll machines. Normal users cannot.
pub fn can_manage_nodes(actor: &UserAccount) -> bool {
    matches!(actor.role, Role::Owner | Role::Admin)
}

/// Lists the roles the actor may create.
pub fn can_create_role(actor: &UserAccount, role: Role) -> bool {
    match actor.role {
        Role::Owner => true,
        Role::Admin => role == Role::User,
        Role::User => false,
    }
}

/// Admin and owner account management. Owners manage everyone except
/// themselves; admins manage only normal users. Role changes are owner-only.
pub fn can_manage_user(actor: &UserAccount, target: &UserAccount) -> bool {
    if actor.id == target.id {
        return false;
    }
    match actor.role {
        Role::Owner => true,
        Role::Admin => target.role == Role::User,
        Role::User => false,
    }
}

pub fn can_change_roles(actor: &UserAccount) -> bool {
    actor.role == Role::Owner
}

/// Effective access for one account on one server. The Owner role and the
/// server's own owner have full access; everyone else needs a share.
pub fn server_access(
    actor: &UserAccount,
    server_id: &str,
    server_owner: &str,
    shares: &[ServerShare],
) -> ServerAccess {
    if actor.role == Role::Owner || (!server_owner.is_empty() && server_owner == actor.id) {
        return ServerAccess::Owner;
    }
    shares
        .iter()
        .find(|share| share.server_id == server_id && share.user_id == actor.id)
        .map(|share| share.access.access())
        .unwrap_or(ServerAccess::None)
}

/// Finds an existing share for one account and server.
pub fn share_for<'a>(
    shares: &'a [ServerShare],
    server_id: &str,
    user_id: &str,
) -> Option<&'a ServerShare> {
    shares
        .iter()
        .find(|share| share.server_id == server_id && share.user_id == user_id)
}

/// Adds or changes a share. Returns the previous level, if any.
pub fn set_share(
    shares: &mut Vec<ServerShare>,
    server_id: &str,
    user_id: &str,
    access: ShareLevel,
) -> Option<ShareLevel> {
    if let Some(existing) = shares
        .iter_mut()
        .find(|share| share.server_id == server_id && share.user_id == user_id)
    {
        let previous = existing.access;
        existing.access = access;
        return Some(previous);
    }
    shares.push(ServerShare {
        server_id: server_id.to_string(),
        user_id: user_id.to_string(),
        access,
    });
    None
}

/// Removes one share and reports whether it existed.
pub fn remove_share(shares: &mut Vec<ServerShare>, server_id: &str, user_id: &str) -> bool {
    let before = shares.len();
    shares.retain(|share| !(share.server_id == server_id && share.user_id == user_id));
    shares.len() != before
}

/// Removes every share that points at a deleted server or account.
pub fn prune_shares(shares: &mut Vec<ServerShare>, users: &UserStore, server_ids: &[String]) {
    shares.retain(|share| {
        server_ids.iter().any(|id| id == &share.server_id) && users.find(&share.user_id).is_some()
    });
}

/// Generates eight fresh recovery codes for TOTP setup. The caller hashes
/// them before storage and shows the plaintext codes once.
pub fn generate_recovery_codes() -> Vec<String> {
    use rand_core::{OsRng, RngCore};
    let mut codes: Vec<String> = Vec::new();
    while codes.len() < 8 {
        let mut bytes = [0u8; 5];
        OsRng.fill_bytes(&mut bytes);
        let code: String = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    codes
}

/// Hashes one recovery code for storage. The code itself is never persisted.
pub fn hash_recovery_code(code: &str) -> String {
    let normalized = code.trim().to_ascii_uppercase();
    crate::node::token::hash_token(&normalized)
}

/// Ends the Desktop, CLI, web and pending sign-in state for one account.
pub fn clear_account_sessions(dir: &Path, user_id: &str) {
    let _ = crate::panel::update(dir, |data| {
        if data.session.as_deref() == Some(user_id) {
            data.session = None;
        }
        if data.cli_session.as_deref() == Some(user_id) {
            data.cli_session = None;
        }
        data.web_sessions
            .retain(|session| session.user_id != user_id);
        data.auto_login_tokens
            .retain(|token| token.user_id != user_id);
        data.totp_pending
            .retain(|pending| pending.user_id != user_id);
        Ok(())
    });
}

/// Loads the local session user id. A missing session means no session.
pub fn load_session(dir: &Path) -> Option<String> {
    crate::panel::load_session_from(dir)
}

/// Writes the local session user id.
pub fn save_session(dir: &Path, user_id: &str) -> Result<(), String> {
    crate::panel::save_session_to(dir, user_id)
}

pub fn clear_session(dir: &Path) {
    crate::panel::clear_session_in(dir);
}

/// Loads the command-line session user id.
pub fn load_cli_session(dir: &Path) -> Option<String> {
    crate::panel::load_cli_session_from(dir)
}

/// Writes the command-line session user id.
pub fn save_cli_session(dir: &Path, user_id: &str) -> Result<(), String> {
    crate::panel::save_cli_session_to(dir, user_id)
}

pub fn clear_cli_session(dir: &Path) {
    crate::panel::clear_cli_session_in(dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-users-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn account(id: &str, username: &str, role: Role) -> UserAccount {
        UserAccount {
            id: id.to_string(),
            username: username.to_string(),
            role,
            password_hash: String::new(),
            created_at: 1,
            disabled: false,
            totp_secret: String::new(),
            must_change_password: false,
            recovery_code_hashes: Vec::new(),
        }
    }

    #[test]
    fn passwords_use_argon2id_random_salts_and_never_plain_text() {
        let first = hash_password("correct horse battery").unwrap();
        let second = hash_password("correct horse battery").unwrap();
        assert!(first.starts_with("$argon2id$"), "{first}");
        assert_ne!(first, second, "each password gets a fresh salt");
        assert!(!first.contains("correct horse battery"));
        assert!(!first.contains("battery"));
        assert_eq!(first.len(), second.len());
        assert!(verify_password(&first, "correct horse battery"));
        assert!(!verify_password(&first, "correct horse batterY"));
        assert!(!verify_password("not a hash", "correct horse battery"));
        assert!(hash_password("short").is_err());
    }

    #[test]
    fn new_accounts_need_unique_valid_names_and_a_hashed_password() {
        let mut store = UserStore::bootstrap_local();
        let owner_id = store.first_owner().unwrap().id.clone();
        store.set_password(&owner_id, "owner-pass-1").unwrap();
        assert!(store.find(&owner_id).unwrap().has_password());

        let user = store.add_user("Alex", Role::User, "alex-pass-1").unwrap();
        assert!(user.password_hash.starts_with("$argon2id$"));
        assert!(!user.password_hash.contains("alex-pass-1"));
        assert!(store.add_user("alex", Role::User, "another-pass").is_err());
        assert!(store.add_user("Al", Role::User, "another-pass").is_err());
        assert!(store
            .add_user("Bad Name", Role::User, "another-pass")
            .is_err());
        assert!(store.add_user("Sam", Role::User, "short").is_err());
        assert_eq!(store.len(), 2);
        assert!(store.authenticate("alex", "alex-pass-1").is_some());
        assert!(store.authenticate("alex", "wrong-password").is_none());
        assert!(store.authenticate("nobody", "alex-pass-1").is_none());
    }

    #[test]
    fn the_first_local_owner_opens_without_a_password() {
        let mut store = UserStore::default();
        let owner = account("u1", "Local", Role::Owner);
        store.users.push(owner);
        let signed_in = store.authenticate("local", "").unwrap();
        assert_eq!(signed_in.id, "u1");
        assert!(store.authenticate("local", "anything").is_none());

        store.set_password("u1", "first-real-pass").unwrap();
        assert!(store.authenticate("local", "").is_none());
        assert!(store.authenticate("local", "first-real-pass").is_some());
    }

    #[test]
    fn roles_follow_the_owner_admin_user_rules() {
        let owner = account("o", "Owner", Role::Owner);
        let admin = account("a", "Admin", Role::Admin);
        let user = account("u", "User", Role::User);
        let other_admin = account("a2", "Admin2", Role::Admin);

        assert!(can_create_role(&owner, Role::Owner));
        assert!(can_create_role(&owner, Role::Admin));
        assert!(can_create_role(&owner, Role::User));
        assert!(can_create_role(&admin, Role::User));
        assert!(!can_create_role(&admin, Role::Admin));
        assert!(!can_create_role(&admin, Role::Owner));
        assert!(!can_create_role(&user, Role::User));

        assert!(can_manage_user(&owner, &admin));
        assert!(can_manage_user(&owner, &user));
        assert!(!can_manage_user(&owner, &owner));
        assert!(can_manage_user(&admin, &user));
        assert!(!can_manage_user(&admin, &owner));
        assert!(!can_manage_user(&admin, &other_admin));
        assert!(!can_manage_user(&user, &user));
        assert!(can_change_roles(&owner));
        assert!(!can_change_roles(&admin));
        assert!(!can_change_roles(&user));
    }

    #[test]
    fn only_an_owner_changes_roles_and_the_last_owner_stays() {
        let mut store = UserStore::default();
        store.users.push(account("o", "Owner", Role::Owner));
        store.users.push(account("a", "Admin", Role::Admin));
        store.users.push(account("u", "User", Role::User));

        assert!(store.set_role("a", "u", Role::Admin).is_err());
        assert!(store.set_role("o", "o", Role::Admin).is_err());
        assert_eq!(store.set_role("o", "u", Role::Admin).unwrap(), Role::User);
        assert_eq!(store.find("u").unwrap().role, Role::Admin);
        let err = store.set_role("o", "o", Role::User).unwrap_err();
        assert!(err.contains("own role"));
        assert_eq!(store.owners(), 1);

        // An owner cannot demote themselves, even when another owner exists.
        // Another owner can change their role.
        store.users.push(account("o2", "Owner2", Role::Owner));
        assert!(store.set_role("o2", "o2", Role::User).is_err());
        assert_eq!(store.set_role("o2", "o", Role::Admin).unwrap(), Role::Owner);
        assert_eq!(store.owners(), 1);
        assert_eq!(store.set_role("o2", "o", Role::Owner).unwrap(), Role::Admin);
        assert_eq!(store.owners(), 2);
    }

    #[test]
    fn admins_remove_only_normal_users_and_owners_stay() {
        let mut store = UserStore::default();
        store.users.push(account("o", "Owner", Role::Owner));
        store.users.push(account("a", "Admin", Role::Admin));
        store.users.push(account("u", "User", Role::User));
        store.users.push(account("o2", "Owner2", Role::Owner));

        assert!(store.remove_user("a", "o").is_err());
        assert!(store.remove_user("a", "o2").is_err());
        assert!(store.remove_user("a", "a").is_err());
        let removed = store.remove_user("a", "u").unwrap();
        assert_eq!(removed.id, "u");
        assert!(store.find("u").is_none());
        store.remove_user("o", "o2").unwrap();
        assert_eq!(store.owners(), 1);
        // The remaining owner cannot be deleted, even by another owner if one
        // existed; here the owner tries to delete itself instead.
        assert!(store.remove_user("o", "o").is_err());
    }

    #[test]
    fn server_access_is_owner_or_shared_view_or_control() {
        let owner_account = account("o", "OwnerRole", Role::Owner);
        let server_owner = account("so", "ServerOwner", Role::User);
        let admin = account("a", "Admin", Role::Admin);
        let viewer = account("v", "Viewer", Role::User);
        let controller = account("c", "Controller", Role::User);
        let stranger = account("x", "Stranger", Role::User);
        let shares = vec![
            ServerShare {
                server_id: "s1".to_string(),
                user_id: "v".to_string(),
                access: ShareLevel::View,
            },
            ServerShare {
                server_id: "s1".to_string(),
                user_id: "c".to_string(),
                access: ShareLevel::Control,
            },
        ];

        assert_eq!(
            server_access(&owner_account, "s1", "so", &shares),
            ServerAccess::Owner
        );
        assert_eq!(
            server_access(&server_owner, "s1", "so", &shares),
            ServerAccess::Owner
        );
        assert_eq!(
            server_access(&admin, "s1", "so", &shares),
            ServerAccess::None
        );
        assert_eq!(
            server_access(&viewer, "s1", "so", &shares),
            ServerAccess::View
        );
        assert_eq!(
            server_access(&controller, "s1", "so", &shares),
            ServerAccess::Control
        );
        assert_eq!(
            server_access(&stranger, "s1", "so", &shares),
            ServerAccess::None
        );
        assert!(!ServerAccess::None.can_view());
        assert!(ServerAccess::View.can_view());
        assert!(!ServerAccess::View.can_control());
        assert!(ServerAccess::Control.can_control());
        assert!(!ServerAccess::Control.can_manage());
        assert!(ServerAccess::Owner.can_manage());
    }

    #[test]
    fn shares_can_be_added_changed_and_removed_without_duplicates() {
        let mut shares = Vec::new();
        assert_eq!(set_share(&mut shares, "s1", "u", ShareLevel::View), None);
        assert_eq!(
            set_share(&mut shares, "s1", "u", ShareLevel::Control),
            Some(ShareLevel::View)
        );
        assert_eq!(shares.len(), 1);
        assert_eq!(shares[0].access, ShareLevel::Control);
        assert_eq!(
            share_for(&shares, "s1", "u").unwrap().access,
            ShareLevel::Control
        );
        assert!(remove_share(&mut shares, "s1", "u"));
        assert!(!remove_share(&mut shares, "s1", "u"));
        assert!(shares.is_empty());

        let mut store = UserStore::default();
        store.users.push(account("u", "User", Role::User));
        shares.push(ServerShare {
            server_id: "gone".to_string(),
            user_id: "u".to_string(),
            access: ShareLevel::View,
        });
        shares.push(ServerShare {
            server_id: "s1".to_string(),
            user_id: "missing".to_string(),
            access: ShareLevel::View,
        });
        prune_shares(&mut shares, &store, &["s1".to_string()]);
        assert!(shares.is_empty());
    }

    #[test]
    fn accounts_can_be_renamed_by_themselves_or_by_their_managers() {
        let mut store = UserStore::default();
        store.users.push(account("o", "Owner", Role::Owner));
        store.users.push(account("a", "Admin", Role::Admin));
        store.users.push(account("u", "User", Role::User));
        store.users.push(account("a2", "Admin2", Role::Admin));

        assert_eq!(store.rename_user("u", "u", "Viewer").unwrap(), "Viewer");
        assert_eq!(store.find("u").unwrap().username, "Viewer");
        assert_eq!(store.find("u").unwrap().role, Role::User);

        assert_eq!(store.rename_user("a", "u", "Viewer2").unwrap(), "Viewer2");
        assert!(store.rename_user("a", "o", "Boss").is_err());
        assert!(store.rename_user("a", "a2", "Other").is_err());
        assert_eq!(store.rename_user("a", "a", "AdminOne").unwrap(), "AdminOne");
        assert_eq!(
            store.rename_user("o", "a2", "AdminTwo").unwrap(),
            "AdminTwo"
        );
        assert_eq!(
            store.rename_user("o", "o", "OwnerRenamed").unwrap(),
            "OwnerRenamed"
        );
        assert_eq!(store.find("o").unwrap().username, "OwnerRenamed");

        assert!(store.rename_user("u", "u", "ownerrenamed").is_err());
        assert!(store.rename_user("u", "u", "Bad Name").is_err());
        assert!(store.rename_user("u", "u", "ab").is_err());
        assert_eq!(store.rename_user("u", "u", "Viewer2").unwrap(), "Viewer2");
        assert!(store.rename_user("missing", "u", "Viewer3").is_err());
        assert!(store.rename_user("u", "missing", "Viewer3").is_err());
        assert_eq!(store.find("u").unwrap().username, "Viewer2");
    }

    #[test]
    fn admin_password_reset_requires_a_change_and_own_change_clears_it() {
        let mut store = UserStore::default();
        store.users.push(account("o", "Owner", Role::Owner));
        store.users.push(account("u", "User", Role::User));
        assert!(store.reset_password("o", "u", "reset-pass-1").is_ok());
        let user = store.find("u").unwrap();
        assert!(user.needs_password_change());
        assert!(store.authenticate("User", "reset-pass-1").is_some());
        assert!(store.reset_password("u", "o", "other-pass-1").is_err());
        store.set_password("u", "chosen-pass-1").unwrap();
        assert!(!store.find("u").unwrap().needs_password_change());
        assert!(store.authenticate("User", "chosen-pass-1").is_some());
        assert!(store.authenticate("User", "reset-pass-1").is_none());
    }

    #[test]
    fn last_enabled_owner_cannot_be_disabled() {
        let mut store = UserStore::default();
        store.users.push(account("o", "Owner", Role::Owner));
        store.users.push(account("o2", "Owner2", Role::Owner));
        store.users.push(account("u", "User", Role::User));
        let err = store.set_disabled("o", "o", true).unwrap_err();
        assert!(err.contains("own account"));
        assert!(store.set_disabled("o", "u", true).is_ok());
        assert!(store.authenticate("User", "").is_none());
        // With two owners, disabling one still leaves an enabled owner.
        assert!(store.set_disabled("o2", "o", true).is_ok());
        let err = store.set_disabled("o", "o2", true).unwrap_err();
        assert!(err.contains("own account") || err.contains("enabled owner"));
        assert_eq!(
            store
                .users
                .iter()
                .filter(|user| user.role == Role::Owner && user.is_enabled())
                .count(),
            1
        );
    }

    #[test]
    fn disabling_clears_desktop_cli_web_and_pending_state() {
        let dir = scratch("disable-sessions");
        let data = crate::panel::PanelData {
            session: Some("u".to_string()),
            cli_session: Some("u".to_string()),
            web_sessions: vec![crate::panel::WebSession {
                token_hash: "hash".to_string(),
                csrf_token: "csrf".to_string(),
                user_id: "u".to_string(),
                created_at: 1,
                expires_at: 999,
                ..Default::default()
            }],
            auto_login_tokens: vec![crate::panel::AutoLoginToken {
                token_hash: "auto".to_string(),
                user_id: "u".to_string(),
                created_at: 1,
                expires_at: 999,
            }],
            totp_pending: vec![crate::panel::PendingTotp {
                user_id: "u".to_string(),
                secret: "ABC".to_string(),
                created_at: 1,
            }],
            ..Default::default()
        };
        crate::panel::save_to(&dir, &data).unwrap();
        clear_account_sessions(&dir, "u");
        let loaded = crate::panel::load_from(&dir).unwrap();
        assert_eq!(loaded.session, None);
        assert_eq!(loaded.cli_session, None);
        assert!(loaded.web_sessions.is_empty());
        assert!(loaded.auto_login_tokens.is_empty());
        assert!(loaded.totp_pending.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn accounts_and_the_local_session_survive_a_round_trip() {
        let dir = scratch("roundtrip");
        let mut store = UserStore::default();
        store.users.push(account("o", "Owner", Role::Owner));
        store.set_password("o", "owner-pass-1").unwrap();
        store
            .add_user("Viewer", Role::User, "viewer-pass-1")
            .unwrap();
        store.save_to(&dir).unwrap();
        let loaded = UserStore::load_from(&dir).unwrap().unwrap();
        assert_eq!(loaded, store);
        let text = fs::read_to_string(crate::panel::PanelData::path_in(&dir)).unwrap();
        assert!(!text.contains("owner-pass-1"));
        assert!(!text.contains("viewer-pass-1"));

        save_session(&dir, "o").unwrap();
        assert_eq!(load_session(&dir).as_deref(), Some("o"));
        let session = fs::read_to_string(crate::panel::PanelData::path_in(&dir)).unwrap();
        assert!(session.contains("\"session\": \"o\""));
        clear_session(&dir);
        assert_eq!(load_session(&dir), None);
        assert!(UserStore::load_from(&dir).unwrap().is_some());
        let _ = fs::remove_dir_all(dir);
    }
}
