//! Доменные модели и разбор ответов API Яндекс Музыки.
//!
//! Живой API сегодня отдаёт объекты «как есть» (без обёртки `result`), но
//! библиотека MarshalX и старые версии заворачивают всё в `{invocationInfo, result}`.
//! Поэтому все парсеры здесь терпимы к обоим вариантам, а идентификаторы
//! (число или строка) приводятся к строке.

use serde_json::Value;

/// Строка или число -> строка.
pub fn jstr(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn jstr_at(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(jstr)
}

pub fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// Ссылка на обложку: `coverUri`/`cover.uri`/`ogImage` + размер вместо `%%`.
pub fn cover_url(uri: &str, size: &str) -> String {
    let u = uri.replace("%%", size);
    if u.starts_with("http://") || u.starts_with("https://") {
        u
    } else {
        format!("https://{u}")
    }
}

pub fn pick_cover(v: &Value) -> Option<String> {
    jstr_at(v, "coverUri")
        .or_else(|| v.get("cover").and_then(|c| jstr_at(c, "uri")))
        .or_else(|| jstr_at(v, "ogImage"))
        .or_else(|| jstr_at(v, "opImage"))
        .or_else(|| jstr_at(v, "image"))
        .filter(|s| !s.is_empty())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ArtistRef {
    pub id: String,
    pub name: String,
}

impl ArtistRef {
    pub fn from_json(v: &Value) -> Option<Self> {
        let id = jstr_at(v, "id")?;
        let name = jstr_at(v, "name").unwrap_or_default();
        Some(Self { id, name })
    }

    pub fn from_list(v: &Value, key: &str) -> Vec<ArtistRef> {
        arr(v, key)
            .iter()
            .filter_map(ArtistRef::from_json)
            .collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct AlbumRef {
    pub id: String,
    pub title: String,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub release_date: Option<String>,
    pub track_position: Option<u32>,
}

impl AlbumRef {
    pub fn from_json(v: &Value) -> Option<Self> {
        let id = jstr_at(v, "id")?;
        Some(Self {
            id,
            title: jstr_at(v, "title").unwrap_or_default(),
            year: v.get("year").and_then(Value::as_i64).map(|x| x as i32),
            genre: jstr_at(v, "genre"),
            release_date: jstr_at(v, "releaseDate"),
            track_position: v
                .get("trackPosition")
                .and_then(|tp| tp.get("index"))
                .and_then(Value::as_u64)
                .map(|x| x as u32),
        })
    }
}

/// Трек в том виде, в котором он нужен плееру и спискам.
#[derive(Clone, Debug, Default)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub version: Option<String>,
    pub artists: Vec<ArtistRef>,
    pub albums: Vec<AlbumRef>,
    pub duration_ms: u64,
    pub cover_uri: Option<String>,
    pub available: bool,
    pub explicit: bool,
}

impl Track {
    pub fn from_json(v: &Value) -> Option<Track> {
        // Элементы плейлистов/чартов/очередей выглядят как {id, track: {...}}.
        let v = match v.get("track") {
            Some(inner) if inner.is_object() && v.get("title").is_none() => inner,
            _ => v,
        };
        let id = jstr_at(v, "id").or_else(|| jstr_at(v, "realId"))?;
        let title = jstr_at(v, "title")
            .unwrap_or_else(|| crate::i18n::t("Без названия", "Untitled").to_string());
        let artists = ArtistRef::from_list(v, "artists");
        let albums: Vec<AlbumRef> = arr(v, "albums")
            .iter()
            .filter_map(AlbumRef::from_json)
            .collect();
        let explicit = v.get("explicit").and_then(Value::as_bool).unwrap_or(false)
            || jstr_at(v, "contentWarning")
                .map(|w| !w.is_empty())
                .unwrap_or(false);
        Some(Track {
            id,
            title,
            version: jstr_at(v, "version").filter(|s| !s.is_empty()),
            artists,
            albums,
            duration_ms: v.get("durationMs").and_then(Value::as_u64).unwrap_or(0),
            cover_uri: pick_cover(v),
            available: v.get("available").and_then(Value::as_bool).unwrap_or(true),
            explicit,
        })
    }

    pub fn artists_names(&self) -> String {
        if self.artists.is_empty() {
            crate::i18n::t("Неизвестный исполнитель", "Unknown artist").to_string()
        } else {
            self.artists
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    pub fn full_title(&self) -> String {
        match &self.version {
            Some(v) if !v.is_empty() => format!("{} ({})", self.title, v),
            _ => self.title.clone(),
        }
    }

    pub fn album(&self) -> Option<&AlbumRef> {
        self.albums.first()
    }

    /// Уникальный ключ для кэша/лайков: `id` (или `id:albumId` для старых short-треков).
    pub fn key(&self) -> &str {
        &self.id
    }
}

/// Карточка альбома (поиск, главная, новые релизы).
#[derive(Clone, Debug, Default)]
pub struct AlbumCard {
    pub id: String,
    pub title: String,
    pub artists: Vec<ArtistRef>,
    pub year: Option<i32>,
    pub cover_uri: Option<String>,
    pub track_count: u32,
    pub genre: Option<String>,
}

impl AlbumCard {
    pub fn from_json(v: &Value) -> Option<Self> {
        let id = jstr_at(v, "id")?;
        Some(Self {
            id,
            title: jstr_at(v, "title")
                .unwrap_or_else(|| crate::i18n::t("Без названия", "Untitled").to_string()),
            artists: ArtistRef::from_list(v, "artists"),
            year: v.get("year").and_then(Value::as_i64).map(|x| x as i32),
            cover_uri: pick_cover(v),
            track_count: v.get("trackCount").and_then(Value::as_u64).unwrap_or(0) as u32,
            genre: jstr_at(v, "genre"),
        })
    }

    pub fn artists_names(&self) -> String {
        if self.artists.is_empty() {
            String::new()
        } else {
            self.artists
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PlaylistCard {
    pub uuid: String,
    pub title: String,
    pub owner: String,
    pub cover_uri: Option<String>,
    pub track_count: u32,
}

impl PlaylistCard {
    pub fn from_json(v: &Value) -> Option<Self> {
        let uuid = jstr_at(v, "playlistUuid")
            .or_else(|| jstr_at(v, "uuid"))
            .or_else(|| jstr_at(v, "id"))?;
        let owner = v
            .get("owner")
            .and_then(|o| jstr_at(o, "name"))
            .or_else(|| jstr_at(v, "ownerName"))
            .unwrap_or_default();
        Some(Self {
            uuid,
            title: jstr_at(v, "title")
                .unwrap_or_else(|| crate::i18n::t("Плейлист", "Playlist").to_string()),
            owner,
            cover_uri: pick_cover(v),
            track_count: v.get("trackCount").and_then(Value::as_u64).unwrap_or(0) as u32,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct ArtistCard {
    pub id: String,
    pub name: String,
    pub cover_uri: Option<String>,
}

impl ArtistCard {
    pub fn from_json(v: &Value) -> Option<Self> {
        let id = jstr_at(v, "id")?;
        Some(Self {
            id,
            name: jstr_at(v, "name")
                .unwrap_or_else(|| crate::i18n::t("Исполнитель", "Artist").to_string()),
            cover_uri: pick_cover(v),
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct SearchResults {
    pub query: String,
    pub tracks: Vec<Track>,
    pub albums: Vec<AlbumCard>,
    pub artists: Vec<ArtistCard>,
    pub playlists: Vec<PlaylistCard>,
}

#[derive(Clone, Debug, Default)]
pub enum HomeBlockKind {
    Albums(Vec<AlbumCard>),
    Tracks(Vec<Track>),
    Playlists(Vec<PlaylistCard>),
    #[default]
    Empty,
}

#[derive(Clone, Debug, Default)]
pub struct HomeBlock {
    pub title: String,
    pub kind: HomeBlockKind,
}

#[derive(Clone, Debug, Default)]
pub struct ChartPage {
    pub title: String,
    pub description: String,
    pub tracks: Vec<Track>,
}

#[derive(Clone, Debug, Default)]
pub struct PlaylistFull {
    pub uuid: String,
    pub title: String,
    pub owner: String,
    pub cover_uri: Option<String>,
    pub tracks: Vec<Track>,
}

#[derive(Clone, Debug, Default)]
pub struct AlbumFull {
    pub id: String,
    pub title: String,
    pub artists: Vec<ArtistRef>,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub cover_uri: Option<String>,
    pub tracks: Vec<Track>,
}

#[derive(Clone, Debug, Default)]
pub struct ArtistFull {
    pub id: String,
    pub name: String,
    pub cover_uri: Option<String>,
    pub tracks: Vec<Track>,
    pub total: u64,
    pub page: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Profile {
    pub uid: u64,
    pub login: String,
    pub name: String,
    pub has_plus: bool,
}

#[derive(Clone, Debug, Default)]
pub struct LikesPage {
    pub tracks: Vec<Track>,
    pub playlist_uuid: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct WaveBatch {
    pub session_id: String,
    pub batch_id: String,
    pub tracks: Vec<Track>,
}

#[derive(Clone, Debug, Default)]
pub struct DownloadInfo {
    pub track_id: String,
    pub quality: String,
    pub codec: String,
    pub bitrate: u32,
    pub transport: String,
    pub key: Option<String>,
    pub urls: Vec<String>,
}

impl DownloadInfo {
    pub fn url(&self) -> Option<&str> {
        self.urls.first().map(String::as_str)
    }

    pub fn extension(&self) -> &'static str {
        let c = self.codec.to_ascii_lowercase();
        if c.contains("flac") {
            if c.contains("mp4") {
                "m4a"
            } else {
                "flac"
            }
        } else if c.starts_with("aac") || c.contains("he-aac") {
            if c.contains("mp4") {
                "m4a"
            } else {
                "aac"
            }
        } else {
            "mp3"
        }
    }

    pub fn is_preview(&self) -> bool {
        self.quality == "preview"
    }

    /// Заголовки «Промокод Upgrade» — рекламные вставки, которые мод вырезает.
    pub fn is_ad_track(track: &Track) -> bool {
        track.title.trim() == "Промокод Upgrade"
    }
}

/// Отфильтровать рекламные вставки и недоступные элементы из очереди волны.
pub fn filter_wave_tracks(raw: &Value) -> Vec<Track> {
    arr(raw, "sequence")
        .iter()
        .filter_map(|item| {
            let t = Track::from_json(item)?;
            if DownloadInfo::is_ad_track(&t) {
                None
            } else if t.title.trim().is_empty() {
                None
            } else {
                Some(t)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Quality;
    use serde_json::json;

    #[test]
    fn parses_track_from_live_shape() {
        let v = json!({
            "id": "38633712",
            "realId": "38633712",
            "title": "Группа крови",
            "available": true,
            "durationMs": 235100,
            "artists": [{"id": 41075, "name": "КИНО"}],
            "albums": [{"id": 10100, "title": "Группа крови", "year": 1988, "genre": "rock", "trackPosition": {"index": 1}}],
            "coverUri": "music-avatars.music.yandex.net/get-music-content/1/%%",
            "contentWarning": "explicit"
        });
        let t = Track::from_json(&v).expect("track");
        assert_eq!(t.id, "38633712");
        assert_eq!(t.full_title(), "Группа крови");
        assert_eq!(t.artists_names(), "КИНО");
        assert_eq!(t.artists[0].id, "41075");
        assert_eq!(t.duration_ms, 235100);
        assert!(t.explicit);
        assert_eq!(t.album().unwrap().year, Some(1988));
        assert_eq!(t.album().unwrap().track_position, Some(1));
        assert!(t.cover_uri.as_deref().unwrap().contains("%%"));
    }

    #[test]
    fn parses_wrapped_short_track_and_version() {
        let v = json!({
            "id": 123,
            "track": {
                "id": "123",
                "title": "Песня",
                "version": "Remix",
                "durationMs": 1000,
                "artists": [{"id": "1", "name": "A"}, {"id": "2", "name": "B"}]
            }
        });
        let t = Track::from_json(&v).expect("track");
        assert_eq!(t.id, "123");
        assert_eq!(t.full_title(), "Песня (Remix)");
        assert_eq!(t.artists_names(), "A, B");
        assert!(t.available);
    }

    #[test]
    fn wave_filters_upgrade_ads() {
        let raw = json!({
            "radioSessionId": "sess",
            "batchId": "batch",
            "sequence": [
                {"track": {"id": "1", "title": "Промокод Upgrade", "artists": [], "durationMs": 1000}},
                {"track": {"id": "2", "title": "Настоящий трек", "artists": [{"id": "a", "name": "Артист"}], "durationMs": 200000}},
                {"track": {"id": "3", "title": "  Промокод Upgrade  ", "artists": [], "durationMs": 1000}},
                {"not_a_track": true}
            ]
        });
        let tracks = filter_wave_tracks(&raw);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "2");
        assert_eq!(tracks[0].artists_names(), "Артист");
    }

    #[test]
    fn cover_url_adds_https_and_replaces_size() {
        assert_eq!(
            cover_url("avatars.yandex.net/a/%%", "300x300"),
            "https://avatars.yandex.net/a/300x300"
        );
        assert_eq!(
            cover_url("https://cdn.example/x/%%?v=1", "orig"),
            "https://cdn.example/x/orig?v=1"
        );
    }

    #[test]
    fn quality_helpers_roundtrip() {
        for q in [Quality::Lossless, Quality::Nq, Quality::Lq] {
            assert_eq!(Quality::from_str(q.as_str()), q);
            assert!(!q.label_ru().is_empty());
            assert!(q.label_ru().contains("FLAC") || q.label_ru().contains("AAC") || q.label_ru().contains("MP3"));
            assert!(q.label_lang(crate::i18n::Lang::En).contains("FLAC")
                || q.label_lang(crate::i18n::Lang::En).contains("AAC")
                || q.label_lang(crate::i18n::Lang::En).contains("MP3"));
        }
        assert_eq!(
            Quality::Lossless.label_lang(crate::i18n::Lang::En),
            "Maximum (FLAC / AAC 256)"
        );
        assert_eq!(
            Quality::Nq.label_lang(crate::i18n::Lang::En),
            "High (AAC 192)"
        );
        assert_eq!(
            Quality::Lq.label_lang(crate::i18n::Lang::En),
            "Low (MP3 192)"
        );
        assert_eq!(
            Quality::Lossless.label_ru(),
            "Максимальное (FLAC / AAC 256)"
        );
        assert_eq!(
            DownloadInfo {
                quality: "preview".into(),
                ..Default::default()
            }
            .is_preview(),
            true
        );
    }
}
