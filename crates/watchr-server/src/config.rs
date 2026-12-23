use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;

/// Server settings, read from `WATCHR_*` environment variables.
/// No `Debug`: it holds the JWT secret.
#[derive(Clone)]
pub struct Config {
    pub bind: SocketAddr,
    pub database_path: PathBuf,
    pub jwt_secret: String,
    /// Optional dedicated key for encrypting stored user secrets (`WATCHR_DATA_KEY`).
    pub data_key: Option<String>,
    pub access_ttl_secs: u64,
    pub refresh_ttl_secs: u64,
    /// Empty: no CORS layer (the desktop client does not need one). `*`: any origin.
    pub cors_origins: Vec<String>,
    /// Read the client IP from `X-Forwarded-For` (only behind a trusted reverse proxy).
    pub trust_proxy: bool,
    pub auth_rate_per_min: u32,
    /// Desktop AppImage offered to clients for download and self-update.
    pub client_appimage: Option<PathBuf>,
    /// Directory of multi-OS client release artifacts (`watchr-{os}-{arch}.{ext}`).
    pub client_releases_dir: Option<PathBuf>,
    /// AIOStreams instance where each account gets its own configuration.
    pub aiostreams_url: Option<String>,
    /// Optional invite code required to register accounts after the initial admin.
    pub invite_code: Option<String>,
    /// Optional bearer token enabling the Prometheus `/metrics` endpoint.
    pub metrics_token: Option<String>,
    /// Folder of daily database snapshots (`WATCHR_BACKUP_DIR`); none when unset.
    pub backup_dir: Option<PathBuf>,
    /// Snapshots kept in `backup_dir`, oldest deleted first.
    pub backup_keep: usize,
}

pub const MIN_SECRET_LEN: usize = 32;

impl Config {
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let var = |key: &str| {
            get(key)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        let jwt_secret = var("WATCHR_JWT_SECRET")
            .ok_or("WATCHR_JWT_SECRET is required (generate one with `openssl rand -hex 32`)")?;
        if jwt_secret.len() < MIN_SECRET_LEN {
            return Err(format!(
                "WATCHR_JWT_SECRET must be at least {MIN_SECRET_LEN} bytes"
            ));
        }

        let data_key = var("WATCHR_DATA_KEY");
        if let Some(dk) = data_key.as_deref()
            && dk.len() < MIN_SECRET_LEN
        {
            return Err(format!(
                "WATCHR_DATA_KEY must be at least {MIN_SECRET_LEN} bytes"
            ));
        }

        Ok(Self {
            bind: parse(&var, "WATCHR_BIND", "0.0.0.0:8080")?,
            database_path: parse(&var, "WATCHR_DATABASE_PATH", "watchr-server.db")?,
            jwt_secret,
            data_key,
            access_ttl_secs: parse(&var, "WATCHR_ACCESS_TTL_SECS", "900")?,
            refresh_ttl_secs: parse::<u64>(&var, "WATCHR_REFRESH_TTL_DAYS", "30")? * 86_400,
            cors_origins: var("WATCHR_CORS_ORIGINS")
                .map(|v| {
                    v.split(',')
                        .map(|o| o.trim().to_string())
                        .filter(|o| !o.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            trust_proxy: parse(&var, "WATCHR_TRUST_PROXY", "false")?,
            auth_rate_per_min: parse(&var, "WATCHR_AUTH_RATE_PER_MIN", "10")?,
            client_appimage: var("WATCHR_CLIENT_APPIMAGE").map(PathBuf::from),
            client_releases_dir: var("WATCHR_CLIENT_RELEASES_DIR").map(PathBuf::from),
            aiostreams_url: var("WATCHR_AIOSTREAMS_URL")
                .map(|u| u.trim_end_matches('/').to_string()),
            invite_code: var("WATCHR_INVITE_CODE"),
            metrics_token: var("WATCHR_METRICS_TOKEN"),
            backup_dir: var("WATCHR_BACKUP_DIR").map(PathBuf::from),
            backup_keep: parse::<usize>(&var, "WATCHR_BACKUP_KEEP", "7")?.max(1),
        })
    }
}

fn parse<T: FromStr>(
    var: &impl Fn(&str) -> Option<String>,
    key: &str,
    default: &str,
) -> Result<T, String> {
    let raw = var(key).unwrap_or_else(|| default.to_string());
    raw.parse()
        .map_err(|_| format!("{key}: invalid value {raw:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| owned.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn requires_a_long_secret_and_applies_defaults() {
        assert!(Config::from_lookup(lookup(&[])).is_err());
        assert!(Config::from_lookup(lookup(&[("WATCHR_JWT_SECRET", "short")])).is_err());

        let secret = "x".repeat(32);
        let cfg = Config::from_lookup(lookup(&[
            ("WATCHR_JWT_SECRET", &secret),
            (
                "WATCHR_CORS_ORIGINS",
                "https://a.example, ,https://b.example",
            ),
        ]))
        .unwrap();
        assert_eq!(cfg.access_ttl_secs, 900);
        assert_eq!(cfg.refresh_ttl_secs, 30 * 86_400);
        assert_eq!(cfg.cors_origins, ["https://a.example", "https://b.example"]);
        assert!(!cfg.trust_proxy);
        assert_eq!(cfg.backup_dir, None);
        assert_eq!(cfg.backup_keep, 7);

        let bad = Config::from_lookup(lookup(&[
            ("WATCHR_JWT_SECRET", &secret),
            ("WATCHR_ACCESS_TTL_SECS", "soon"),
        ]));
        assert!(bad.is_err_and(|e| e.contains("WATCHR_ACCESS_TTL_SECS")));
    }
}
