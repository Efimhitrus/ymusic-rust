//! Токовый бэкенд: принимает команды UI, ходит в API, качает аудио и обложки.

use crate::api::{device_poll, device_request_code, Api, PollOutcome, Quality};
use crate::audio::AudioCmd;
use crate::bus::{DownloadItem, DownloadState, UiBus, UiEvent};
use crate::config::{self, Config};
use crate::download::{
    cache_file_path, cleanup_audio_cache, download_decrypted, fetch_bytes, find_cached_audio,
    save_track_file,
};
use crate::models::*;
use egui::ColorImage;
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender as StdSender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

pub enum Cmd {
    Bootstrap,
    LoginStart,
    LoginCancel,
    LoginToken(String),
    Logout,
    Search(String),
    LoadHome,
    LoadChart,
    LoadLikes {
        uid: u64,
    },
    OpenPlaylist(String),
    OpenAlbum(String),
    OpenArtist(String),
    LoadArtistPage {
        id: String,
        page: u64,
    },
    WaveStart,
    WaveMore {
        session_id: String,
        queue: Vec<String>,
    },
    WaveFeedback {
        session_id: String,
        event_type: String,
        track_id: Option<String>,
        played_secs: Option<f64>,
        batch_id: Option<String>,
    },
    PlayTrack {
        gen: u64,
        track: Track,
        quality: Quality,
        start_ms: u64,
    },
    Pause,
    Resume,
    Toggle,
    Stop,
    Seek(u64),
    SetVolume(f32),
    Download {
        tracks: Vec<Track>,
        quality: Quality,
        folder: String,
    },
    FetchCover {
        key: String,
        url: String,
    },
    Like {
        uid: u64,
        track_id: String,
        like: bool,
    },
    Shutdown,
}

#[derive(Clone)]
struct Ctx {
    bus: UiBus,
    api: Arc<Api>,
    cfg: Arc<Mutex<Config>>,
    audio_tx: StdSender<AudioCmd>,
    latest_play_gen: Arc<AtomicU64>,
    login_gen: Arc<AtomicU64>,
    download_gen: Arc<AtomicU64>,
    download_id: Arc<AtomicU64>,
    covers_pending: Arc<Mutex<HashSet<String>>>,
    covers_sem: Arc<tokio::sync::Semaphore>,
}

impl Ctx {
    fn cfg(&self) -> Config {
        self.cfg
            .lock()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    fn update_cfg<F: FnOnce(&mut Config)>(&self, f: F) {
        if let Ok(mut guard) = self.cfg.lock() {
            f(&mut guard);
            config::save(&guard);
        }
    }
}

pub fn spawn_backend(
    bus: UiBus,
    cfg: Arc<Mutex<Config>>,
    audio_tx: StdSender<AudioCmd>,
    rx: UnboundedReceiver<Cmd>,
) {
    let _ = std::thread::Builder::new()
        .name("ymusic-backend".to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("ymusic-tokio")
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    crate::log_line(&format!("backend: не удалось создать tokio runtime: {e}"));
                    return;
                }
            };
            rt.block_on(async move {
                backend_main(bus, cfg, audio_tx, rx).await;
            });
        });
}

async fn backend_main(
    bus: UiBus,
    cfg: Arc<Mutex<Config>>,
    audio_tx: StdSender<AudioCmd>,
    mut rx: UnboundedReceiver<Cmd>,
) {
    let token = cfg
        .lock()
        .ok()
        .and_then(|c| c.token.clone())
        .filter(|t| !t.is_empty());
    let api = match Api::new(token) {
        Ok(a) => Arc::new(a),
        Err(e) => {
            bus.send(UiEvent::LoginError(format!(
                "{}: {e}",
                crate::i18n::t("HTTP-клиент", "HTTP client")
            )));
            return;
        }
    };

    // Чистим старый аудио-кэш в фоне, чтобы не задерживать старт.
    {
        let limit = cfg.lock().map(|c| c.cache_limit_mb).unwrap_or(512);
        std::thread::spawn(move || cleanup_audio_cache(limit));
    }

    let ctx = Ctx {
        bus,
        api,
        cfg,
        audio_tx,
        latest_play_gen: Arc::new(AtomicU64::new(0)),
        login_gen: Arc::new(AtomicU64::new(0)),
        download_gen: Arc::new(AtomicU64::new(0)),
        download_id: Arc::new(AtomicU64::new(1)),
        covers_pending: Arc::new(Mutex::new(HashSet::new())),
        covers_sem: Arc::new(tokio::sync::Semaphore::new(4)),
    };

    while let Some(cmd) = rx.recv().await {
        match cmd {
            Cmd::Shutdown => break,
            Cmd::Bootstrap => {
                let c = ctx.clone();
                tokio::spawn(async move { bootstrap(c).await });
            }
            Cmd::LoginStart => {
                let c = ctx.clone();
                tokio::spawn(async move { login_flow(c).await });
            }
            Cmd::LoginCancel => {
                ctx.login_gen.fetch_add(1, Ordering::SeqCst);
            }
            Cmd::LoginToken(raw) => {
                let c = ctx.clone();
                tokio::spawn(async move { finish_login(c, raw).await });
            }
            Cmd::Logout => {
                ctx.login_gen.fetch_add(1, Ordering::SeqCst);
                ctx.api.set_token(None);
                ctx.update_cfg(|c| c.token = None);
                ctx.bus.send(UiEvent::LoggedOut);
            }
            Cmd::Search(query) => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    match c.api.search(&query, 0).await {
                        Ok(res) => c.bus.send(UiEvent::SearchResult(res)),
                        Err(e) => c.bus.send(UiEvent::SearchError(format!(
                            "{}: {e}",
                            crate::i18n::t("Поиск", "Search")
                        ))),
                    }
                });
            }
            Cmd::LoadHome => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    match c.api.home().await {
                        Ok(blocks) => c.bus.send(UiEvent::HomeLoaded(blocks)),
                        Err(e) => c.bus.send(UiEvent::HomeError(format!(
                            "{}: {e}",
                            crate::i18n::t("Главная", "Home")
                        ))),
                    }
                });
            }
            Cmd::LoadChart => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    match c.api.chart().await {
                        Ok(chart) => c.bus.send(UiEvent::ChartLoaded(chart)),
                        Err(e) => c.bus.send(UiEvent::ChartError(format!(
                            "{}: {e}",
                            crate::i18n::t("Чарт", "Chart")
                        ))),
                    }
                });
            }
            Cmd::LoadLikes { uid } => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    match c.api.likes(uid).await {
                        Ok(page) => c.bus.send(UiEvent::LikesLoaded(page)),
                        Err(e) => c.bus.send(UiEvent::LikesError(format!(
                            "{}: {e}",
                            crate::i18n::t("Мне нравится", "Likes")
                        ))),
                    }
                });
            }
            Cmd::OpenPlaylist(uuid) => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    match c.api.playlist(&uuid).await {
                        Ok(pl) => c.bus.send(UiEvent::PlaylistLoaded(pl)),
                        Err(e) => c.bus.send(UiEvent::PlaylistError(format!(
                            "{}: {e}",
                            crate::i18n::t("Плейлист", "Playlist")
                        ))),
                    }
                });
            }
            Cmd::OpenAlbum(id) => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    match c.api.album(&id).await {
                        Ok(album) => c.bus.send(UiEvent::AlbumLoaded(album)),
                        Err(e) => c.bus.send(UiEvent::AlbumError(format!(
                            "{}: {e}",
                            crate::i18n::t("Альбом", "Album")
                        ))),
                    }
                });
            }
            Cmd::OpenArtist(id) => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    match c.api.artist(&id).await {
                        Ok(artist) => c.bus.send(UiEvent::ArtistLoaded(artist)),
                        Err(e) => c.bus.send(UiEvent::ArtistError(format!(
                            "{}: {e}",
                            crate::i18n::t("Исполнитель", "Artist")
                        ))),
                    }
                });
            }
            Cmd::LoadArtistPage { id, page } => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    match c.api.artist_tracks(&id, page).await {
                        Ok((tracks, total)) => c.bus.send(UiEvent::ArtistPageLoaded {
                            id,
                            tracks,
                            total,
                            page,
                        }),
                        Err(e) => c.bus.send(UiEvent::ArtistPageError(format!(
                            "{}: {e}",
                            crate::i18n::t("Треки артиста", "Artist tracks")
                        ))),
                    }
                });
            }
            Cmd::WaveStart => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    let seeds = vec!["user:onyourwave".to_string()];
                    match c.api.wave_new(&seeds).await {
                        Ok(batch) if batch.tracks.is_empty() => c.bus.send(UiEvent::WaveError(
                            crate::i18n::t(
                                "Волна вернула пустую очередь",
                                "Wave returned an empty queue",
                            )
                            .to_string(),
                        )),
                        Ok(batch) => c.bus.send(UiEvent::WaveLoaded(batch)),
                        Err(e) => c.bus.send(UiEvent::WaveError(format!(
                            "{}: {e}",
                            crate::i18n::t("Моя волна", "My Wave")
                        ))),
                    }
                });
            }
            Cmd::WaveMore { session_id, queue } => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    match c.api.wave_tracks(&session_id, &queue).await {
                        Ok(batch) => c.bus.send(UiEvent::WaveMore {
                            tracks: batch.tracks,
                            batch_id: batch.batch_id,
                        }),
                        Err(e) => c.bus.send(UiEvent::WaveError(format!(
                            "{}: {e}",
                            crate::i18n::t("Моя волна", "My Wave")
                        ))),
                    }
                });
            }
            Cmd::WaveFeedback {
                session_id,
                event_type,
                track_id,
                played_secs,
                batch_id,
            } => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    let res = c
                        .api
                        .wave_feedback(
                            &session_id,
                            &event_type,
                            track_id.as_deref(),
                            played_secs,
                            batch_id.as_deref(),
                            None,
                        )
                        .await;
                    if let Err(e) = res {
                        crate::log_line(&format!("wave feedback {event_type}: {e}"));
                    }
                });
            }
            Cmd::PlayTrack {
                gen,
                track,
                quality,
                start_ms,
            } => {
                ctx.latest_play_gen.store(gen, Ordering::SeqCst);
                // Сразу глушим предыдущий трек: пока новый трек получает ссылку и
                // скачивается, старая песня не должна продолжать играть.
                let _ = ctx.audio_tx.send(AudioCmd::Stop);
                let c = ctx.clone();
                tokio::spawn(async move { play_task(c, gen, track, quality, start_ms).await });
            }
            Cmd::Pause => {
                let _ = ctx.audio_tx.send(AudioCmd::Pause);
            }
            Cmd::Resume => {
                let _ = ctx.audio_tx.send(AudioCmd::Resume);
            }
            Cmd::Toggle => {
                let _ = ctx.audio_tx.send(AudioCmd::Toggle);
            }
            Cmd::Stop => {
                ctx.latest_play_gen.fetch_add(1, Ordering::SeqCst);
                let _ = ctx.audio_tx.send(AudioCmd::Stop);
            }
            Cmd::Seek(ms) => {
                let _ = ctx.audio_tx.send(AudioCmd::Seek { ms });
            }
            Cmd::SetVolume(v) => {
                let _ = ctx.audio_tx.send(AudioCmd::SetVolume(v));
            }
            Cmd::Download {
                tracks,
                quality,
                folder,
            } => {
                let c = ctx.clone();
                tokio::spawn(async move { download_task(c, tracks, quality, folder).await });
            }
            Cmd::FetchCover { key, url } => {
                let c = ctx.clone();
                tokio::spawn(async move { cover_task(c, key, url).await });
            }
            Cmd::Like {
                uid,
                track_id,
                like,
            } => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    let res = if like {
                        c.api.like_add(uid, &track_id).await
                    } else {
                        c.api.like_remove(uid, &track_id).await
                    };
                    match res {
                        Ok(()) => c.bus.send(UiEvent::LikeResult {
                            track_id,
                            liked: like,
                            ok: true,
                            error: None,
                        }),
                        Err(e) => c.bus.send(UiEvent::LikeResult {
                            track_id,
                            liked: !like,
                            ok: false,
                            error: Some(e.to_string()),
                        }),
                    }
                });
            }
        }
    }
}

// ==================================================================== auth

fn is_auth_error(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.contains("unauthorized")
        || m.contains("401")
        || m.contains("invalid_token")
        || m.contains("token")
        || m.contains("сессия")
        || m.contains("войдите")
        || m.contains("session")
        || m.contains("sign in")
}

async fn bootstrap(ctx: Ctx) {
    if !ctx.api.has_token() {
        return;
    }
    match ctx.api.account_about().await {
        Ok(profile) => {
            crate::log_line(&format!(
                "bootstrap: вошли как {} (uid {})",
                profile.name, profile.uid
            ));
            ctx.bus.send(UiEvent::LoggedIn(profile));
        }
        Err(e) => {
            let msg = e.to_string();
            if is_auth_error(&msg) {
                crate::log_line(&format!("bootstrap: токен недействителен: {msg}"));
                ctx.api.set_token(None);
                ctx.update_cfg(|c| c.token = None);
                ctx.bus.send(UiEvent::LoggedOut);
                ctx.bus.send(UiEvent::LoginError(
                    crate::i18n::t(
                        "Сессия истекла — войдите заново",
                        "Session expired — please sign in again",
                    )
                    .to_string(),
                ));
            } else {
                ctx.bus.send(UiEvent::LoginError(format!(
                    "{}: {msg}",
                    crate::i18n::t("Проверка входа", "Sign-in check")
                )));
            }
        }
    }
}

fn describe_oauth_error(e: &str) -> String {
    if e.contains("expired") || e.contains("истёк") {
        crate::i18n::t(
            "Код подтверждения истёк. Попробуйте снова.",
            "The confirmation code has expired. Please try again.",
        )
        .to_string()
    } else if e.contains("access_denied") || e.contains("denied") {
        crate::i18n::t(
            "Доступ отклонён на странице подтверждения.",
            "Access was denied on the confirmation page.",
        )
        .to_string()
    } else {
        format!("{}: {e}", crate::i18n::t("Ошибка входа", "Sign-in error"))
    }
}

async fn login_flow(ctx: Ctx) {
    let my_gen = ctx.login_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let http = ctx.api.http().clone();
    let info = match device_request_code(&http).await {
        Ok(i) => i,
        Err(e) => {
            ctx.bus.send(UiEvent::LoginError(format!(
                "{}: {e}",
                crate::i18n::t("Не удалось получить код", "Failed to get code")
            )));
            return;
        }
    };
    crate::log_line(&format!(
        "login: откройте {} и введите код {}",
        info.verification_url, info.user_code
    ));
    ctx.bus.send(UiEvent::DeviceCode {
        user_code: info.user_code.clone(),
        verification_url: info.verification_url.clone(),
    });
    let deadline = Instant::now() + Duration::from_secs(info.expires_in);
    loop {
        if ctx.login_gen.load(Ordering::SeqCst) != my_gen {
            return;
        }
        if Instant::now() >= deadline {
            ctx.bus.send(UiEvent::LoginError(
                crate::i18n::t(
                    "Код подтверждения истёк. Попробуйте снова.",
                    "The confirmation code has expired. Please try again.",
                )
                .to_string(),
            ));
            return;
        }
        tokio::time::sleep(Duration::from_secs(info.interval)).await;
        if ctx.login_gen.load(Ordering::SeqCst) != my_gen {
            return;
        }
        match device_poll(&http, &info.device_code).await {
            PollOutcome::Pending => continue,
            PollOutcome::Error(e) => {
                ctx.bus.send(UiEvent::LoginError(describe_oauth_error(&e)));
                return;
            }
            PollOutcome::Token { access_token } => {
                finish_login(ctx, access_token).await;
                return;
            }
        }
    }
}

async fn finish_login(ctx: Ctx, raw_token: String) {
    let token = Config::clean_token(&raw_token);
    if token.is_empty() {
        ctx.bus
            .send(UiEvent::LoginError(crate::i18n::t("Пустой токен", "Empty token").to_string()));
        return;
    }
    let prev = ctx.cfg().token;
    ctx.api.set_token(Some(token.clone()));
    match ctx.api.account_about().await {
        Ok(profile) => {
            ctx.update_cfg(|c| c.token = Some(token));
            crate::log_line(&format!(
                "login: успешно вошли как {} (uid {})",
                profile.name, profile.uid
            ));
            ctx.bus.send(UiEvent::LoggedIn(profile));
        }
        Err(e) => {
            ctx.api.set_token(prev);
            ctx.bus.send(UiEvent::LoginError(format!(
                "{}: {e}",
                crate::i18n::t("Токен не подошёл", "Token was rejected")
            )));
        }
    }
}

// ==================================================================== play

async fn play_task(ctx: Ctx, gen: u64, track: Track, quality: Quality, start_ms: u64) {
    let http = ctx.api.http().clone();
    let started = Instant::now();

    // 1. Трек уже есть в аудио-кэше — играем сразу, без запроса к API.
    if let Some((path, codec, _ext)) = find_cached_audio(&track.id, quality) {
        if ctx.latest_play_gen.load(Ordering::SeqCst) != gen {
            return;
        }
        crate::log_line(&format!(
            "play: {} - {} [cache quality={} codec={}] {}",
            track.artists_names(),
            track.full_title(),
            quality.as_str(),
            codec,
            path.display()
        ));
        ctx.bus.send(UiEvent::TrackResolved {
            gen,
            quality: quality.as_str().to_string(),
            codec,
            bitrate: 0,
            is_preview: false,
        });
        let _ = ctx.audio_tx.send(AudioCmd::Play {
            path,
            gen,
            duration_ms: track.duration_ms,
        });
        if start_ms > 0 {
            let _ = ctx.audio_tx.send(AudioCmd::Seek { ms: start_ms });
        }
        return;
    }

    // 2. Получаем ссылку у API и качаем файл. При ошибке (подписанные ссылки
    //    устарели, сеть моргнула) один раз пробуем заново с новыми ссылками.
    let mut api_ms: u128 = 0;
    let mut dl_ms: u128 = 0;
    let mut last_err: Option<String> = None;
    let mut resolved: Option<(DownloadInfo, std::path::PathBuf)> = None;
    for attempt in 0..2 {
        if ctx.latest_play_gen.load(Ordering::SeqCst) != gen {
            return;
        }
        let t_api = Instant::now();
        let info = match ctx.api.get_file_info(&track.id, quality).await {
            Ok(i) => i,
            Err(e) => {
                if attempt == 0 {
                    crate::log_line(&format!(
                        "play: get-file-info {} — ошибка ({e}), повторяю",
                        track.id
                    ));
                    continue;
                }
                last_err = Some(format!(
                    "{}: {e}",
                    crate::i18n::t("Не удалось получить ссылку на трек", "Failed to get track URL")
                ));
                break;
            }
        };
        api_ms += t_api.elapsed().as_millis();
        if ctx.latest_play_gen.load(Ordering::SeqCst) != gen {
            return;
        }
        let ext = info.extension();
        let path = cache_file_path(&track.id, quality, &info.codec, ext);
        let need_download = match std::fs::metadata(&path) {
            Ok(m) => m.len() == 0,
            Err(_) => true,
        };
        if !need_download {
            resolved = Some((info, path));
            break;
        }
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| format!("{}.{ext}", track.id));
        // Уникальный .part на каждую попытку: если пользователь быстро кликает
        // по трекам, устаревшая задача не удалит файл новой.
        let tmp = path.with_file_name(format!("{file_name}.{gen}.part"));
        let t_dl = Instant::now();
        let res = download_decrypted(&http, &info, &tmp, |_, _| {}).await;
        dl_ms += t_dl.elapsed().as_millis();
        match res {
            Ok(_) => {
                if ctx.latest_play_gen.load(Ordering::SeqCst) != gen {
                    let _ = std::fs::remove_file(&tmp);
                    return;
                }
                match std::fs::rename(&tmp, &path) {
                    Ok(()) => {
                        resolved = Some((info, path));
                        break;
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp);
                        last_err = Some(format!(
                            "{}: {e}",
                            crate::i18n::t("Ошибка аудио-кэша", "Audio cache error")
                        ));
                    }
                }
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                if ctx.latest_play_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                crate::log_line(&format!(
                    "play: {} — ошибка загрузки (попытка {}): {e}",
                    track.id,
                    attempt + 1
                ));
                last_err = Some(format!(
                    "{}: {e}",
                    crate::i18n::t("Ошибка загрузки трека", "Track download error")
                ));
            }
        }
    }
    let Some((info, path)) = resolved else {
        if ctx.latest_play_gen.load(Ordering::SeqCst) == gen {
            ctx.bus.send(UiEvent::AudioFailed {
                gen,
                message: last_err.unwrap_or_else(|| {
                    crate::i18n::t("Не удалось загрузить трек", "Failed to load track").to_string()
                }),
            });
        }
        return;
    };
    if ctx.latest_play_gen.load(Ordering::SeqCst) != gen {
        return;
    }
    crate::log_line(&format!(
        "play: {} - {} [quality={} codec={} {}kbps] {} (итого {:.2} с: API {} мс, загрузка {} мс)",
        track.artists_names(),
        track.full_title(),
        info.quality,
        info.codec,
        info.bitrate,
        path.display(),
        started.elapsed().as_secs_f64(),
        api_ms,
        dl_ms
    ));
    ctx.bus.send(UiEvent::TrackResolved {
        gen,
        quality: info.quality.clone(),
        codec: info.codec.clone(),
        bitrate: info.bitrate,
        is_preview: info.is_preview(),
    });
    let _ = ctx.audio_tx.send(AudioCmd::Play {
        path,
        gen,
        duration_ms: track.duration_ms,
    });
    if start_ms > 0 {
        let _ = ctx.audio_tx.send(AudioCmd::Seek { ms: start_ms });
    }
}

// ==================================================================== covers

async fn cover_task(ctx: Ctx, key: String, url: String) {
    {
        let Ok(mut pending) = ctx.covers_pending.lock() else {
            return;
        };
        if !pending.insert(key.clone()) {
            return;
        }
    }
    let permit = ctx.covers_sem.clone().acquire_owned().await.ok();
    let result = fetch_bytes(ctx.api.http(), &url).await;
    let image = match result {
        Ok(bytes) => {
            tokio::task::spawn_blocking(move || -> Option<ColorImage> {
                let img = image::load_from_memory(&bytes).ok()?;
                let rgba = img.to_rgba8();
                let (w, h) = (rgba.width() as usize, rgba.height() as usize);
                if w == 0 || h == 0 || w > 2048 || h > 2048 {
                    return None;
                }
                Some(ColorImage::from_rgba_unmultiplied([w, h], rgba.as_raw()))
            })
            .await
            .ok()
            .flatten()
        }
        Err(_) => None,
    };
    drop(permit);
    if let Ok(mut pending) = ctx.covers_pending.lock() {
        pending.remove(&key);
    }
    if let Some(image) = image {
        ctx.bus.send(UiEvent::Cover {
            key,
            image: Arc::new(image),
        });
    }
}

// ==================================================================== downloads

async fn download_task(ctx: Ctx, tracks: Vec<Track>, quality: Quality, folder: String) {
    let batch_gen = ctx.download_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let http = ctx.api.http().clone();
    let folder_path = std::path::PathBuf::from(&folder);
    let save_cover_file = ctx.cfg().save_cover_file;
    let mut ok = 0usize;
    let mut failed = 0usize;
    if tracks.is_empty() {
        ctx.bus.send(UiEvent::DownloadBatchDone { ok, failed });
        return;
    }
    let total = tracks.len();
    crate::log_line(&format!(
        "download: старт {} трек(ов), качество {}, папка {}",
        total,
        quality.as_str(),
        folder
    ));
    for (n, track) in tracks.into_iter().enumerate() {
        if ctx.download_gen.load(Ordering::SeqCst) != batch_gen {
            break;
        }
        let item_id = ctx.download_id.fetch_add(1, Ordering::SeqCst);
        let subtitle = format!(
            "{} · {} · {}/{}",
            track.artists_names(),
            quality.label_ru(),
            n + 1,
            total
        );
        let item = DownloadItem {
            id: item_id,
            track_id: track.id.clone(),
            title: track.full_title(),
            subtitle: subtitle.clone(),
            state: DownloadState::Queued,
        };
        ctx.bus.send(UiEvent::DownloadUpdate(item.clone()));
        if !track.available {
            ctx.bus.send(UiEvent::DownloadUpdate(DownloadItem {
                state: DownloadState::Skipped {
                    reason: crate::i18n::t("трек недоступен", "track unavailable").to_string(),
                },
                ..item
            }));
            failed += 1;
            continue;
        }
        ctx.bus.send(UiEvent::DownloadUpdate(DownloadItem {
            state: DownloadState::Fetching,
            ..item.clone()
        }));
        let info = match ctx.api.get_file_info(&track.id, quality).await {
            Ok(i) => i,
            Err(e) => {
                crate::log_line(&format!("download: {} — ошибка ссылки: {e}", track.title));
                ctx.bus.send(UiEvent::DownloadUpdate(DownloadItem {
                    state: DownloadState::Failed {
                        error: e.to_string(),
                    },
                    ..item
                }));
                failed += 1;
                continue;
            }
        };
        if info.is_preview() && quality != Quality::Lq {
            crate::log_line(&format!(
                "download: {} — сервер отдал только preview (войдите в аккаунт или проверьте подписку)",
                track.title
            ));
        }
        let bus_progress = ctx.bus.clone();
        let item_progress = item.clone();
        let mut last_step: i32 = -1;
        let save_res = save_track_file(
            &http,
            &info,
            &track,
            &folder_path,
            save_cover_file,
            move |downloaded, total_bytes| {
                let percent = match total_bytes {
                    Some(t) if t > 0 => downloaded as f32 / t as f32 * 100.0,
                    _ => 0.0,
                };
                let step = (percent / 2.0) as i32; // событие не чаще, чем раз в 2%
                if step != last_step {
                    last_step = step;
                    bus_progress.send(UiEvent::DownloadUpdate(DownloadItem {
                        state: DownloadState::Downloading { percent },
                        ..item_progress.clone()
                    }));
                }
            },
        )
        .await;
        match save_res {
            Ok(path) => {
                ok += 1;
                crate::log_line(&format!("download: сохранено {}", path.display()));
                ctx.bus.send(UiEvent::DownloadUpdate(DownloadItem {
                    state: DownloadState::Downloading { percent: 100.0 },
                    ..item.clone()
                }));
                ctx.bus.send(UiEvent::DownloadUpdate(DownloadItem {
                    state: DownloadState::Done {
                        path: path.to_string_lossy().to_string(),
                    },
                    ..item
                }));
            }
            Err(e) => {
                failed += 1;
                crate::log_line(&format!("download: {} — ошибка: {e}", track.title));
                ctx.bus.send(UiEvent::DownloadUpdate(DownloadItem {
                    state: DownloadState::Failed {
                        error: e.to_string(),
                    },
                    ..item
                }));
            }
        }
        if ctx.download_gen.load(Ordering::SeqCst) != batch_gen {
            break;
        }
    }
    crate::log_line(&format!("download: завершено, успешно {ok}, ошибок {failed}"));
    ctx.bus.send(UiEvent::DownloadBatchDone { ok, failed });
    let limit = ctx.cfg().cache_limit_mb;
    std::thread::spawn(move || cleanup_audio_cache(limit));
    let _ = Path::new(&folder);
}

/// Открыть папку в проводнике (или браузер — для URL).
pub fn open_path(path: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

pub fn open_url(url: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

/// Удобный тип для UI.
pub type CmdSender = UnboundedSender<Cmd>;
