use std::path::Path;

use crate::host_port;

pub enum Role<'a> {
    Server { bind: &'a str, port: u16 },
    Client { host: &'a str, port: u16 },
}

fn esc(path: &Path) -> String {
    path.display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

pub async fn open_session(
    ca_pem: &Path,
    cert_pem: &Path,
    key_pem: &Path,
    role: Role<'_>,
) -> Result<zenoh::Session, String> {
    for path in [ca_pem, cert_pem, key_pem] {
        crate::check_owned_links(path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let ca = esc(ca_pem);
    let cert = esc(cert_pem);
    let key = esc(key_pem);
    let (mode, listen, connect, tls_identity, limits, acl) = match role {
        Role::Server { bind, port } => (
            "router".to_string(),
            format!("[\"tls/{}\"]", host_port(bind, port)),
            "[]".to_string(),
            format!("listen_private_key: \"{key}\", listen_certificate: \"{cert}\","),
            // Twice `sinkd_proto::MAX_REQUEST`, so the hub can still say why it refused one.
            "rx: { max_message_size: 268435456 },",
            // Only the hub may answer queries or publish heads. Paired devices
            // share this network, so a client certificate must not be enough
            // to pose as the hub. Devices may receive those puts; the router
            // checks egress separately, and a missing put rule drops every head.
            r#",
            access_control: {
                enabled: true,
                default_permission: "deny",
                rules: [
                    { id: "hub", key_exprs: ["sinkd/**"], messages: ["put", "query", "reply", "declare_subscriber", "declare_queryable", "liveliness_token", "liveliness_query", "declare_liveliness_subscriber"], permission: "allow" },
                    { id: "device", key_exprs: ["sinkd/**"], messages: ["query", "reply", "declare_subscriber", "liveliness_query", "declare_liveliness_subscriber"], permission: "allow" },
                    { id: "heads", key_exprs: ["sinkd/**"], messages: ["put"], permission: "allow", flows: ["egress"] }
                ],
                subjects: [
                    { id: "hub", cert_common_names: ["sinkd-server"] },
                    { id: "device" }
                ],
                policies: [
                    { rules: ["hub"], subjects: ["hub"] },
                    { rules: ["device", "heads"], subjects: ["device"] }
                ]
            }"#,
        ),
        Role::Client { host, port } => {
            let endpoints = connect_endpoints(host, port).await;
            (
                "client".to_string(),
                "[]".to_string(),
                endpoints,
                format!("connect_private_key: \"{key}\", connect_certificate: \"{cert}\","),
                "",
                // The TLS check takes any certificate from the hub CA or a public
                // one, under any name. Say nothing to, and hear nothing from,
                // anyone but the certificate the hub CA named as the hub.
                r#",
            access_control: {
                enabled: true,
                default_permission: "deny",
                rules: [
                    { id: "hub", key_exprs: ["**"], messages: ["put", "delete", "query", "reply", "declare_subscriber", "declare_queryable", "liveliness_token", "liveliness_query", "declare_liveliness_subscriber"], permission: "allow" }
                ],
                subjects: [
                    { id: "hub", cert_common_names: ["sinkd-server"] }
                ],
                policies: [
                    { rules: ["hub"], subjects: ["hub"] }
                ]
            }"#,
            )
        }
    };
    let json = format!(
        r#"{{
            mode: "{mode}",
            listen: {{ endpoints: {listen} }},
            connect: {{ endpoints: {connect} }},
            scouting: {{ multicast: {{ enabled: false }} }},
            transport: {{
                shared_memory: {{ enabled: false }},
                link: {{
                    {limits}
                    protocols: ["tls"],
                    tls: {{
                        enable_mtls: true,
                        verify_name_on_connect: false,
                        root_ca_certificate: "{ca}",
                        {tls_identity}
                    }}
                }}
            }}{acl}
        }}"#
    );
    let config = zenoh::Config::from_json5(&json).map_err(|e| format!("zenoh config: {e}"))?;
    zenoh::open(config).await.map_err(|e| e.to_string())
}

/// One Zenoh endpoint per resolved address, so a name that is both IPv6 and IPv4 is tried both ways.
async fn connect_endpoints(host: &str, port: u16) -> String {
    let mut seen = Vec::new();
    if let Ok(list) = tokio::net::lookup_host((crate::bare_host(host), port)).await {
        for addr in list {
            let endpoint = format!("\"tls/{}\"", host_port(&addr.ip().to_string(), addr.port()));
            if !seen.contains(&endpoint) {
                seen.push(endpoint);
            }
        }
    }
    if seen.is_empty() {
        seen.push(format!("\"tls/{}\"", host_port(host, port)));
    }
    format!("[{}]", seen.join(", "))
}
