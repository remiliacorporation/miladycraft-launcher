use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use ss_store::{ContentStore, rename_with_retry};
use ss_types::{HashAlgorithm, HashSpec};
use tempfile::NamedTempFile;

pub const USER_AGENT: &str =
    "miladycraft-launcher/0.1 (https://github.com/remiliacorporation/miladycraft-launcher)";

/// All external service roots, overridable for offline/wiremock testing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Endpoints {
    pub mojang_version_manifest: String,
    pub mojang_resources: String,
    pub mojang_libraries: String,
    pub neoforge_maven: String,
    pub forge_maven: String,
    pub fabric_meta: String,
    pub quilt_meta: String,
    pub maven_central: String,
    pub adoptium_api: String,
    pub modrinth_api: String,
    pub curseforge_api: String,
    pub github_api: String,
    pub msa_oauth_base: String,
    pub xbl_auth: String,
    pub xsts_auth: String,
    pub minecraft_services: String,
}

impl Endpoints {
    pub fn production() -> Self {
        Self {
            mojang_version_manifest:
                "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json".to_owned(),
            mojang_resources: "https://resources.download.minecraft.net".to_owned(),
            mojang_libraries: "https://libraries.minecraft.net".to_owned(),
            neoforge_maven: "https://maven.neoforged.net/releases".to_owned(),
            forge_maven: "https://maven.minecraftforge.net".to_owned(),
            fabric_meta: "https://meta.fabricmc.net".to_owned(),
            quilt_meta: "https://meta.quiltmc.org".to_owned(),
            maven_central: "https://repo1.maven.org/maven2".to_owned(),
            adoptium_api: "https://api.adoptium.net".to_owned(),
            modrinth_api: "https://api.modrinth.com".to_owned(),
            curseforge_api: "https://api.curseforge.com".to_owned(),
            github_api: "https://api.github.com".to_owned(),
            msa_oauth_base: "https://login.microsoftonline.com/consumers/oauth2/v2.0".to_owned(),
            xbl_auth: "https://user.auth.xboxlive.com/user/authenticate".to_owned(),
            xsts_auth: "https://xsts.auth.xboxlive.com/xsts/authorize".to_owned(),
            minecraft_services: "https://api.minecraftservices.com".to_owned(),
        }
    }
}

impl Default for Endpoints {
    fn default() -> Self {
        Self::production()
    }
}

#[derive(Debug, Clone)]
pub struct DownloadOutcome {
    pub sha256: String,
    pub size: u64,
    pub source_url: String,
    pub from_cache: bool,
}

#[derive(Debug, Clone)]
pub struct ClockSkewInfo {
    pub local_utc: DateTime<Utc>,
    pub remote_utc: DateTime<Utc>,
    pub skew_seconds: i64,
}

#[derive(Debug, Clone)]
pub struct ConditionalResponse {
    pub not_modified: bool,
    pub etag: Option<String>,
    pub body: Option<Vec<u8>>,
    pub clock_skew: Option<ClockSkewInfo>,
}

/// Pure-Rust HTTP client with automatic IPv4 fallback on broken IPv6 connect failures
/// and exponential backoff respecting `Retry-After`.
#[derive(Clone)]
pub struct NetClient {
    primary: Client,
    ipv4: Client,
    pub endpoints: Arc<Endpoints>,
}

impl NetClient {
    pub fn new(endpoints: Endpoints) -> Result<Self> {
        let primary = Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_mins(2))
            .pool_max_idle_per_host(12)
            .build()
            .context("failed to build primary HTTP client")?;
        let ipv4 = Client::builder()
            .user_agent(USER_AGENT)
            .local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_mins(2))
            .pool_max_idle_per_host(12)
            .build()
            .context("failed to build IPv4 fallback HTTP client")?;
        Ok(Self {
            primary,
            ipv4,
            endpoints: Arc::new(endpoints),
        })
    }

    pub fn production() -> Result<Self> {
        Self::new(Endpoints::production())
    }

    pub fn client(&self) -> &Client {
        &self.primary
    }

    pub fn ipv4_client(&self) -> &Client {
        &self.ipv4
    }

    /// Executes a GET with automatic IPv4 retry on connect failure and bounded retry on 429/5xx.
    pub async fn get_with_retry(&self, url: &str) -> Result<Response> {
        self.send_with_retry(|client| client.get(url)).await
    }

    pub async fn send_with_retry<F>(&self, build: F) -> Result<Response>
    where
        F: Fn(&Client) -> reqwest::RequestBuilder,
    {
        let mut last_err = None;
        let mut use_ipv4 = false;
        for attempt in 0..4_u32 {
            let client = if use_ipv4 { &self.ipv4 } else { &self.primary };
            match build(client).send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if (status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error())
                        && attempt < 3
                    {
                        let delay = parse_retry_after(&resp)
                            .unwrap_or_else(|| Duration::from_millis(400 * (1_u64 << attempt)));
                        tokio::time::sleep(delay.min(Duration::from_secs(15))).await;
                        continue;
                    }
                    return Ok(resp);
                }
                Err(err) => {
                    if err.is_connect() && !use_ipv4 {
                        use_ipv4 = true;
                    }
                    last_err = Some(err);
                    if attempt < 3 {
                        tokio::time::sleep(Duration::from_millis(300 * (1_u64 << attempt))).await;
                    }
                }
            }
        }
        Err(anyhow!(
            "HTTP request failed after retries: {}",
            last_err.map_or_else(|| "unknown error".to_owned(), |e| e.to_string())
        ))
    }

    pub async fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let resp = self.get_with_retry(url).await?;
        let status = resp.status();
        if !status.is_success() {
            bail!("HTTP {status} fetching {url}");
        }
        Ok(resp.bytes().await?.to_vec())
    }

    pub async fn get_text(&self, url: &str) -> Result<String> {
        let bytes = self.get_bytes(url).await?;
        String::from_utf8(bytes).with_context(|| format!("non-UTF8 response from {url}"))
    }

    pub async fn get_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T> {
        let bytes = self.get_bytes(url).await?;
        serde_json::from_slice(&bytes).with_context(|| format!("failed to decode JSON from {url}"))
    }

    /// Conditional GET with `If-None-Match` (used for 304 no-update pointer checks).
    pub async fn get_conditional(
        &self,
        url: &str,
        etag: Option<&str>,
    ) -> Result<ConditionalResponse> {
        let resp = self
            .send_with_retry(|client| {
                let mut req = client.get(url);
                if let Some(tag) = etag {
                    req = req.header(reqwest::header::IF_NONE_MATCH, tag);
                }
                req
            })
            .await?;
        let clock_skew = detect_clock_skew(&resp);
        let new_etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        if resp.status() == StatusCode::NOT_MODIFIED {
            return Ok(ConditionalResponse {
                not_modified: true,
                etag: new_etag.or_else(|| etag.map(ToOwned::to_owned)),
                body: None,
                clock_skew,
            });
        }
        let status = resp.status();
        if !status.is_success() {
            bail!("HTTP {status} fetching {url}");
        }
        let body = resp.bytes().await?.to_vec();
        Ok(ConditionalResponse {
            not_modified: false,
            etag: new_etag,
            body: Some(body),
            clock_skew,
        })
    }

    /// Streams from ordered `sources` into `store`, computing SHA-256 and verifying
    /// `expected_hash` if provided. Tries the next source on HTTP errors OR hash mismatch.
    pub async fn download_to_store<F>(
        &self,
        store: &ContentStore,
        sources: &[String],
        expected_hash: Option<&HashSpec>,
        on_chunk: F,
    ) -> Result<DownloadOutcome>
    where
        F: Fn(u64) + Send + Sync,
    {
        if let Some(spec) = expected_hash
            && spec.algorithm == HashAlgorithm::Sha256
            && store.has(&spec.value)
        {
            let size = std::fs::metadata(store.object_path(&spec.value)?)?.len();
            return Ok(DownloadOutcome {
                sha256: spec.value.clone(),
                size,
                source_url: sources.first().cloned().unwrap_or_default(),
                from_cache: true,
            });
        }

        if sources.is_empty() {
            bail!("no download URLs available");
        }

        let mut failures = Vec::new();
        for url in sources {
            match self
                .stream_one_to_store(store, url, expected_hash, &on_chunk)
                .await
            {
                Ok(outcome) => return Ok(outcome),
                Err(err) => {
                    failures.push(format!("{url}: {err:#}"));
                }
            }
        }
        bail!(
            "all {} download source(s) failed:\n  {}",
            sources.len(),
            failures.join("\n  ")
        )
    }

    async fn stream_one_to_store<F>(
        &self,
        store: &ContentStore,
        url: &str,
        expected_hash: Option<&HashSpec>,
        on_chunk: &F,
    ) -> Result<DownloadOutcome>
    where
        F: Fn(u64) + Send + Sync,
    {
        let resp = self.get_with_retry(url).await?;
        let status = resp.status();
        if !status.is_success() {
            bail!("HTTP {status}");
        }
        let mut tmp = NamedTempFile::new_in(store.tmp_dir())?;
        let mut sha256 = Sha256::new();
        let mut sha1 = Sha1::new();
        let mut sha512 = Sha512::new();
        let need_sha1 = expected_hash.is_some_and(|h| h.algorithm == HashAlgorithm::Sha1);
        let need_sha512 = expected_hash.is_some_and(|h| h.algorithm == HashAlgorithm::Sha512);
        let mut total_bytes = 0_u64;

        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("error while streaming response body")?;
            tmp.write_all(&chunk)?;
            sha256.update(&chunk);
            if need_sha1 {
                sha1.update(&chunk);
            }
            if need_sha512 {
                sha512.update(&chunk);
            }
            total_bytes = total_bytes.saturating_add(chunk.len() as u64);
            on_chunk(chunk.len() as u64);
        }
        tmp.as_file().sync_all()?;

        let digest_sha256 = hex::encode(sha256.finalize());
        if let Some(expected) = expected_hash {
            let observed = match expected.algorithm {
                HashAlgorithm::Sha256 => digest_sha256.clone(),
                HashAlgorithm::Sha1 => hex::encode(sha1.finalize()),
                HashAlgorithm::Sha512 => hex::encode(sha512.finalize()),
            };
            if !observed.eq_ignore_ascii_case(&expected.value) {
                bail!(
                    "{} mismatch (expected {}, got {observed})",
                    expected.algorithm.as_str(),
                    expected.value
                );
            }
        }

        let tmp_path = tmp.into_temp_path();
        store.commit_temp_file(&tmp_path, &digest_sha256)?;
        Ok(DownloadOutcome {
            sha256: digest_sha256,
            size: total_bytes,
            source_url: url.to_owned(),
            from_cache: false,
        })
    }

    /// Streams directly to `dest` atomically, verifying `expected_hash` if present.
    pub async fn download_to_path<F>(
        &self,
        sources: &[String],
        dest: &Path,
        expected_hash: Option<&HashSpec>,
        on_chunk: F,
    ) -> Result<DownloadOutcome>
    where
        F: Fn(u64) + Send + Sync,
    {
        if dest.is_file()
            && let Some(expected) = expected_hash
            && let Ok(observed) = ss_types::hash_file(expected.algorithm, dest)
            && observed.eq_ignore_ascii_case(&expected.value)
        {
            let sha256 = if expected.algorithm == HashAlgorithm::Sha256 {
                observed
            } else {
                ss_types::hash_file(HashAlgorithm::Sha256, dest)?
            };
            let size = std::fs::metadata(dest)?.len();
            return Ok(DownloadOutcome {
                sha256,
                size,
                source_url: sources.first().cloned().unwrap_or_default(),
                from_cache: true,
            });
        }

        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;

        let mut failures = Vec::new();
        for url in sources {
            match self
                .stream_one_to_path(parent, dest, url, expected_hash, &on_chunk)
                .await
            {
                Ok(outcome) => return Ok(outcome),
                Err(err) => failures.push(format!("{url}: {err:#}")),
            }
        }
        bail!(
            "all {} source(s) failed for {}:\n  {}",
            sources.len(),
            dest.display(),
            failures.join("\n  ")
        )
    }

    async fn stream_one_to_path<F>(
        &self,
        parent: &Path,
        dest: &Path,
        url: &str,
        expected_hash: Option<&HashSpec>,
        on_chunk: &F,
    ) -> Result<DownloadOutcome>
    where
        F: Fn(u64) + Send + Sync,
    {
        let resp = self.get_with_retry(url).await?;
        let status = resp.status();
        if !status.is_success() {
            bail!("HTTP {status}");
        }
        let mut tmp = NamedTempFile::new_in(parent)?;
        let mut sha256 = Sha256::new();
        let mut sha1 = Sha1::new();
        let mut sha512 = Sha512::new();
        let need_sha1 = expected_hash.is_some_and(|h| h.algorithm == HashAlgorithm::Sha1);
        let need_sha512 = expected_hash.is_some_and(|h| h.algorithm == HashAlgorithm::Sha512);
        let mut total_bytes = 0_u64;

        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("error while streaming download")?;
            tmp.write_all(&chunk)?;
            sha256.update(&chunk);
            if need_sha1 {
                sha1.update(&chunk);
            }
            if need_sha512 {
                sha512.update(&chunk);
            }
            total_bytes = total_bytes.saturating_add(chunk.len() as u64);
            on_chunk(chunk.len() as u64);
        }
        tmp.as_file().sync_all()?;

        let digest_sha256 = hex::encode(sha256.finalize());
        if let Some(expected) = expected_hash {
            let observed = match expected.algorithm {
                HashAlgorithm::Sha256 => digest_sha256.clone(),
                HashAlgorithm::Sha1 => hex::encode(sha1.finalize()),
                HashAlgorithm::Sha512 => hex::encode(sha512.finalize()),
            };
            if !observed.eq_ignore_ascii_case(&expected.value) {
                bail!(
                    "{} mismatch (expected {}, got {observed})",
                    expected.algorithm.as_str(),
                    expected.value
                );
            }
        }

        let tmp_path = tmp.into_temp_path();
        rename_with_retry(&tmp_path, dest)?;
        Ok(DownloadOutcome {
            sha256: digest_sha256,
            size: total_bytes,
            source_url: url.to_owned(),
            from_cache: false,
        })
    }
}

/// Constructs ordered CurseForge direct CDN URLs (`mediafilez.forgecdn.net` primary,
/// `edge.forgecdn.net` mirror). The second path segment is unpadded (`file_id % 1000`).
pub fn curseforge_cdn_urls(file_id: u64, filename: &str) -> Vec<String> {
    let encoded: String = utf8_percent_encode(filename, NON_ALPHANUMERIC)
        .to_string()
        .replace("%2D", "-")
        .replace("%2E", ".")
        .replace("%5F", "_")
        .replace("%7E", "~");
    let high = file_id / 1000;
    let low = file_id % 1000;
    vec![
        format!("https://mediafilez.forgecdn.net/files/{high}/{low}/{encoded}"),
        format!("https://edge.forgecdn.net/files/{high}/{low}/{encoded}"),
    ]
}

pub fn parse_retry_after(resp: &Response) -> Option<Duration> {
    let raw = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(seconds) = raw.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    None
}

pub fn detect_clock_skew(resp: &Response) -> Option<ClockSkewInfo> {
    let date_header = resp.headers().get(reqwest::header::DATE)?.to_str().ok()?;
    let remote = DateTime::parse_from_rfc2822(date_header)
        .ok()?
        .with_timezone(&Utc);
    let local = Utc::now();
    let skew_seconds = (local - remote).num_seconds();
    Some(ClockSkewInfo {
        local_utc: local,
        remote_utc: remote,
        skew_seconds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn curseforge_cdn_url_strips_leading_zeros_on_second_segment() {
        let urls = curseforge_cdn_urls(5_000_007, "my mod+1.21.jar");
        assert_eq!(
            urls[0],
            "https://mediafilez.forgecdn.net/files/5000/7/my%20mod%2B1.21.jar"
        );
    }

    #[tokio::test]
    async fn download_to_store_falls_back_on_hash_mismatch() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/bad"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes("<html>captive portal</html>"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/good"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"real-jar-bytes".as_slice()))
            .mount(&server)
            .await;

        let tmp = tempfile::tempdir().unwrap();
        let store = ContentStore::open(tmp.path().join("store")).unwrap();
        let net = NetClient::production().unwrap();
        let expected = HashSpec::sha256(ss_types::sha256_bytes(b"real-jar-bytes")).unwrap();

        let outcome = net
            .download_to_store(
                &store,
                &[
                    format!("{}/bad", server.uri()),
                    format!("{}/good", server.uri()),
                ],
                Some(&expected),
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(outcome.sha256, expected.value);
        assert!(!outcome.from_cache);
        assert!(store.verify(&outcome.sha256).unwrap());
    }
}
