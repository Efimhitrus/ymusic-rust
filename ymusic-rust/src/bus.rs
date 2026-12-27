//! Канал «бэкенд -> UI»: события и тосты.

use crate::models::*;
use std::sync::mpsc::Sender;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum DownloadState {
    Queued,
    Fetching,
    Downloading { percent: f32 },
    Tagging,
    Done { path: String },
    Failed { error: String },
    Skipped { reason: String },
}

#[derive(Clone, Debug)]
pub struct DownloadItem {
    pub id: u64,
    pub track_id: String,
    pub title: String,
    pub subtitle: String,
    pub state: DownloadState,
}

#[derive(Clone)]
pub struct UiBus {
    tx: Sender<UiEvent>,
    ctx: egui::Context,
}

impl UiBus {
    pub fn new(tx: Sender<UiEvent>, ctx: egui::Context) -> Self {
        Self { tx, ctx }
    }

    pub fn send(&self, ev: UiEvent) {
        let _ = self.tx.send(ev);
        self.ctx.request_repaint();
    }
}

pub enum UiEvent {
    // --- авторизация
    DeviceCode {
        user_code: String,
        verification_url: String,
    },
    LoginError(String),
    LoggedIn(Profile),
    LoggedOut,
    // --- данные
    HomeLoaded(Vec<HomeBlock>),
    HomeError(String),
    SearchResult(SearchResults),
    SearchError(String),
    ChartLoaded(ChartPage),
    ChartError(String),
    LikesLoaded(LikesPage),
    LikesError(String),
    PlaylistLoaded(PlaylistFull),
    PlaylistError(String),
    AlbumLoaded(AlbumFull),
    AlbumError(String),
    ArtistLoaded(ArtistFull),
    ArtistError(String),
    ArtistPageLoaded {
        id: String,
        tracks: Vec<Track>,
        total: u64,
        page: u64,
    },
    ArtistPageError(String),
    // --- обложки
    Cover {
        key: String,
        image: Arc<egui::ColorImage>,
    },
    // --- воспроизведение
    TrackResolved {
        gen: u64,
        quality: String,
        codec: String,
        bitrate: u32,
        is_preview: bool,
    },
    AudioStarted {
        gen: u64,
        track_id: String,
    },
    AudioFailed {
        gen: u64,
        message: String,
    },
    TrackEnded {
        gen: u64,
    },
    // --- волна
    WaveLoaded(WaveBatch),
    WaveMore {
        tracks: Vec<Track>,
        batch_id: String,
    },
    WaveError(String),
    // --- лайки
    LikeResult {
        track_id: String,
        liked: bool,
        ok: bool,
        error: Option<String>,
    },
    // --- загрузки
    DownloadUpdate(DownloadItem),
    DownloadBatchDone {
        ok: usize,
        failed: usize,
    },
}
