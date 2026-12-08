use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum HostProtocol {
    #[default]
    Ssh,
    Sftp,
    Ftp,
}

impl HostProtocol {
    pub fn default_port(self) -> u16 {
        match self {
            Self::Ssh | Self::Sftp => 22,
            Self::Ftp => 21,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ssh => "SSH",
            Self::Sftp => "SFTP",
            Self::Ftp => "FTP",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_ref: Option<String>,
    pub name: String,
    pub hostname: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub username: String,
    #[serde(default)]
    pub protocol: HostProtocol,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub badge_color: Option<String>,
    #[serde(default)]
    pub auth: AuthConfig,
    #[serde(default)]
    pub default_command: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_host: Option<JumpHostConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bookmarks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JumpHostConfig {
    /// ID of a saved host in EvertySSH to use as bastion, if linked
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hostname: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(default)]
    pub auth: AuthConfig,
}

impl Default for JumpHostConfig {
    fn default() -> Self {
        Self {
            host_id: None,
            hostname: String::new(),
            port: 22,
            username: String::new(),
            auth: AuthConfig::default(),
        }
    }
}

fn default_port() -> u16 {
    22
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuthConfig {
    Agent,
    Key {
        path: PathBuf,
        #[serde(default)]
        passphrase: Option<String>,
    },
    Password {
        #[serde(default)]
        password: Option<String>,
    },
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self::Agent
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HostsDocument {
    #[serde(default)]
    pub settings: GlobalSettings,
    #[serde(default)]
    pub hosts: Vec<HostConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AppLanguage {
    #[default]
    Ru,
    En,
}

impl AppLanguage {
    pub fn toggle(self) -> Self {
        match self {
            Self::Ru => Self::En,
            Self::En => Self::Ru,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalSettings {
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_scrollback")]
    pub scrollback_lines: usize,
    #[serde(default)]
    pub master_password_hash: Option<String>,
    #[serde(default = "default_confirm_delete")]
    pub confirm_delete: bool,
    /// Only shell integration events are recorded; raw terminal input is never logged.
    #[serde(default)]
    pub record_command_history: bool,
    #[serde(default = "default_user")]
    pub default_user: String,
    #[serde(default)]
    pub language: AppLanguage,
}

impl Default for GlobalSettings {
    fn default() -> Self {
        Self {
            font_size: default_font_size(),
            theme: default_theme(),
            scrollback_lines: default_scrollback(),
            master_password_hash: None,
            confirm_delete: true,
            record_command_history: false,
            default_user: "root".to_string(),
            language: AppLanguage::Ru,
        }
    }
}

fn default_font_size() -> f32 {
    14.0
}

fn default_theme() -> String {
    "dark".to_string()
}

fn default_scrollback() -> usize {
    5000
}

fn default_confirm_delete() -> bool {
    true
}

fn default_user() -> String {
    "root".to_string()
}

pub fn hash_password(password: &str) -> Result<String, String> {
    use argon2::{
        password_hash::{PasswordHasher, SaltString},
        Argon2,
    };
    let salt = SaltString::generate(&mut rand_core::OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| e.to_string())
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    use argon2::{
        password_hash::{PasswordHash, PasswordVerifier},
        Argon2,
    };
    if hash.starts_with("$argon2id$") {
        return PasswordHash::new(hash).is_ok_and(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        });
    }
    // Legacy hashes are accepted only for migration on successful unlock.
    let mut hasher = Sha256::new();
    hasher.update(b"evertyssh_salt_v1_");
    hasher.update(password.as_bytes());
    format!("{:x}", hasher.finalize()) == hash
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportBundle {
    pub version: u32,
    pub exported_at: String,
    pub hosts: Vec<HostConfig>,
    #[serde(default)]
    pub settings: GlobalSettings,
}

pub fn config_dir() -> PathBuf {
    dirs::home_dir()
        .map(|h| h.join(".evertyssh"))
        .unwrap_or_else(|| PathBuf::from(".evertyssh"))
}

pub fn hosts_file_path() -> PathBuf {
    config_dir().join("hosts.toml")
}

pub fn sample_hosts_document() -> HostsDocument {
    HostsDocument {
        settings: GlobalSettings::default(),
        hosts: vec![
            HostConfig {
                secret_ref: None,
                id: "local-dev".into(),
                name: "Local Development Server".into(),
                hostname: "127.0.0.1".into(),
                port: 22,
                username: "root".into(),
                protocol: HostProtocol::Ssh,
                group: Some("Development".into()),
                tags: vec!["local".into(), "docker".into()],
                badge_color: Some("#10b981".into()),
                auth: AuthConfig::Agent,
                default_command: None,
                env: HashMap::new(),
                jump_host: None,
                bookmarks: vec![],
            },
            HostConfig {
                secret_ref: None,
                id: "prod-web".into(),
                name: "Production Web 01".into(),
                hostname: "web01.example.com".into(),
                port: 2222,
                username: "deploy".into(),
                protocol: HostProtocol::Ssh,
                group: Some("Production".into()),
                tags: vec!["prod".into(), "nginx".into()],
                badge_color: Some("#ef4444".into()),
                auth: AuthConfig::Key {
                    path: dirs::home_dir()
                        .map(|h| h.join(".ssh/id_ed25519"))
                        .unwrap_or_else(|| PathBuf::from("~/.ssh/id_ed25519")),
                    passphrase: None,
                },
                default_command: Some("tmux attach || tmux".into()),
                env: HashMap::new(),
                jump_host: None,
                bookmarks: vec![],
            },
        ],
    }
}

/// Parses standard OpenSSH `~/.ssh/config` content into EvertySSH `HostConfig` entries.
/// Wildcard patterns (`*`, `?`, `!`) are skipped cleanly.
pub fn parse_ssh_config(content: &str) -> Vec<HostConfig> {
    struct Entry {
        aliases: Vec<String>,
        hostname: Option<String>,
        port: Option<u16>,
        user: Option<String>,
        identity_file: Option<PathBuf>,
        proxy_jump: Option<String>,
    }

    let mut entries: Vec<Entry> = Vec::new();
    let mut current: Option<Entry> = None;

    for raw_line in content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let (key, val) = if let Some((k, v)) = line.split_once('=') {
            (k.trim().to_ascii_lowercase(), v.trim())
        } else if let Some((k, v)) = line.split_once(char::is_whitespace) {
            (k.trim().to_ascii_lowercase(), v.trim())
        } else {
            continue;
        };
        let val = val.trim_matches('"').trim_matches('\'');

        if key == "host" {
            if let Some(prev) = current.take() {
                entries.push(prev);
            }
            let aliases: Vec<String> = val
                .split_whitespace()
                .filter(|a| !a.contains('*') && !a.contains('?') && !a.starts_with('!'))
                .map(|s| s.to_string())
                .collect();
            if !aliases.is_empty() {
                current = Some(Entry {
                    aliases,
                    hostname: None,
                    port: None,
                    user: None,
                    identity_file: None,
                    proxy_jump: None,
                });
            }
            continue;
        }

        let Some(entry) = current.as_mut() else {
            continue;
        };
        match key.as_str() {
            "hostname" if entry.hostname.is_none() => entry.hostname = Some(val.to_string()),
            "port" if entry.port.is_none() => entry.port = val.parse::<u16>().ok(),
            "user" if entry.user.is_none() => entry.user = Some(val.to_string()),
            "identityfile" if entry.identity_file.is_none() => {
                let p = if let Some(rest) = val.strip_prefix("~/") {
                    dirs::home_dir()
                        .map(|h| h.join(rest))
                        .unwrap_or_else(|| PathBuf::from(val))
                } else {
                    PathBuf::from(val)
                };
                entry.identity_file = Some(p);
            }
            "proxyjump" if entry.proxy_jump.is_none() && !val.eq_ignore_ascii_case("none") => {
                entry.proxy_jump = Some(val.to_string());
            }
            _ => {}
        }
    }
    if let Some(prev) = current.take() {
        entries.push(prev);
    }

    let default_user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "root".into());

    let mut result = Vec::new();
    for entry in entries {
        for alias in entry.aliases {
            let hostname = entry.hostname.clone().unwrap_or_else(|| alias.clone());
            if hostname.is_empty() {
                continue;
            }
            let auth = match &entry.identity_file {
                Some(path) => AuthConfig::Key {
                    path: path.clone(),
                    passphrase: None,
                },
                None => AuthConfig::Agent,
            };
            let jump_host = entry.proxy_jump.as_ref().map(|pj| {
                let first_hop = pj.split(',').next().unwrap_or(pj).trim();
                let (u, rest) = match first_hop.split_once('@') {
                    Some((u, r)) => (u.to_string(), r),
                    None => (default_user.clone(), first_hop),
                };
                let (h, p) = match rest.split_once(':') {
                    Some((h, port_s)) => (h.to_string(), port_s.parse::<u16>().unwrap_or(22)),
                    None => (rest.to_string(), 22),
                };
                JumpHostConfig {
                    host_id: None,
                    hostname: h,
                    port: p,
                    username: u,
                    auth: AuthConfig::Agent,
                }
            });

            result.push(HostConfig {
                id: format!("sshcfg-{}", uuid::Uuid::new_v4()),
                secret_ref: None,
                name: alias,
                hostname,
                port: entry.port.unwrap_or(22),
                username: entry.user.clone().unwrap_or_else(|| default_user.clone()),
                protocol: HostProtocol::Ssh,
                group: Some("SSH Config".into()),
                tags: vec!["ssh-config".into()],
                badge_color: Some("#2dd4bf".into()),
                auth,
                default_command: None,
                env: HashMap::new(),
                jump_host,
                bookmarks: vec![],
            });
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_jump_host_config_toml_roundtrip() {
        let host = HostConfig {
            secret_ref: None,
            id: "internal-db".into(),
            name: "Internal Database".into(),
            hostname: "10.0.1.5".into(),
            port: 22,
            username: "postgres".into(),
            protocol: HostProtocol::Ssh,
            group: Some("Internal".into()),
            tags: vec![],
            badge_color: None,
            auth: AuthConfig::Agent,
            default_command: None,
            env: HashMap::new(),
            jump_host: Some(JumpHostConfig {
                host_id: Some("prod-bastion".into()),
                hostname: "bastion.example.com".into(),
                port: 2222,
                username: "jumpuser".into(),
                auth: AuthConfig::Agent,
            }),
            bookmarks: vec!["/var/log".into(), "/etc/nginx".into()],
        };

        let toml_str = toml::to_string(&host).expect("serialize host with jump_host");
        assert!(toml_str.contains("jump_host"));
        assert!(toml_str.contains("prod-bastion"));

        let deserialized: HostConfig =
            toml::from_str(&toml_str).expect("deserialize host with jump_host");
        assert_eq!(host, deserialized);
    }

    #[test]
    fn test_legacy_host_toml_without_jump_host() {
        let legacy_toml = r#"
id = "legacy-server"
name = "Legacy Server"
hostname = "1.2.3.4"
port = 22
username = "root"

[auth]
type = "agent"
"#;
        let host: HostConfig = toml::from_str(legacy_toml).expect("deserialize legacy host");
        assert_eq!(host.jump_host, None);
        assert_eq!(host.protocol, HostProtocol::Ssh);
    }

    #[test]
    fn test_host_protocol_toml_roundtrip() {
        for proto in [HostProtocol::Ssh, HostProtocol::Sftp, HostProtocol::Ftp] {
            let mut host = sample_hosts_document().hosts.remove(0);
            host.protocol = proto;
            host.port = proto.default_port();
            let s = toml::to_string(&host).unwrap();
            let back: HostConfig = toml::from_str(&s).unwrap();
            assert_eq!(back.protocol, proto);
            assert_eq!(back.port, proto.default_port());
        }
    }

    #[test]
    fn test_parse_ssh_config_imports_hosts_and_skips_wildcards() {
        let cfg = r#"
# Global defaults (must be skipped)
Host *
    ServerAliveInterval 60

Host prod-api
    HostName 10.0.1.25
    User deploy
    Port 2222
    IdentityFile ~/.ssh/id_prod
    ProxyJump admin@bastion.corp:2200

Host staging-web
    HostName staging.example.com
    User ubuntu
"#;
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].name, "prod-api");
        assert_eq!(hosts[0].hostname, "10.0.1.25");
        assert_eq!(hosts[0].port, 2222);
        assert_eq!(hosts[0].username, "deploy");
        assert!(matches!(hosts[0].auth, AuthConfig::Key { .. }));
        let jh = hosts[0].jump_host.as_ref().unwrap();
        assert_eq!(jh.hostname, "bastion.corp");
        assert_eq!(jh.port, 2200);
        assert_eq!(jh.username, "admin");

        assert_eq!(hosts[1].name, "staging-web");
        assert_eq!(hosts[1].hostname, "staging.example.com");
        assert_eq!(hosts[1].port, 22);
        assert_eq!(hosts[1].username, "ubuntu");
        assert_eq!(hosts[1].auth, AuthConfig::Agent);
    }
}
