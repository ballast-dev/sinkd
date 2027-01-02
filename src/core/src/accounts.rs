//! Hub accounts and paired devices. Replaces the old `peers` file.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::rootfs::read_owned_to_string;
use crate::paths::{hex_decode, hex_encode, random_bytes};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct AccountStore {
    #[serde(default)]
    format: u32,
    #[serde(default)]
    accounts: Vec<Account>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Account {
    user: String,
    hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct DeviceStore {
    #[serde(default)]
    format: u32,
    #[serde(default)]
    devices: Vec<Device>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub user: String,
    pub secret: String,
    #[serde(default)]
    pub host: String,
}

static TURN: Mutex<()> = Mutex::new(());

#[must_use]
pub fn normalize_user(name: &str) -> Option<String> {
    let user = name.trim().to_ascii_lowercase();
    // The name is also the user's directory on the hub.
    if matches!(user.as_str(), "" | "." | ".." | ".sinkd" | "share") || user.len() > 32 {
        return None;
    }
    if !user
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-' || c == '_')
    {
        return None;
    }
    Some(user)
}

pub fn fingerprint_sha256(cert_der: &[u8]) -> String {
    hex_encode(&Sha256::digest(cert_der))
}

pub fn accounts_path(state: &Path) -> PathBuf {
    state.join("accounts.toml")
}

pub fn devices_path(state: &Path) -> PathBuf {
    state.join("devices.toml")
}

pub fn load_devices(state: &Path) -> Result<HashMap<String, Device>, String> {
    let path = devices_path(state);
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let text = read_owned_to_string(&path).map_err(|e| e.to_string())?;
    let store: DeviceStore = toml::from_str(&text).map_err(|e| e.to_string())?;
    Ok(store
        .devices
        .into_iter()
        .map(|device| (device.id.clone(), device))
        .collect())
}

pub fn device_secret(device: &Device) -> Result<[u8; 32], String> {
    let bytes = hex_decode(&device.secret)?;
    bytes
        .try_into()
        .map_err(|_| "device secret must be 32 bytes".to_string())
}

pub fn admin_path(state: &Path) -> PathBuf {
    state.join("admin")
}

pub fn admin_user_path(state: &Path) -> PathBuf {
    state.join("admin_user")
}

/// Administrator username, once one has been chosen.
#[must_use]
pub fn admin_user(state: &Path) -> Option<String> {
    let text = read_owned_to_string(&admin_user_path(state)).ok()?;
    let user = text.trim().to_ascii_lowercase();
    if user.is_empty() {
        None
    } else {
        Some(user)
    }
}

#[must_use]
pub fn admin_password_set(state: &Path) -> bool {
    admin_path(state).exists()
}

/// True when this hub still needs the first-visit administrator form.
#[must_use]
pub fn admin_needs_setup(state: &Path) -> bool {
    !admin_password_set(state)
}

/// Password is set, but the administrator has not chosen a username yet.
#[must_use]
pub fn admin_needs_claim(state: &Path) -> bool {
    admin_password_set(state) && admin_user(state).is_none()
}

pub fn admin_matches(state: &Path, password: &str) -> bool {
    let Ok(stored) = read_owned_to_string(&admin_path(state)) else {
        return false;
    };
    verify(stored.trim(), password)
}

pub fn account_exists(state: &Path, user: &str) -> bool {
    let Some(user) = normalize_user(user) else {
        return false;
    };
    read_accounts(state)
        .is_ok_and(|store| store.accounts.iter().any(|account| account.user == user))
}

/// Check a paired user's password. Does not create an account.
pub fn user_matches(state: &Path, user: &str, password: &str) -> bool {
    let Some(user) = normalize_user(user) else {
        return false;
    };
    let Ok(store) = read_accounts(state) else {
        return false;
    };
    store
        .accounts
        .iter()
        .find(|account| account.user == user)
        .is_some_and(|account| verify(&account.hash, password))
}

fn reserved_message(user: &str) -> String {
    format!("{user} is reserved for the hub. Choose another name.")
}

/// Create the administrator. The name must be free, and no administrator may exist yet.
pub fn create_admin(state: &Path, user: &str, password: &str) -> Result<String, String> {
    if !admin_needs_setup(state) {
        return Err("administrator already set".into());
    }
    let user = normalize_user(user).ok_or_else(|| "bad username".to_string())?;
    if password.len() < 8 {
        return Err("password must be at least 8 characters".into());
    }
    if account_exists(state, &user) {
        return Err("that name is already used by a paired computer. Choose another name.".into());
    }
    store_admin_password(state, password)?;
    write_admin_user(state, &user)?;
    Ok(user)
}

/// Keep the existing administrator password and record the username.
pub fn claim_admin(state: &Path, password: &str, user: &str) -> Result<String, String> {
    if !admin_needs_claim(state) {
        return Err("administrator username already set".into());
    }
    if !admin_matches(state, password) {
        return Err("wrong password".into());
    }
    let user = normalize_user(user).ok_or_else(|| "bad username".to_string())?;
    if account_exists(state, &user) {
        return Err("that name is already used by a paired computer. Choose another name.".into());
    }
    write_admin_user(state, &user)?;
    Ok(user)
}

pub fn store_admin_password(state: &Path, password: &str) -> Result<(), String> {
    if password.len() < 8 {
        return Err("password must be at least 8 characters".into());
    }
    let hash = hash_password(password)?;
    write_private(&admin_path(state), hash.as_bytes())
}

fn write_admin_user(state: &Path, user: &str) -> Result<(), String> {
    write_private(&admin_user_path(state), format!("{user}\n").as_bytes())
}

/// Create the account when the name is free. An existing name needs the password.
pub fn admit_user(state: &Path, user: &str, password: &str) -> Result<String, String> {
    let user = normalize_user(user).ok_or_else(|| "bad username".to_string())?;
    if admin_user(state).as_deref() == Some(user.as_str()) {
        return Err(reserved_message(&user));
    }
    if password.len() < 8 {
        return Err("password must be at least 8 characters".into());
    }
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let mut store = read_accounts(state)?;
    if let Some(account) = store.accounts.iter().find(|account| account.user == user) {
        if verify(&account.hash, password) {
            return Ok(user);
        }
        return Err("name is taken".into());
    }
    store.format = 1;
    store.accounts.push(Account {
        user: user.clone(),
        hash: hash_password(password)?,
    });
    write_accounts(state, &store)?;
    Ok(user)
}

pub fn set_password(state: &Path, user: &str, password: &str) -> Result<(), String> {
    let user = normalize_user(user).ok_or_else(|| "bad username".to_string())?;
    if password.len() < 8 {
        return Err("password must be at least 8 characters".into());
    }
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let mut store = read_accounts(state)?;
    let Some(account) = store
        .accounts
        .iter_mut()
        .find(|account| account.user == user)
    else {
        return Err("no such user".into());
    };
    account.hash = hash_password(password)?;
    store.format = 1;
    write_accounts(state, &store)
}

pub fn issue_device(
    state: &Path,
    user: &str,
    host: &str,
    retire: Option<(&str, &[u8; 32])>,
) -> Result<(String, [u8; 32]), String> {
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let mut devices = load_devices(state)?;
    if let Some((old_id, old_secret)) = retire {
        if let Some(old) = devices.get(old_id) {
            if device_secret(old).ok().as_ref() == Some(old_secret) {
                devices.remove(old_id);
            }
        }
    }
    let id = hex_encode(&random_bytes::<16>()?);
    let secret = random_bytes::<32>()?;
    devices.insert(
        id.clone(),
        Device {
            id: id.clone(),
            user: user.to_string(),
            secret: hex_encode(&secret),
            host: host.to_string(),
        },
    );
    write_devices(state, &devices)?;
    Ok((id, secret))
}

pub fn remember_device_host(state: &Path, id: &str, host: &str) -> Result<(), String> {
    if host.is_empty() {
        return Ok(());
    }
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let mut devices = load_devices(state)?;
    let Some(device) = devices.get_mut(id) else {
        return Ok(());
    };
    if device.host == host {
        return Ok(());
    }
    device.host = host.to_string();
    write_devices(state, &devices)
}

pub fn remove_device(state: &Path, id: &str) -> Result<(), String> {
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let mut devices = load_devices(state)?;
    devices.remove(id);
    write_devices(state, &devices)
}

fn read_accounts(state: &Path) -> Result<AccountStore, String> {
    let path = accounts_path(state);
    if !path.exists() {
        return Ok(AccountStore {
            format: 1,
            accounts: Vec::new(),
        });
    }
    let text = read_owned_to_string(&path).map_err(|e| e.to_string())?;
    toml::from_str(&text).map_err(|e| e.to_string())
}

fn write_accounts(state: &Path, store: &AccountStore) -> Result<(), String> {
    let text = toml::to_string_pretty(store).map_err(|e| e.to_string())?;
    write_private(&accounts_path(state), text.as_bytes())
}

fn write_devices(state: &Path, devices: &HashMap<String, Device>) -> Result<(), String> {
    let mut list: Vec<Device> = devices.values().cloned().collect();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    let store = DeviceStore {
        format: 1,
        devices: list,
    };
    let text = toml::to_string_pretty(&store).map_err(|e| e.to_string())?;
    write_private(&devices_path(state), text.as_bytes())
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    use std::io::Write;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn hash_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut argon2::password_hash::rand_core::OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| e.to_string())
}

fn verify(hash: &str, password: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::{
        account_exists, admin_needs_claim, admin_needs_setup, admit_user, claim_admin,
        create_admin, normalize_user, store_admin_password, user_matches,
    };

    #[test]
    fn names_and_taken_accounts() {
        assert_eq!(normalize_user("Tony").as_deref(), Some("tony"));
        assert!(normalize_user("share").is_none());
        let dir = tempfile::tempdir().unwrap();
        admit_user(dir.path(), "tony", "password1").unwrap();
        assert!(admit_user(dir.path(), "tony", "password1").is_ok());
        assert_eq!(
            admit_user(dir.path(), "tony", "wrong-password").unwrap_err(),
            "name is taken"
        );
        assert!(user_matches(dir.path(), "tony", "password1"));
        assert!(!user_matches(dir.path(), "tony", "wrong-password"));
        assert!(!user_matches(dir.path(), "missing", "password1"));
        assert!(!account_exists(dir.path(), "missing"));
    }

    #[test]
    fn names_that_are_not_folders_are_refused() {
        for name in [".", "..", ".sinkd"] {
            assert!(normalize_user(name).is_none(), "{name}");
        }
    }

    #[test]
    fn administrator_name_is_reserved_after_setup() {
        let dir = tempfile::tempdir().unwrap();
        assert!(admin_needs_setup(dir.path()));
        admit_user(dir.path(), "tony", "password1").unwrap();
        assert_eq!(
            create_admin(dir.path(), "Tony", "password1").unwrap_err(),
            "that name is already used by a paired computer. Choose another name."
        );
        assert_eq!(create_admin(dir.path(), "Pat", "password1").unwrap(), "pat");
        assert!(!admin_needs_setup(dir.path()));
        assert!(!admin_needs_claim(dir.path()));
        assert_eq!(
            admit_user(dir.path(), "PAT", "password1").unwrap_err(),
            "pat is reserved for the hub. Choose another name."
        );
        assert!(admit_user(dir.path(), "tony", "password1").is_ok());
    }

    #[test]
    fn password_only_admin_can_claim_a_username() {
        let dir = tempfile::tempdir().unwrap();
        store_admin_password(dir.path(), "password1").unwrap();
        assert!(admin_needs_claim(dir.path()));
        assert_eq!(
            claim_admin(dir.path(), "wrong-password", "pat").unwrap_err(),
            "wrong password"
        );
        assert_eq!(claim_admin(dir.path(), "password1", "pat").unwrap(), "pat");
        assert!(!admin_needs_claim(dir.path()));
    }
}
