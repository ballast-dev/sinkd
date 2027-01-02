use std::path::PathBuf;

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from)
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map_or_else(|| home().join(".config"), PathBuf::from)
        .join("sinkd")
}

pub fn state_dir(app: &str) -> PathBuf {
    if let Some(path) = std::env::var_os("SINKD_STATE_DIR") {
        return PathBuf::from(path);
    }
    std::env::var_os("XDG_STATE_HOME")
        .map_or_else(|| home().join(".local/state"), PathBuf::from)
        .join(app)
}

pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from)
}

/// `::1` and `[::1]` both become `::1`.
pub fn bare_host(host: &str) -> &str {
    host.trim().trim_start_matches('[').trim_end_matches(']')
}

/// `host:port`, with brackets around an IPv6 address.
pub fn host_port(host: &str, port: u16) -> String {
    let host = bare_host(host);
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub fn expand(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        return home().join(rest);
    }
    if path == "~" {
        return home();
    }
    PathBuf::from(path)
}

pub fn user_name() -> String {
    std::env::var("USER").unwrap_or_else(|_| "user".to_string())
}

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return "host".to_string();
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

pub fn sanitize(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "x".to_string()
    } else {
        cleaned
    }
}

#[must_use]
pub fn anchor_id(path: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Hub folder name for a typed anchor path. `~/notes` becomes `notes`.
/// An absolute path becomes `abs/etc/something`.
#[must_use]
pub fn hub_name(typed: &str) -> String {
    let typed = typed.trim().trim_end_matches('/');
    if typed == "~" {
        return "home".into();
    }
    if let Some(rest) = typed.strip_prefix("~/") {
        return rest.to_string();
    }
    if let Some(rest) = typed.strip_prefix('/') {
        return format!("abs/{rest}");
    }
    typed.to_string()
}

/// `.`, `..` and doubled slashes resolved, so a client names a folder the hub accepts.
/// A `..` that climbs above `~` or a relative start is resolved from the real directory.
#[must_use]
pub fn clean_typed(typed: &str) -> String {
    let typed = typed.trim();
    let (prefix, rest) = if typed == "~" {
        ("~/", "")
    } else if let Some(rest) = typed.strip_prefix("~/") {
        ("~/", rest)
    } else if let Some(rest) = typed.strip_prefix('/') {
        ("/", rest)
    } else {
        ("", typed)
    };
    let mut parts = Vec::new();
    let mut climbs = false;
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => climbs |= parts.pop().is_none(),
            other => parts.push(other),
        }
    }
    let rootless = prefix != "/" && (climbs || (prefix.is_empty() && parts.is_empty()));
    if rootless {
        let path = expand(typed);
        let absolute = if path.is_absolute() {
            path
        } else {
            std::env::current_dir().map_or_else(|_| PathBuf::from("/"), |cwd| cwd.join(path))
        };
        if absolute.is_absolute() {
            return clean_typed(&absolute.to_string_lossy());
        }
    }
    let rest = parts.join("/");
    if prefix == "~/" && rest.is_empty() {
        return "~".into();
    }
    format!("{prefix}{rest}")
}

/// True for a `user/folder` key that stays inside that user's part of the hub.
#[must_use]
pub fn valid_anchor_key(key: &str) -> bool {
    key.contains('/')
        && !key.contains(['\\', '\0'])
        && key
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".." | ".sinkd"))
}

pub fn anchor_key(user: &str, typed: &str) -> Result<String, String> {
    let name = hub_name(typed);
    let key = format!("{}/{name}", sanitize(user));
    if user.is_empty() || user.contains(['/', '\\', '\0']) || !valid_anchor_key(&key) {
        return Err(format!("bad folder name {typed:?}"));
    }
    Ok(key)
}

pub fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    let mut file = std::fs::File::open("/dev/urandom").map_err(|e| e.to_string())?;
    std::io::Read::read_exact(&mut file, &mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

pub fn hex_decode(text: &str) -> Result<Vec<u8>, String> {
    if !text.len().is_multiple_of(2) {
        return Err("odd hex length".into());
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let hi = hex_val(bytes[i])?;
        let lo = hex_val(bytes[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Ok(out)
}

fn hex_val(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(format!("bad hex byte {byte}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchor_id_is_stable() {
        assert_eq!(anchor_id("/data/notes"), anchor_id("/data/notes"));
        assert_ne!(anchor_id("/data/notes"), anchor_id("/data/other"));
    }

    #[test]
    fn host_port_brackets_ipv6_only() {
        assert_eq!(host_port("127.0.0.1", 7447), "127.0.0.1:7447");
        assert_eq!(host_port("::", 7447), "[::]:7447");
        assert_eq!(host_port("[::1]", 7447), "[::1]:7447");
        assert_eq!(host_port("hub.local", 1), "hub.local:1");
    }

    #[test]
    fn hex_roundtrip() {
        let bytes = [0u8, 255, 16, 10];
        let text = hex_encode(&bytes);
        assert_eq!(hex_decode(&text).expect("decode"), bytes);
    }

    #[test]
    fn default_anchor_expands_under_the_login_home() {
        let expanded = expand("~/sinkd");
        assert_eq!(expanded, home().join("sinkd"));
        assert_ne!(expanded, PathBuf::from("/home/sinkd"));
    }
}
