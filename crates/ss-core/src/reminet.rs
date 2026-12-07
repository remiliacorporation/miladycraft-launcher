use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chrono::{DateTime, SecondsFormat, Utc};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use ss_net::NetClient;
use ss_store::atomic_write_json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::official_launcher::OfficialMinecraftProfile;

pub const DEFAULT_REMINET_ISSUER: &str = "https://www.remilia.net/oidc/realms/remilia";
pub const DEFAULT_REMINET_CLIENT_ID: &str = "miladycraft";
pub const DEFAULT_REMINET_REDIRECT_PORT: u16 = 47235;
pub const DEFAULT_REMINET_ACCOUNT_URL: &str = "https://www.remilia.net/api/v1/me";
pub const DEFAULT_REMINET_HANDLE_FIELD: &str = "user.username";
pub const HANDOFF_FILE_NAME: &str = "reminet_connect-handoff.json";
pub const CLIENT_PROPS_FILE_NAME: &str = "reminet_connect-client.properties";
pub const COMMON_CONFIG_FILE_NAME: &str = "reminet_connect-common.toml";

#[derive(Debug, Clone)]
pub struct ReminetEndpointsConfig {
    pub issuer: String,
    pub client_id: String,
    pub redirect_port: u16,
    pub account_url: String,
    pub handle_field: String,
}

impl Default for ReminetEndpointsConfig {
    fn default() -> Self {
        Self {
            issuer: DEFAULT_REMINET_ISSUER.to_owned(),
            client_id: DEFAULT_REMINET_CLIENT_ID.to_owned(),
            redirect_port: DEFAULT_REMINET_REDIRECT_PORT,
            account_url: DEFAULT_REMINET_ACCOUNT_URL.to_owned(),
            handle_field: DEFAULT_REMINET_HANDLE_FIELD.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReminetLinkStatus {
    Linked {
        handle: String,
        pending_minutes: Option<u64>,
        pending_handle: Option<String>,
    },
    HeldPendingJoin {
        handle: Option<String>,
        minutes_left: u64,
    },
    NotLinked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HandoffPayload {
    schema: u32,
    issuer: String,
    client_id: String,
    access_token: String,
    id_token: String,
    nonce: String,
    expires_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReminetHandoffReceipt {
    pub handle: Option<String>,
    pub expires_at: String,
    pub minutes_left: u64,
    pub handoff_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ReminetExchangeParams {
    pub issuer: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub token_endpoint: String,
    pub account_url: String,
    pub handle_field: String,
    pub state: String,
    pub code_verifier: String,
    pub nonce: String,
}

pub struct PendingReminetLogin {
    pub auth_url: String,
    pub params: ReminetExchangeParams,
    pub tls_detected: Arc<AtomicBool>,
    pub cancel_tx: Option<oneshot::Sender<()>>,
    pub callback_rx: oneshot::Receiver<Result<String>>,
}

#[derive(Debug, Deserialize)]
struct OidcDiscoveryDoc {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
}

#[derive(Debug, Deserialize)]
struct OidcTokenResponse {
    access_token: String,
    id_token: String,
    expires_in: i64,
}

#[derive(Debug, Deserialize)]
struct MojangPublicProfile {
    id: String,
    name: String,
}

/// Normalizes either a 32-hex or hyphenated Minecraft UUID to canonical lowercase hyphenated form
/// matching Java's `UUID.toString()`.
pub fn normalize_mc_uuid(raw: &str) -> Result<String> {
    let parsed = uuid::Uuid::parse_str(raw.trim())
        .with_context(|| format!("invalid Minecraft UUID '{raw}'"))?;
    Ok(parsed.hyphenated().to_string())
}

/// Exact match for `reminet-connect`'s `AccountBinding.nonceFor(UUID)`:
/// `base64url_nopad(sha256("reminet_connect:" + uuid.toString()))`.
pub fn compute_account_binding_nonce(mc_uuid: &str) -> Result<String> {
    let hyphenated = normalize_mc_uuid(mc_uuid)?;
    let digest = Sha256::digest(format!("reminet_connect:{hyphenated}").as_bytes());
    Ok(URL_SAFE_NO_PAD.encode(digest))
}

/// Reads `reminet_connect-common.toml` from `game_dir/config` if present, falling back to
/// production RemiNET defaults.
pub fn load_reminet_config(game_dir: &Path) -> ReminetEndpointsConfig {
    let mut cfg = ReminetEndpointsConfig::default();
    let path = game_dir.join("config").join(COMMON_CONFIG_FILE_NAME);
    let Ok(text) = fs::read_to_string(&path) else {
        return cfg;
    };
    let Ok(table) = toml::from_str::<toml::Value>(&text) else {
        return cfg;
    };
    if let Some(reminet) = table.get("reminet").and_then(toml::Value::as_table) {
        if let Some(v) = reminet
            .get("issuer")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.issuer = v.trim_end_matches('/').to_owned();
        }
        if let Some(v) = reminet
            .get("client_id")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.client_id = v.to_owned();
        }
        if let Some(port) = reminet
            .get("redirect_port")
            .and_then(toml::Value::as_integer)
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p >= 1024)
        {
            cfg.redirect_port = port;
        }
    }
    if let Some(server) = table.get("server").and_then(toml::Value::as_table) {
        if let Some(v) = server
            .get("account_url")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.account_url = v.to_owned();
        }
        if let Some(v) = server
            .get("account_handle_field")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.handle_field = v.to_owned();
        }
    }
    cfg
}

pub fn handoff_path(game_dir: &Path) -> PathBuf {
    game_dir.join("config").join(HANDOFF_FILE_NAME)
}

pub fn clear_reminet_handoff(game_dir: &Path) {
    let _ = fs::remove_file(handoff_path(game_dir));
}

/// Reads confirmed link status from `config/reminet_connect-client.properties` plus any fresh
/// pending handoff in `config/reminet_connect-handoff.json` (auto-purging expired handoffs).
pub fn read_reminet_status(game_dir: &Path, mc_uuid: Option<&str>) -> ReminetLinkStatus {
    let norm_uuid = mc_uuid.and_then(|u| normalize_mc_uuid(u).ok());
    let expected_nonce = norm_uuid
        .as_deref()
        .and_then(|u| compute_account_binding_nonce(u).ok());

    let linked_handle = read_confirmed_handle(game_dir, norm_uuid.as_deref());
    let pending = read_fresh_handoff(game_dir, expected_nonce.as_deref());

    match (linked_handle, pending) {
        (Some(handle), Some((pending_handle, mins))) => ReminetLinkStatus::Linked {
            handle,
            pending_minutes: Some(mins),
            pending_handle,
        },
        (Some(handle), None) => ReminetLinkStatus::Linked {
            handle,
            pending_minutes: None,
            pending_handle: None,
        },
        (None, Some((handle, minutes_left))) => ReminetLinkStatus::HeldPendingJoin {
            handle,
            minutes_left,
        },
        (None, None) => ReminetLinkStatus::NotLinked,
    }
}

fn read_confirmed_handle(game_dir: &Path, norm_uuid: Option<&str>) -> Option<String> {
    let path = game_dir.join("config").join(CLIENT_PROPS_FILE_NAME);
    let text = fs::read_to_string(path).ok()?;
    let target_key = norm_uuid.map(|u| format!("linked_as.{u}"));
    let mut fallback_any = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        let Some((k, v)) = line.split_once('=').or_else(|| line.split_once(':')) else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        if let Some(want) = &target_key {
            if key.eq_ignore_ascii_case(want) {
                return Some(val.to_owned());
            }
        } else if key.starts_with("linked_as.") && fallback_any.is_none() {
            fallback_any = Some(val.to_owned());
        }
    }
    fallback_any
}

fn read_fresh_handoff(
    game_dir: &Path,
    expected_nonce: Option<&str>,
) -> Option<(Option<String>, u64)> {
    let path = handoff_path(game_dir);
    let bytes = fs::read(&path).ok()?;
    let Ok(payload) = serde_json::from_slice::<HandoffPayload>(&bytes) else {
        let _ = fs::remove_file(&path);
        return None;
    };
    let Ok(expires_at) = DateTime::parse_from_rfc3339(&payload.expires_at) else {
        let _ = fs::remove_file(&path);
        return None;
    };
    let now = Utc::now();
    let remaining_secs = (expires_at.with_timezone(&Utc) - now).num_seconds();
    if remaining_secs <= 30 {
        let _ = fs::remove_file(&path);
        return None;
    }
    if let Some(want_nonce) = expected_nonce
        && payload.nonce != want_nonce
    {
        return None;
    }
    let minutes_left = ((remaining_secs + 59) / 60).max(1) as u64;
    Some((payload.handle, minutes_left))
}

/// Resolves a Minecraft username to its canonical UUID using Mojang's public profile API.
pub async fn resolve_minecraft_profile_by_username(
    net: &NetClient,
    username: &str,
) -> Result<OfficialMinecraftProfile> {
    let clean = username.trim();
    if clean.len() < 3
        || clean.len() > 16
        || !clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        bail!("Enter a valid Minecraft username (3–16 letters, numbers, or underscores)");
    }
    let url = format!(
        "https://api.mojang.com/users/profiles/minecraft/{}",
        encode_query(clean)
    );
    let prof: MojangPublicProfile = net.get_json(&url).await.with_context(|| {
        format!("Could not find Minecraft account '{clean}' on Mojang's profile service")
    })?;
    let uuid = normalize_mc_uuid(&prof.id)?;
    Ok(OfficialMinecraftProfile {
        uuid,
        username: prof.name,
    })
}

/// Starts a RemiNET OIDC Authorization Code + PKCE S256 login bound to `mc_uuid` on
/// `127.0.0.1:<redirect_port>/callback` (matching `reminet-connect`'s registered client).
pub async fn begin_reminet_login(
    net: &NetClient,
    game_dir: &Path,
    mc_uuid: &str,
    force_login: bool,
) -> Result<PendingReminetLogin> {
    let cfg = load_reminet_config(game_dir);
    let issuer = cfg.issuer.trim_end_matches('/').to_owned();
    let discovery_url = format!("{issuer}/.well-known/openid-configuration");
    let doc: OidcDiscoveryDoc = net
        .get_json(&discovery_url)
        .await
        .context("Could not reach RemiNET login server; check your connection and retry")?;
    if doc.issuer.trim_end_matches('/') != issuer {
        bail!(
            "RemiNET issuer mismatch: expected '{issuer}', server advertised '{}'",
            doc.issuer
        );
    }

    let nonce = compute_account_binding_nonce(mc_uuid)?;
    let (code_verifier, code_challenge) = generate_pkce();
    let state = random_url_token(24);

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, cfg.redirect_port)))
        .await
        .with_context(|| {
            format!(
                "Port {} is busy (close any open RemiNET login screen in Minecraft and try again)",
                cfg.redirect_port
            )
        })?;
    let redirect_uri = format!("http://127.0.0.1:{}/callback", cfg.redirect_port);

    let mut auth_url = format!(
        "{}?response_type=code&client_id={}&redirect_uri={}&scope=openid&state={}&nonce={}&code_challenge={}&code_challenge_method=S256",
        doc.authorization_endpoint,
        encode_query(&cfg.client_id),
        encode_query(&redirect_uri),
        encode_query(&state),
        encode_query(&nonce),
        encode_query(&code_challenge),
    );
    if force_login {
        auth_url.push_str("&prompt=login");
    }

    let tls_detected = Arc::new(AtomicBool::new(false));
    let tls_flag = Arc::clone(&tls_detected);
    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
    let (callback_tx, callback_rx) = oneshot::channel::<Result<String>>();
    let expected_state = state.clone();

    tokio::spawn(async move {
        let outcome = tokio::time::timeout(Duration::from_mins(10), async {
            loop {
                let mut stream = tokio::select! {
                    _ = &mut cancel_rx => return Err(anyhow!("RemiNET login cancelled")),
                    res = listener.accept() => res.context("loopback accept failed")?.0,
                };
                let mut buf = vec![0_u8; 8192];
                let Ok(Ok(n)) =
                    tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await
                else {
                    let _ = stream.shutdown().await;
                    continue;
                };
                if n == 0 {
                    continue;
                }
                // TLS ClientHello (0x16): browser HTTPS-Only upgraded http://127.0.0.1 to https://.
                if buf[0] == 0x16 {
                    tls_flag.store(true, Ordering::Relaxed);
                    let _ = stream.shutdown().await;
                    continue;
                }
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let target = first_line.split_whitespace().nth(1).unwrap_or("/");
                let Ok(parsed) = url::Url::parse(&format!("http://127.0.0.1{target}")) else {
                    let _ = stream.shutdown().await;
                    continue;
                };
                if parsed.path() != "/callback" {
                    write_callback_html(
                        &mut stream,
                        404,
                        false,
                        "NOT FOUND",
                        "This local address only receives RemiNET login callbacks for Miladycraft.",
                        "",
                        "You may close this tab.",
                    )
                    .await;
                    continue;
                }
                match extract_code_from_pairs(parsed.query_pairs(), &expected_state) {
                    Ok(code) => {
                        write_callback_html(
                            &mut stream,
                            200,
                            true,
                            "ACCOUNT LINKED",
                            "Your RemiNET login was received by Miladycraft Launcher. You may close this tab.",
                            "",
                            "Return to Miladycraft Launcher and press Play.",
                        )
                        .await;
                        return Ok(code);
                    }
                    Err(err) => {
                        let msg = format!("{err:#}");
                        if msg.contains("state") {
                            write_callback_html(
                                &mut stream,
                                400,
                                false,
                                "EXPIRED LINK",
                                "This login link does not match the active launcher session.",
                                "Invalid or expired login state.",
                                "Close this tab and start linking again from Miladycraft Launcher.",
                            )
                            .await;
                            continue;
                        }
                        write_callback_html(
                            &mut stream,
                            200,
                            false,
                            "LOGIN ERROR",
                            "RemiNET did not complete the login.",
                            &msg,
                            "Close this tab and try again from Miladycraft Launcher.",
                        )
                        .await;
                        return Err(err);
                    }
                }
            }
        })
        .await;

        let final_res = match outcome {
            Ok(inner) => inner,
            Err(_) => Err(anyhow!("Timed out waiting for RemiNET login in browser")),
        };
        let _ = callback_tx.send(final_res);
    });

    Ok(PendingReminetLogin {
        auth_url,
        params: ReminetExchangeParams {
            issuer,
            client_id: cfg.client_id,
            redirect_uri,
            token_endpoint: doc.token_endpoint,
            account_url: cfg.account_url,
            handle_field: cfg.handle_field,
            state,
            code_verifier,
            nonce,
        },
        tls_detected,
        cancel_tx: Some(cancel_tx),
        callback_rx,
    })
}

/// Parses a manually pasted `http://127.0.0.1:47235/callback?state=...&code=...` URL
/// (fallback when browser HTTPS-Only or a strict firewall blocks loopback redirects).
pub fn parse_manual_callback_code(raw_input: &str, expected_state: &str) -> Result<String> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        bail!("Paste the full 127.0.0.1/callback URL from your browser address bar");
    }
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let url = if let Some(q) = without_frag.split_once('?').map(|(_, q)| q) {
        url::Url::parse(&format!("http://127.0.0.1/callback?{q}"))
            .context("That does not look like a valid RemiNET callback URL")?
    } else if without_frag.contains("code=") || without_frag.contains("state=") {
        url::Url::parse(&format!("http://127.0.0.1/callback?{without_frag}"))
            .context("That does not look like a valid RemiNET callback URL")?
    } else {
        bail!("Copy the full 127.0.0.1/callback?state=...&code=... URL from your browser");
    };
    extract_code_from_pairs(url.query_pairs(), expected_state)
}

/// Exchanges the OIDC authorization code for RemiNET tokens, confirms the player's handle via
/// `/api/v1/me`, and writes the short-lived one-shot handoff file for in-game `reminet-connect`.
pub async fn complete_reminet_login(
    net: &NetClient,
    game_dir: &Path,
    params: &ReminetExchangeParams,
    code: &str,
) -> Result<ReminetHandoffReceipt> {
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", params.redirect_uri.as_str()),
        ("client_id", params.client_id.as_str()),
        ("code_verifier", params.code_verifier.as_str()),
    ];
    let resp = net
        .send_with_retry(|c| {
            c.post(&params.token_endpoint)
                .header("Accept", "application/json")
                .form(&form)
        })
        .await
        .context("Could not reach RemiNET token endpoint")?;
    let status = resp.status();
    if !status.is_success() {
        bail!("RemiNET refused the login code (HTTP {})", status.as_u16());
    }
    let token_resp: OidcTokenResponse = resp
        .json()
        .await
        .context("RemiNET returned a malformed token response")?;
    if token_resp.access_token.trim().is_empty()
        || token_resp.id_token.trim().is_empty()
        || token_resp.expires_in <= 0
    {
        bail!("RemiNET login answer lacked valid tokens");
    }

    let expires_at = Utc::now() + chrono::Duration::seconds(token_resp.expires_in);
    let minutes_left = ((token_resp.expires_in + 59) / 60).max(1) as u64;

    // Confirm account status & handle via `/api/v1/me` (same check the server performs).
    let handle = fetch_reminet_handle(
        net,
        &params.account_url,
        &params.handle_field,
        &token_resp.access_token,
    )
    .await?;

    let path = handoff_path(game_dir);
    let payload = HandoffPayload {
        schema: 1,
        issuer: params.issuer.clone(),
        client_id: params.client_id.clone(),
        access_token: token_resp.access_token,
        id_token: token_resp.id_token,
        nonce: params.nonce.clone(),
        expires_at: expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        handle: handle.clone(),
    };
    atomic_write_json(&path, &payload)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }

    Ok(ReminetHandoffReceipt {
        handle,
        expires_at: payload.expires_at,
        minutes_left,
        handoff_path: path,
    })
}

async fn fetch_reminet_handle(
    net: &NetClient,
    account_url: &str,
    handle_field: &str,
    access_token: &str,
) -> Result<Option<String>> {
    let resp = net
        .send_with_retry(|c| {
            c.get(account_url)
                .bearer_auth(access_token)
                .header("Accept", "application/json")
        })
        .await;
    let Ok(resp) = resp else {
        // Non-fatal if /api/v1/me is temporarily unreachable; server will verify on join.
        return Ok(None);
    };
    let code = resp.status().as_u16();
    if code == 401 || code == 403 {
        bail!("RemiNET did not accept this account (HTTP {code})");
    }
    if !resp.status().is_success() {
        return Ok(None);
    }
    let Ok(json) = resp.json::<Value>().await else {
        return Ok(None);
    };
    Ok(extract_dotted_string(&json, handle_field))
}

fn extract_dotted_string(root: &Value, dotted_path: &str) -> Option<String> {
    let mut cur = root;
    for seg in dotted_path.split('.') {
        cur = cur.get(seg)?;
    }
    cur.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extract_code_from_pairs<'a>(
    pairs: impl Iterator<Item = (std::borrow::Cow<'a, str>, std::borrow::Cow<'a, str>)>,
    expected_state: &str,
) -> Result<String> {
    let mut code = None;
    let mut got_state = None;
    let mut err = None;
    let mut err_desc = None;
    for (k, v) in pairs {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => got_state = Some(v.into_owned()),
            "error" => err = Some(v.into_owned()),
            "error_description" => err_desc = Some(v.into_owned()),
            _ => {}
        }
    }
    let Some(received_state) = got_state else {
        bail!("Callback URL is missing login state");
    };
    if !constant_time_eq(received_state.as_bytes(), expected_state.as_bytes()) {
        bail!("Callback URL state does not match this login attempt");
    }
    if let Some(error_code) = err {
        let detail = err_desc
            .filter(|d| !d.trim().is_empty())
            .unwrap_or(error_code);
        bail!("RemiNET login was not completed: {detail}");
    }
    code.filter(|c| !c.trim().is_empty())
        .ok_or_else(|| anyhow!("Callback URL did not contain a RemiNET login code"))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

const CALLBACK_HTML_TEMPLATE: &str = include_str!("../../../assets/reminet-callback/callback.html");
const CALLBACK_FAVICON_PNG: &[u8] =
    include_bytes!("../../../assets/reminet-callback/favicon-32x32.png");
const CALLBACK_FONT_HEI_TTF: &[u8] = include_bytes!("../../../assets/reminet-callback/Hei.ttf");
const CALLBACK_FONT_MINCHO_TTF: &[u8] =
    include_bytes!("../../../assets/reminet-callback/BIZUDMincho.ttf");
const CALLBACK_BG_WEBP: &[u8] = include_bytes!("../../../assets/reminet-callback/fallback.webp");

fn expanded_callback_template() -> &'static str {
    static TEMPLATE: OnceLock<String> = OnceLock::new();
    TEMPLATE.get_or_init(|| {
        CALLBACK_HTML_TEMPLATE
            .replace(
                "{{FAVICON_DATA_URI}}",
                &format!(
                    "data:image/png;base64,{}",
                    STANDARD.encode(CALLBACK_FAVICON_PNG)
                ),
            )
            .replace(
                "{{FONT_HEI_DATA_URI}}",
                &format!(
                    "data:font/ttf;base64,{}",
                    STANDARD.encode(CALLBACK_FONT_HEI_TTF)
                ),
            )
            .replace(
                "{{FONT_MINCHO_DATA_URI}}",
                &format!(
                    "data:font/ttf;base64,{}",
                    STANDARD.encode(CALLBACK_FONT_MINCHO_TTF)
                ),
            )
            .replace(
                "{{BG_DATA_URI}}",
                &format!(
                    "data:image/webp;base64,{}",
                    STANDARD.encode(CALLBACK_BG_WEBP)
                ),
            )
    })
}

fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Renders the authentic RemiliaNET SSO callback page (matching `reminet-connect`'s
/// `LoopbackLogin.renderPage`) in a single placeholder pass so untrusted error strings
/// cannot inject HTML or expand other placeholders.
pub fn render_callback_page(
    ok: bool,
    heading: &str,
    message: &str,
    detail: &str,
    hint: &str,
) -> String {
    let alert_html = if !ok && !detail.trim().is_empty() {
        format!(
            "<div role=\"alert\" class=\"alert alert-error auth-message\">\
             <div class=\"alert-icon\"><svg xmlns=\"http://www.w3.org/2000/svg\" width=\"20\" height=\"20\" \
             viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" \
             stroke-linecap=\"round\" stroke-linejoin=\"round\"><circle cx=\"12\" cy=\"12\" r=\"10\"></circle>\
             <line x1=\"15\" y1=\"9\" x2=\"9\" y2=\"15\"></line>\
             <line x1=\"9\" y1=\"9\" x2=\"15\" y2=\"15\"></line></svg></div>\
             <div class=\"alert-content\"><span>{}</span></div></div>",
            html_escape(detail)
        )
    } else {
        String::new()
    };

    let page_title = html_escape(if ok {
        "RemiliaNET — Account Linked"
    } else {
        "RemiliaNET — Link Error"
    });
    let heading_esc = html_escape(heading);
    let message_esc = html_escape(message);
    let hint_esc = html_escape(hint);

    let tpl = expanded_callback_template();
    let mut out = String::with_capacity(tpl.len() + 256);
    let mut rest = tpl;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let key = &after_open[..end];
        match key {
            "PAGE_TITLE" => out.push_str(&page_title),
            "ALERT_HTML" => out.push_str(&alert_html),
            "HEADING" => out.push_str(&heading_esc),
            "MESSAGE" => out.push_str(&message_esc),
            "HINT" => out.push_str(&hint_esc),
            _ => {
                out.push_str("{{");
                out.push_str(key);
                out.push_str("}}");
            }
        }
        rest = &after_open[end + 2..];
    }
    out.push_str(rest);
    out
}

async fn write_callback_html(
    stream: &mut tokio::net::TcpStream,
    status: u16,
    ok: bool,
    heading: &str,
    message: &str,
    detail: &str,
    hint: &str,
) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        _ => "Not Found",
    };
    let html = render_callback_page(ok, heading, message, detail, hint);
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nConnection: close\r\n\r\n{html}",
        html.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;
}

fn generate_pkce() -> (String, String) {
    let verifier = random_url_token(48);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

fn random_url_token(bytes: usize) -> String {
    let mut raw = vec![0_u8; bytes];
    OsRng.fill_bytes(&mut raw);
    URL_SAFE_NO_PAD.encode(raw)
}

fn encode_query(val: &str) -> String {
    utf8_percent_encode(val, NON_ALPHANUMERIC).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_binding_nonce_matches_java_reminet_connect() {
        let uuid_plain = "11111111222233334444555555555555";
        let uuid_hyph = "11111111-2222-3333-4444-555555555555";
        let n1 = compute_account_binding_nonce(uuid_plain).unwrap();
        let n2 = compute_account_binding_nonce(uuid_hyph).unwrap();
        assert_eq!(n1, n2);
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(
            b"reminet_connect:11111111-2222-3333-4444-555555555555",
        ));
        assert_eq!(n1, expected);
    }

    #[test]
    fn reads_confirmed_properties_and_auto_purges_expired_handoff() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_dir = tmp.path().join("config");
        fs::create_dir_all(&cfg_dir).unwrap();
        let mc_uuid = "11111111-2222-3333-4444-555555555555";
        let nonce = compute_account_binding_nonce(mc_uuid).unwrap();

        fs::write(
            cfg_dir.join(CLIENT_PROPS_FILE_NAME),
            format!("# RemiNET Connect\nlinked_as.{mc_uuid}=onno\n"),
        )
        .unwrap();

        // Write an expired handoff — read_reminet_status must purge it and still report Linked.
        let expired = HandoffPayload {
            schema: 1,
            issuer: DEFAULT_REMINET_ISSUER.to_owned(),
            client_id: DEFAULT_REMINET_CLIENT_ID.to_owned(),
            access_token: "a".to_owned(),
            id_token: "i".to_owned(),
            nonce: nonce.clone(),
            expires_at: (Utc::now() - chrono::Duration::seconds(5)).to_rfc3339(),
            handle: Some("onno".to_owned()),
        };
        atomic_write_json(&handoff_path(tmp.path()), &expired).unwrap();

        let st = read_reminet_status(tmp.path(), Some(mc_uuid));
        assert_eq!(
            st,
            ReminetLinkStatus::Linked {
                handle: "onno".to_owned(),
                pending_minutes: None,
                pending_handle: None,
            }
        );
        assert!(!handoff_path(tmp.path()).exists());

        // Write a fresh handoff — status reports pending refresh minutes.
        let fresh = HandoffPayload {
            schema: 1,
            issuer: DEFAULT_REMINET_ISSUER.to_owned(),
            client_id: DEFAULT_REMINET_CLIENT_ID.to_owned(),
            access_token: "a2".to_owned(),
            id_token: "i2".to_owned(),
            nonce,
            expires_at: (Utc::now() + chrono::Duration::seconds(720)).to_rfc3339(),
            handle: Some("onno2".to_owned()),
        };
        atomic_write_json(&handoff_path(tmp.path()), &fresh).unwrap();
        match read_reminet_status(tmp.path(), Some(mc_uuid)) {
            ReminetLinkStatus::Linked {
                handle,
                pending_minutes,
                pending_handle,
            } => {
                assert_eq!(handle, "onno");
                assert!(pending_minutes.unwrap_or(0) >= 11);
                assert_eq!(pending_handle.as_deref(), Some("onno2"));
            }
            other => panic!("unexpected status: {other:?}"),
        }
    }

    #[test]
    fn manual_callback_parser_validates_state_and_extracts_code() {
        let code = parse_manual_callback_code(
            "http://127.0.0.1:47235/callback?state=abc123&code=xyz789#frag",
            "abc123",
        )
        .unwrap();
        assert_eq!(code, "xyz789");

        let err = parse_manual_callback_code(
            "http://127.0.0.1:47235/callback?state=wrong&code=xyz789",
            "abc123",
        )
        .unwrap_err();
        assert!(err.to_string().contains("state"));
    }

    #[test]
    fn callback_page_uses_authentic_remilianet_visuals_and_escapes_errors() {
        let ok_html = render_callback_page(
            true,
            "ACCOUNT LINKED",
            "Your RemiNET login was received by Miladycraft Launcher.",
            "",
            "Return to Miladycraft Launcher and press Play.",
        );
        assert!(ok_html.contains("RemiliaNET"));
        assert!(ok_html.contains("halftone-canvas"));
        assert!(ok_html.contains("data:image/png;base64,"));
        assert!(ok_html.contains("data:image/webp;base64,"));
        assert!(ok_html.contains("data:font/ttf;base64,"));
        assert!(ok_html.contains("ACCOUNT LINKED"));
        assert!(!ok_html.contains("role=\"alert\""));
        assert!(!ok_html.contains("{{HEADING}}"));
        assert!(!ok_html.contains("{{BG_DATA_URI}}"));

        let err_html = render_callback_page(
            false,
            "LOGIN ERROR",
            "RemiNET did not complete the login.",
            "<script>{{HEADING}}</script>",
            "Close this tab and try again.",
        );
        assert!(err_html.contains("role=\"alert\""));
        assert!(err_html.contains("&lt;script&gt;{{HEADING}}&lt;/script&gt;"));
        assert!(!err_html.contains("<script>{{HEADING}}</script>"));
    }
}
