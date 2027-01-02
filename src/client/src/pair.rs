//! Pairing with a hub: TLS pin, one-time code, and stored client bundle.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sinkd_core::{save_client_bundle, user_name};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::folders::ensure_default_anchor;

/// Fingerprint carried by a `sinkd://` link, if the hub put one there.
#[must_use]
pub fn pair_link_fingerprint(input: &str) -> Option<String> {
    let query = input.trim().strip_prefix("sinkd://")?.split_once('?')?.1;
    for part in query.split('&') {
        if let Some(value) = part.strip_prefix("fp=") {
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// `sinkd://host:7449?code=123456` or a plain host. An explicit `code` wins over the query.
pub fn parse_pair_target(
    input: &str,
    port: u16,
    code: Option<String>,
) -> Result<(String, u16, Option<String>), String> {
    let input = input.trim();
    let Some(rest) = input.strip_prefix("sinkd://") else {
        return Ok((input.to_string(), port, code));
    };
    let (addr, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut from_uri = None;
    for part in query.split('&') {
        if let Some(value) = part.strip_prefix("code=") {
            if !value.is_empty() {
                from_uri = Some(value.to_string());
            }
        }
    }
    let (host, uri_port) = split_host_port(addr)?;
    if host.is_empty() {
        return Err("pair link is missing a host".into());
    }
    Ok((host, uri_port.unwrap_or(port), code.or(from_uri)))
}

fn split_host_port(addr: &str) -> Result<(String, Option<u16>), String> {
    if let Some(rest) = addr.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| "pair link has a bad address".to_string())?;
        let port = tail
            .strip_prefix(':')
            .map(|text| {
                text.parse::<u16>()
                    .map_err(|_| "pair link has a bad port".to_string())
            })
            .transpose()?;
        return Ok((host.to_string(), port));
    }
    match addr.rsplit_once(':') {
        Some((host, text)) if !host.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) => {
            let port = text
                .parse::<u16>()
                .map_err(|_| "pair link has a bad port".to_string())?;
            Ok((host.to_string(), Some(port)))
        }
        _ => Ok((addr.to_string(), None)),
    }
}

pub struct PairRequest {
    pub code: Option<String>,
    pub user: Option<String>,
    pub password: Option<String>,
    pub fingerprint: Option<String>,
    /// When this login is already paired as someone else, continue without asking.
    pub switch_user: bool,
    /// Read the one-time code from this file instead of the request or the terminal.
    pub code_file: Option<PathBuf>,
    /// Administrator name, when the caller already knows it. Checked before connecting.
    pub reserved: Option<String>,
}

pub async fn pair(state: &Path, host: &str, port: u16, code: Option<String>) -> Result<(), String> {
    pair_with(
        state,
        host,
        port,
        PairRequest {
            code,
            user: None,
            password: None,
            fingerprint: None,
            switch_user: false,
            code_file: None,
            reserved: None,
        },
        None,
    )
    .await
    .map(|_| ())
}

pub async fn pair_with(
    state: &Path,
    host: &str,
    port: u16,
    req: PairRequest,
    config: Option<&Path>,
) -> Result<String, String> {
    let user = req
        .user
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(user_name);
    if let Some(reserved) = req.reserved.as_deref() {
        if user.trim().eq_ignore_ascii_case(reserved.trim()) && !reserved.trim().is_empty() {
            return Err(format!(
                "{} is reserved for the hub. Choose another name.",
                reserved.trim().to_ascii_lowercase()
            ));
        }
    }
    let password = match req
        .password
        .or_else(|| std::env::var("SINKD_PASSWORD").ok())
    {
        Some(password) if !password.is_empty() => password,
        _ if std::io::IsTerminal::is_terminal(&std::io::stdin()) => read_secret("password: ")?,
        _ => return Err("set SINKD_PASSWORD".into()),
    };
    confirm_switch(state, &user, req.switch_user)?;
    let tcp = TcpStream::connect((host, port))
        .await
        .map_err(|e| format!("pair {host}:{port}: {e}"))?;
    let mut sock = pair_tls(tcp, req.fingerprint.as_deref()).await?;
    write_frame(&mut sock, user.as_bytes()).await?;
    let ready = read_frame(&mut sock).await?;
    if ready != b"ready" {
        let message = String::from_utf8_lossy(&ready);
        return Err(if message.is_empty() || ready == b"no" {
            "server did not accept a pair".into()
        } else {
            message.into_owned()
        });
    }
    let code = if let Some(path) = req.code_file.as_deref() {
        read_code_file(path)?
    } else if let Some(code) = req.code {
        code
    } else {
        eprint!("code from the server: ");
        read_line()?
    };
    write_frame(&mut sock, code.trim().as_bytes()).await?;
    write_frame(&mut sock, password.as_bytes()).await?;
    let old_id = sinkd_core::read_owned_to_string(&state.join("id")).unwrap_or_default();
    let old_secret = sinkd_core::read_owned(&state.join("secret")).unwrap_or_default();
    write_frame(&mut sock, old_id.trim().as_bytes()).await?;
    write_frame(&mut sock, &old_secret).await?;
    let status = read_frame(&mut sock).await?;
    if status != b"ok" {
        let message = String::from_utf8_lossy(&status);
        return Err(if message.is_empty() || status == b"no" {
            "pair code rejected".into()
        } else {
            message.into_owned()
        });
    }
    let client_id = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let server_id = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let ca = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let cert = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let key = String::from_utf8(read_frame(&mut sock).await?).map_err(|e| e.to_string())?;
    let secret_bytes = read_frame(&mut sock).await?;
    let secret: [u8; 32] = secret_bytes
        .try_into()
        .map_err(|_| "server secret was not 32 bytes".to_string())?;
    std::fs::create_dir_all(state).map_err(|e| e.to_string())?;
    sinkd_core::atomic_write(
        &state.join("id"),
        format!("{}\n", client_id.trim()).as_bytes(),
    )?;
    sinkd_core::atomic_write(&state.join("user"), format!("{}\n", user.trim()).as_bytes())?;
    save_client_bundle(state, server_id.trim(), host, &ca, &cert, &key, &secret)?;
    ensure_default_anchor(config)?;
    log::info!("paired with {host} ({})", server_id.trim());
    Ok(code)
}

fn read_code_file(path: &Path) -> Result<String, String> {
    for _ in 0..40 {
        if let Ok(text) = std::fs::read_to_string(path) {
            let code: String = text.chars().filter(char::is_ascii_digit).take(6).collect();
            if code.len() == 6 {
                return Ok(code);
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err("hub did not publish a pair code".into())
}

/// Read the hub certificate fingerprint. Does not start a pair or use a code.
pub async fn hub_fingerprint(host: &str, port: u16) -> Result<String, String> {
    let tcp = TcpStream::connect((host, port))
        .await
        .map_err(|e| format!("pair {host}:{port}: {e}"))?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(Pin {
            seen: std::sync::Arc::clone(&seen),
        }))
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
    let name = rustls::pki_types::ServerName::try_from("sinkd-server")
        .map_err(|e| e.to_string())?
        .to_owned();
    let _sock = connector
        .connect(name, tcp)
        .await
        .map_err(|e| format!("pair tls: {e}"))?;
    let got = seen
        .lock()
        .map_err(|_| "fingerprint lock".to_string())?
        .clone();
    if got.is_empty() {
        Err("hub did not send a fingerprint".into())
    } else {
        Ok(got)
    }
}

fn confirm_switch(state: &Path, user: &str, allowed: bool) -> Result<(), String> {
    let Ok(previous) = sinkd_core::read_owned_to_string(&state.join("user")) else {
        return Ok(());
    };
    let previous = previous.trim();
    if previous.is_empty() || previous == user.trim().to_ascii_lowercase() {
        return Ok(());
    }
    if allowed || std::env::var_os("SINKD_PAIR_YES").is_some() {
        return Ok(());
    }
    eprintln!(
        "this login is paired as {}; pairing as {} will sync its folders to that account",
        sinkd_core::printable(previous),
        sinkd_core::printable(user)
    );
    eprint!("continue? [y/N] ");
    let answer = read_line()?;
    if answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes") {
        Ok(())
    } else {
        Err("pair cancelled".into())
    }
}

fn read_line() -> Result<String, String> {
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line.trim().to_string())
}

fn read_secret(prompt: &str) -> Result<String, String> {
    eprint!("{prompt}");
    let _ = std::io::Write::flush(&mut std::io::stderr());
    let fd = libc::STDIN_FILENO;
    let mut term = unsafe {
        let mut term = std::mem::zeroed::<libc::termios>();
        if libc::tcgetattr(fd, &raw mut term) != 0 {
            return read_line();
        }
        term
    };
    let original = term;
    term.c_lflag &= !libc::ECHO;
    unsafe {
        libc::tcsetattr(fd, libc::TCSANOW, &raw const term);
    }
    let line = read_line();
    unsafe {
        libc::tcsetattr(fd, libc::TCSANOW, &raw const original);
    }
    eprintln!();
    line
}

async fn pair_tls(
    tcp: TcpStream,
    fingerprint: Option<&str>,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(Pin {
            seen: std::sync::Arc::clone(&seen),
        }))
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
    let name = rustls::pki_types::ServerName::try_from("sinkd-server")
        .map_err(|e| e.to_string())?
        .to_owned();
    let sock = connector
        .connect(name, tcp)
        .await
        .map_err(|e| format!("pair tls: {e}"))?;
    let got = seen
        .lock()
        .map_err(|_| "fingerprint lock".to_string())?
        .clone();
    let want = fingerprint
        .map(|text| {
            text.chars()
                .filter(char::is_ascii_hexdigit)
                .collect::<String>()
        })
        .filter(|text| !text.is_empty());
    if let Some(want) = want {
        if !got.eq_ignore_ascii_case(&want) {
            return Err("hub fingerprint does not match".into());
        }
    } else if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        eprintln!("hub fingerprint {got}");
        eprint!("trust this hub? [y/N] ");
        let answer = read_line()?;
        if !(answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes")) {
            return Err("pair cancelled".into());
        }
    } else {
        return Err("pass --fingerprint".into());
    }
    Ok(sock)
}

#[derive(Debug)]
struct Pin {
    seen: std::sync::Arc<std::sync::Mutex<String>>,
}

impl rustls::client::danger::ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let fp = sinkd_core::fingerprint_sha256(end_entity.as_ref());
        if let Ok(mut seen) = self.seen.lock() {
            *seen = fp;
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub(crate) async fn read_frame<S>(sock: &mut S) -> Result<Vec<u8>, String>
where
    S: tokio::io::AsyncRead + Unpin,
{
    let mut len_buf = [0u8; 4];
    timeout(Duration::from_secs(60), sock.read_exact(&mut len_buf))
        .await
        .map_err(|_| "pair timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let len = usize::try_from(u32::from_be_bytes(len_buf)).map_err(|_| "bad frame".to_string())?;
    if len > 1_000_000 {
        return Err("pair frame too large".into());
    }
    let mut buf = vec![0u8; len];
    timeout(Duration::from_secs(60), sock.read_exact(&mut buf))
        .await
        .map_err(|_| "pair timed out".to_string())?
        .map_err(|e| e.to_string())?;
    Ok(buf)
}

pub(crate) async fn write_frame<S>(sock: &mut S, bytes: &[u8]) -> Result<(), String>
where
    S: tokio::io::AsyncWrite + Unpin,
{
    let len = u32::try_from(bytes.len()).map_err(|_| "frame too large".to_string())?;
    sock.write_all(&len.to_be_bytes())
        .await
        .map_err(|e| e.to_string())?;
    sock.write_all(bytes).await.map_err(|e| e.to_string())?;
    Ok(())
}
