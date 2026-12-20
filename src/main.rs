use std::{
    collections::BTreeMap,
    env,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use axum::{extract::State, routing::post, Json, Router};
use chrono::{SecondsFormat, Utc};
use lambda_runtime::{service_fn, LambdaEvent};
use rand::Rng;
use reqwest::{header, Client};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::{net::TcpListener, task::JoinSet, time};
use tracing::{error, info, warn};
use url::Url;

const CLIENT_NAME: &str = "AskNavidrome";
const CATALOG_TYPE: &str = "AMAZON.MusicRecording";
const CATALOG_VERSION: f64 = 2.0;
const CATALOG_STATE_FILE_PREFIX: &str = "catalog-state";

#[derive(Clone)]
struct Config {
    skill_id: Option<String>,
    catalog_id: Option<String>,
    lwa_client_id: Option<String>,
    lwa_client_secret: Option<String>,
    lwa_refresh_token: Option<String>,
    data_dir: PathBuf,
    sync_interval: Duration,
    locale_country: String,
    locale_language: String,
    server_url: Url,
    username: String,
    password: String,
    api_path: String,
    api_version: String,
    http_host: IpAddr,
    http_port: u16,
}

impl Config {
    fn from_env(lambda_mode: bool) -> Result<Self> {
        let mut server_url =
            Url::parse(&required_env("NAVI_URL")?).context("NAVI_URL must be an absolute URL")?;
        if let Some(port) = optional_env("NAVI_PORT") {
            let port = port
                .parse::<u16>()
                .context("NAVI_PORT must be a valid port number")?;
            server_url
                .set_port(Some(port))
                .map_err(|_| anyhow!("NAVI_PORT is not valid for NAVI_URL"))?;
        }
        if server_url.scheme() != "https" {
            bail!("NAVI_URL must use HTTPS because Alexa streams directly from Navidrome");
        }

        let config = Self {
            skill_id: optional_env("NAVI_SKILL_ID"),
            catalog_id: optional_env("NAVI_CATALOG_ID"),
            lwa_client_id: optional_env("NAVI_LWA_CLIENT_ID"),
            lwa_client_secret: optional_env("NAVI_LWA_CLIENT_SECRET"),
            lwa_refresh_token: optional_env("NAVI_LWA_REFRESH_TOKEN"),
            data_dir: env::var_os("NAVI_DATA_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/data")),
            sync_interval: Duration::from_secs(
                env::var("NAVI_SYNC_INTERVAL_MINUTES")
                    .unwrap_or_else(|_| "360".to_owned())
                    .parse::<u64>()
                    .context("NAVI_SYNC_INTERVAL_MINUTES must be a positive integer")?
                    .checked_mul(60)
                    .filter(|seconds| *seconds > 0)
                    .ok_or_else(|| {
                        anyhow!("NAVI_SYNC_INTERVAL_MINUTES must be greater than zero")
                    })?,
            ),
            locale_country: env::var("NAVI_LOCALE_COUNTRY").unwrap_or_else(|_| "US".to_owned()),
            locale_language: env::var("NAVI_LOCALE_LANGUAGE").unwrap_or_else(|_| "en".to_owned()),
            server_url,
            username: required_env("NAVI_USER")?,
            password: required_env("NAVI_PASS")?,
            api_path: env::var("NAVI_API_PATH").unwrap_or_else(|_| "/rest".to_owned()),
            api_version: env::var("NAVI_API_VER").unwrap_or_else(|_| "1.16.1".to_owned()),
            http_host: env::var("NAVI_HTTP_HOST")
                .unwrap_or_else(|_| "127.0.0.1".to_owned())
                .parse()
                .context("NAVI_HTTP_HOST must be an IP address")?,
            http_port: env::var("NAVI_HTTP_PORT")
                .unwrap_or_else(|_| "5000".to_owned())
                .parse()
                .context("NAVI_HTTP_PORT must be a valid port number")?,
        };
        if !lambda_mode {
            config.require_catalog_config()?;
        }
        Ok(config)
    }

    fn require_catalog_config(&self) -> Result<()> {
        for (name, value) in [
            ("NAVI_SKILL_ID", &self.skill_id),
            ("NAVI_CATALOG_ID", &self.catalog_id),
            ("NAVI_LWA_CLIENT_ID", &self.lwa_client_id),
            ("NAVI_LWA_CLIENT_SECRET", &self.lwa_client_secret),
            ("NAVI_LWA_REFRESH_TOKEN", &self.lwa_refresh_token),
        ] {
            if value.is_none() {
                bail!(
                    "Required environment variable {name} is missing for catalog synchronization"
                );
            }
        }
        Ok(())
    }

    fn smapi(&self) -> Result<SmapiConfig> {
        self.require_catalog_config()?;
        Ok(SmapiConfig {
            catalog_id: self.catalog_id.clone().context("Missing NAVI_CATALOG_ID")?,
            skill_id: self.skill_id.clone().context("Missing NAVI_SKILL_ID")?,
            client_id: self
                .lwa_client_id
                .clone()
                .context("Missing NAVI_LWA_CLIENT_ID")?,
            client_secret: self
                .lwa_client_secret
                .clone()
                .context("Missing NAVI_LWA_CLIENT_SECRET")?,
            refresh_token: self
                .lwa_refresh_token
                .clone()
                .context("Missing NAVI_LWA_REFRESH_TOKEN")?,
        })
    }
}

fn required_env(name: &str) -> Result<String> {
    env::var(name).with_context(|| format!("Required environment variable {name} is missing"))
}

fn optional_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.trim().is_empty())
}

async fn send_checked(
    request: reqwest::RequestBuilder,
    context: &'static str,
) -> Result<reqwest::Response> {
    let response = request
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .with_context(|| context.to_owned())?;
    response
        .error_for_status()
        .map_err(reqwest::Error::without_url)
        .with_context(|| context.to_owned())
}

#[derive(Clone)]
struct Subsonic {
    config: Arc<Config>,
    client: Client,
}

impl Subsonic {
    fn new(config: Arc<Config>) -> Result<Self> {
        Ok(Self {
            config,
            client: Client::builder().timeout(Duration::from_secs(30)).build()?,
        })
    }

    fn endpoint(&self, method: &str) -> Result<Url> {
        let mut url = self.config.server_url.clone();
        let prefix = url.path().trim_end_matches('/');
        let api_path = self.config.api_path.trim_matches('/');
        url.set_path(&format!("{prefix}/{api_path}/{method}.view"));
        Ok(url)
    }

    fn auth_params(&self, url: &mut Url) {
        let salt = format!("{:032x}", rand::random::<u128>());
        let token = format!(
            "{:x}",
            md5::compute(format!("{}{}", self.config.password, salt))
        );
        url.query_pairs_mut()
            .append_pair("u", &self.config.username)
            .append_pair("s", &salt)
            .append_pair("t", &token)
            .append_pair("v", &self.config.api_version)
            .append_pair("c", CLIENT_NAME)
            .append_pair("f", "json");
    }

    async fn call(&self, method: &str, params: &[(&str, String)]) -> Result<Value> {
        let mut url = self.endpoint(method)?;
        self.auth_params(&mut url);
        {
            let mut query = url.query_pairs_mut();
            for (key, value) in params {
                query.append_pair(key, value);
            }
        }
        let response = send_checked(self.client.get(url), "Subsonic API request failed").await?;
        let body: Value = response
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .context("Invalid JSON from Subsonic API")?;
        let root = body.get("subsonic-response").unwrap_or(&body);
        if root.get("status").and_then(Value::as_str) == Some("failed") {
            let error = root.get("error").unwrap_or(&Value::Null);
            bail!(
                "Subsonic API error {}: {}",
                error
                    .get("code")
                    .and_then(Value::as_i64)
                    .unwrap_or_default(),
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
            );
        }
        Ok(root.clone())
    }

    async fn ping(&self) -> Result<()> {
        self.call("ping", &[]).await.map(|_| ())
    }

    async fn song(&self, id: &str) -> Result<Value> {
        let response = self.call("getSong", &[("id", id.to_owned())]).await?;
        response
            .get("song")
            .cloned()
            .ok_or_else(|| anyhow!("Navidrome did not return song {id}"))
    }

    async fn album_songs(&self, id: &str) -> Result<Vec<Value>> {
        let response = self.call("getAlbum", &[("id", id.to_owned())]).await?;
        Ok(items(response.get("album").unwrap_or(&Value::Null), "song"))
    }

    async fn all_albums(&self) -> Result<Vec<Value>> {
        let mut albums = Vec::new();
        let mut offset = 0usize;
        loop {
            let response = self
                .call(
                    "getAlbumList2",
                    &[
                        ("type", "alphabeticalByName".to_owned()),
                        ("size", "500".to_owned()),
                        ("offset", offset.to_string()),
                    ],
                )
                .await?;
            let page = items(response.get("albumList2").unwrap_or(&Value::Null), "album");
            let page_len = page.len();
            albums.extend(page);
            if page_len < 500 {
                break;
            }
            offset += page_len;
        }
        Ok(albums)
    }

    fn stream_url(&self, song_id: &str) -> Result<String> {
        let mut url = self.endpoint("stream")?;
        self.auth_params(&mut url);
        url.query_pairs_mut().append_pair("id", song_id);
        Ok(url.to_string())
    }

    fn cover_url(&self, song: &Value) -> Option<String> {
        let cover_id = string_field(song, "coverArt")?;
        let mut url = self.endpoint("getCoverArt").ok()?;
        self.auth_params(&mut url);
        url.query_pairs_mut()
            .append_pair("id", &cover_id)
            .append_pair("size", "600");
        Some(url.to_string())
    }
}

fn items(parent: &Value, key: &str) -> Vec<Value> {
    match parent.get(key) {
        Some(Value::Array(values)) => values.clone(),
        Some(Value::Object(_)) => vec![parent[key].clone()],
        _ => Vec::new(),
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(|value| match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    })
}

fn numeric_field(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or_default()
}

#[derive(Clone, Debug)]
struct Track {
    id: String,
    title: String,
    artist: String,
    album: String,
    artist_id: String,
    album_id: String,
    duration_ms: i64,
    cover_url: Option<String>,
}

impl Track {
    fn from_song(api: &Subsonic, song: &Value) -> Result<Self> {
        let id = string_field(song, "id").ok_or_else(|| anyhow!("Song has no ID"))?;
        let title = string_field(song, "title").unwrap_or_default();
        if title.trim().is_empty() {
            bail!("Song {id} has no title");
        }
        Ok(Self {
            id,
            title,
            artist: string_field(song, "artist").unwrap_or_default(),
            album: string_field(song, "album").unwrap_or_default(),
            artist_id: string_field(song, "artistId").unwrap_or_default(),
            album_id: string_field(song, "albumId").unwrap_or_default(),
            duration_ms: numeric_field(song, "duration").saturating_mul(1000),
            cover_url: api.cover_url(song),
        })
    }

    fn content_id(&self) -> String {
        format!("navidrome:track:{}", self.id)
    }

    fn metadata(&self) -> Value {
        let mut metadata = json!({
            "type": "TRACK",
            "name": {
                "speech": {"type": "PLAIN_TEXT", "text": self.title},
                "display": self.title
            },
            "authors": [{
                "name": {
                    "speech": {"type": "PLAIN_TEXT", "text": self.artist},
                    "display": self.artist
                }
            }],
            "art": {"sources": []}
        });
        if let Some(url) = &self.cover_url {
            metadata["art"]["sources"] = json!([{
                "url": url,
                "size": "X_LARGE",
                "widthPixels": 600,
                "heightPixels": 600
            }]);
        }
        metadata
    }

    fn playable_item(
        &self,
        api: &Subsonic,
        previous_enabled: bool,
        next_enabled: bool,
    ) -> Result<Value> {
        let valid_until =
            (Utc::now() + chrono::Duration::hours(12)).to_rfc3339_opts(SecondsFormat::Secs, true);
        Ok(json!({
            "id": self.content_id(),
            "playbackInfo": {"type": "DEFAULT"},
            "metadata": self.metadata(),
            "durationInMilliseconds": self.duration_ms,
            "controls": [
                {"type": "COMMAND", "name": "NEXT", "enabled": next_enabled},
                {"type": "COMMAND", "name": "PREVIOUS", "enabled": previous_enabled}
            ],
            "rules": {"feedbackEnabled": true},
            "stream": {
                "id": format!("stream-{:032x}", rand::random::<u128>()),
                "uri": api.stream_url(&self.id)?,
                "offsetInMilliseconds": 0,
                "validUntil": valid_until
            }
        }))
    }

    fn catalog_entity(&self, country: &str, language: &str, last_updated: &str) -> Value {
        let mut entity = json!({
            "id": self.content_id(),
            "names": [{"language": language, "value": self.title}],
            "popularity": {"default": 50},
            "lastUpdatedTime": last_updated
        });
        if !self.artist.is_empty() {
            entity["artists"] = json!([{
                "id": format!("navidrome:artist:{}", self.artist_id),
                "names": [{"language": language, "value": self.artist}]
            }]);
        }
        if !self.album.is_empty() {
            entity["albums"] = json!([{
                "id": format!("navidrome:album:{}", self.album_id),
                "names": [{"language": language, "value": self.album}]
            }]);
        }
        entity["locales"] = json!([{"country": country, "language": language}]);
        entity
    }
}

#[derive(Clone)]
struct AppState {
    api: Subsonic,
    sync: Option<CatalogSync>,
}

#[derive(Clone)]
struct CatalogSync {
    config: Arc<Config>,
    api: Subsonic,
    client: Client,
}

#[derive(Clone)]
struct SmapiConfig {
    skill_id: String,
    catalog_id: String,
    client_id: String,
    client_secret: String,
    refresh_token: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CatalogSnapshot {
    entities: BTreeMap<String, Value>,
}

impl CatalogSync {
    fn new(config: Arc<Config>, api: Subsonic) -> Result<Self> {
        Ok(Self {
            config,
            api,
            client: Client::builder()
                .timeout(Duration::from_secs(120))
                .build()?,
        })
    }

    async fn sync(&self) -> Result<usize> {
        let smapi = self.config.smapi()?;
        let prior = self.read_snapshot().await?;
        let current = self.fetch_catalog().await?;
        let (delta, next_snapshot) = catalog_delta(
            &prior,
            current,
            &self.config.locale_country,
            &self.config.locale_language,
        );
        if delta.is_empty() {
            info!("Navidrome catalog is up to date");
            return Ok(0);
        }
        let count = delta.len();
        let document = json!({
            "type": CATALOG_TYPE,
            "version": CATALOG_VERSION,
            "locales": [{
                "country": self.config.locale_country,
                "language": self.config.locale_language
            }],
            "entities": delta
        });
        let body = serde_json::to_vec(&document)?;
        if body.len() as u64 >= 5 * 1024 * 1024 * 1024 {
            bail!("Catalog exceeds Amazon's 5 GB single-part upload limit");
        }
        let access_token = self.access_token(&smapi).await?;
        self.upload(&smapi, &access_token, &body).await?;
        self.write_snapshot(&next_snapshot).await?;
        info!("Uploaded {count} catalog changes to Amazon");
        Ok(count)
    }

    async fn fetch_catalog(&self) -> Result<BTreeMap<String, Track>> {
        let albums = self.api.all_albums().await?;
        let mut tracks = BTreeMap::new();
        let mut pending = JoinSet::new();
        for album in albums {
            let Some(album_id) = string_field(&album, "id") else {
                continue;
            };
            let api = self.api.clone();
            pending.spawn(async move { api.album_songs(&album_id).await });
            if pending.len() >= 8 {
                collect_album_tracks(&mut pending, &self.api, &mut tracks).await?;
            }
        }
        while !pending.is_empty() {
            collect_album_tracks(&mut pending, &self.api, &mut tracks).await?;
        }
        if tracks.len() > 500_000 {
            bail!("Navidrome library exceeds Amazon's 500,000-entity catalog limit");
        }
        Ok(tracks)
    }

    async fn read_snapshot(&self) -> Result<CatalogSnapshot> {
        let path = self.snapshot_path()?;
        match tokio::fs::read(&path).await {
            Ok(data) => serde_json::from_slice(&data)
                .with_context(|| format!("Invalid catalog sync state at {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(CatalogSnapshot::default())
            }
            Err(error) => Err(error).with_context(|| format!("Could not read {}", path.display())),
        }
    }

    async fn write_snapshot(&self, snapshot: &CatalogSnapshot) -> Result<()> {
        tokio::fs::create_dir_all(&self.config.data_dir)
            .await
            .with_context(|| {
                format!(
                    "Could not create catalog state directory {}",
                    self.config.data_dir.display()
                )
            })?;
        let path = self.snapshot_path()?;
        let file_name = path
            .file_name()
            .ok_or_else(|| anyhow!("Invalid catalog sync state path"))?
            .to_string_lossy();
        let temporary_path = self.config.data_dir.join(format!("{file_name}.tmp"));
        let data = serde_json::to_vec(snapshot)?;
        tokio::fs::write(&temporary_path, data)
            .await
            .with_context(|| format!("Could not write {}", temporary_path.display()))?;
        tokio::fs::rename(&temporary_path, &path)
            .await
            .with_context(|| format!("Could not replace {}", path.display()))?;
        Ok(())
    }

    fn snapshot_path(&self) -> Result<PathBuf> {
        let smapi = self.config.smapi()?;
        let key = format!(
            "{}:{}:{}:{}",
            smapi.skill_id,
            smapi.catalog_id,
            self.config.locale_country,
            self.config.locale_language
        );
        let digest = format!("{:x}", md5::compute(key));
        Ok(self
            .config
            .data_dir
            .join(format!("{CATALOG_STATE_FILE_PREFIX}-{digest}.json")))
    }

    async fn access_token(&self, smapi: &SmapiConfig) -> Result<String> {
        let response = send_checked(
            self.client
                .post("https://api.amazon.com/auth/o2/token")
                .form(&[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", smapi.refresh_token.as_str()),
                    ("client_id", smapi.client_id.as_str()),
                    ("client_secret", smapi.client_secret.as_str()),
                    ("scope", "alexa::ask:catalogs:readwrite"),
                ]),
            "Login with Amazon token refresh failed",
        )
        .await?;
        let body: Value = response
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .context("Invalid Login with Amazon token response")?;
        body.get("access_token")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("Amazon token response did not contain access_token"))
    }

    async fn upload(&self, smapi: &SmapiConfig, token: &str, body: &[u8]) -> Result<()> {
        let api = "https://api.amazonalexa.com";
        send_checked(
            self.client
                .put(format!(
                    "{api}/v0/skills/{}/catalogs/{}",
                    smapi.skill_id, smapi.catalog_id
                ))
                .bearer_auth(token)
                .header(header::CONTENT_TYPE, "application/json"),
            "Could not associate the Amazon catalog with the skill",
        )
        .await?;
        let create = send_checked(
            self.client
                .post(format!("{api}/v0/catalogs/{}/uploads", smapi.catalog_id))
                .bearer_auth(token)
                .json(&json!({"numberOfUploadParts": 1})),
            "Could not create an Amazon catalog upload",
        )
        .await?;
        let upload: Value = create
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .context("Invalid Amazon catalog upload response")?;
        let upload_id = upload
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("Amazon upload response did not contain an upload ID"))?;
        let part = upload
            .pointer("/presignedUploadParts/0")
            .ok_or_else(|| anyhow!("Amazon upload response did not contain an upload URL"))?;
        let upload_url = part
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("Amazon upload response contained an invalid URL"))?;
        let part_number = part
            .get("partNumber")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("Amazon upload response contained an invalid part number"))?;

        let uploaded = send_checked(
            self.client
                .put(upload_url)
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.to_vec()),
            "Could not upload catalog content to Amazon S3",
        )
        .await?;
        let etag = uploaded
            .headers()
            .get(header::ETAG)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| anyhow!("Amazon S3 upload response did not contain an ETag"))?;

        send_checked(
            self.client
                .post(format!(
                    "{api}/v0/catalogs/{}/uploads/{upload_id}",
                    smapi.catalog_id
                ))
                .bearer_auth(token)
                .json(&json!({"partETags": [{"eTag": etag, "partNumber": part_number}]})),
            "Could not complete the Amazon catalog upload",
        )
        .await?;
        time::timeout(
            Duration::from_secs(30 * 60),
            self.wait_for_upload(smapi, token, upload_id),
        )
        .await
        .context("Amazon catalog upload status polling exceeded 30 minutes")??;
        Ok(())
    }

    async fn wait_for_upload(
        &self,
        smapi: &SmapiConfig,
        token: &str,
        upload_id: &str,
    ) -> Result<()> {
        for _ in 0..360 {
            let response = send_checked(
                self.client
                    .get(format!(
                        "https://api.amazonalexa.com/v0/catalogs/{}/uploads/{upload_id}",
                        smapi.catalog_id
                    ))
                    .bearer_auth(token),
                "Could not check Amazon catalog upload status",
            )
            .await?;
            let status: Value = response
                .json()
                .await
                .map_err(reqwest::Error::without_url)
                .context("Invalid Amazon upload status response")?;
            match status.get("status").and_then(Value::as_str) {
                Some("SUCCEEDED") => return Ok(()),
                Some("FAILED") => bail!(
                    "Amazon catalog upload failed validation: {}",
                    upload_failure_details(&status)
                ),
                Some("PENDING" | "PROCESSING") => time::sleep(Duration::from_secs(5)).await,
                other => bail!("Amazon returned an unexpected upload status: {other:?}"),
            }
        }
        bail!("Amazon catalog upload did not finish within 30 minutes");
    }
}

async fn collect_album_tracks(
    pending: &mut JoinSet<Result<Vec<Value>>>,
    api: &Subsonic,
    tracks: &mut BTreeMap<String, Track>,
) -> Result<()> {
    let songs = pending
        .join_next()
        .await
        .ok_or_else(|| anyhow!("Album fetch task ended unexpectedly"))???;
    for song in songs {
        match Track::from_song(api, &song) {
            Ok(track) => {
                tracks.insert(track.content_id(), track);
            }
            Err(error) => warn!("Skipping an invalid Navidrome song: {error:#}"),
        }
    }
    Ok(())
}

fn upload_failure_details(status: &Value) -> Value {
    let failures = items(status, "ingestionSteps")
        .into_iter()
        .filter(|step| step.get("status").and_then(Value::as_str) == Some("FAILED"))
        .flat_map(|step| items(&step, "errors"))
        .map(|error| {
            json!({
                "code": error.get("code").cloned().unwrap_or(Value::Null),
                "message": error.get("message").cloned().unwrap_or(Value::Null)
            })
        })
        .collect::<Vec<_>>();
    Value::Array(failures)
}

fn catalog_delta(
    prior: &CatalogSnapshot,
    tracks: BTreeMap<String, Track>,
    country: &str,
    language: &str,
) -> (Vec<Value>, CatalogSnapshot) {
    let updated_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let mut delta = Vec::new();
    let mut next = CatalogSnapshot::default();
    for (id, track) in tracks {
        let mut entity = track.catalog_entity(country, language, &updated_at);
        if let Some(old) = prior.entities.get(&id) {
            if catalog_entity_equal(old, &entity) {
                next.entities.insert(id, old.clone());
                continue;
            }
        }
        delta.push(entity.clone());
        next.entities.insert(id, std::mem::take(&mut entity));
    }
    for id in prior.entities.keys() {
        if !next.entities.contains_key(id) {
            delta.push(json!({
                "id": id,
                "lastUpdatedTime": updated_at,
                "deleted": true
            }));
        }
    }
    (delta, next)
}

fn catalog_entity_equal(left: &Value, right: &Value) -> bool {
    let mut left = left.clone();
    let mut right = right.clone();
    if let Some(object) = left.as_object_mut() {
        object.remove("lastUpdatedTime");
    }
    if let Some(object) = right.as_object_mut() {
        object.remove("lastUpdatedTime");
    }
    left == right
}

fn music_response(namespace: &str, name: &str, message_id: &str, payload: Value) -> Value {
    json!({
        "header": {
            "namespace": namespace,
            "name": name,
            "messageId": message_id,
            "payloadVersion": "1.0"
        },
        "payload": payload
    })
}

async fn handle_directive(api: &Subsonic, request: Value) -> Result<Value> {
    let namespace = request
        .pointer("/header/namespace")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let name = request
        .pointer("/header/name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let message_id = request
        .pointer("/header/messageId")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let payload = request.get("payload").unwrap_or(&Value::Null);

    match (namespace, name) {
        ("Alexa.Media.Search", "GetPlayableContent") => {
            let content_id = payload
                .pointer("/selectionCriteria/attributes")
                .and_then(Value::as_array)
                .and_then(|attributes| {
                    attributes.iter().find(|attribute| {
                        attribute.get("type").and_then(Value::as_str) == Some("TRACK")
                    })
                })
                .and_then(|attribute| attribute.get("entityId"))
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("GetPlayableContent request had no TRACK entityId"))?;
            let track_id = navidrome_id(content_id)?;
            let song = api.song(track_id).await?;
            let track = Track::from_song(api, &song)?;
            Ok(music_response(
                namespace,
                "GetPlayableContent.Response",
                message_id,
                json!({"content": {"id": track.content_id(), "metadata": track.metadata()}}),
            ))
        }
        ("Alexa.Media.Playback", "Initiate") => {
            let content_id = payload
                .get("contentId")
                .and_then(Value::as_str)
                .or_else(|| {
                    payload
                        .pointer("/selectionCriteria/attributes")
                        .and_then(Value::as_array)
                        .and_then(|attributes| {
                            attributes.iter().find(|attribute| {
                                attribute.get("type").and_then(Value::as_str) == Some("TRACK")
                            })
                        })
                        .and_then(|attribute| attribute.get("entityId"))
                        .and_then(Value::as_str)
                })
                .ok_or_else(|| anyhow!("Initiate request had no contentId"))?;
            let track_id = navidrome_id(content_id)?;
            let song = api.song(track_id).await?;
            let track = Track::from_song(api, &song)?;
            let first_item = track.playable_item(api, false, true)?;
            let queue_id = format!("{:032x}", rand::thread_rng().gen::<u128>());
            Ok(music_response(
                namespace,
                "Initiate.Response",
                message_id,
                json!({
                    "playbackMethod": {
                        "type": "ALEXA_AUDIO_PLAYER_QUEUE",
                        "id": queue_id,
                        "controls": [
                            {"type": "TOGGLE", "name": "SHUFFLE", "enabled": false, "selected": false},
                            {"type": "TOGGLE", "name": "LOOP", "enabled": false, "selected": false}
                        ],
                        "rules": {"feedback": {"type": "PREFERENCE", "enabled": true}},
                        "firstItem": first_item
                    }
                }),
            ))
        }
        ("Alexa.Audio.PlayQueue", "GetNextItem") => {
            let current_item = payload
                .pointer("/currentItemReference/id")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("GetNextItem request had no currentItemReference.id"))?;
            let current_id = navidrome_id(current_item)?;
            let current = api.song(current_id).await?;
            let album_id = string_field(&current, "albumId").unwrap_or_default();
            let mut songs = if album_id.is_empty() {
                Vec::new()
            } else {
                api.album_songs(&album_id).await?
            };
            songs.sort_by_key(|song| {
                (
                    numeric_field(song, "discNumber"),
                    numeric_field(song, "track"),
                )
            });
            let current_index = songs
                .iter()
                .position(|song| string_field(song, "id").as_deref() == Some(current_id));
            let next_index =
                current_index.and_then(|index| (index + 1 < songs.len()).then_some(index + 1));
            let item = match next_index {
                Some(index) => {
                    let track = Track::from_song(api, &songs[index])?;
                    track.playable_item(api, true, index + 1 < songs.len())?
                }
                None => Value::Null,
            };
            Ok(music_response(
                namespace,
                "GetNextItem.Response",
                message_id,
                json!({"isQueueFinished": item.is_null(), "item": item}),
            ))
        }
        ("Alexa.Audio.PlayQueue", "GetPreviousItem") => {
            let current_item = payload
                .pointer("/currentItemReference/id")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("GetPreviousItem request had no currentItemReference.id"))?;
            let current_id = navidrome_id(current_item)?;
            let current = api.song(current_id).await?;
            let album_id = string_field(&current, "albumId").unwrap_or_default();
            let mut songs = if album_id.is_empty() {
                Vec::new()
            } else {
                api.album_songs(&album_id).await?
            };
            songs.sort_by_key(|song| {
                (
                    numeric_field(song, "discNumber"),
                    numeric_field(song, "track"),
                )
            });
            let previous_index = songs
                .iter()
                .position(|song| string_field(song, "id").as_deref() == Some(current_id))
                .and_then(|index| index.checked_sub(1));
            match previous_index {
                Some(index) => {
                    let track = Track::from_song(api, &songs[index])?;
                    Ok(music_response(
                        namespace,
                        "GetPreviousItem.Response",
                        message_id,
                        json!({"item": track.playable_item(api, index > 0, true)?}),
                    ))
                }
                None => Ok(music_response(
                    "Alexa.Media",
                    "ErrorResponse",
                    message_id,
                    json!({
                        "type": "ITEM_NOT_FOUND",
                        "message": "There is no previous item."
                    }),
                )),
            }
        }
        _ => bail!("Unsupported Music Skill directive: {namespace}.{name}"),
    }
}

fn navidrome_id(content_id: &str) -> Result<&str> {
    content_id
        .strip_prefix("navidrome:track:")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow!("Unsupported Music Skill content ID"))
}

async fn alexa_http(
    State(state): State<AppState>,
    Json(request): Json<Value>,
) -> Result<Json<Value>, (axum::http::StatusCode, String)> {
    handle_directive(&state.api, request)
        .await
        .map(Json)
        .map_err(|error| {
            error!("Music Skill directive failed: {error:#}");
            (axum::http::StatusCode::BAD_GATEWAY, error.to_string())
        })
}

async fn lambda_handler(state: &AppState, request: Value) -> Result<Value> {
    if request.get("source").and_then(Value::as_str) == Some("asknavidrome.catalog-sync") {
        let sync = state
            .sync
            .as_ref()
            .ok_or_else(|| anyhow!("Catalog sync event received without SMAPI configuration"))?;
        let count = sync.sync().await?;
        return Ok(json!({"status": "synced", "changedEntities": count}));
    }
    handle_directive(&state.api, request).await
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(env::var("RUST_LOG").unwrap_or_else(|_| "info".to_owned()))
        .with_target(false)
        .init();

    if env::var_os("AWS_LAMBDA_RUNTIME_API").is_some() {
        let config = Arc::new(Config::from_env(true)?);
        let api = Subsonic::new(config.clone())?;
        let sync = if config.smapi().is_ok() {
            Some(CatalogSync::new(config, api.clone())?)
        } else {
            None
        };
        let state = AppState { api, sync };
        lambda_runtime::run(service_fn(move |event: LambdaEvent<Value>| {
            let state = state.clone();
            async move {
                lambda_handler(&state, event.payload)
                    .await
                    .map_err(|error| -> lambda_runtime::Error { error.into() })
            }
        }))
        .await
        .map_err(|error| anyhow!("Lambda runtime failed: {error}"))?;
        return Ok(());
    }

    let config = Arc::new(Config::from_env(false)?);
    let api = Subsonic::new(config.clone())?;
    if let Err(error) = api.ping().await {
        warn!("Could not connect to Navidrome at startup: {error:#}");
    } else {
        info!("Connected to Navidrome");
    }

    let sync = CatalogSync::new(config.clone(), api.clone())?;
    let background_sync = sync.clone();
    tokio::spawn(async move {
        if let Err(error) = background_sync.sync().await {
            error!("Initial catalog sync failed: {error:#}");
        }
        let mut interval = time::interval(background_sync.config.sync_interval);
        interval.tick().await;
        loop {
            interval.tick().await;
            if let Err(error) = background_sync.sync().await {
                error!("Periodic catalog sync failed: {error:#}");
            }
        }
    });

    let state = AppState {
        api,
        sync: Some(sync),
    };
    let address = SocketAddr::new(config.http_host, config.http_port);
    let listener = TcpListener::bind(address).await?;
    info!("AskNavidrome Music Skill service listening on {address}");
    let router = Router::new().route("/", post(alexa_http)).with_state(state);
    axum::serve(listener, router).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Query, routing::get};
    use std::collections::HashMap;

    fn test_track(id: &str, title: &str) -> Track {
        Track {
            id: id.to_owned(),
            title: title.to_owned(),
            artist: "Example Artist".to_owned(),
            album: "Example Album".to_owned(),
            artist_id: "artist-id".to_owned(),
            album_id: "album-id".to_owned(),
            duration_ms: 60_000,
            cover_url: None,
        }
    }

    async fn fake_song(Query(query): Query<HashMap<String, String>>) -> Json<Value> {
        let id = query.get("id").map(String::as_str).unwrap_or("one");
        let track_number = if id == "two" { 2 } else { 1 };
        Json(json!({
            "subsonic-response": {
                "status": "ok",
                "song": {
                    "id": id,
                    "title": format!("Track {id}"),
                    "artist": "Test Artist",
                    "artistId": "artist",
                    "album": "Test Album",
                    "albumId": "album",
                    "duration": 120,
                    "track": track_number
                }
            }
        }))
    }

    async fn fake_album() -> Json<Value> {
        Json(json!({
            "subsonic-response": {
                "status": "ok",
                "album": {
                    "song": [
                        {"id": "one", "title": "Track one", "artist": "Test Artist", "album": "Test Album", "albumId": "album", "track": 1, "duration": 120},
                        {"id": "two", "title": "Track two", "artist": "Test Artist", "album": "Test Album", "albumId": "album", "track": 2, "duration": 120}
                    ]
                }
            }
        }))
    }

    async fn fake_album_list(Query(query): Query<HashMap<String, String>>) -> Json<Value> {
        assert_eq!(
            query.get("type").map(String::as_str),
            Some("alphabeticalByName")
        );
        assert_eq!(query.get("size").map(String::as_str), Some("500"));
        Json(json!({
            "subsonic-response": {
                "status": "ok",
                "albumList2": {"album": []}
            }
        }))
    }

    async fn test_api() -> Subsonic {
        let app = Router::new()
            .route("/rest/getSong.view", get(fake_song))
            .route("/rest/getAlbum.view", get(fake_album))
            .route("/rest/getAlbumList2.view", get(fake_album_list));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let config = Config {
            skill_id: None,
            catalog_id: None,
            lwa_client_id: None,
            lwa_client_secret: None,
            lwa_refresh_token: None,
            data_dir: PathBuf::from("/tmp"),
            sync_interval: Duration::from_secs(60),
            locale_country: "US".to_owned(),
            locale_language: "en".to_owned(),
            server_url: Url::parse(&format!("http://{address}")).unwrap(),
            username: "test".to_owned(),
            password: "test".to_owned(),
            api_path: "/rest".to_owned(),
            api_version: "1.16.1".to_owned(),
            http_host: "127.0.0.1".parse().unwrap(),
            http_port: 5000,
        };
        Subsonic::new(Arc::new(config)).unwrap()
    }

    #[test]
    fn catalog_delta_includes_new_changed_and_deleted_entities_only() {
        let prior = CatalogSnapshot {
            entities: BTreeMap::from([
                (
                    "navidrome:track:old".to_owned(),
                    test_track("old", "Old title").catalog_entity(
                        "US",
                        "en",
                        "2024-01-01T00:00:00Z",
                    ),
                ),
                (
                    "navidrome:track:changed".to_owned(),
                    test_track("changed", "Before").catalog_entity(
                        "US",
                        "en",
                        "2024-01-01T00:00:00Z",
                    ),
                ),
            ]),
        };
        let current = BTreeMap::from([
            (
                "navidrome:track:changed".to_owned(),
                test_track("changed", "After"),
            ),
            (
                "navidrome:track:new".to_owned(),
                test_track("new", "New title"),
            ),
        ]);
        let (delta, snapshot) = catalog_delta(&prior, current, "US", "en");
        assert_eq!(delta.len(), 3);
        assert!(delta.iter().any(|entity| entity["deleted"] == true));
        assert!(snapshot.entities.contains_key("navidrome:track:new"));
        assert!(!snapshot.entities.contains_key("navidrome:track:old"));
    }

    #[test]
    fn unchanged_catalog_entities_are_not_reuploaded() {
        let old_track = test_track("one", "Same title");
        let old = old_track.catalog_entity("US", "en", "2024-01-01T00:00:00Z");
        let prior = CatalogSnapshot {
            entities: BTreeMap::from([("navidrome:track:one".to_owned(), old)]),
        };
        let (delta, snapshot) = catalog_delta(
            &prior,
            BTreeMap::from([("navidrome:track:one".to_owned(), old_track)]),
            "US",
            "en",
        );
        assert!(delta.is_empty());
        assert_eq!(
            snapshot.entities["navidrome:track:one"]["lastUpdatedTime"],
            "2024-01-01T00:00:00Z"
        );
    }

    #[test]
    fn music_response_uses_directive_response_envelope() {
        let response = music_response(
            "Alexa.Media.Search",
            "GetPlayableContent.Response",
            "message-id",
            json!({"content": {"id": "navidrome:track:one"}}),
        );
        assert_eq!(response["header"]["namespace"], "Alexa.Media.Search");
        assert_eq!(response["header"]["name"], "GetPlayableContent.Response");
        assert_eq!(response["header"]["messageId"], "message-id");
        assert_eq!(response["payload"]["content"]["id"], "navidrome:track:one");
    }

    #[tokio::test]
    async fn music_search_and_initiate_return_catalogued_content_and_stream() {
        let api = test_api().await;
        let search = handle_directive(
            &api,
            json!({
                "header": {
                    "namespace": "Alexa.Media.Search",
                    "name": "GetPlayableContent",
                    "messageId": "search-id"
                },
                "payload": {
                    "selectionCriteria": {
                        "attributes": [{"type": "TRACK", "entityId": "navidrome:track:one"}]
                    }
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            search["payload"]["content"]["metadata"]["name"]["display"],
            "Track one"
        );

        let initiate = handle_directive(
            &api,
            json!({
                "header": {
                    "namespace": "Alexa.Media.Playback",
                    "name": "Initiate",
                    "messageId": "initiate-id"
                },
                "payload": {"contentId": "navidrome:track:one"}
            }),
        )
        .await
        .unwrap();
        assert!(
            initiate["payload"]["playbackMethod"]["firstItem"]["stream"]["uri"]
                .as_str()
                .unwrap()
                .contains("/rest/stream.view")
        );
    }

    #[tokio::test]
    async fn queue_returns_the_next_album_track_then_marks_queue_finished() {
        let api = test_api().await;
        let request = |current_id: &str| {
            json!({
                "header": {
                    "namespace": "Alexa.Audio.PlayQueue",
                    "name": "GetNextItem",
                    "messageId": "next-id"
                },
                "payload": {
                    "currentItemReference": {"id": current_id}
                }
            })
        };
        let next = handle_directive(&api, request("navidrome:track:one"))
            .await
            .unwrap();
        assert_eq!(next["payload"]["item"]["id"], "navidrome:track:two");

        let finished = handle_directive(&api, request("navidrome:track:two"))
            .await
            .unwrap();
        assert_eq!(finished["payload"]["isQueueFinished"], true);
        assert!(finished["payload"]["item"].is_null());
    }

    #[tokio::test]
    async fn catalog_enumeration_uses_supported_paged_album_list() {
        let api = test_api().await;
        assert!(api.all_albums().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn previous_item_returns_prior_track_or_item_not_found() {
        let api = test_api().await;
        let request = |current_id: &str| {
            json!({
                "header": {
                    "namespace": "Alexa.Audio.PlayQueue",
                    "name": "GetPreviousItem",
                    "messageId": "previous-id"
                },
                "payload": {
                    "currentItemReference": {"id": current_id}
                }
            })
        };
        let previous = handle_directive(&api, request("navidrome:track:two"))
            .await
            .unwrap();
        assert_eq!(previous["payload"]["item"]["id"], "navidrome:track:one");

        let first = handle_directive(&api, request("navidrome:track:one"))
            .await
            .unwrap();
        assert_eq!(first["header"]["namespace"], "Alexa.Media");
        assert_eq!(first["header"]["name"], "ErrorResponse");
        assert_eq!(first["payload"]["type"], "ITEM_NOT_FOUND");
    }
}
