//! Linux Secret Service storage with a private-file fallback.
//!
//! On Linux the Discord bot token and the playit.gg account secret are kept in
//! the freedesktop Secret Service (GNOME Keyring, KWallet or another keyring
//! provider). When no Secret Service is available, Crafthost falls back to an
//! owner-only 0600 file and reports that fallback through [`SecretLocation`]
//! so the app can tell the user once. Windows DPAPI, the Android Keystore
//! vault and other platforms keep their existing file storage.

#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::Path;

/// Where a saved secret is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretLocation {
    /// The Linux desktop keyring through the freedesktop Secret Service.
    Keyring,
    /// The 0600 file because the Linux Secret Service was not available.
    FileFallback,
    /// Windows DPAPI or the Android Keystore vault.
    PlatformStore,
    /// A plain private file on a platform without a platform secret store.
    PrivateFile,
}

/// Message shown once when Linux has to use the private file.
pub const LINUX_FALLBACK_NOTICE: &str = "The Linux Secret Service is not available on this computer. Crafthost keeps saved passwords in a private file that only you can read. Start or install a keyring such as GNOME Keyring or KWallet to use the system keyring.";

impl SecretLocation {
    /// A one-time user notice for the private-file fallback, if this location
    /// needs one.
    pub fn fallback_notice(self) -> Option<&'static str> {
        (self == Self::FileFallback).then_some(LINUX_FALLBACK_NOTICE)
    }
}

/// A loaded secret together with the store it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedSecret {
    pub value: String,
    pub location: SecretLocation,
}

/// Minimal keyring backend so the fallback path can be tested without a
/// running desktop keyring.
pub trait SecretKeyring {
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    fn set(&self, key: &str, secret: &str) -> Result<(), String>;
    fn delete(&self, key: &str) -> Result<(), String>;
}

/// The Linux Secret Service keyring. Each method opens a short session-bus
/// connection and uses the default collection.
#[cfg(target_os = "linux")]
pub struct LinuxKeyring;

#[cfg(target_os = "linux")]
impl LinuxKeyring {
    const SERVICE: &'static str = "crafthost";

    fn connect() -> Result<secret_service::blocking::SecretService<'static>, String> {
        // Unit tests and headless test runs must never touch a real desktop
        // keyring. The production app does not set this variable.
        if cfg!(test) || std::env::var_os("CRAFTHOST_NO_SECRET_SERVICE").is_some() {
            return Err("the Linux Secret Service is disabled for this test".to_string());
        }
        secret_service::blocking::SecretService::connect(secret_service::EncryptionType::Dh)
            .map_err(|error| format!("Linux Secret Service is not available: {error}"))
    }

    fn attributes<'a>(key: &'a str) -> HashMap<&'a str, &'a str> {
        HashMap::from([("service", Self::SERVICE), ("key", key)])
    }
}

#[cfg(target_os = "linux")]
impl SecretKeyring for LinuxKeyring {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        let service = Self::connect()?;
        let items = service
            .search_items(Self::attributes(key))
            .map_err(|error| format!("Linux Secret Service lookup failed: {error}"))?;
        let item = match items.unlocked.first() {
            Some(item) => item,
            None => match items.locked.first() {
                Some(item) => {
                    item.unlock()
                        .map_err(|error| format!("Linux Secret Service unlock failed: {error}"))?;
                    item
                }
                None => return Ok(None),
            },
        };
        let bytes = item
            .get_secret()
            .map_err(|error| format!("Linux Secret Service read failed: {error}"))?;
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| "the secret in the Linux Secret Service is not valid UTF-8".to_string())
    }

    fn set(&self, key: &str, secret: &str) -> Result<(), String> {
        let service = Self::connect()?;
        let collection = service
            .get_default_collection()
            .map_err(|error| format!("Linux Secret Service default collection failed: {error}"))?;
        collection
            .create_item(
                &format!("Crafthost {key}"),
                Self::attributes(key),
                secret.as_bytes(),
                true,
                "text/plain",
            )
            .map(|_| ())
            .map_err(|error| format!("Linux Secret Service save failed: {error}"))
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        let service = Self::connect()?;
        let items = service
            .search_items(Self::attributes(key))
            .map_err(|error| format!("Linux Secret Service lookup failed: {error}"))?;
        for item in items.unlocked.iter().chain(items.locked.iter()) {
            item.delete()
                .map_err(|error| format!("Linux Secret Service delete failed: {error}"))?;
        }
        Ok(())
    }
}

/// Saves a secret in the Linux keyring, or in `file` with mode 0600 when the
/// keyring is unavailable. A successful keyring save removes an old fallback
/// file so no plaintext copy stays behind.
pub fn save_with_keyring(
    file: &Path,
    key: &str,
    secret: &str,
    keyring: &dyn SecretKeyring,
) -> Result<SecretLocation, String> {
    match keyring.set(key, secret) {
        Ok(()) => {
            remove_file_if_present(file)?;
            Ok(SecretLocation::Keyring)
        }
        Err(_) => {
            write_private_file(file, secret.as_bytes())?;
            Ok(SecretLocation::FileFallback)
        }
    }
}

/// Loads a secret from the Linux keyring. When the keyring is unavailable it
/// reads the private fallback file. An old fallback file moves into the
/// keyring automatically once the Secret Service works.
pub fn load_with_keyring(
    file: &Path,
    key: &str,
    keyring: &dyn SecretKeyring,
) -> Result<Option<LoadedSecret>, String> {
    match keyring.get(key) {
        Ok(Some(value)) => Ok(Some(LoadedSecret {
            value,
            location: SecretLocation::Keyring,
        })),
        Ok(None) => match read_private_file(file)? {
            Some(value) => match keyring.set(key, &value) {
                Ok(()) => {
                    remove_file_if_present(file)?;
                    Ok(Some(LoadedSecret {
                        value,
                        location: SecretLocation::Keyring,
                    }))
                }
                Err(_) => Ok(Some(LoadedSecret {
                    value,
                    location: SecretLocation::FileFallback,
                })),
            },
            None => Ok(None),
        },
        Err(_) => Ok(read_private_file(file)?.map(|value| LoadedSecret {
            value,
            location: SecretLocation::FileFallback,
        })),
    }
}

/// Removes a secret from both the keyring and the fallback file. A missing
/// keyring or item is not an error; a failed file removal is reported.
pub fn clear_with_keyring(
    file: &Path,
    key: &str,
    keyring: &dyn SecretKeyring,
) -> Result<(), String> {
    let _ = keyring.delete(key);
    remove_file_if_present(file)
}

fn remove_file_if_present(file: &Path) -> Result<(), String> {
    match fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("Could not remove the saved secret: {error}")),
    }
}

/// Writes a secret file atomically and owner-only. On Unix the temporary file
/// is created with mode 0600 before any byte is written.
pub fn write_private_file(file: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create the secret folder: {error}"))?;
    }
    let temp = file.with_extension("tmp");
    #[cfg(unix)]
    let mut handle = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temp)
            .map_err(|error| format!("Could not save the secret file: {error}"))?
    };
    #[cfg(not(unix))]
    let mut handle = fs::File::create(&temp)
        .map_err(|error| format!("Could not save the secret file: {error}"))?;
    handle
        .write_all(bytes)
        .map_err(|error| format!("Could not save the secret file: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&temp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&temp, file).map_err(|error| format!("Could not save the secret file: {error}"))
}

fn read_private_file(file: &Path) -> Result<Option<String>, String> {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "Could not read the saved secret at {}: {error}",
                file.display()
            ))
        }
    };
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| "the saved secret is not valid UTF-8".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Mutex;

    struct MockKeyring {
        available: bool,
        values: Mutex<HashMap<String, String>>,
    }

    impl MockKeyring {
        fn available() -> Self {
            Self {
                available: true,
                values: Mutex::new(HashMap::new()),
            }
        }

        fn unavailable() -> Self {
            Self {
                available: false,
                values: Mutex::new(HashMap::new()),
            }
        }

        fn contains(&self, key: &str) -> bool {
            self.values
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(key)
        }
    }

    impl SecretKeyring for MockKeyring {
        fn get(&self, key: &str) -> Result<Option<String>, String> {
            if !self.available {
                return Err("no secret service".to_string());
            }
            Ok(self
                .values
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(key)
                .cloned())
        }

        fn set(&self, key: &str, secret: &str) -> Result<(), String> {
            if !self.available {
                return Err("no secret service".to_string());
            }
            self.values
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key.to_string(), secret.to_string());
            Ok(())
        }

        fn delete(&self, key: &str) -> Result<(), String> {
            if !self.available {
                return Err("no secret service".to_string());
            }
            self.values
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(key);
            Ok(())
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-secret-store-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn keyring_stores_the_secret_without_a_file() {
        let dir = scratch("keyring");
        let file = dir.join("secrets").join("discord_token");
        let keyring = MockKeyring::available();
        let secret = "fake-test-token.for-crafthost-tests.0123456789";
        assert_eq!(
            save_with_keyring(&file, "discord-token", secret, &keyring).unwrap(),
            SecretLocation::Keyring
        );
        assert!(keyring.contains("discord-token"));
        assert!(!file.exists(), "the keyring path must not write a file");
        let loaded = load_with_keyring(&file, "discord-token", &keyring)
            .unwrap()
            .expect("saved secret");
        assert_eq!(loaded.value, secret);
        assert_eq!(loaded.location, SecretLocation::Keyring);
        assert_eq!(SecretLocation::Keyring.fallback_notice(), None);
        clear_with_keyring(&file, "discord-token", &keyring).unwrap();
        assert!(!keyring.contains("discord-token"));
        assert_eq!(
            load_with_keyring(&file, "discord-token", &keyring).unwrap(),
            None
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_secret_service_falls_back_to_a_private_file_and_reports_it() {
        let dir = scratch("fallback");
        let file = dir.join("secrets").join("discord_token");
        let keyring = MockKeyring::unavailable();
        let secret = "fake-test-token.for-crafthost-tests.0123456789";
        let location = save_with_keyring(&file, "discord-token", secret, &keyring).unwrap();
        assert_eq!(location, SecretLocation::FileFallback);
        assert_eq!(fs::read(&file).unwrap(), secret.as_bytes());
        let notice = location
            .fallback_notice()
            .expect("the fallback must return a user notice");
        assert!(notice.contains("Secret Service"), "{notice}");
        assert!(notice.contains("private file"), "{notice}");
        assert!(
            !notice.contains(secret),
            "the notice must never expose a token"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "the fallback file must stay owner-only");
        }
        let loaded = load_with_keyring(&file, "discord-token", &keyring)
            .unwrap()
            .expect("fallback secret");
        assert_eq!(loaded.value, secret);
        assert_eq!(loaded.location, SecretLocation::FileFallback);
        clear_with_keyring(&file, "discord-token", &keyring).unwrap();
        assert!(!file.exists());
        assert_eq!(
            load_with_keyring(&file, "discord-token", &keyring).unwrap(),
            None
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_fallback_file_moves_into_the_keyring_when_it_becomes_available() {
        let dir = scratch("migrate");
        let file = dir.join("secrets").join("discord_token");
        let keyring = MockKeyring::unavailable();
        let secret = "fake-test-token.for-crafthost-tests.0123456789";
        assert_eq!(
            save_with_keyring(&file, "discord-token", secret, &keyring).unwrap(),
            SecretLocation::FileFallback
        );
        assert!(file.exists());
        let working = MockKeyring::available();
        let loaded = load_with_keyring(&file, "discord-token", &working)
            .unwrap()
            .expect("migrated secret");
        assert_eq!(loaded.value, secret);
        assert_eq!(loaded.location, SecretLocation::Keyring);
        assert!(
            !file.exists(),
            "the plaintext fallback file must disappear after the move"
        );
        assert!(working.contains("discord-token"));
        // A keyring save also removes a stale fallback file.
        write_private_file(&file, b"old").unwrap();
        assert_eq!(
            save_with_keyring(&file, "discord-token", secret, &working).unwrap(),
            SecretLocation::Keyring
        );
        assert!(!file.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
