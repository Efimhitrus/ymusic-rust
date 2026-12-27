//! Клиент HTTP API Яндекс Музыки (неофициальный, no auth / OAuth).
//!
//! Эндпоинты и заголовки взяты из оригинального мода и библиотеки MarshalX:
//!   * заголовки `X-Yandex-Music-Client: YandexMusicDesktopAppWindows/<ver>`,
//!     `X-Yandex-Music-Frontend: new`, `X-Yandex-Music-Without-Invocation-Info: 1`;
//!   * подпись `get-file-info` HMAC-SHA256 (см. `crypto.rs`);
//!   * OAuth Device Flow через `oauth.yandex.ru` (client_id Android-приложения).

use crate::crypto::hmac_sign;
use crate::models::*;
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use rand::distributions::Alphanumeric;
use rand::Rng;
use reqwest::StatusCode;
use serde_json::{json, Value};
use std::sync::RwLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const API_BASE: &str = "https://api.music.yandex.net";
pub const OAUTH_BASE: &str = "https://oauth.yandex.ru";
pub const CLIENT_ID: &str = "23cabbbdc6cd418abb4b39c32c41195d";
pub const CLIENT_SECRET: &str = "53bc75238f0c4d08a118e51fe9203300";
pub const CLIENT_VERSION: &str = "5.132.0";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Lossless,
    Nq,
    Lq,
}

impl Quality {
    pub fn as_str(self) -> &'static str {
        match self {
            Quality::Lossless => "lossless",
            Quality::Nq => "nq",
            Quality::Lq => "lq",
        }
    }

    pub fn from_str(s: &str) -> Quality {
        match s {
            "lq" => Quality::Lq,
            "nq" => Quality::Nq,
            _ => Quality::Lossless,
        }
    }

    /// Подпись для русского интерфейса/CLI (не зависит от текущего языка).
    pub fn label_ru(self) -> &'static str {
        match self {
            Quality::Lossless => "Максимальное (FLAC / AAC 256)",
            Quality::Nq => "Высокое (AAC 192)",
            Quality::Lq => "Низкое (MP3 192)",
        }
    }

    /// Подпись на заданном языке интерфейса.
    pub fn label_lang(self, lang: crate::i18n::Lang) -> &'static str {
        use crate::i18n::tlang;
        match self {
            Quality::Lossless => tlang(
                lang,
                "Максимальное (FLAC / AAC 256)",
                "Maximum (FLAC / AAC 256)",
            ),
            Quality::Nq => tlang(lang, "Высокое (AAC 192)", "High (AAC 192)"),
            Quality::Lq => tlang(lang, "Низкое (MP3 192)", "Low (MP3 192)"),
        }
    }

    /// Подпись на текущем языке интерфейса (ru/en).
    pub fn label(self) -> &'static str {
        self.label_lang(crate::i18n::current())
    }
}

pub fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(format!("YandexMusicRust/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(4)
        .build()
        .context(crate::i18n::t(
            "не удалось создать HTTP-клиент",
            "failed to create HTTP client",
        ))
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let t: String = s.chars().take(max).collect();
        format!("{t}…")
    }
}

/// Развернуть `{invocationInfo, result}` (старый формат) в сам объект.
fn unwrap_result(v: Value) -> Value {
    if let Some(obj) = v.as_object() {
        if obj.contains_key("result")
            && obj.keys().all(|k| k == "result" || k == "invocationInfo")
        {
            return v.get("result").cloned().unwrap_or(Value::Null);
        }
    }
    v
}

fn error_message(v: &Value) -> Option<String> {
    match v.get("error") {
        Some(Value::String(s)) if !s.is_empty() => return Some(s.clone()),
        Some(Value::Object(o)) => {
            if let Some(m) = o.get("message").and_then(Value::as_str) {
                return Some(m.to_string());
            }
            if let Some(m) = o.get("error").and_then(Value::as_str) {
                return Some(m.to_string());
            }
        }
        _ => {}
    }
    None
}

fn parse_response(status: StatusCode, text: &str) -> Result<Value> {
    let parsed: std::result::Result<Value, _> = serde_json::from_str(text);
    if !status.is_success() {
        let msg = match &parsed {
            Ok(v) => error_message(v)
                .unwrap_or_else(|| format!("HTTP {}: {}", status.as_u16(), truncate(text, 160))),
            Err(_) => format!("HTTP {}: {}", status.as_u16(), truncate(text, 160)),
        };
        bail!("{msg}");
    }
    match parsed {
        Ok(v) => {
            let v = unwrap_result(v);
            if let Some(msg) = error_message(&v) {
                bail!("{msg}");
            }
            if let Some(obj) = v.as_object() {
                // Например {"result": "ok"} после unwrap — это нормально.
                if obj.is_empty() && text.trim() != "{}" {
                    bail!("{}", crate::i18n::t("пустой ответ API", "empty API response"));
                }
            }
            Ok(v)
        }
        Err(_) => bail!(
            "{}: {}",
            crate::i18n::t("некорректный JSON ответа API", "invalid API JSON response"),
            truncate(text, 120)
        ),
    }
}

pub struct Api {
    http: reqwest::Client,
    token: RwLock<Option<String>>,
}

impl Api {
    pub fn new(token: Option<String>) -> Result<Self> {
        Ok(Self {
            http: http_client()?,
            token: RwLock::new(token.filter(|t| !t.is_empty())),
        })
    }

    pub fn set_token(&self, token: Option<String>) {
        if let Ok(mut guard) = self.token.write() {
            *guard = token.filter(|t| !t.is_empty());
        }
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub fn has_token(&self) -> bool {
        self.token
            .read()
            .map(|g| g.as_deref().map(|t| !t.is_empty()).unwrap_or(false))
            .unwrap_or(false)
    }

    fn auth_header(&self) -> Option<String> {
        self.token
            .read()
            .ok()
            .and_then(|g| g.clone())
            .map(|t| format!("OAuth {t}"))
    }

    fn with_headers(&self, rb: reqwest::RequestBuilder, auth: bool) -> reqwest::RequestBuilder {
        let mut rb = rb
            .header(
                "X-Yandex-Music-Client",
                format!("YandexMusicDesktopAppWindows/{CLIENT_VERSION}"),
            )
            .header("X-Yandex-Music-Frontend", "new")
            .header("X-Yandex-Music-Without-Invocation-Info", "1");
        if auth {
            if let Some(h) = self.auth_header() {
                rb = rb.header("Authorization", h);
            }
        }
        rb
    }

    fn api_url(&self, path: &str) -> String {
        format!("{API_BASE}{path}")
    }

    async fn get_json(&self, path_and_query: &str) -> Result<Value> {
        let rb = self.with_headers(self.http.get(self.api_url(path_and_query)), true);
        let resp = rb
            .send()
            .await
            .with_context(|| format!("GET {path_and_query}"))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .with_context(|| {
                format!(
                    "{} GET {path_and_query}",
                    crate::i18n::t("чтение ответа", "reading response")
                )
            })?;
        parse_response(status, &text).with_context(|| format!("GET {path_and_query}"))
    }

    async fn post_form_json(&self, path: &str, form: &[(&str, &str)]) -> Result<Value> {
        let rb = self.with_headers(self.http.post(self.api_url(path)).form(form), true);
        let resp = rb.send().await.with_context(|| format!("POST {path}"))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .with_context(|| {
                format!(
                    "{} POST {path}",
                    crate::i18n::t("чтение ответа", "reading response")
                )
            })?;
        parse_response(status, &text).with_context(|| format!("POST {path}"))
    }

    async fn post_json(&self, path: &str, body: &Value) -> Result<Value> {
        let rb = self.with_headers(self.http.post(self.api_url(path)).json(body), true);
        let resp = rb.send().await.with_context(|| format!("POST {path}"))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .with_context(|| {
                format!(
                    "{} POST {path}",
                    crate::i18n::t("чтение ответа", "reading response")
                )
            })?;
        parse_response(status, &text).with_context(|| format!("POST {path}"))
    }

    // ---------------------------------------------------------------- профиль

    pub async fn account_about(&self) -> Result<Profile> {
        let v = self.get_json("/account/about").await?;
        let uid = v
            .get("uid")
            .and_then(|x| {
                x.as_u64()
                    .or_else(|| x.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .ok_or_else(|| {
                anyhow!(crate::i18n::t(
                    "в ответе нет uid (войдите в аккаунт)",
                    "no uid in response (please sign in)"
                ))
            })?;
        let login = jstr_at(&v, "login").unwrap_or_default();
        let name = jstr_at(&v, "displayName")
            .filter(|s| !s.is_empty())
            .or_else(|| jstr_at(&v, "fullName").filter(|s| !s.is_empty()))
            .unwrap_or_else(|| login.clone());
        let has_plus = v
            .get("hasPlus")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok(Profile {
            uid,
            login,
            name,
            has_plus,
        })
    }

    // ---------------------------------------------------------------- треки

    pub async fn get_tracks(&self, ids: &[String]) -> Result<Vec<Track>> {
        let mut out = Vec::new();
        for chunk in ids.chunks(50) {
            let joined = chunk.join(",");
            let path = format!(
                "/tracks?trackIds={}&removeDuplicates=false&withProgress=true",
                urlencoding::encode(&joined)
            );
            let v = self.get_json(&path).await?;
            let list = if let Some(a) = v.as_array() {
                a.clone()
            } else if let Some(a) = v.get("tracks").and_then(Value::as_array) {
                a.clone()
            } else {
                Vec::new()
            };
            for item in &list {
                if let Some(t) = Track::from_json(item) {
                    out.push(t);
                }
            }
        }
        Ok(out)
    }

    // ---------------------------------------------------------------- поиск

    pub async fn search(&self, text: &str, page: u32) -> Result<SearchResults> {
        let path = format!(
            "/search?text={}&type=all&page={}&nocorrect=false&nosave=true",
            urlencoding::encode(text.trim()),
            page
        );
        let v = self.get_json(&path).await?;

        let mut tracks: Vec<Track> = Vec::new();
        if let Some(t) = v.get("tracks").and_then(|t| t.get("results")).and_then(Value::as_array) {
            tracks = t.iter().filter_map(Track::from_json).collect();
        }
        let albums = v
            .get("albums")
            .and_then(|a| a.get("results"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(AlbumCard::from_json).collect())
            .unwrap_or_default();
        let artists = v
            .get("artists")
            .and_then(|a| a.get("results"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(ArtistCard::from_json).collect())
            .unwrap_or_default();
        let playlists = v
            .get("playlists")
            .and_then(|a| a.get("results"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(PlaylistCard::from_json).collect())
            .unwrap_or_default();

        Ok(SearchResults {
            query: text.trim().to_string(),
            tracks,
            albums,
            artists,
            playlists,
        })
    }

    // ---------------------------------------------------------------- главная

    pub async fn home(&self) -> Result<Vec<HomeBlock>> {
        let path = "/landing3?blocks=personal-playlists,new-releases,chart";
        let v = self.get_json(path).await?;
        let mut blocks = Vec::new();
        for block in arr(&v, "blocks") {
            let title = jstr_at(block, "title").unwrap_or_default();
            let entities = arr(block, "entities");
            let mut albums: Vec<AlbumCard> = Vec::new();
            let mut tracks: Vec<Track> = Vec::new();
            let mut playlists: Vec<PlaylistCard> = Vec::new();
            for ent in entities {
                let etype = jstr_at(ent, "type").unwrap_or_default();
                let data = ent.get("data").cloned().unwrap_or(Value::Null);
                if data.get("chart").is_some() || etype == "chart-item" {
                    if let Some(t) = data.get("track").and_then(Track::from_json) {
                        tracks.push(t);
                    }
                } else if etype == "album" || data.get("trackCount").is_some() && data.get("artists").is_some() {
                    if let Some(a) = AlbumCard::from_json(&data) {
                        albums.push(a);
                    }
                } else if etype == "playlist" || data.get("playlistUuid").is_some() {
                    if let Some(p) = PlaylistCard::from_json(&data) {
                        playlists.push(p);
                    }
                } else if data.get("title").is_some() && data.get("durationMs").is_some() {
                    if let Some(t) = Track::from_json(&data) {
                        tracks.push(t);
                    }
                }
            }
            let kind = if !albums.is_empty() {
                albums.truncate(18);
                HomeBlockKind::Albums(albums)
            } else if !tracks.is_empty() {
                tracks.truncate(10);
                HomeBlockKind::Tracks(tracks)
            } else if !playlists.is_empty() {
                playlists.truncate(18);
                HomeBlockKind::Playlists(playlists)
            } else {
                HomeBlockKind::Empty
            };
            if !matches!(kind, HomeBlockKind::Empty) {
                blocks.push(HomeBlock { title, kind });
            }
        }
        Ok(blocks)
    }

    // ---------------------------------------------------------------- чарт

    pub async fn chart(&self) -> Result<ChartPage> {
        let v = self.get_json("/landing3/chart").await?;
        let chart = v.get("chart").cloned().unwrap_or(Value::Null);
        let mut tracks = Vec::new();
        for item in arr(&chart, "tracks") {
            let t = item
                .get("track")
                .and_then(Track::from_json)
                .or_else(|| Track::from_json(item));
            if let Some(t) = t {
                if !DownloadInfo::is_ad_track(&t) {
                    tracks.push(t);
                }
            }
        }
        if tracks.is_empty() {
            // Запасной путь: чарт как обычный плейлист.
            if let Some(uuid) = jstr_at(&chart, "playlistUuid") {
                let pl = self.playlist(&uuid).await?;
                tracks = pl.tracks;
            }
        }
        Ok(ChartPage {
            title: jstr_at(&chart, "title")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| crate::i18n::t("Чарт", "Chart").to_string()),
            description: jstr_at(&v, "chartDescription")
                .or_else(|| jstr_at(&chart, "chartDescription"))
                .unwrap_or_else(|| {
                    crate::i18n::t(
                        "Треки, популярные на Яндекс Музыке прямо сейчас",
                        "Tracks trending on Yandex Music right now",
                    )
                    .to_string()
                }),
            tracks,
        })
    }

    // ---------------------------------------------------------------- плейлист

    pub async fn playlist(&self, uuid: &str) -> Result<PlaylistFull> {
        let path = format!("/playlist/{}", urlencoding::encode(uuid));
        let v = self.get_json(&path).await?;
        let mut tracks: Vec<Track> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        for item in arr(&v, "tracks") {
            if let Some(t) = item.get("track").and_then(Track::from_json) {
                tracks.push(t);
            } else if let Some(t) = Track::from_json(item) {
                if item.get("title").is_some() {
                    tracks.push(t);
                } else {
                    missing.push(t.id);
                }
            }
        }
        if !missing.is_empty() {
            let fetched = self.get_tracks(&missing).await.unwrap_or_default();
            let mut by_id: std::collections::HashMap<String, Track> =
                fetched.into_iter().map(|t| (t.id.clone(), t)).collect();
            for id in &missing {
                if let Some(t) = by_id.remove(id) {
                    tracks.push(t);
                }
            }
        }
        let owner = v
            .get("owner")
            .and_then(|o| jstr_at(o, "name"))
            .unwrap_or_default();
        Ok(PlaylistFull {
            uuid: jstr_at(&v, "playlistUuid")
                .or_else(|| jstr_at(&v, "uuid"))
                .unwrap_or_else(|| uuid.to_string()),
            title: jstr_at(&v, "title")
                .unwrap_or_else(|| crate::i18n::t("Плейлист", "Playlist").to_string()),
            owner,
            cover_uri: pick_cover(&v),
            tracks,
        })
    }

    // ---------------------------------------------------------------- альбом

    pub async fn album(&self, id: &str) -> Result<AlbumFull> {
        let path = format!(
            "/albums/{}/with-tracks?resumeStream=false&richTracks=true&withListeningFinished=false",
            urlencoding::encode(id)
        );
        let v = self.get_json(&path).await?;
        let mut ids: Vec<String> = Vec::new();
        let mut embedded: std::collections::HashMap<String, Track> = std::collections::HashMap::new();
        for volume in arr(&v, "volumes") {
            if let Some(items) = volume.as_array() {
                for item in items {
                    if let Some(t) = Track::from_json(item) {
                        ids.push(t.id.clone());
                        if item.get("title").is_some() {
                            embedded.insert(t.id.clone(), t);
                        }
                    }
                }
            }
        }
        let mut need: Vec<String> = ids
            .iter()
            .filter(|id| !embedded.contains_key(*id))
            .cloned()
            .collect();
        need.dedup();
        if !need.is_empty() {
            if let Ok(fetched) = self.get_tracks(&need).await {
                for t in fetched {
                    embedded.insert(t.id.clone(), t);
                }
            }
        }
        let tracks: Vec<Track> = ids
            .iter()
            .filter_map(|id| embedded.get(id).cloned())
            .collect();

        Ok(AlbumFull {
            id: jstr_at(&v, "id").unwrap_or_else(|| id.to_string()),
            title: jstr_at(&v, "title")
                .unwrap_or_else(|| crate::i18n::t("Альбом", "Album").to_string()),
            artists: ArtistRef::from_list(&v, "artists"),
            year: v.get("year").and_then(Value::as_i64).map(|x| x as i32),
            genre: jstr_at(&v, "genre"),
            cover_uri: pick_cover(&v),
            tracks,
        })
    }

    // ---------------------------------------------------------------- артист

    pub async fn artist(&self, id: &str) -> Result<ArtistFull> {
        let brief_path = format!("/artists/{}/brief-info", urlencoding::encode(id));
        let brief = self.get_json(&brief_path).await?;
        let artist = brief.get("artist").cloned().unwrap_or(Value::Null);
        let card = ArtistCard::from_json(&artist)
            .or_else(|| ArtistCard::from_json(&brief))
            .unwrap_or(ArtistCard {
                id: id.to_string(),
                name: crate::i18n::t("Исполнитель", "Artist").to_string(),
                cover_uri: None,
            });
        let (tracks, total) = self.artist_tracks(id, 0).await?;
        Ok(ArtistFull {
            id: card.id,
            name: card.name,
            cover_uri: card.cover_uri,
            tracks,
            total,
            page: 0,
        })
    }

    pub async fn artist_tracks(&self, id: &str, page: u64) -> Result<(Vec<Track>, u64)> {
        let path = format!(
            "/artists/{}/tracks?page={}&page-size=50",
            urlencoding::encode(id),
            page
        );
        let v = self.get_json(&path).await?;
        let tracks: Vec<Track> = arr(&v, "tracks")
            .iter()
            .filter_map(Track::from_json)
            .collect();
        let total = v
            .get("pager")
            .and_then(|p| p.get("total"))
            .and_then(Value::as_u64)
            .unwrap_or(tracks.len() as u64);
        Ok((tracks, total))
    }

    // ---------------------------------------------------------------- лайки

    pub async fn likes(&self, uid: u64) -> Result<LikesPage> {
        let path = format!("/users/{uid}/likes/tracks");
        let v = self.get_json(&path).await?;
        // Форма ответа: TracksList {uid, revision, tracks, playlistUuid} или
        // {library: {...}} или просто массив.
        let source = v
            .get("library")
            .filter(|l| l.is_object())
            .unwrap_or(&v);
        let playlist_uuid = jstr_at(source, "playlistUuid").or_else(|| jstr_at(&v, "playlistUuid"));
        let mut tracks: Vec<Track> = Vec::new();
        let mut short_ids: Vec<String> = Vec::new();
        let items: Vec<Value> = if let Some(a) = source.as_array() {
            a.clone()
        } else {
            arr(source, "tracks").to_vec()
        };
        for item in &items {
            if let Some(full) = item.get("track").filter(|t| t.is_object()) {
                if let Some(t) = Track::from_json(full) {
                    tracks.push(t);
                }
                continue;
            }
            if item.get("title").is_some() {
                if let Some(t) = Track::from_json(item) {
                    tracks.push(t);
                }
                continue;
            }
            if let Some(id) = jstr_at(item, "id") {
                // TrackShort: id + albumId -> полный идентификатор "id:albumId".
                match jstr_at(item, "albumId") {
                    Some(album) if !album.is_empty() && album != "0" => {
                        short_ids.push(format!("{id}:{album}"));
                    }
                    _ => short_ids.push(id),
                }
            }
        }
        if !short_ids.is_empty() {
            short_ids.truncate(1000);
            let fetched = self.get_tracks(&short_ids).await?;
            // Сохранить порядок лайков (API может вернуть в другом порядке).
            let mut by_id: std::collections::HashMap<String, Track> = fetched
                .into_iter()
                .map(|t| (t.id.clone(), t))
                .collect();
            for sid in &short_ids {
                let base = sid.split(':').next().unwrap_or(sid);
                if let Some(t) = by_id.remove(base) {
                    tracks.push(t);
                }
            }
        }
        Ok(LikesPage {
            tracks,
            playlist_uuid,
        })
    }

    pub async fn like_add(&self, uid: u64, track_id: &str) -> Result<()> {
        let path = format!("/users/{uid}/likes/tracks/add-multiple");
        self.post_form_json(&path, &[("track-ids", track_id)])
            .await
            .map(|_| ())
    }

    pub async fn like_remove(&self, uid: u64, track_id: &str) -> Result<()> {
        let path = format!("/users/{uid}/likes/tracks/remove");
        self.post_form_json(&path, &[("track-ids", track_id)])
            .await
            .map(|_| ())
    }

    // ---------------------------------------------------------------- файлы

    /// Подписанный запрос `get-file-info` (полное качество/превью, `encraw`).
    pub async fn get_file_info(&self, track_id: &str, quality: Quality) -> Result<DownloadInfo> {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        // Список кодеков — это предпочтения серверу (по данным живого API):
        //   lossless + полный список -> flac-mp4 (настоящий FLAC) или aac-mp4 256 kbps;
        //   nq       + полный список -> aac-mp4 192 kbps;
        //   lq       + только mp3    -> mp3 192 kbps (вместо he-aac-mp4 64, который
        //                               symphonia не умеет декодировать полностью).
        let codecs: &[&str] = match quality {
            Quality::Lossless | Quality::Nq => {
                &["flac", "aac", "he-aac", "mp3", "flac-mp4", "aac-mp4", "he-aac-mp4"]
            }
            Quality::Lq => &["mp3"],
        };
        let transports = "encraw";
        let data = format!(
            "{ts}{track_id}{}{}{transports}",
            quality.as_str(),
            codecs.concat()
        );
        let sign = hmac_sign(crate::crypto::SIGN_SECRET, &data);
        let codecs_param = codecs.join(",");
        let path = format!(
            "/get-file-info?ts={ts}&trackId={}&quality={}&codecs={}&transports={transports}&sign={}",
            urlencoding::encode(track_id),
            quality.as_str(),
            urlencoding::encode(&codecs_param),
            urlencoding::encode(&sign)
        );
        let v = self.get_json(&path).await?;
        let di = v.get("downloadInfo").cloned().unwrap_or(Value::Null);
        let mut urls: Vec<String> = arr(&di, "urls")
            .iter()
            .filter_map(|u| u.as_str().map(String::from))
            .collect();
        if urls.is_empty() {
            if let Some(u) = jstr_at(&di, "url") {
                urls.push(u);
            }
        }
        if urls.is_empty() {
            bail!(
            "{}",
            crate::i18n::t(
                "сервер не вернул ссылку на аудиофайл",
                "server did not return an audio file URL"
            )
        );
        }
        Ok(DownloadInfo {
            track_id: jstr_at(&di, "trackId").unwrap_or_else(|| track_id.to_string()),
            quality: jstr_at(&di, "quality").unwrap_or_default(),
            codec: jstr_at(&di, "codec").unwrap_or_else(|| "mp3".to_string()),
            bitrate: di
                .get("bitrate")
                .or_else(|| di.get("bitrateInKbps"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
            transport: jstr_at(&di, "transport").unwrap_or_default(),
            key: jstr_at(&di, "key"),
            urls,
        })
    }

    // ---------------------------------------------------------------- волна

    pub async fn wave_new(&self, seeds: &[String]) -> Result<WaveBatch> {
        let body = json!({ "seeds": seeds });
        let v = self.post_json("/rotor/session/new", &body).await?;
        Ok(wave_batch_from(&v))
    }

    pub async fn wave_tracks(&self, session_id: &str, queue: &[String]) -> Result<WaveBatch> {
        let path = format!("/rotor/session/{}/tracks", urlencoding::encode(session_id));
        let body = json!({ "queue": queue });
        let v = self.post_json(&path, &body).await?;
        let mut batch = wave_batch_from(&v);
        batch.session_id = session_id.to_string();
        Ok(batch)
    }

    /// Событие обратной связи для сессии волны: `radioStarted`, `trackStarted`,
    /// `trackFinished`, `skip`, `like`, `dislike`...
    #[allow(clippy::too_many_arguments)]
    pub async fn wave_feedback(
        &self,
        session_id: &str,
        event_type: &str,
        track_id: Option<&str>,
        total_played_seconds: Option<f64>,
        batch_id: Option<&str>,
        from_: Option<&str>,
    ) -> Result<()> {
        let mut event = serde_json::Map::new();
        event.insert("type".into(), Value::String(event_type.to_string()));
        event.insert(
            "timestamp".into(),
            Value::String(utc_now_iso()),
        );
        if let Some(id) = track_id {
            event.insert("trackId".into(), Value::String(id.to_string()));
        }
        if let Some(secs) = total_played_seconds {
            event.insert("totalPlayedSeconds".into(), json!(secs));
        }
        let mut body = serde_json::Map::new();
        body.insert("event".into(), Value::Object(event));
        if let Some(b) = batch_id {
            body.insert("batchId".into(), Value::String(b.to_string()));
        }
        if let Some(f) = from_ {
            body.insert("from".into(), Value::String(f.to_string()));
        }
        let path = format!(
            "/rotor/session/{}/feedback",
            urlencoding::encode(session_id)
        );
        self.post_json(&path, &Value::Object(body)).await.map(|_| ())
    }
}

fn wave_batch_from(v: &Value) -> WaveBatch {
    WaveBatch {
        session_id: jstr_at(v, "radioSessionId").unwrap_or_default(),
        batch_id: jstr_at(v, "batchId").unwrap_or_default(),
        tracks: filter_wave_tracks(v),
    }
}

/// Текущее время в формате ISO 8601 UTC (`2026-12-19T12:00:00.000Z`).
pub fn utc_now_iso() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as i64;
    let millis = now.subsec_millis();
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (h, m, s) = (sod / 3600, (sod % 3600) / 60, sod % 60);
    // Гражданская дата из числа дней (алгоритм Говарда Хиннанта).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if mo <= 2 { y + 1 } else { y };
    format!("{year:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}.{millis:03}Z")
}

// ==================================================================== OAuth

#[derive(Clone, Debug)]
pub struct DeviceCodeInfo {
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub interval: u64,
    pub expires_in: u64,
}

pub enum PollOutcome {
    Pending,
    Token { access_token: String },
    Error(String),
}

pub async fn device_request_code(http: &reqwest::Client) -> Result<DeviceCodeInfo> {
    let device_id: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(10)
        .map(char::from)
        .collect();
    let resp = http
        .post(format!("{OAUTH_BASE}/device/code"))
        .form(&[
            ("client_id", CLIENT_ID),
            ("device_id", device_id.as_str()),
            ("device_name", "YandexMusicRust"),
        ])
        .send()
        .await
        .context(crate::i18n::t(
            "запрос кода устройства",
            "requesting device code",
        ))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        bail!(
            "OAuth device/code: {}",
            error_message(&v).unwrap_or_else(|| format!("HTTP {}", status.as_u16()))
        );
    }
    let v = unwrap_result(v);
    Ok(DeviceCodeInfo {
        device_code: jstr_at(&v, "device_code").ok_or_else(|| {
            anyhow!(crate::i18n::t(
                "OAuth: нет device_code в ответе",
                "OAuth: no device_code in response"
            ))
        })?,
        user_code: jstr_at(&v, "user_code").unwrap_or_default(),
        verification_url: jstr_at(&v, "verification_url")
            .unwrap_or_else(|| "https://ya.ru/device".to_string()),
        interval: v.get("interval").and_then(Value::as_u64).unwrap_or(5).max(1),
        expires_in: v
            .get("expires_in")
            .and_then(Value::as_u64)
            .unwrap_or(300)
            .max(30),
    })
}

pub async fn device_poll(http: &reqwest::Client, device_code: &str) -> PollOutcome {
    let resp = match http
        .post(format!("{OAUTH_BASE}/token"))
        .form(&[
            ("grant_type", "device_code"),
            ("code", device_code),
            ("client_id", CLIENT_ID),
            ("client_secret", CLIENT_SECRET),
        ])
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return PollOutcome::Error(format!(
                "{}: {e}",
                crate::i18n::t("сеть", "network")
            ))
        }
    };
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let v = unwrap_result(v);
    if status.is_success() {
        if let Some(tok) = jstr_at(&v, "access_token") {
            return PollOutcome::Token { access_token: tok };
        }
    }
    let err = jstr_at(&v, "error").unwrap_or_default();
    if err == "authorization_pending" || err == "slow_down" {
        return PollOutcome::Pending;
    }
    let desc = jstr_at(&v, "error_description").unwrap_or_default();
    let msg = if !err.is_empty() && !desc.is_empty() {
        format!("{err}: {desc}")
    } else if !desc.is_empty() {
        desc
    } else if !err.is_empty() {
        err
    } else {
        format!("OAuth: HTTP {} {}", status.as_u16(), truncate(&text, 120))
    };
    PollOutcome::Error(msg)
}

/// Base64-декодер (используется в тестах/утилитах).
#[allow(dead_code)]
pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(s).ok()
}
