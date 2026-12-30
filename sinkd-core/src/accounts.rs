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
    if user.is_empty() || user == "share" || user.len() > 32 {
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
    let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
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

/// Create the account when the name is free. An existing name needs the password.
pub fn admit_user(state: &Path, user: &str, password: &str) -> Result<String, String> {
    let user = normalize_user(user).ok_or_else(|| "bad username".to_string())?;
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
    let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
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
    use super::{admit_user, normalize_user};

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
    }
}
