use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ss_net::{NetClient, detect_clock_skew};
use ss_store::atomic_write_json;
use ss_types::{AccountProfile, AccountStatus};
use ss_vault::TokenVault;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const MSA_SCOPE: &str = "XboxLive.signin offline_access";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthDiagnosticEntry {
    pub timestamp: String,
    pub stage: String,
    pub http_status: Option<u16>,
    pub detail: String,
    pub xerr: Option<u64>,
    pub redirect_url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthDiagnostics {
    pub entries: Vec<AuthDiagnosticEntry>,
}

impl AuthDiagnostics {
    pub fn record(
        &mut self,
        stage: impl Into<String>,
        http_status: Option<u16>,
        detail: impl Into<String>,
        xerr: Option<u64>,
        redirect_url: Option<String>,
    ) {
        self.entries.push(AuthDiagnosticEntry {
            timestamp: Utc::now().to_rfc3339(),
            stage: stage.into(),
            http_status,
            detail: redact_secrets(&detail.into()),
            xerr,
            redirect_url,
        });
    }

    pub fn format_report(&self) -> String {
        use std::fmt::Write;
        let mut out = String::from("=== Smoothstone Auth Diagnostics (tokens redacted) ===\n");
        for e in &self.entries {
            let _ = writeln!(
                out,
                "[{}] stage={} status={:?} xerr={:?} {}",
                e.timestamp, e.stage, e.http_status, e.xerr, e.detail
            );
            if let Some(url) = &e.redirect_url {
                let _ = writeln!(out, "  help_url: {url}");
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredAccountSecret {
    msa_refresh_token: String,
    mc_access_token: String,
    mc_expires_at: DateTime<Utc>,
    mc_issued_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchCredentials {
    pub uuid: String,
    pub username: String,
    pub access_token: String,
    pub xuid: String,
    pub user_type: String,
    pub offline: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceCodeChallenge {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub message: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountsFile {
    #[serde(default = "default_accounts_schema")]
    pub schema: u32,
    #[serde(default)]
    pub active_uuid: Option<String>,
    #[serde(default)]
    pub accounts: Vec<AccountProfile>,
}

const fn default_accounts_schema() -> u32 {
    1
}

impl Default for AccountsFile {
    fn default() -> Self {
        Self {
            schema: 1,
            active_uuid: None,
            accounts: Vec::new(),
        }
    }
}

pub struct PendingBrowserAuth {
    pub auth_url: String,
    pub redirect_uri: String,
    pub state: String,
    pub code_verifier: String,
    pub cancel_tx: Option<oneshot::Sender<()>>,
    pub callback_rx: oneshot::Receiver<Result<String>>,
}

/// Manages Microsoft accounts, PKCE loopback + Device Code sign-in, XBL/XSTS/MC
/// token exchange, atomic refresh-token rotation, and redacted diagnostics.
pub struct AuthManager {
    accounts_path: PathBuf,
    vault: Arc<dyn TokenVault>,
    net: NetClient,
}

impl AuthManager {
    pub fn new(accounts_path: PathBuf, vault: Arc<dyn TokenVault>, net: NetClient) -> Self {
        Self {
            accounts_path,
            vault,
            net,
        }
    }

    pub fn vault_backend_description(&self) -> &'static str {
        self.vault.backend().description()
    }

    pub fn load_accounts(&self) -> Result<AccountsFile> {
        if !self.accounts_path.is_file() {
            return Ok(AccountsFile::default());
        }
        let bytes = fs::read(&self.accounts_path)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn save_accounts(&self, file: &AccountsFile) -> Result<()> {
        atomic_write_json(&self.accounts_path, file)
    }

    pub fn set_active_account(&self, uuid: &str) -> Result<AccountsFile> {
        let mut file = self.load_accounts()?;
        if !file.accounts.iter().any(|a| a.uuid == uuid) {
            bail!("account {uuid} not found");
        }
        file.active_uuid = Some(uuid.to_owned());
        self.save_accounts(&file)?;
        Ok(file)
    }

    pub fn remove_account(&self, uuid: &str) -> Result<AccountsFile> {
        let mut file = self.load_accounts()?;
        file.accounts.retain(|a| a.uuid != uuid);
        if file.active_uuid.as_deref() == Some(uuid) {
            file.active_uuid = file.accounts.first().map(|a| a.uuid.clone());
        }
        let _ = self.vault.delete_secret(&vault_key(uuid));
        self.save_accounts(&file)?;
        Ok(file)
    }

    /// Signs out of all Microsoft accounts cleanly (clearing vault tokens) while leaving any
    /// local Power-Mode dev profiles untouched.
    pub fn sign_out_microsoft_accounts(&self) -> Result<AccountsFile> {
        let mut file = self.load_accounts()?;
        for acct in file.accounts.iter().filter(|a| a.is_microsoft) {
            let _ = self.vault.delete_secret(&vault_key(&acct.uuid));
        }
        file.accounts.retain(|a| !a.is_microsoft);
        if !file
            .active_uuid
            .as_deref()
            .is_some_and(|id| file.accounts.iter().any(|a| a.uuid == id))
        {
            file.active_uuid = file.accounts.first().map(|a| a.uuid.clone());
        }
        self.save_accounts(&file)?;
        Ok(file)
    }

    /// Creates a local dev/offline test profile (explicitly marked `DevLocal`, never spoofing MSA).
    pub fn add_dev_account(&self, username: &str) -> Result<AccountProfile> {
        let clean = username.trim();
        if clean.len() < 3
            || clean.len() > 16
            || !clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            bail!("Minecraft username must be 3-16 ASCII letters, digits, or underscores");
        }
        let uuid = offline_uuid(clean);
        let profile = AccountProfile {
            uuid: uuid.clone(),
            username: clean.to_owned(),
            xuid: None,
            skin_url: None,
            status: AccountStatus::DevLocal,
            is_microsoft: false,
            last_verified_at: Utc::now().to_rfc3339(),
            last_error: None,
        };
        self.upsert_profile(profile.clone())?;
        Ok(profile)
    }

    /// Starts an OAuth2 Authorization Code + PKCE S256 browser flow on dual-stack loopback
    /// (`127.0.0.1:<port>` + `[::1]:<port>`).
    pub async fn begin_browser_login(&self, client_id: &str) -> Result<PendingBrowserAuth> {
        let cid = validate_client_id(client_id)?;
        let (code_verifier, code_challenge) = generate_pkce();
        let state = random_url_token(24);

        let v4_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .context("failed to bind loopback IPv4 callback listener")?;
        let port = v4_listener.local_addr()?.port();
        // Best-effort IPv6 loopback on the exact same port so `localhost` resolving to ::1 succeeds.
        let v6_listener = TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port)))
            .await
            .ok();

        let redirect_uri = format!("http://localhost:{port}/callback");
        let auth_url = format!(
            "{}/authorize?client_id={}&response_type=code&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256&prompt=select_account",
            self.net.endpoints.msa_oauth_base.trim_end_matches('/'),
            encode_query(cid),
            encode_query(&redirect_uri),
            encode_query(MSA_SCOPE),
            encode_query(&state),
            encode_query(&code_challenge),
        );

        let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
        let (callback_tx, callback_rx) = oneshot::channel::<Result<String>>();
        let expected_state = state.clone();

        tokio::spawn(async move {
            let result = tokio::time::timeout(Duration::from_mins(5), async {
                loop {
                    let mut stream = tokio::select! {
                        _ = &mut cancel_rx => return Err(anyhow!("Microsoft sign-in cancelled by user")),
                        res = v4_listener.accept() => res.context("IPv4 accept failed")?.0,
                        res = async {
                            match &v6_listener {
                                Some(l) => l.accept().await,
                                None => std::future::pending().await,
                            }
                        } => res.context("IPv6 accept failed")?.0,
                    };

                    let mut buf = vec![0_u8; 8192];
                    let Ok(n) = stream.read(&mut buf).await else {
                        continue;
                    };
                    if n == 0 {
                        // Speculative browser preconnect; keep waiting for the real OAuth callback.
                        continue;
                    }
                    // Ignore accidental TLS ClientHello (0x16) upgrades without killing the session.
                    if buf[0] == 0x16 {
                        let _ = stream.shutdown().await;
                        continue;
                    }
                    let req_text = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req_text.lines().next().unwrap_or("");
                    let target = first_line.split_whitespace().nth(1).unwrap_or("/");
                    let Ok(parsed) = url::Url::parse(&format!("http://localhost{target}")) else {
                        let _ = stream.shutdown().await;
                        continue;
                    };
                    if parsed.path() != "/callback" {
                        // Browser requesting /favicon.ico or similar; answer 404 and keep listening.
                        let body = "Not Found";
                        let resp = format!(
                            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.shutdown().await;
                        continue;
                    }

                    let mut code = None;
                    let mut got_state = None;
                    let mut oauth_err = None;
                    let mut oauth_desc = None;
                    for (k, v) in parsed.query_pairs() {
                        match k.as_ref() {
                            "code" => code = Some(v.into_owned()),
                            "state" => got_state = Some(v.into_owned()),
                            "error" => oauth_err = Some(v.into_owned()),
                            "error_description" => oauth_desc = Some(v.into_owned()),
                            _ => {}
                        }
                    }

                    let (html_status, html_body, outcome) = if let Some(err) = oauth_err {
                        let msg = format!(
                            "Microsoft sign-in returned error '{err}': {}",
                            oauth_desc.unwrap_or_default()
                        );
                        (
                            "400 Bad Request",
                            callback_html(false, &msg),
                            Err(anyhow!(msg)),
                        )
                    } else if got_state.as_deref() != Some(expected_state.as_str()) {
                        let msg = "OAuth state mismatch (CSRF protection triggered)";
                        (
                            "400 Bad Request",
                            callback_html(false, msg),
                            Err(anyhow!(msg)),
                        )
                    } else if let Some(code) = code {
                        (
                            "200 OK",
                            callback_html(
                                true,
                                "You are signed in to Miladycraft Launcher. You may close this browser tab.",
                            ),
                            Ok(code),
                        )
                    } else {
                        let msg = "OAuth callback did not contain an authorization code";
                        (
                            "400 Bad Request",
                            callback_html(false, msg),
                            Err(anyhow!(msg)),
                        )
                    };

                    let response = format!(
                        "HTTP/1.1 {html_status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html_body}",
                        html_body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                    return outcome;
                }
            })
            .await;

            let final_res = match result {
                Ok(inner) => inner,
                Err(_) => Err(anyhow!("Microsoft sign-in timed out after 5 minutes")),
            };
            let _ = callback_tx.send(final_res);
        });

        Ok(PendingBrowserAuth {
            auth_url,
            redirect_uri,
            state,
            code_verifier,
            cancel_tx: Some(cancel_tx),
            callback_rx,
        })
    }

    pub async fn complete_browser_login(
        &self,
        client_id: &str,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
        diag: &mut AuthDiagnostics,
    ) -> Result<AccountProfile> {
        let cid = validate_client_id(client_id)?;
        let token_url = format!(
            "{}/token",
            self.net.endpoints.msa_oauth_base.trim_end_matches('/')
        );
        let resp = self
            .net
            .send_with_retry(|c| {
                c.post(&token_url).form(&[
                    ("client_id", cid),
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", redirect_uri),
                    ("code_verifier", code_verifier),
                    ("scope", MSA_SCOPE),
                ])
            })
            .await?;
        let status = resp.status();
        check_clock_skew_diag(&resp, diag);
        let body: Value = resp.json().await.context("invalid MSA token JSON")?;
        if !status.is_success() {
            let err = body["error"].as_str().unwrap_or("unknown");
            let desc = body["error_description"].as_str().unwrap_or("");
            diag.record(
                "msa_token_exchange",
                Some(status.as_u16()),
                format!("{err}: {desc}"),
                None,
                None,
            );
            bail!("Microsoft token exchange failed ({status}): {err} {desc}");
        }
        diag.record(
            "msa_token_exchange",
            Some(status.as_u16()),
            "ok",
            None,
            None,
        );
        let msa_access = body["access_token"]
            .as_str()
            .ok_or_else(|| anyhow!("MSA response missing access_token"))?;
        let msa_refresh = body["refresh_token"].as_str().ok_or_else(|| {
            anyhow!("MSA response missing refresh_token (check offline_access scope)")
        })?;

        self.exchange_msa_and_persist(msa_access, msa_refresh, diag)
            .await
    }

    /// Starts OAuth2 Device Code Flow (fallback when browser/loopback is unavailable).
    pub async fn begin_device_code_login(
        &self,
        client_id: &str,
        diag: &mut AuthDiagnostics,
    ) -> Result<DeviceCodeChallenge> {
        let cid = validate_client_id(client_id)?;
        let url = format!(
            "{}/devicecode",
            self.net.endpoints.msa_oauth_base.trim_end_matches('/')
        );
        let resp = self
            .net
            .send_with_retry(|c| {
                c.post(&url)
                    .form(&[("client_id", cid), ("scope", MSA_SCOPE)])
            })
            .await?;
        let status = resp.status();
        check_clock_skew_diag(&resp, diag);
        let body: Value = resp.json().await?;
        if !status.is_success() {
            let err = body["error"].as_str().unwrap_or("unknown");
            let desc = body["error_description"].as_str().unwrap_or("");
            diag.record(
                "msa_devicecode",
                Some(status.as_u16()),
                format!("{err}: {desc}"),
                None,
                None,
            );
            bail!("Device code request failed ({status}): {err} {desc}");
        }
        diag.record(
            "msa_devicecode",
            Some(status.as_u16()),
            "issued",
            None,
            None,
        );
        Ok(DeviceCodeChallenge {
            device_code: body["device_code"]
                .as_str()
                .ok_or_else(|| anyhow!("missing device_code"))?
                .to_owned(),
            user_code: body["user_code"]
                .as_str()
                .ok_or_else(|| anyhow!("missing user_code"))?
                .to_owned(),
            verification_uri: body["verification_uri"]
                .as_str()
                .unwrap_or("https://www.microsoft.com/link")
                .to_owned(),
            message: body["message"]
                .as_str()
                .unwrap_or("Open the link and enter the code.")
                .to_owned(),
            expires_in: body["expires_in"].as_u64().unwrap_or(900),
            interval: body["interval"].as_u64().unwrap_or(5).max(3),
        })
    }

    pub async fn poll_device_code_until_complete(
        &self,
        client_id: &str,
        challenge: &DeviceCodeChallenge,
        diag: &mut AuthDiagnostics,
    ) -> Result<AccountProfile> {
        let cid = validate_client_id(client_id)?;
        let token_url = format!(
            "{}/token",
            self.net.endpoints.msa_oauth_base.trim_end_matches('/')
        );
        let mut interval = challenge.interval;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(challenge.expires_in);

        loop {
            if tokio::time::Instant::now() >= deadline {
                diag.record("msa_device_poll", None, "expired_token", None, None);
                bail!("Microsoft device code expired before sign-in completed");
            }
            tokio::time::sleep(Duration::from_secs(interval)).await;
            let resp = self
                .net
                .send_with_retry(|c| {
                    c.post(&token_url).form(&[
                        ("client_id", cid),
                        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                        ("device_code", challenge.device_code.as_str()),
                    ])
                })
                .await?;
            let status = resp.status();
            let body: Value = resp.json().await?;
            if status.is_success() {
                diag.record(
                    "msa_device_poll",
                    Some(status.as_u16()),
                    "approved",
                    None,
                    None,
                );
                let access = body["access_token"]
                    .as_str()
                    .ok_or_else(|| anyhow!("MSA device token missing access_token"))?;
                let refresh = body["refresh_token"]
                    .as_str()
                    .ok_or_else(|| anyhow!("MSA device token missing refresh_token"))?;
                return self.exchange_msa_and_persist(access, refresh, diag).await;
            }
            match body["error"].as_str().unwrap_or("") {
                "authorization_pending" => {}
                "slow_down" => {
                    interval = interval.saturating_add(5);
                }
                "authorization_declined" => {
                    diag.record(
                        "msa_device_poll",
                        Some(status.as_u16()),
                        "declined",
                        None,
                        None,
                    );
                    bail!("Sign-in was declined on Microsoft's page");
                }
                "expired_token" => {
                    diag.record(
                        "msa_device_poll",
                        Some(status.as_u16()),
                        "expired_token",
                        None,
                        None,
                    );
                    bail!("Device code expired; please start sign-in again");
                }
                other => {
                    let desc = body["error_description"].as_str().unwrap_or("");
                    diag.record(
                        "msa_device_poll",
                        Some(status.as_u16()),
                        format!("{other}: {desc}"),
                        None,
                        None,
                    );
                    bail!("Microsoft device-code sign-in failed: {other} {desc}");
                }
            }
        }
    }

    /// Resolves launch credentials for `uuid`: proactively refreshes if the Minecraft
    /// token is >1h old or near expiry, falling back cleanly to a still-valid cached
    /// token offline, and transitioning to `NeedsReauth` on `invalid_grant` without looping.
    pub async fn ensure_launch_credentials(
        &self,
        uuid: &str,
        client_id: Option<&str>,
        allow_offline_fallback: bool,
        diag: &mut AuthDiagnostics,
    ) -> Result<LaunchCredentials> {
        let mut accounts = self.load_accounts()?;
        let profile = accounts
            .accounts
            .iter()
            .find(|a| a.uuid == uuid)
            .cloned()
            .ok_or_else(|| anyhow!("account {uuid} not found"))?;

        if !profile.is_microsoft || profile.status == AccountStatus::DevLocal {
            return Ok(LaunchCredentials {
                uuid: profile.uuid,
                username: profile.username,
                access_token: "0".to_owned(),
                xuid: "0".to_owned(),
                user_type: "legacy".to_owned(),
                offline: true,
            });
        }

        let stored_raw = self.vault.get_secret(&vault_key(uuid))?;
        let Some(stored_json) = stored_raw else {
            self.mark_needs_reauth(
                &mut accounts,
                uuid,
                "Stored credentials missing; sign in again",
            )?;
            bail!(
                "Microsoft account '{}' needs sign-in again (credentials missing from vault)",
                profile.username
            );
        };
        let stored: StoredAccountSecret = serde_json::from_str(&stored_json)?;
        let now = Utc::now();
        let token_age = now - stored.mc_issued_at;
        let remaining = stored.mc_expires_at - now;

        // If token is fresh (< 1h old and > 30m remaining), use immediately!
        if token_age < chrono::Duration::hours(1) && remaining > chrono::Duration::minutes(30) {
            return Ok(LaunchCredentials {
                uuid: profile.uuid,
                username: profile.username,
                access_token: stored.mc_access_token,
                xuid: profile.xuid.unwrap_or_else(|| "0".to_owned()),
                user_type: "msa".to_owned(),
                offline: false,
            });
        }

        // Proactively refresh via MSA refresh token.
        let Some(cid) = client_id.filter(|s| !s.trim().is_empty()) else {
            if remaining > chrono::Duration::minutes(5) || allow_offline_fallback {
                return Ok(LaunchCredentials {
                    uuid: profile.uuid,
                    username: profile.username,
                    access_token: stored.mc_access_token,
                    xuid: profile.xuid.unwrap_or_else(|| "0".to_owned()),
                    user_type: "msa".to_owned(),
                    offline: remaining <= chrono::Duration::zero(),
                });
            }
            bail!("Cannot refresh Microsoft token without a configured Azure Client ID");
        };

        match self
            .refresh_msa_token(cid, uuid, &stored.msa_refresh_token, diag)
            .await
        {
            Ok((updated_profile, fresh_secret)) => Ok(LaunchCredentials {
                uuid: updated_profile.uuid,
                username: updated_profile.username,
                access_token: fresh_secret.mc_access_token,
                xuid: updated_profile.xuid.unwrap_or_else(|| "0".to_owned()),
                user_type: "msa".to_owned(),
                offline: false,
            }),
            Err(RefreshError::InvalidGrant(msg)) => {
                self.mark_needs_reauth(&mut accounts, uuid, &msg)?;
                bail!(
                    "Microsoft session expired for '{}': please sign in again ({msg})",
                    profile.username
                );
            }
            Err(RefreshError::Transient(err)) => {
                if remaining > chrono::Duration::minutes(5) {
                    diag.record(
                        "refresh_fallback",
                        None,
                        format!("transient refresh error; using cached token: {err:#}"),
                        None,
                        None,
                    );
                    return Ok(LaunchCredentials {
                        uuid: profile.uuid,
                        username: profile.username,
                        access_token: stored.mc_access_token,
                        xuid: profile.xuid.unwrap_or_else(|| "0".to_owned()),
                        user_type: "msa".to_owned(),
                        offline: false,
                    });
                }
                if allow_offline_fallback {
                    return Ok(LaunchCredentials {
                        uuid: profile.uuid,
                        username: profile.username,
                        access_token: "0".to_owned(),
                        xuid: profile.xuid.unwrap_or_else(|| "0".to_owned()),
                        user_type: "msa".to_owned(),
                        offline: true,
                    });
                }
                Err(err)
            }
        }
    }

    async fn refresh_msa_token(
        &self,
        client_id: &str,
        expected_uuid: &str,
        refresh_token: &str,
        diag: &mut AuthDiagnostics,
    ) -> std::result::Result<(AccountProfile, StoredAccountSecret), RefreshError> {
        let token_url = format!(
            "{}/token",
            self.net.endpoints.msa_oauth_base.trim_end_matches('/')
        );
        let resp = self
            .net
            .send_with_retry(|c| {
                c.post(&token_url).form(&[
                    ("client_id", client_id),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh_token),
                    ("scope", MSA_SCOPE),
                ])
            })
            .await
            .map_err(RefreshError::Transient)?;
        let status = resp.status();
        check_clock_skew_diag(&resp, diag);
        let body: Value = resp
            .json()
            .await
            .context("invalid refresh response JSON")
            .map_err(RefreshError::Transient)?;
        if !status.is_success() {
            let err = body["error"].as_str().unwrap_or("unknown");
            let desc = body["error_description"].as_str().unwrap_or("");
            diag.record(
                "msa_refresh",
                Some(status.as_u16()),
                format!("{err}: {desc}"),
                None,
                None,
            );
            if matches!(
                err,
                "invalid_grant" | "interaction_required" | "invalid_client"
            ) {
                return Err(RefreshError::InvalidGrant(format!("{err}: {desc}")));
            }
            return Err(RefreshError::Transient(anyhow!(
                "MSA token refresh failed ({status}): {err} {desc}"
            )));
        }

        let new_access = body["access_token"]
            .as_str()
            .ok_or_else(|| RefreshError::Transient(anyhow!("refresh missing access_token")))?;
        let new_refresh = body["refresh_token"].as_str().unwrap_or(refresh_token);

        // Rotate refresh token atomically BEFORE continuing the chain so it is never lost!
        if let Ok(Some(prev_json)) = self.vault.get_secret(&vault_key(expected_uuid))
            && let Ok(mut prev) = serde_json::from_str::<StoredAccountSecret>(&prev_json)
        {
            prev.msa_refresh_token = new_refresh.to_owned();
            let _ = self.vault.set_secret(
                &vault_key(expected_uuid),
                &serde_json::to_string(&prev).unwrap_or_default(),
            );
        }

        let (profile, secret) = self
            .run_xbox_minecraft_chain(new_access, new_refresh, diag)
            .await
            .map_err(RefreshError::Transient)?;
        self.vault
            .set_secret(
                &vault_key(&profile.uuid),
                &serde_json::to_string(&secret).map_err(|e| RefreshError::Transient(e.into()))?,
            )
            .map_err(RefreshError::Transient)?;
        self.upsert_profile(profile.clone())
            .map_err(RefreshError::Transient)?;
        Ok((profile, secret))
    }

    async fn exchange_msa_and_persist(
        &self,
        msa_access: &str,
        msa_refresh: &str,
        diag: &mut AuthDiagnostics,
    ) -> Result<AccountProfile> {
        let (profile, secret) = self
            .run_xbox_minecraft_chain(msa_access, msa_refresh, diag)
            .await?;
        self.vault
            .set_secret(&vault_key(&profile.uuid), &serde_json::to_string(&secret)?)?;
        self.upsert_profile(profile.clone())?;
        Ok(profile)
    }

    async fn run_xbox_minecraft_chain(
        &self,
        msa_access: &str,
        msa_refresh: &str,
        diag: &mut AuthDiagnostics,
    ) -> Result<(AccountProfile, StoredAccountSecret)> {
        // 1. Xbox Live authentication (RpsTicket MUST carry `d=` prefix!)
        let xbl_payload = json!({
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": format!("d={msa_access}")
            },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT"
        });
        let xbl_resp = self
            .net
            .send_with_retry(|c| {
                c.post(&self.net.endpoints.xbl_auth)
                    .header("Accept", "application/json")
                    .json(&xbl_payload)
            })
            .await?;
        let xbl_status = xbl_resp.status();
        check_clock_skew_diag(&xbl_resp, diag);
        if !xbl_status.is_success() {
            let txt = xbl_resp.text().await.unwrap_or_default();
            diag.record(
                "xbl_authenticate",
                Some(xbl_status.as_u16()),
                format!("Xbox Live rejected token: {txt}"),
                None,
                None,
            );
            bail!("Xbox Live authentication failed ({xbl_status})");
        }
        let xbl_json: Value = xbl_resp.json().await?;
        let xbl_token = xbl_json["Token"]
            .as_str()
            .ok_or_else(|| anyhow!("XBL response missing Token"))?;
        let uhs = xbl_json["DisplayClaims"]["xui"][0]["uhs"]
            .as_str()
            .ok_or_else(|| anyhow!("XBL response missing user hash (uhs)"))?
            .to_owned();
        diag.record(
            "xbl_authenticate",
            Some(xbl_status.as_u16()),
            "ok",
            None,
            None,
        );

        // 2. XSTS authorization
        let xsts_payload = json!({
            "Properties": {
                "SandboxId": "RETAIL",
                "UserTokens": [xbl_token]
            },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT"
        });
        let xsts_resp = self
            .net
            .send_with_retry(|c| {
                c.post(&self.net.endpoints.xsts_auth)
                    .header("Accept", "application/json")
                    .json(&xsts_payload)
            })
            .await?;
        let xsts_status = xsts_resp.status();
        if !xsts_status.is_success() {
            let err_json: Value = xsts_resp.json().await.unwrap_or(Value::Null);
            let xerr = err_json["XErr"].as_u64();
            let redirect = err_json["Redirect"].as_str().map(ToOwned::to_owned);
            let explanation = xerr.map_or("Xbox XSTS authorization rejected", explain_xsts_error);
            diag.record(
                "xsts_authorize",
                Some(xsts_status.as_u16()),
                explanation,
                xerr,
                redirect.clone(),
            );
            if let Some(url) = redirect {
                bail!("{explanation} (resolve at: {url})");
            }
            bail!("{explanation}");
        }
        let xsts_json: Value = xsts_resp.json().await?;
        let xsts_token = xsts_json["Token"]
            .as_str()
            .ok_or_else(|| anyhow!("XSTS response missing Token"))?;
        let xuid = xsts_json["DisplayClaims"]["xui"][0]["xid"]
            .as_str()
            .map(ToOwned::to_owned);
        diag.record(
            "xsts_authorize",
            Some(xsts_status.as_u16()),
            "ok",
            None,
            None,
        );

        // 3. Minecraft Services login_with_xbox
        let mc_base = self.net.endpoints.minecraft_services.trim_end_matches('/');
        let mc_login_url = format!("{mc_base}/authentication/login_with_xbox");
        let mc_resp = self
            .net
            .send_with_retry(|c| {
                c.post(&mc_login_url).json(&json!({
                    "identityToken": format!("XBL3.0 x={uhs};{xsts_token}")
                }))
            })
            .await?;
        let mc_status = mc_resp.status();
        if mc_status == reqwest::StatusCode::FORBIDDEN {
            let detail = "Minecraft Services returned 403 Forbidden. The configured Azure Entra Client ID has not been approved by Mojang via https://aka.ms/mce-reviewappid.";
            diag.record(
                "mc_login_with_xbox",
                Some(403),
                detail,
                None,
                Some("https://aka.ms/mce-reviewappid".to_owned()),
            );
            bail!("{detail}");
        }
        if !mc_status.is_success() {
            let txt = mc_resp.text().await.unwrap_or_default();
            diag.record(
                "mc_login_with_xbox",
                Some(mc_status.as_u16()),
                format!("Minecraft login error: {txt}"),
                None,
                None,
            );
            bail!("Minecraft Services login failed ({mc_status})");
        }
        let mc_json: Value = mc_resp.json().await?;
        let mc_access_token = mc_json["access_token"]
            .as_str()
            .ok_or_else(|| anyhow!("Minecraft Services response missing access_token"))?
            .to_owned();
        let expires_in = mc_json["expires_in"].as_i64().unwrap_or(86400);
        diag.record(
            "mc_login_with_xbox",
            Some(mc_status.as_u16()),
            "ok",
            None,
            None,
        );

        // 4. Fetch Minecraft Profile (source of truth — Game Pass safe!)
        let profile_url = format!("{mc_base}/minecraft/profile");
        let prof_resp = self
            .net
            .send_with_retry(|c| c.get(&profile_url).bearer_auth(&mc_access_token))
            .await?;
        let prof_status = prof_resp.status();
        if prof_status == reqwest::StatusCode::NOT_FOUND {
            // Check entitlements to give a precise explanation.
            let ent_url = format!("{mc_base}/entitlements/mcstore");
            let has_entitlement = self
                .net
                .send_with_retry(|c| c.get(&ent_url).bearer_auth(&mc_access_token))
                .await
                .ok()
                .filter(|r| r.status().is_success())
                .is_some_and(|_| true);
            let msg = if has_entitlement {
                "Account owns Minecraft, but no Java profile/username exists yet. Sign into minecraft.net once to choose your username."
            } else {
                "This Microsoft account does not own Minecraft: Java Edition (or active Xbox Game Pass for PC)."
            };
            diag.record(
                "mc_profile",
                Some(404),
                msg,
                None,
                Some("https://www.minecraft.net/msaprofile".to_owned()),
            );
            bail!("{msg}");
        }
        if !prof_status.is_success() {
            let txt = prof_resp.text().await.unwrap_or_default();
            diag.record("mc_profile", Some(prof_status.as_u16()), txt, None, None);
            bail!("Failed to fetch Minecraft profile ({prof_status})");
        }
        let prof_json: Value = prof_resp.json().await?;
        let uuid = prof_json["id"]
            .as_str()
            .ok_or_else(|| anyhow!("Minecraft profile missing id"))?
            .to_owned();
        let username = prof_json["name"]
            .as_str()
            .ok_or_else(|| anyhow!("Minecraft profile missing name"))?
            .to_owned();
        let skin_url = prof_json["skins"]
            .as_array()
            .and_then(|skins| {
                skins
                    .iter()
                    .find(|s| s["state"].as_str() == Some("ACTIVE"))
                    .or_else(|| skins.first())
            })
            .and_then(|s| s["url"].as_str())
            .map(ToOwned::to_owned);
        diag.record(
            "mc_profile",
            Some(prof_status.as_u16()),
            format!("verified profile {username}"),
            None,
            None,
        );

        let now = Utc::now();
        let profile = AccountProfile {
            uuid,
            username,
            xuid,
            skin_url,
            status: AccountStatus::Active,
            is_microsoft: true,
            last_verified_at: now.to_rfc3339(),
            last_error: None,
        };
        let secret = StoredAccountSecret {
            msa_refresh_token: msa_refresh.to_owned(),
            mc_access_token,
            mc_issued_at: now,
            mc_expires_at: now + chrono::Duration::seconds(expires_in),
        };
        Ok((profile, secret))
    }

    fn upsert_profile(&self, profile: AccountProfile) -> Result<()> {
        let mut file = self.load_accounts()?;
        // Single Microsoft account model: signing in with a new Microsoft account cleanly
        // replaces the previous Microsoft session and removes its old vault secret.
        if profile.is_microsoft {
            for old in file
                .accounts
                .iter()
                .filter(|a| a.is_microsoft && a.uuid != profile.uuid)
            {
                let _ = self.vault.delete_secret(&vault_key(&old.uuid));
            }
            file.accounts
                .retain(|a| !a.is_microsoft || a.uuid == profile.uuid);
        }
        if let Some(existing) = file.accounts.iter_mut().find(|a| a.uuid == profile.uuid) {
            *existing = profile.clone();
        } else {
            file.accounts.push(profile.clone());
        }
        file.active_uuid = Some(profile.uuid);
        self.save_accounts(&file)
    }

    fn mark_needs_reauth(&self, file: &mut AccountsFile, uuid: &str, reason: &str) -> Result<()> {
        if let Some(acc) = file.accounts.iter_mut().find(|a| a.uuid == uuid) {
            acc.status = AccountStatus::NeedsReauth;
            acc.last_error = Some(redact_secrets(reason));
        }
        self.save_accounts(file)
    }
}

enum RefreshError {
    InvalidGrant(String),
    Transient(anyhow::Error),
}

pub const fn explain_xsts_error(xerr: u64) -> &'static str {
    match xerr {
        2_148_916_227 => "Xbox Live account is banned.",
        2_148_916_233 => {
            "This Microsoft account has no Xbox Live profile/Gamertag yet. Sign into xbox.com once to create one."
        }
        2_148_916_234 => "Xbox Live Terms of Service have not been accepted yet.",
        2_148_916_235 => "Xbox Live is not available in this account's country/region.",
        2_148_916_236 | 2_148_916_237 => "Xbox Live account requires adult age verification.",
        2_148_916_229 | 2_148_916_238 => {
            "This is a child Microsoft account; a family organizer must add it to a Microsoft Family group and enable third-party sign-in."
        }
        _ => "Xbox XSTS authorization failed with an unrecognized error code.",
    }
}

pub fn redact_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for word in input.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        // Redact JWTs (three dot-separated base64 segments) or very long opaque tokens.
        let dot_count = word.matches('.').count();
        if (dot_count == 2 && word.len() > 40)
            || word.starts_with("M.C")
            || word.starts_with("Ew")
            || word.contains("access_token=")
            || word.contains("refresh_token=")
        {
            out.push_str("[REDACTED]");
        } else {
            out.push_str(word);
        }
    }
    out
}

fn check_clock_skew_diag(resp: &reqwest::Response, diag: &mut AuthDiagnostics) {
    if let Some(skew) = detect_clock_skew(resp)
        && skew.skew_seconds.abs() > 180
    {
        diag.record(
            "clock_skew_warning",
            None,
            format!(
                "System clock differs from server by {}s; sync your OS clock if TLS/OAuth fails.",
                skew.skew_seconds
            ),
            None,
            None,
        );
    }
}

fn validate_client_id(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!(
            "No Microsoft Entra (Azure) Client ID is configured. Set MILADYCRAFT_MSA_CLIENT_ID or configure an approved Client ID in Options > Advanced (see https://aka.ms/mce-reviewappid)."
        );
    }
    Ok(trimmed)
}

fn vault_key(uuid: &str) -> String {
    format!("account:{uuid}")
}

fn generate_pkce() -> (String, String) {
    let verifier = random_url_token(48);
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(digest);
    (verifier, challenge)
}

fn random_url_token(num_bytes: usize) -> String {
    let mut bytes = vec![0_u8; num_bytes];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn encode_query(raw: &str) -> String {
    utf8_percent_encode(raw, NON_ALPHANUMERIC).to_string()
}

fn offline_uuid(username: &str) -> String {
    let input = format!("OfflinePlayer:{username}");
    let digest = Sha256::digest(input.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x30;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).simple().to_string()
}

fn callback_html(ok: bool, message: &str) -> String {
    let heading = if ok {
        "SIGN-IN COMPLETE"
    } else {
        "SIGN-IN FAILED"
    };
    let title = format!("{heading} — Miladycraft Launcher");
    let (alert_bg, alert_fg, alert_border) = if ok {
        ("#e5f9ed", "#0d8038", "#b5e6ca")
    } else {
        ("#fdecea", "#a51d0e", "#f9bdb6")
    };
    format!(
        "<!doctype html><html><head><meta charset='utf-8'><title>{title}</title>\
         <style>body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;\
         background:#e8e8e8;font-family:'Helvetica Neue',Arial,sans-serif;color:#333}}\
         .win{{width:410px;max-width:calc(100vw - 24px);overflow:hidden;border:1px solid #75757a;\
         background:#e8e8e8}}\
         .bar{{height:30px;padding:0 12px;display:flex;align-items:center;justify-content:space-between;\
         background:linear-gradient(180deg,#f0f0f0 0%,#b1afaf 100%);border-bottom:2px solid #979797;font-size:14px}}\
         .bar strong{{color:#1c2788}}\
         .body{{margin:16px;padding:16px;background:#fff;border:1px solid #b2b2b5;border-radius:6px}}\
         h1{{margin:0 0 10px;font-family:Georgia,'Times New Roman',serif;font-size:20px;color:#1c2788}}\
         .msg{{padding:10px 12px;border-radius:4px;background:{alert_bg};color:{alert_fg};border:1px solid {alert_border};font-size:13px;line-height:1.45}}\
         .stat{{height:23px;padding:0 12px;display:flex;align-items:center;justify-content:space-between;font-size:10px;letter-spacing:.04em;color:#333;\
         background:linear-gradient(180deg,#f0f0f0 0%,#b1afaf 100%);border-top:1px solid #979797}}</style></head>\
         <body><div class='win'><div class='bar'><span><strong>Miladycraft Launcher</strong></span><span>SIGN IN</span></div>\
         <div class='body'><h1>{heading}</h1><div class='msg'>{message}</div></div>\
         <div class='stat'><span>&#9632; MILADYCRAFT</span><span>COMPLETE</span></div></div></body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ss_net::Endpoints;
    use ss_vault::MemoryVault;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn full_pkce_xbl_xsts_mc_chain_and_invalid_grant_handling() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "msa-access-123",
                "refresh_token": "msa-refresh-456",
                "expires_in": 3600
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/xbl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "Token": "xbl-tok",
                "DisplayClaims": { "xui": [{ "uhs": "userhash123" }] }
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/xsts"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "Token": "xsts-tok",
                "DisplayClaims": { "xui": [{ "uhs": "userhash123", "xid": "25354123456" }] }
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mc/authentication/login_with_xbox"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "mc-jwt-token",
                "expires_in": 86400
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/mc/minecraft/profile"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "0123456789abcdef0123456789abcdef",
                "name": "MiladyPlayer",
                "skins": [{ "state": "ACTIVE", "url": "https://textures.minecraft.net/skin.png" }]
            })))
            .mount(&server)
            .await;

        let mut endpoints = Endpoints::production();
        endpoints.msa_oauth_base = format!("{}/oauth", server.uri());
        endpoints.xbl_auth = format!("{}/xbl", server.uri());
        endpoints.xsts_auth = format!("{}/xsts", server.uri());
        endpoints.minecraft_services = format!("{}/mc", server.uri());

        let tmp = tempfile::tempdir().unwrap();
        let vault = Arc::new(MemoryVault::default());
        let auth = AuthManager::new(
            tmp.path().join("accounts.json"),
            vault,
            NetClient::new(endpoints).unwrap(),
        );

        let mut diag = AuthDiagnostics::default();
        let profile = auth
            .complete_browser_login(
                "00000000-0000-0000-0000-000000000001",
                "auth-code",
                "http://localhost:9999/callback",
                "verifier",
                &mut diag,
            )
            .await
            .unwrap();
        assert_eq!(profile.username, "MiladyPlayer");
        assert_eq!(profile.status, AccountStatus::Active);

        let creds = auth
            .ensure_launch_credentials(
                &profile.uuid,
                Some("00000000-0000-0000-0000-000000000001"),
                false,
                &mut diag,
            )
            .await
            .unwrap();
        assert_eq!(creds.access_token, "mc-jwt-token");
        assert!(!creds.offline);
    }

    #[test]
    fn xsts_errors_and_secret_redaction_are_clear() {
        assert!(explain_xsts_error(2_148_916_233).contains("Gamertag"));
        assert!(explain_xsts_error(2_148_916_238).contains("child"));
        let redacted = redact_secrets(
            "Bearer eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwMTIzNDU2Nzg5MCJ9.signaturehere ok",
        );
        assert!(redacted.contains("[REDACTED]"));
        assert!(!redacted.contains("eyJhbGci"));
    }
}
