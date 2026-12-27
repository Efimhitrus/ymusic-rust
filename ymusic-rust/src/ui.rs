//! Интерфейс приложения (egui): страницы, плеер, настройки, вход.

use crate::api::Quality;
use crate::audio::AudioHandle;
use crate::backend::{self, Cmd};
use crate::bus::{DownloadItem, DownloadState, UiBus, UiEvent};
use crate::config::{self, Config};
use crate::discord::{self, DiscordCmd};
use crate::download;
use crate::i18n::{self, Lang};
use crate::models::*;
use crate::smtc::{Smtc, SmtcTrack};
use crate::theme::{self, Palette};
use crate::tray::{TrayMsg, TrayState};
use crate::widgets::{self, Icons};
use eframe::egui;
use egui::{Color32, CornerRadius, Margin, RichText, Stroke};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender as StdSender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::UnboundedSender;

const MAX_COVERS: usize = 180;
const ACCENT_PRESETS: [&str; 6] = [
    "#FED42A", "#FF5C4D", "#EB469F", "#8341EF", "#3F68F9", "#37C84F",
];
const FONTS: [(&str, &str); 4] = [
    ("system", "Яндекс (YS Text)"),
    ("jetbrains", "JetBrains Mono"),
    ("andy", "Andy"),
    ("minecraft", "Minecraft"),
];

#[derive(Clone)]
enum Load<T> {
    Idle,
    Loading,
    Loaded(Arc<T>),
    Error(String),
}

#[derive(Clone, PartialEq, Debug)]
enum Page {
    Home,
    Search,
    Wave,
    Likes,
    Chart,
    Playlist(String),
    Album(String),
    Artist(String),
    Downloads,
    Settings,
}

#[derive(Clone)]
struct WaveCtx {
    session_id: String,
    batch_id: String,
    played: Vec<String>,
}

#[derive(Clone)]
struct TrackQuality {
    quality: String,
    codec: String,
    bitrate: u32,
    is_preview: bool,
}

#[derive(Clone)]
enum LoginState {
    Idle,
    Requesting,
    Waiting { code: String, url: String },
}

#[derive(Clone, Copy, PartialEq)]
enum ToastKind {
    Info,
    Success,
    Error,
}

struct Toast {
    text: String,
    kind: ToastKind,
    created: Instant,
}

pub struct YMusicApp {
    cmd_tx: UnboundedSender<Cmd>,
    ev_rx: std::sync::mpsc::Receiver<UiEvent>,
    cfg: Arc<Mutex<Config>>,
    audio: AudioHandle,
    discord_tx: StdSender<DiscordCmd>,
    logo: Option<egui::TextureHandle>,
    applied: Option<(Color32, bool, String, f32)>,
    // auth
    profile: Option<Profile>,
    guest: bool,
    login_state: LoginState,
    login_error: Option<String>,
    token_input: String,
    show_token_input: bool,
    // navigation
    page: Page,
    history: Vec<Page>,
    /// 0..1 — появление содержимого новой страницы (fade + небольшой сдвиг).
    page_anim: f32,
    // data
    home: Load<Vec<HomeBlock>>,
    search: Load<SearchResults>,
    search_query: String,
    query: String,
    chart: Load<ChartPage>,
    likes: Load<LikesPage>,
    liked_ids: HashSet<String>,
    playlist: Load<PlaylistFull>,
    album: Load<AlbumFull>,
    artist: Load<ArtistFull>,
    artist_loading_more: bool,
    // playback
    queue: Arc<Vec<Track>>,
    queue_pos: usize,
    current_track: Option<Track>,
    loading_track: Option<String>,
    play_gen: u64,
    track_quality: Option<TrackQuality>,
    wave: Option<WaveCtx>,
    wave_starting: bool,
    wave_waiting: bool,
    dragging_seek: Option<f32>,
    volume_before_mute: f32,
    /// 0..1 — появление информации о новом треке в панели плеера.
    track_anim: f32,
    track_anim_id: Option<String>,
    discord_last: Option<(String, bool)>,
    // downloads
    downloads: Vec<DownloadItem>,
    download_active: bool,
    // covers
    covers: HashMap<String, egui::TextureHandle>,
    cover_order: VecDeque<String>,
    covers_requested: HashSet<String>,
    // toasts
    toasts: Vec<Toast>,
    // settings
    cache_size_label: String,
    accent_input: String,
    settings_loaded: bool,
    // tray / window
    tray: Option<TrayState>,
    /// Общий канал удалённого управления (меню/клики трея и медиа-кнопки SMTC).
    remote_rx: std::sync::mpsc::Receiver<TrayMsg>,
    /// Публикация трека в Windows SMTC (для системной медиа-панели и lyrics-overlay).
    smtc: Smtc,
    quitting: bool,
    hidden_flag: Arc<AtomicBool>,
    minimize_armed: bool,
    // официальный вид
    icons: Icons,
    mod_sheet_open: bool,
    shuffle: bool,
    repeat: bool,
    // отладочные скриншоты (debug-сборка, env YMUSIC_SCREENSHOT_DIR)
    shot_frames: u32,
    shot_sent: bool,
    shot_done: bool,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Решение для `start_wave`: новую волну запускаем только если текущей нет
/// и она не находится в процессе запуска.
pub(crate) fn should_start_new_wave(has_wave: bool, wave_starting: bool) -> bool {
    !has_wave && !wave_starting
}

/// Один и тот же список треков (по указателю на буфер), например очередь волны.
pub(crate) fn same_queue(a: &[Track], b: &[Track]) -> bool {
    a.len() == b.len() && std::ptr::eq(a.as_ptr(), b.as_ptr())
}

/// Обрезать строку по фактической ширине в пикселях (с многоточием).
fn truncate_to_width(painter: &egui::Painter, text: &str, font: egui::FontId, max_w: f32) -> String {
    if painter
        .layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE)
        .size()
        .x
        <= max_w
    {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let s: String = chars[..mid].iter().collect::<String>() + "…";
        if painter
            .layout_no_wrap(s, font.clone(), Color32::WHITE)
            .size()
            .x
            <= max_w
        {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect::<String>() + "…"
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let t: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{t}…")
    }
}

/// HWND главного окна из контекста eframe (для WinRT `GetForWindow` в SMTC).
#[cfg(windows)]
fn window_hwnd(cc: &eframe::CreationContext<'_>) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = cc.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(w) => Some(w.hwnd.get() as isize),
        _ => None,
    }
}

#[cfg(not(windows))]
fn window_hwnd(_cc: &eframe::CreationContext<'_>) -> Option<isize> {
    None
}

impl YMusicApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = &cc.egui_ctx;
        let hwnd = window_hwnd(cc);
        if let Some(h) = hwnd {
            crate::tray::set_main_window(h);
        }
        let cfg = Arc::new(Mutex::new(config::load()));
        if let Ok(c) = cfg.lock() {
            i18n::set_lang(Lang::from_code(&c.language));
        }
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = std::sync::mpsc::channel();
        let bus = UiBus::new(ev_tx, ctx.clone());
        let volume = cfg.lock().map(|c| c.volume).unwrap_or(0.8);
        let audio = crate::audio::spawn_audio(bus.clone(), volume);
        let discord_tx = discord::spawn_discord();
        backend::spawn_backend(bus, cfg.clone(), audio.tx.clone(), cmd_rx);

        let logo = image::load_from_memory(include_bytes!("../assets/icon.png"))
            .ok()
            .map(|img| {
                let rgba = img.to_rgba8();
                let (w, h) = (rgba.width() as usize, rgba.height() as usize);
                let image = egui::ColorImage::from_rgba_unmultiplied([w, h], rgba.as_raw());
                ctx.load_texture("ymusic-logo", image, egui::TextureOptions::LINEAR)
            });

        let accent_input = cfg
            .lock()
            .map(|c| c.accent.clone())
            .unwrap_or_else(|_| config::DEFAULT_ACCENT.to_string());
        let has_session = cfg.lock().map(|c| c.has_session()).unwrap_or(false);
        let (remote_tx, remote_rx) = std::sync::mpsc::channel::<TrayMsg>();
        let hidden_flag = Arc::new(AtomicBool::new(false));
        let cmd_tx_for_smtc = cmd_tx.clone();
        let audio_shared_for_smtc = audio.shared.clone();
        let hidden_for_smtc = hidden_flag.clone();
        let remote_tx_for_smtc = remote_tx.clone();
        let ctx_for_smtc = ctx.clone();

        let mut app = Self {
            cmd_tx,
            ev_rx,
            cfg,
            audio,
            discord_tx,
            logo,
            applied: None,

            profile: None,
            guest: false,
            login_state: LoginState::Idle,
            login_error: None,
            token_input: String::new(),
            show_token_input: false,
            page: Page::Home,
            history: Vec::new(),
            page_anim: 1.0,
            home: Load::Loading,
            search: Load::Idle,
            search_query: String::new(),
            query: String::new(),
            chart: Load::Idle,
            likes: Load::Idle,
            liked_ids: HashSet::new(),
            playlist: Load::Idle,
            album: Load::Idle,
            artist: Load::Idle,
            artist_loading_more: false,
            queue: Arc::new(Vec::new()),
            queue_pos: 0,
            current_track: None,
            loading_track: None,
            play_gen: 0,
            track_quality: None,
            wave: None,
            wave_starting: false,
            wave_waiting: false,
            dragging_seek: None,
            volume_before_mute: 0.8,
            track_anim: 1.0,
            track_anim_id: None,
            discord_last: None,
            downloads: Vec::new(),
            download_active: false,
            covers: HashMap::new(),
            cover_order: VecDeque::new(),
            covers_requested: HashSet::new(),
            toasts: Vec::new(),
            cache_size_label: String::new(),
            accent_input,
            settings_loaded: false,
            tray: None,
            remote_rx,
            smtc: Smtc::new(
                hwnd,
                cmd_tx_for_smtc,
                audio_shared_for_smtc,
                hidden_for_smtc,
                remote_tx_for_smtc,
                ctx_for_smtc,
            ),
            quitting: false,
            hidden_flag,
            minimize_armed: true,
            icons: Icons::load(ctx),
            mod_sheet_open: false,
            shuffle: false,
            repeat: false,
            shot_frames: 0,
            shot_sent: false,
            shot_done: false,
        };
        // Тему и шрифты применяем сразу при создании приложения: egui вступает в силу
        // новые шрифты с начала следующего прохода, а первый проход уже рисует UI.
        let cfg0 = app.cfg();
        let accent0 =
            theme::parse_hex(&cfg0.accent).unwrap_or(Color32::from_rgb(0xFE, 0xD4, 0x2A));
        theme::apply_theme(ctx, accent0, cfg0.dark);
        theme::apply_fonts(ctx, &cfg0.font);
        ctx.set_zoom_factor(cfg0.scale.clamp(0.6, 2.0));
        app.applied = Some((accent0, cfg0.dark, cfg0.font.clone(), cfg0.scale));

        app.tray = TrayState::new(
            ctx.clone(),
            app.cmd_tx.clone(),
            app.hidden_flag.clone(),
            remote_tx,
        );
        if let Some(tray) = &app.tray {
            crate::log_line(&format!(
                "tray: значок в трее создан (available={})",
                tray.is_available()
            ));
        } else {
            crate::log_line("tray: не удалось создать значок в трее");
        }
        let _ = app.cmd_tx.send(Cmd::LoadHome);
        if has_session {
            let _ = app.cmd_tx.send(Cmd::Bootstrap);
        }
        #[cfg(debug_assertions)]
        if std::env::var_os("YMUSIC_SHOT_DEMO").is_some() {
            // Демо-состояние только для отладочных скриншотов (debug-сборка).
            let demo = Track {
                id: "demo".to_string(),
                title: "Демо-трек для проверки панели".to_string(),
                version: None,
                artists: vec![ArtistRef {
                    id: "1".to_string(),
                    name: "Исполнитель".to_string(),
                }],
                albums: vec![],
                duration_ms: 214_000,
                cover_uri: None,
                available: true,
                explicit: false,
            };
            app.current_track = Some(demo.clone());
            app.track_anim_id = Some("demo".to_string());
            app.queue = Arc::new(vec![demo]);
            app.queue_pos = 0;
            app.track_quality = Some(TrackQuality {
                quality: "lossless".to_string(),
                codec: "flac-mp4".to_string(),
                bitrate: 0,
                is_preview: false,
            });
            app.liked_ids.insert("demo".to_string());
            app.loading_track = None;
            app.profile = Some(Profile {
                uid: 1,
                login: "demo".to_string(),
                name: "Демо".to_string(),
                has_plus: true,
            });
            app.audio.shared.position_ms.store(63_000, Ordering::Relaxed);
            app.audio.shared.duration_ms.store(214_000, Ordering::Relaxed);
        }
        // Демо-состояния экрана входа только для отладочных скриншотов (debug-сборка).
        #[cfg(debug_assertions)]
        match std::env::var("YMUSIC_LOGIN_DEMO").as_deref() {
            Ok("waiting") => {
                app.login_state = LoginState::Waiting {
                    code: "ABCD2345".to_string(),
                    url: "https://ya.ru/device".to_string(),
                };
            }
            Ok("token") => {
                app.show_token_input = true;
            }
            _ => {}
        }
        app
    }

    /// Запросить/получить текстуру обложки для абсолютной отрисовки (без вёрстки).
    fn cover_tex(&mut self, uri: Option<&str>, size_param: &str) -> Option<egui::TextureId> {
        let uri = uri.filter(|u| !u.is_empty())?;
        let key = format!("{uri}|{size_param}");
        if !self.covers.contains_key(&key) && !self.covers_requested.contains(&key) {
            self.covers_requested.insert(key.clone());
            let url = cover_url(uri, size_param);
            let _ = self.cmd_tx.send(Cmd::FetchCover {
                key: key.clone(),
                url,
            });
        }
        self.covers.get(&key).map(|t| t.id())
    }

    // ------------------------------------------------------------ tray / window

    fn hide_to_tray(&mut self, ctx: &egui::Context, reason: &str) {
        if self.hidden_flag.load(Ordering::SeqCst) {
            return;
        }
        // Клоакинг DWM: окно исчезает с экрана, панели задач и Alt+Tab, но остаётся
        // «видимым» для eframe. Так цикл кадров продолжает работать (автопереход
        // треков, SMTC, меню трея), а не уходит в 100% CPU из-за того, что
        // request_redraw у по-настоящему скрытого окна теряется (eframe оставляет
        // ControlFlow::Poll). Если клоакинг недоступен — прячем окно как раньше.
        if !crate::tray::hide_main_window() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        self.hidden_flag.store(true, Ordering::SeqCst);
        crate::log_line(&format!("окно свёрнуто в трей ({reason})"));
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        crate::tray::uncloak_main_window();
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        if self.hidden_flag.swap(false, Ordering::SeqCst) {
            crate::log_line("окно восстановлено из трея");
        }
        ctx.request_repaint();
    }

    fn tray_toggle_play(&mut self) {
        let shared = self.audio.shared.clone();
        if self.loading_track.is_some() {
            let _ = self.cmd_tx.send(Cmd::Toggle);
        } else if !shared.has_track() {
            if self.current_track.is_some() {
                self.play_index(self.queue_pos);
            }
        } else {
            let _ = self.cmd_tx.send(Cmd::Toggle);
        }
    }

    fn handle_remote_msgs(&mut self, ctx: &egui::Context) {
        // Сначала сообщения из трея/SMTC, затем сообщения трея, пришедшие, пока
        // обрабатывались первые (порядок «Show» → «Next» сохраняется).
        let mut msgs = Vec::new();
        while let Ok(m) = self.remote_rx.try_recv() {
            msgs.push(m);
        }
        for msg in msgs {
            match msg {
                TrayMsg::Show => self.show_window(ctx),
                TrayMsg::Hide => self.hide_to_tray(ctx, "меню трея"),
                TrayMsg::PlayPause => self.tray_toggle_play(),
                TrayMsg::Prev => self.prev_track(),
                TrayMsg::Next => self.next_track(true),
                TrayMsg::Quit => {
                    crate::log_line("tray: выход из приложения");
                    self.quitting = true;
                    let _ = self.cmd_tx.send(Cmd::Shutdown);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn sync_tray(&mut self) {
        let playing = self.audio.shared.is_playing();
        let tip = match &self.current_track {
            Some(t) => format!(
                "{} — {} ({})",
                i18n::t("Яндекс Музыка", "Yandex Music"),
                truncate_chars(&t.full_title(), 44),
                truncate_chars(&t.artists_names(), 28)
            ),
            None => i18n::app_title().to_string(),
        };
        if let Some(tray) = self.tray.as_mut() {
            tray.set_language(i18n::current());
            tray.set_hidden(self.hidden_flag.load(Ordering::SeqCst));
            tray.set_playing(playing);
            tray.set_tooltip(&tip);
        }
    }

    /// Сменить язык интерфейса: настройки, заголовок окна, меню трея и перерисовка.
    fn set_language(&mut self, ctx: &egui::Context, lang: Lang) {
        if let Ok(mut g) = self.cfg.lock() {
            g.language = lang.code().to_string();
            config::save(&g);
        }
        if i18n::current() == lang {
            return;
        }
        i18n::set_lang(lang);
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(i18n::app_title().to_string()));
        if let Some(tray) = self.tray.as_mut() {
            tray.set_language(lang);
        }
        crate::log_line(&format!("ui: язык интерфейса изменён ({})", lang.code()));
        ctx.request_repaint();
    }

    /// Перевод строки для текущего языка интерфейса.
    fn t(&self, ru: &'static str, en: &'static str) -> &'static str {
        i18n::t(ru, en)
    }

    /// Синхронно остановить звук и SMTC перед завершением процесса.
    fn shutdown_media(&mut self, reason: &str) {
        self.quitting = true;
        let _ = self.audio.tx.send(crate::audio::AudioCmd::Stop);
        self.smtc.clear();
        self.smtc.shutdown();
        crate::log_line(&format!(
            "выход: воспроизведение остановлено, SMTC закрыт ({reason})"
        ));
    }

    // ------------------------------------------------------------ helpers

    fn cfg(&self) -> Config {
        self.cfg
            .lock()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    fn save_cfg(&self) {
        if let Ok(guard) = self.cfg.lock() {
            config::save(&guard);
        }
    }

    fn palette(&self) -> Palette {
        theme::palette(self.cfg().dark)
    }

    fn accent(&self) -> Color32 {
        let cfg = self.cfg();
        theme::parse_hex(&cfg.accent).unwrap_or(Color32::from_rgb(0x4A, 0x9E, 0xFF))
    }

    fn toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        let text = text.into();
        crate::log_line(&format!("ui: {text}"));
        self.toasts.push(Toast {
            text,
            kind,
            created: Instant::now(),
        });
        if self.toasts.len() > 5 {
            self.toasts.remove(0);
        }
    }

    fn is_login_screen(&self) -> bool {
        let has_session = self.cfg.lock().map(|c| c.has_session()).unwrap_or(false);
        self.profile.is_none() && !self.guest && !has_session
    }

    fn is_liked(&self, id: &str) -> bool {
        self.liked_ids.contains(id)
    }

    fn toggle_like(&mut self, track_id: &str) {
        let Some(profile) = self.profile.clone() else {
            self.toast(
                ToastKind::Error,
                i18n::t("Войдите в аккаунт, чтобы ставить лайки", "Sign in to like tracks"),
            );
            return;
        };
        let like = !self.liked_ids.contains(track_id);
        let _ = self.cmd_tx.send(Cmd::Like {
            uid: profile.uid,
            track_id: track_id.to_string(),
            like,
        });
    }

    fn page_title(&self) -> String {
        match &self.page {
            Page::Home => i18n::t("Главная", "Home").to_string(),
            Page::Search => i18n::t("Поиск", "Search").to_string(),
            Page::Wave => i18n::t("Моя волна", "My Wave").to_string(),
            Page::Likes => i18n::t("Мне нравится", "Likes").to_string(),
            Page::Chart => i18n::t("Чарт", "Chart").to_string(),
            Page::Playlist(_) => i18n::t("Плейлист", "Playlist").to_string(),
            Page::Album(_) => i18n::t("Альбом", "Album").to_string(),
            Page::Artist(_) => i18n::t("Исполнитель", "Artist").to_string(),
            Page::Downloads => i18n::t("Загрузки", "Downloads").to_string(),
            Page::Settings => i18n::t("Настройки", "Settings").to_string(),
        }
    }

    // ------------------------------------------------------------ navigation

    fn open_page(&mut self, page: Page, push_history: bool) {
        if self.page != page {
            self.page_anim = 0.0;
        }
        if push_history && self.page != page {
            self.history.push(self.page.clone());
            if self.history.len() > 60 {
                self.history.remove(0);
            }
        }
        self.page = page.clone();
        match page {
            Page::Home => {
                if !matches!(self.home, Load::Loaded(_) | Load::Loading) {
                    self.home = Load::Loading;
                    let _ = self.cmd_tx.send(Cmd::LoadHome);
                }
            }
            Page::Chart => {
                if !matches!(self.chart, Load::Loaded(_) | Load::Loading) {
                    self.chart = Load::Loading;
                    let _ = self.cmd_tx.send(Cmd::LoadChart);
                }
            }
            Page::Likes => {
                if let Some(profile) = self.profile.clone() {
                    if !matches!(self.likes, Load::Loaded(_) | Load::Loading) {
                        self.likes = Load::Loading;
                        let _ = self.cmd_tx.send(Cmd::LoadLikes { uid: profile.uid });
                    }
                }
            }
            Page::Playlist(uuid) => {
                self.playlist = Load::Loading;
                let _ = self.cmd_tx.send(Cmd::OpenPlaylist(uuid));
            }
            Page::Album(id) => {
                self.album = Load::Loading;
                let _ = self.cmd_tx.send(Cmd::OpenAlbum(id));
            }
            Page::Artist(id) => {
                self.artist = Load::Loading;
                self.artist_loading_more = false;
                let _ = self.cmd_tx.send(Cmd::OpenArtist(id));
            }
            Page::Settings => {
                self.settings_loaded = true;
                self.accent_input = self.cfg().accent;
                self.cache_size_label = download::human_size(download::audio_cache_size_bytes());
            }
            _ => {}
        }
    }

    fn go(&mut self, page: Page) {
        self.open_page(page, true);
    }

    fn back(&mut self) {
        if let Some(prev) = self.history.pop() {
            self.open_page(prev, false);
        }
    }

    fn do_search(&mut self) {
        let q = self.query.trim().to_string();
        if q.is_empty() {
            return;
        }
        self.search_query = q.clone();
        self.search = Load::Loading;
        self.open_page(Page::Search, true);
        let _ = self.cmd_tx.send(Cmd::Search(q));
    }

    // ------------------------------------------------------------ playback

    fn play_list(&mut self, tracks: Vec<Track>, index: usize) {
        if index >= tracks.len() {
            return;
        }
        self.wave = None;
        self.wave_starting = false;
        self.wave_waiting = false;
        self.queue = Arc::new(tracks);
        self.play_index(index);
    }

    fn play_index(&mut self, index: usize) {
        let Some(track) = self.queue.get(index).cloned() else {
            return;
        };
        self.queue_pos = index;
        self.current_track = Some(track.clone());
        self.loading_track = Some(track.id.clone());
        self.track_quality = None;
        self.dragging_seek = None;
        self.play_gen += 1;
        let gen = self.play_gen;
        self.smtc.set_track(Some(SmtcTrack::from_track(&track)));
        let quality = self.cfg().quality_enum();
        if let Some(w) = self.wave.as_mut() {
            w.played.push(track.id.clone());
        }
        let _ = self.cmd_tx.send(Cmd::PlayTrack {
            gen,
            track: track.clone(),
            quality,
            start_ms: 0,
        });
        if self.wave.is_some() {
            self.send_wave_feedback("trackStarted", Some(&track.id), None);
        }
    }

    fn send_wave_feedback(&self, event_type: &str, track_id: Option<&str>, played: Option<f64>) {
        let Some(w) = &self.wave else {
            return;
        };
        let _ = self.cmd_tx.send(Cmd::WaveFeedback {
            session_id: w.session_id.clone(),
            event_type: event_type.to_string(),
            track_id: track_id.map(String::from),
            played_secs: played,
            batch_id: Some(w.batch_id.clone()),
        });
    }

    /// Нужно ли начинать новую волну. Если волна уже идёт или запускается,
    /// повторный клик по «Моей волне» лишь открывает вкладку и не сбрасывает
    /// контекст/очередь/воспроизведение.
    fn start_wave(&mut self) {
        if self.profile.is_none() {
            self.toast(
                ToastKind::Error,
                self.t("Войдите в аккаунт, чтобы слушать «Мою волну»", "Sign in to listen to My Wave"),
            );
            return;
        }
        if should_start_new_wave(self.wave.is_some(), self.wave_starting) {
            self.wave = None;
            self.wave_waiting = false;
            self.wave_starting = true;
            self.open_page(Page::Wave, true);
            let _ = self.cmd_tx.send(Cmd::WaveStart);
        } else {
            // Волна уже активна (или запускается) — сохраняем её как есть.
            self.open_page(Page::Wave, true);
        }
    }

    fn stop_wave(&mut self) {
        self.wave = None;
        self.wave_starting = false;
        self.wave_waiting = false;
        self.play_gen += 1;
        self.current_track = None;
        self.loading_track = None;
        self.track_quality = None;
        self.queue = Arc::new(Vec::new());
        self.queue_pos = 0;
        self.dragging_seek = None;
        self.smtc.clear();
        let _ = self.cmd_tx.send(Cmd::Stop);
    }

    fn advance_auto(&mut self) {
        let len = self.queue.len();
        let next = if self.wave.is_some() || len == 0 {
            self.queue_pos + 1
        } else if self.shuffle && len > 1 {
            let mut r = self.queue_pos;
            for _ in 0..8 {
                let cand = rand::random::<usize>() % len;
                if cand != self.queue_pos {
                    r = cand;
                    break;
                }
            }
            r
        } else if self.repeat && self.queue_pos + 1 >= len {
            0
        } else {
            self.queue_pos + 1
        };
        if next < len {
            self.play_index(next);
        } else if let Some(w) = self.wave.clone() {
            if !self.wave_waiting {
                self.wave_waiting = true;
                let _ = self.cmd_tx.send(Cmd::WaveMore {
                    session_id: w.session_id,
                    queue: w.played,
                });
            }
        } else {
            self.loading_track = None;
            let _ = self.cmd_tx.send(Cmd::Stop);
        }
    }

    fn on_track_ended(&mut self) {
        if self.wave.is_some() {
            let info = self
                .current_track
                .as_ref()
                .map(|t| (t.id.clone(), t.duration_ms as f64 / 1000.0));
            if let Some((id, dur)) = info {
                let shared_dur = self.audio.shared.duration();
                let played = if shared_dur > 0.0 { shared_dur } else { dur };
                self.send_wave_feedback("trackFinished", Some(&id), Some(played));
            }
        }
        self.advance_auto();
    }

    fn next_track(&mut self, manual: bool) {
        let Some(cur) = self.current_track.clone() else {
            return;
        };
        if self.wave.is_some() && manual {
            let pos = self.audio.shared.position();
            self.send_wave_feedback("skip", Some(&cur.id), Some(pos));
        }
        self.advance_auto();
    }

    fn prev_track(&mut self) {
        if self.audio.shared.position() > 3.0 {
            self.dragging_seek = None;
            let _ = self.cmd_tx.send(Cmd::Seek(0));
            return;
        }
        if self.queue_pos > 0 {
            let idx = self.queue_pos - 1;
            if self.wave.is_some() {
                if let Some(w) = self.wave.as_mut() {
                    w.played.pop();
                    w.played.pop();
                }
            }
            self.play_index(idx);
        }
    }

    fn download_tracks(&mut self, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        let cfg = self.cfg();
        let n = tracks.len();
        let _ = self.cmd_tx.send(Cmd::Download {
            tracks,
            quality: cfg.quality_enum(),
            folder: cfg.download_folder.clone(),
        });
        self.download_active = true;
        self.toast(
            ToastKind::Info,
            if i18n::is_en() {
                format!("Downloading: {n} track(s) → {}", cfg.download_folder)
            } else {
                format!("Загрузка: {n} трек(ов) → {}", cfg.download_folder)
            },
        );
    }

    // ------------------------------------------------------------ covers

    fn cover(
        &mut self,
        ui: &mut egui::Ui,
        uri: Option<&str>,
        size_param: &str,
        px: f32,
        corner: u8,
    ) -> egui::Response {
        let pal = self.palette();
        let Some(uri) = uri.filter(|u| !u.is_empty()) else {
            return placeholder_cover(ui, px, corner, pal);
        };
        let key = format!("{uri}|{size_param}");
        if !self.covers.contains_key(&key) && !self.covers_requested.contains(&key) {
            self.covers_requested.insert(key.clone());
            let url = cover_url(uri, size_param);
            let _ = self.cmd_tx.send(Cmd::FetchCover {
                key: key.clone(),
                url,
            });
        }
        if let Some(tex) = self.covers.get(&key) {
            ui.add(
                egui::Image::new(egui::load::SizedTexture::new(
                    tex.id(),
                    egui::vec2(px, px),
                ))
                .fit_to_exact_size(egui::vec2(px, px))
                .corner_radius(CornerRadius::same(corner))
                .sense(egui::Sense::click()),
            )
        } else {
            placeholder_cover(ui, px, corner, pal)
        }
    }

    // ------------------------------------------------------------ events

    fn handle_event(&mut self, ev: UiEvent, ctx: &egui::Context) {
        match ev {
            UiEvent::DeviceCode {
                user_code,
                verification_url,
            } => {
                self.login_state = LoginState::Waiting {
                    code: user_code,
                    url: verification_url,
                };
                self.login_error = None;
            }
            UiEvent::LoginError(msg) => {
                self.login_state = LoginState::Idle;
                crate::log_line(&format!("ui: login error: {msg}"));
                if self.is_login_screen() {
                    self.login_error = Some(msg);
                } else {
                    self.toast(ToastKind::Error, msg);
                }
            }
            UiEvent::LoggedIn(profile) => {
                self.login_state = LoginState::Idle;
                self.login_error = None;
                self.guest = false;
                let uid = profile.uid;
                let name = profile.name.clone();
                let was_none = self.profile.is_none();
                self.profile = Some(profile);
                self.toast(
                    ToastKind::Success,
                    if i18n::is_en() {
                        format!("Signed in as {name}")
                    } else {
                        format!("Вы вошли как {name}")
                    },
                );
                self.likes = Load::Loading;
                let _ = self.cmd_tx.send(Cmd::LoadLikes { uid });
                if was_none {
                    // Обновить главную (персональные плейлисты) после входа.
                    self.home = Load::Loading;
                    let _ = self.cmd_tx.send(Cmd::LoadHome);
                    if self.page == Page::Home {
                        self.open_page(Page::Home, false);
                    }
                }
            }
            UiEvent::LoggedOut => {
                self.profile = None;
                self.liked_ids.clear();
                self.likes = Load::Idle;
                self.login_state = LoginState::Idle;
                self.wave = None;
                self.wave_starting = false;
                self.wave_waiting = false;
            }
            UiEvent::HomeLoaded(blocks) => {
                self.home = Load::Loaded(Arc::new(blocks));
                // Отладочный автозапуск для проверки воспроизведения/SMTC без кликов.
                #[cfg(debug_assertions)]
                if std::env::var_os("YMUSIC_AUTOPLAY").is_some()
                    && self.current_track.is_none()
                    && self.wave.is_none()
                {
                    let first = match &self.home {
                        Load::Loaded(blocks) => blocks.iter().find_map(|b| match &b.kind {
                            HomeBlockKind::Tracks(t) if !t.is_empty() => Some(t.clone()),
                            _ => None,
                        }),
                        _ => None,
                    };
                    if let Some(tracks) = first {
                        crate::log_line(&format!(
                            "debug autoplay: запускаю первый трек из {} шт.",
                            tracks.len()
                        ));
                        self.play_list(tracks, 0);
                    }
                }
            }
            UiEvent::HomeError(e) => {
                self.home = Load::Error(e.clone());
                self.toast(ToastKind::Error, e);
            }
            UiEvent::SearchResult(res) => self.search = Load::Loaded(Arc::new(res)),
            UiEvent::SearchError(e) => {
                self.search = Load::Error(e.clone());
                self.toast(ToastKind::Error, e);
            }
            UiEvent::ChartLoaded(chart) => self.chart = Load::Loaded(Arc::new(chart)),
            UiEvent::ChartError(e) => {
                self.chart = Load::Error(e.clone());
                self.toast(ToastKind::Error, e);
            }
            UiEvent::LikesLoaded(page) => {
                self.liked_ids = page.tracks.iter().map(|t| t.id.clone()).collect();
                self.likes = Load::Loaded(Arc::new(page));
            }
            UiEvent::LikesError(e) => {
                self.likes = Load::Error(e.clone());
                self.toast(ToastKind::Error, e);
            }
            UiEvent::PlaylistLoaded(pl) => self.playlist = Load::Loaded(Arc::new(pl)),
            UiEvent::PlaylistError(e) => {
                self.playlist = Load::Error(e.clone());
                self.toast(ToastKind::Error, e);
            }
            UiEvent::AlbumLoaded(a) => self.album = Load::Loaded(Arc::new(a)),
            UiEvent::AlbumError(e) => {
                self.album = Load::Error(e.clone());
                self.toast(ToastKind::Error, e);
            }
            UiEvent::ArtistLoaded(a) => {
                self.artist = Load::Loaded(Arc::new(a));
                self.artist_loading_more = false;
            }
            UiEvent::ArtistError(e) => {
                self.artist = Load::Error(e.clone());
                self.artist_loading_more = false;
                self.toast(ToastKind::Error, e);
            }
            UiEvent::ArtistPageLoaded {
                id,
                tracks,
                total,
                page,
            } => {
                self.artist_loading_more = false;
                if let Load::Loaded(artist) = &mut self.artist {
                    if artist.id == id {
                        let a = Arc::make_mut(artist);
                        a.tracks.extend(tracks);
                        a.total = total;
                        a.page = page;
                    }
                }
            }
            UiEvent::ArtistPageError(e) => {
                self.artist_loading_more = false;
                self.toast(ToastKind::Error, e);
            }
            UiEvent::Cover { key, image } => {
                let tex = ctx.load_texture(
                    format!("cover-{key}"),
                    (*image).clone(),
                    egui::TextureOptions::LINEAR,
                );
                self.covers.insert(key.clone(), tex);
                self.cover_order.push_back(key);
                while self.covers.len() > MAX_COVERS {
                    if let Some(old) = self.cover_order.pop_front() {
                        if self.covers.remove(&old).is_some() {
                            self.covers_requested.remove(&old);
                        }
                    } else {
                        break;
                    }
                }
            }
            UiEvent::TrackResolved {
                gen,
                quality,
                codec,
                bitrate,
                is_preview,
            } => {
                if gen == self.play_gen {
                    self.track_quality = Some(TrackQuality {
                        quality,
                        codec,
                        bitrate,
                        is_preview,
                    });
                }
            }
            UiEvent::AudioStarted { gen, .. } => {
                if gen == self.play_gen {
                    self.loading_track = None;
                }
            }
            UiEvent::AudioFailed { gen, message } => {
                if gen == self.play_gen {
                    self.loading_track = None;
                    self.smtc.clear();
                    self.toast(
                        ToastKind::Error,
                        format!("{}: {message}", i18n::t("Воспроизведение", "Playback")),
                    );
                }
            }
            UiEvent::TrackEnded { gen } => {
                if gen == self.play_gen {
                    self.on_track_ended();
                }
            }
            UiEvent::WaveLoaded(batch) => {
                self.wave_starting = false;
                if batch.tracks.is_empty() {
                    self.toast(
                        ToastKind::Error,
                        i18n::t("Волна вернула пустую очередь", "Wave returned an empty queue"),
                    );
                    return;
                }
                self.wave = Some(WaveCtx {
                    session_id: batch.session_id.clone(),
                    batch_id: batch.batch_id.clone(),
                    played: Vec::new(),
                });
                self.wave_waiting = false;
                self.queue = Arc::new(batch.tracks);
                self.queue_pos = 0;
                self.send_wave_feedback("radioStarted", None, None);
                self.play_index(0);
            }
            UiEvent::WaveMore { tracks, batch_id } => {
                if let Some(w) = self.wave.as_mut() {
                    w.batch_id = batch_id;
                }
                if self.wave.is_some() && !tracks.is_empty() {
                    let old_len = self.queue.len();
                    Arc::make_mut(&mut self.queue).extend(tracks);
                    if self.wave_waiting {
                        self.wave_waiting = false;
                        self.play_index(old_len);
                    }
                } else if self.wave_waiting {
                    self.wave_waiting = false;
                    self.toast(
                        ToastKind::Error,
                        i18n::t("Волна не вернула новые треки", "Wave returned no new tracks"),
                    );
                }
            }
            UiEvent::WaveError(e) => {
                self.wave_starting = false;
                self.wave_waiting = false;
                self.toast(ToastKind::Error, e);
            }
            UiEvent::LikeResult {
                track_id,
                liked,
                ok,
                error,
            } => {
                if ok {
                    if liked {
                        self.liked_ids.insert(track_id);
                    } else {
                        self.liked_ids.remove(&track_id);
                    }
                } else {
                    self.toast(
                        ToastKind::Error,
                        format!(
                            "{}: {}",
                            i18n::t("Лайк не отправлен", "Like was not sent"),
                            error.unwrap_or_default()
                        ),
                    );
                }
            }
            UiEvent::DownloadUpdate(item) => {
                if let Some(existing) = self.downloads.iter_mut().find(|d| d.id == item.id) {
                    *existing = item;
                } else {
                    self.downloads.push(item);
                }
            }
            UiEvent::DownloadBatchDone { ok, failed } => {
                self.download_active = false;
                if failed == 0 {
                    self.toast(
                        ToastKind::Success,
                        if i18n::is_en() {
                            format!("Download complete: {ok} track(s)")
                        } else {
                            format!("Загрузка завершена: {ok} трек(ов)")
                        },
                    );
                } else {
                    self.toast(
                        ToastKind::Error,
                        if i18n::is_en() {
                            format!("Downloads: {ok} succeeded, {failed} failed")
                        } else {
                            format!("Загрузка: успешно {ok}, ошибок {failed}")
                        },
                    );
                }
            }
        }
    }

    // ------------------------------------------------------------ appearance

    fn apply_appearance_if_needed(&mut self, ctx: &egui::Context) {
        let cfg = self.cfg();
        let accent = theme::parse_hex(&cfg.accent).unwrap_or(Color32::from_rgb(0x4A, 0x9E, 0xFF));
        let key = (accent, cfg.dark, cfg.font.clone(), cfg.scale);
        if self.applied.as_ref() == Some(&key) {
            return;
        }
        let prev_theme = self.applied.as_ref().map(|k| (k.0, k.1));
        if prev_theme != Some((accent, cfg.dark)) {
            theme::apply_theme(ctx, accent, cfg.dark);
        }
        let prev_font = self.applied.as_ref().map(|k| k.2.clone());
        if prev_font.as_deref() != Some(cfg.font.as_str()) {
            theme::apply_fonts(ctx, &cfg.font);
        }
        ctx.set_zoom_factor(cfg.scale.clamp(0.6, 2.0));
        self.applied = Some(key);
    }

    fn update_discord(&mut self) {
        let cfg = self.cfg();
        let shared = &self.audio.shared;
        let active = cfg.discord_enabled
            && shared.has_track()
            && shared.is_playing()
            && self.current_track.is_some();
        let key = if active {
            self.current_track
                .as_ref()
                .map(|t| (t.id.clone(), cfg.discord_mod_button))
        } else {
            None
        };
        if key == self.discord_last {
            return;
        }
        self.discord_last = key.clone();
        let activity = match (&key, &self.current_track) {
            (Some((_, show_mod)), Some(t)) => {
                let pos_ms = (shared.position() * 1000.0) as u64;
                let dur_ms = ((shared.duration().max(0.1)) * 1000.0) as u64;
                let now = now_ms();
                let start = now.saturating_sub(pos_ms);
                Some(discord::Activity {
                    details: t.full_title(),
                    state: t.artists_names(),
                    large_image: t.cover_uri.as_deref().map(|u| cover_url(u, "300x300")),
                    start_ms: start,
                    end_ms: start + dur_ms,
                    track_url: format!("https://music.yandex.ru/track/{}", t.id),
                    show_mod_button: *show_mod,
                })
            }
            _ => None,
        };
        let _ = self.discord_tx.send(DiscordCmd::Update(activity));
    }

    // ------------------------------------------------------------ login UI

    fn login_ui(&mut self, ui: &mut egui::Ui) {
        let pal = self.palette();
        let accent = self.accent();
        let avail = ui.available_size();
        // Одна центрированная колонка: логотип, заголовки, карточка, подписи и
        // переключатель языка выровнены по общему центру. Обычный ui.horizontal
        // внутри top_down(Align::Center) растягивается на всю доступную ширину и
        // прижимает содержимое влево, поэтому строки-группы (спиннер с текстом,
        // код с кнопкой, переключатель языка) собираются через
        // widgets::centered_row с заранее измеренной шириной.
        let col_w = 560.0_f32.min((avail.x - 24.0).max(320.0));
        let card_inner_w = (col_w - 48.0).clamp(272.0, 460.0);
        // Держим блок по вертикальному центру окна. В состоянии ожидания кода
        // карточка выше, поэтому целевой верхний отступ меньше; переход плавный,
        // чтобы экран не «прыгал» при получении кода и отмене.
        let content_h = if matches!(self.login_state, LoginState::Waiting { .. }) {
            655.0
        } else {
            395.0
        };
        let target_gap = ((avail.y - content_h) * 0.5).clamp(16.0, 280.0);
        let top_gap = ui.ctx().animate_value_with_time(
            egui::Id::new("ym-login-top-gap"),
            target_gap,
            0.22,
        );
        let gap = ui.spacing().item_spacing.x;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(top_gap);
                    ui.allocate_ui_with_layout(
                        egui::vec2(col_w, 0.0),
                        egui::Layout::top_down(egui::Align::Center),
                        |ui| {
                            ui.set_width(col_w);
                            // Логотип «Яндекс Музыка» (квадратный тайл 64×64 с логотипом 172:40 внутри)
                            let logo_w = 292.0_f32.min(col_w - 40.0);
                            let vis_h = logo_w * (56.0 / 64.0) * (40.0 / 172.0);
                            let (row, _) = ui.allocate_exact_size(
                                egui::vec2(col_w, vis_h + 8.0),
                                egui::Sense::hover(),
                            );
                            self.icons.draw(
                                ui.painter(),
                                "logo_text",
                                egui::Rect::from_center_size(
                                    row.center(),
                                    egui::vec2(logo_w, logo_w),
                                ),
                                pal.text,
                            );
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new(i18n::t(
                                    "Войдите, чтобы слушать музыку",
                                    "Sign in to listen to music",
                                ))
                                .font(theme::font_headline(28.0))
                                .color(pal.text),
                            );
                            ui.label(
                                RichText::new(i18n::t(
                                    "Лёгкий нативный клиент на Rust · без Electron, рекламы и телеметрии",
                                    "Lightweight native Rust client · no Electron, ads or telemetry",
                                ))
                                .font(theme::font_regular(14.0))
                                .color(pal.muted),
                            );
                            ui.add_space(18.0);

                            egui::Frame::NONE
                                .fill(pal.card)
                                .corner_radius(CornerRadius::same(16))
                                .stroke(Stroke::new(1.0_f32, pal.border))
                                .inner_margin(Margin::symmetric(24, 22))
                                .show(ui, |ui| {
                                    ui.set_width(card_inner_w);
                                    let waiting = match &self.login_state {
                                        LoginState::Waiting { code, url } => {
                                            Some((code.clone(), url.clone()))
                                        }
                                        _ => None,
                                    };
                                    if let Some((code, url)) = waiting {
                                        ui.label(
                                            RichText::new(i18n::t(
                                                "Подтвердите вход в браузере",
                                                "Confirm sign-in in your browser",
                                            ))
                                            .font(theme::font_bold(18.0))
                                            .color(pal.text),
                                        );
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(i18n::t(
                                                "1. Откройте страницу подтверждения Яндекса",
                                                "1. Open the Yandex confirmation page",
                                            ))
                                            .font(theme::font_regular(14.0))
                                            .color(pal.muted),
                                        );
                                        ui.add_space(6.0);
                                        if widgets::primary_button(
                                            ui,
                                            i18n::t(
                                                "Открыть страницу подтверждения",
                                                "Open confirmation page",
                                            ),
                                            accent,
                                        )
                                        .clicked()
                                        {
                                            backend::open_url(&url);
                                        }
                                        ui.add_space(8.0);
                                        ui.label(
                                            RichText::new(i18n::t(
                                                "2. Введите этот код:",
                                                "2. Enter this code:",
                                            ))
                                            .font(theme::font_regular(14.0))
                                            .color(pal.muted),
                                        );
                                        ui.add_space(2.0);
                                        let copy_label = i18n::t("Скопировать", "Copy");
                                        let code_font = theme::font_heavy(34.0);
                                        let code_w =
                                            widgets::text_width(ui, &code, code_font.clone());
                                        let copy_w = widgets::text_width(
                                            ui,
                                            copy_label,
                                            theme::font_medium(14.0),
                                        ) + 28.0;
                                        widgets::centered_row(
                                            ui,
                                            code_w + gap + copy_w,
                                            44.0,
                                            |ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&code)
                                                            .font(code_font.clone())
                                                            .color(accent),
                                                    )
                                                    .selectable(true),
                                                );
                                                if widgets::chip(
                                                    ui,
                                                    copy_label,
                                                    false,
                                                    accent,
                                                    pal,
                                                )
                                                .clicked()
                                                {
                                                    ui.ctx().copy_text(code.clone());
                                                }
                                            },
                                        );
                                        ui.add_space(8.0);
                                        let wait_label = i18n::t(
                                            "Ожидаем подтверждение…",
                                            "Waiting for confirmation…",
                                        );
                                        let wait_w = widgets::text_width(
                                            ui,
                                            wait_label,
                                            theme::font_regular(14.0),
                                        );
                                        widgets::centered_row(
                                            ui,
                                            18.0 + gap + wait_w,
                                            24.0,
                                            |ui| {
                                                ui.add(egui::Spinner::new().size(18.0));
                                                ui.label(
                                                    RichText::new(wait_label)
                                                        .font(theme::font_regular(14.0))
                                                        .color(pal.muted),
                                                );
                                            },
                                        );
                                        ui.add_space(10.0);
                                        if widgets::chip(
                                            ui,
                                            i18n::t("Отменить", "Cancel"),
                                            false,
                                            accent,
                                            pal,
                                        )
                                        .clicked()
                                        {
                                            let _ = self.cmd_tx.send(Cmd::LoginCancel);
                                            self.login_state = LoginState::Idle;
                                        }
                                    } else {
                                        if let Some(err) = &self.login_error {
                                            ui.label(
                                                RichText::new(err)
                                                    .font(theme::font_regular(14.0))
                                                    .color(pal.error),
                                            );
                                            ui.add_space(4.0);
                                        }
                                        let requesting =
                                            matches!(self.login_state, LoginState::Requesting);
                                        if !requesting {
                                            if widgets::primary_button(
                                                ui,
                                                i18n::t("Войти по коду", "Sign in with code"),
                                                accent,
                                            )
                                            .clicked()
                                            {
                                                self.login_state = LoginState::Requesting;
                                                self.login_error = None;
                                                let _ = self.cmd_tx.send(Cmd::LoginStart);
                                            }
                                        } else {
                                            let label =
                                                i18n::t("Получаем код…", "Requesting code…");
                                            let tw = widgets::text_width(
                                                ui,
                                                label,
                                                theme::font_regular(14.0),
                                            );
                                            widgets::centered_row(
                                                ui,
                                                18.0 + gap + tw,
                                                24.0,
                                                |ui| {
                                                    ui.add(egui::Spinner::new().size(18.0));
                                                    ui.label(
                                                        RichText::new(label)
                                                            .font(theme::font_regular(14.0))
                                                            .color(pal.muted),
                                                    );
                                                },
                                            );
                                        }
                                        ui.add_space(8.0);
                                        if ui
                                            .selectable_label(
                                                self.show_token_input,
                                                RichText::new(i18n::t(
                                                    "Ввести OAuth-токен вручную",
                                                    "Enter OAuth token manually",
                                                ))
                                                .font(theme::font_regular(14.0))
                                                .color(pal.muted),
                                            )
                                            .clicked()
                                        {
                                            self.show_token_input = !self.show_token_input;
                                        }
                                        if self.show_token_input {
                                            ui.add_space(6.0);
                                            ui.add(
                                                egui::TextEdit::singleline(&mut self.token_input)
                                                    .hint_text(i18n::t(
                                                        "OAuth-токен из официального приложения",
                                                        "OAuth token from the official app",
                                                    ))
                                                    .desired_width(f32::INFINITY),
                                            );
                                            ui.add_space(6.0);
                                            let can =
                                                !self.token_input.trim().is_empty() && !requesting;
                                            if ui
                                                .add_enabled(
                                                    can,
                                                    egui::Button::new(
                                                        RichText::new(i18n::t(
                                                            "Войти с токеном",
                                                            "Sign in with token",
                                                        ))
                                                        .font(theme::font_regular(14.0)),
                                                    ),
                                                )
                                                .clicked()
                                            {
                                                self.login_state = LoginState::Requesting;
                                                self.login_error = None;
                                                let token = self.token_input.clone();
                                                let _ =
                                                    self.cmd_tx.send(Cmd::LoginToken(token));
                                            }
                                            ui.add_space(4.0);
                                            ui.label(
                                                RichText::new(i18n::t(
                                                    "Токен хранится только на этом компьютере в config.json",
                                                    "The token is stored only on this computer in config.json",
                                                ))
                                                .font(theme::font_regular(12.0))
                                                .color(pal.muted),
                                            );
                                        }
                                    }
                                });

                            ui.add_space(12.0);
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(i18n::t(
                                            "Продолжить без входа (предпросмотр 30 сек)",
                                            "Continue without signing in (30 sec preview)",
                                        ))
                                        .font(theme::font_regular(14.0))
                                        .color(pal.muted),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text(i18n::t(
                                    "Без аккаунта доступны поиск, чарт и 30-секундные превью треков",
                                    "Without an account you can use search, the chart and 30-second track previews",
                                ))
                                .clicked()
                            {
                                self.guest = true;
                            }
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(i18n::t(
                                    "Приложение не отправляет данные никуда, кроме API Яндекс Музыки (и Discord RPC по желанию).",
                                    "The app sends data nowhere except the Yandex Music API (and Discord RPC if enabled).",
                                ))
                                .font(theme::font_regular(12.0))
                                .color(pal.dim),
                            );
                            ui.add_space(10.0);
                            // Переключатель языка прямо на экране входа (для гостей тоже).
                            let lang_label = i18n::t("Язык:", "Language:");
                            let label_w = widgets::text_width(
                                ui,
                                lang_label,
                                theme::font_regular(12.0),
                            );
                            let langs = [Lang::Ru, Lang::En];
                            let chip_ws = langs.map(|l| {
                                widgets::text_width(ui, l.label(), theme::font_medium(14.0)) + 28.0
                            });
                            let row_w = label_w + gap * 2.0 + chip_ws[0] + chip_ws[1];
                            widgets::centered_row(ui, row_w, 34.0, |ui| {
                                ui.label(
                                    RichText::new(lang_label)
                                        .font(theme::font_regular(12.0))
                                        .color(pal.dim),
                                );
                                for (lang, _) in langs.into_iter().zip(chip_ws) {
                                    let selected = i18n::current() == lang;
                                    if widgets::chip(ui, lang.label(), selected, accent, pal)
                                        .clicked()
                                        && !selected
                                    {
                                        self.set_language(ui.ctx(), lang);
                                    }
                                }
                            });
                        },
                    );
                    ui.add_space(24.0);
                });
            });
    }

    // ------------------------------------------------------------ top bar

    fn top_bar(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context) {
        let pal = self.palette();
        let accent = self.accent();
        ui.horizontal_centered(|ui| {
            let can_back = !self.history.is_empty();
            let back = widgets::icon_button(
                ui,
                &self.icons,
                "arrow_left",
                38.0,
                22.0,
                if can_back { pal.text } else { pal.dim },
                pal.card_hover,
                i18n::t("Назад", "Back"),
            );
            if back.clicked() && can_back {
                self.back();
            }
            ui.add_space(8.0);
            // Поиск в тёмной пилюле, как в Яндекс Музыке
            let search_w = (ui.available_width() - 240.0).clamp(200.0, 560.0);
            let enter = egui::Frame::NONE
                .fill(pal.input)
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::symmetric(14, 5))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        self.icons.show(ui, "search", 20.0, pal.muted);
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.query)
                                .frame(false)
                                .hint_text(RichText::new(i18n::t("Поиск", "Search")).color(pal.muted))
                                .desired_width(search_w - 70.0),
                        );
                        resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                    })
                })
                .inner
                .inner;
            if enter {
                self.do_search();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.profile.is_none() {
                    if widgets::primary_button(ui, i18n::t("Войти", "Sign in"), accent).clicked() {
                        self.guest = false;
                    }
                }
                let q = self.cfg().quality_enum();
                let label = match q {
                    Quality::Lossless => "Lossless",
                    Quality::Nq => i18n::t("Высокое", "High"),
                    Quality::Lq => i18n::t("Низкое", "Low"),
                };
                widgets::pill(
                    ui,
                    label,
                    theme::mix(pal.bg, accent, 0.18),
                    theme::lighten(accent, 0.1),
                );
            });
        });
    }

    // ------------------------------------------------------------ sidebar

    fn nav_item(
        &mut self,
        ui: &mut egui::Ui,
        icon: &str,
        icon_sel: &str,
        label: &str,
        selected: bool,
    ) -> bool {
        let pal = self.palette();
        let accent = self.accent();
        let (rect, resp) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), egui::Sense::click());
        let hov = widgets::hover_t(ui, resp.id, resp.hovered());
        let sel = widgets::anim_bool(ui.ctx(), resp.id.with("ym-sel"), selected, 0.18);
        let bg_t = (hov * 0.9).max(sel * 0.45);
        if bg_t > 0.001 {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(10), theme::fade(pal.btn, bg_t));
        }
        if sel > 0.001 {
            let bar = egui::Rect::from_center_size(
                egui::pos2(rect.left() + 1.0, rect.center().y),
                egui::vec2(3.0, 18.0 * sel),
            );
            ui.painter()
                .rect_filled(bar, CornerRadius::same(2), theme::fade(accent, sel));
        }
        let fg = theme::lerp(pal.muted, pal.text, hov.max(sel));
        let irect = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 24.0, rect.center().y),
            egui::vec2(24.0, 24.0),
        );
        // Плавно перетекаем между контурной и залитой иконками.
        if icon_sel == icon || !self.icons.has(icon_sel) {
            self.icons.draw(ui.painter(), icon, irect, fg);
        } else {
            if sel < 0.999 {
                self.icons
                    .draw(ui.painter(), icon, irect, theme::fade(fg, 1.0 - sel));
            }
            if sel > 0.001 {
                self.icons
                    .draw(ui.painter(), icon_sel, irect, theme::fade(fg, sel));
            }
        }
        // Начертание тоже кроссфейдим, чтобы не было рывка при выборе.
        let text_pos = egui::pos2(rect.left() + 46.0, rect.center().y);
        if sel < 0.999 {
            ui.painter().text(
                text_pos,
                egui::Align2::LEFT_CENTER,
                label,
                theme::font_medium(15.0),
                theme::fade(fg, 1.0 - sel),
            );
        }
        if sel > 0.001 {
            ui.painter().text(
                text_pos,
                egui::Align2::LEFT_CENTER,
                label,
                theme::font_bold(15.0),
                theme::fade(fg, sel),
            );
        }
        resp.clicked()
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context) {
        let pal = self.palette();
        let accent = self.accent();
        ui.add_space(6.0);
        // Логотип «Яндекс Музыка» (квадратная текстура-тайл 64×64, внутри — логотип 4.3:1)
        let (row, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), egui::Sense::hover());
        let px = 142.0_f32.min(ui.available_width() + 6.0);
        let center = egui::pos2(row.left() + 6.0 + px * 0.5, row.center().y);
        self.icons.draw(
            ui.painter(),
            "logo_text",
            egui::Rect::from_center_size(center, egui::vec2(px, px)),
            pal.text,
        );
        ui.add_space(10.0);

        let page = self.page.clone();
        if self.nav_item(ui, "home", "home_sel", i18n::t("Главная", "Home"), page == Page::Home) {
            self.go(Page::Home);
        }
        if self.nav_item(ui, "wave", "wave", i18n::t("Моя волна", "My Wave"), page == Page::Wave) {
            self.start_wave();
        }
        if self.nav_item(ui, "heart", "heart_sel", i18n::t("Мне нравится", "Likes"), page == Page::Likes) {
            if self.profile.is_some() {
                self.go(Page::Likes);
            } else {
                self.toast(
                    ToastKind::Error,
                    i18n::t(
                        "Войдите в аккаунт, чтобы увидеть «Мне нравится»",
                        "Sign in to see your Likes",
                    ),
                );
            }
        }
        if self.nav_item(ui, "queue", "queue", i18n::t("Чарт", "Chart"), page == Page::Chart) {
            self.go(Page::Chart);
        }
        if self.nav_item(ui, "search", "search_sel", i18n::t("Поиск", "Search"), page == Page::Search) {
            self.go(Page::Search);
        }
        ui.add_space(10.0);
        let dl_label = if self.download_active {
            i18n::t("Загрузки •", "Downloads •")
        } else {
            i18n::t("Загрузки", "Downloads")
        };
        if self.nav_item(ui, "download_l", "download_l", dl_label, page == Page::Downloads) {
            self.go(Page::Downloads);
        }
        if self.nav_item(ui, "settings", "settings", i18n::t("Настройки", "Settings"), page == Page::Settings) {
            self.go(Page::Settings);
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.label(
                RichText::new(format!("v{} · Rust + egui", env!("CARGO_PKG_VERSION")))
                    .font(theme::font_regular(11.0))
                    .color(pal.dim),
            );
            ui.add_space(6.0);
            // Кнопка «Меню мода» — пилюля с логотипом, как в оригинальном моде
            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(ui.available_width(), 38.0), egui::Sense::click());
            let hov = widgets::hover_t(ui, resp.id, resp.hovered());
            let open = widgets::anim_bool(
                ui.ctx(),
                resp.id.with("ym-open"),
                self.mod_sheet_open,
                0.18,
            );
            let bg = theme::lerp(
                theme::lerp(pal.btn, pal.btn_hover, hov),
                theme::mix(pal.btn, accent, 0.22),
                open,
            );
            ui.painter().rect_filled(rect, CornerRadius::same(19), bg);
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(19),
                Stroke::new(1.0_f32, pal.border),
                egui::StrokeKind::Inside,
            );
            let irect = egui::Rect::from_center_size(
                egui::pos2(rect.left() + 26.0, rect.center().y),
                egui::vec2(20.0, 20.0),
            );
            self.icons.draw(ui.painter(), "logo", irect, pal.text);
            ui.painter().text(
                egui::pos2(rect.left() + 44.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                i18n::t("Меню мода", "Mod menu"),
                theme::font_medium(14.0),
                pal.text,
            );
            if resp.clicked() {
                self.mod_sheet_open = !self.mod_sheet_open;
            }
            ui.add_space(8.0);
            // Пользователь (аватар + имя)
            ui.horizontal(|ui| {
                let (arect, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
                ui.painter().circle_filled(arect.center(), 17.0, accent);
                let initial = self
                    .profile
                    .as_ref()
                    .map(|p| {
                        p.name
                            .chars()
                            .next()
                            .unwrap_or_else(|| if i18n::is_en() { 'Y' } else { 'Я' })
                            .to_uppercase()
                            .to_string()
                    })
                    .unwrap_or_else(|| i18n::t("Г", "G").to_string());
                ui.painter().text(
                    arect.center(),
                    egui::Align2::CENTER_CENTER,
                    initial,
                    theme::font_bold(15.0),
                    Color32::BLACK,
                );
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let name = self
                        .profile
                        .as_ref()
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| i18n::t("Гость", "Guest").to_string());
                    ui.add(
                        egui::Label::new(
                            RichText::new(truncate_chars(&name, 18))
                                .font(theme::font_medium(14.0))
                                .color(pal.text),
                        )
                        .truncate(),
                    );
                    let sub = self
                        .profile
                        .as_ref()
                        .map(|p| {
                            if p.has_plus {
                                "Plus".to_string()
                            } else {
                                format!("@{}", p.login)
                            }
                        })
                        .unwrap_or_else(|| i18n::t("предпросмотр 30 сек", "30 sec preview").to_string());
                    ui.add(
                        egui::Label::new(
                            RichText::new(truncate_chars(&sub, 20))
                                .font(theme::font_regular(12.0))
                                .color(pal.muted),
                        )
                        .truncate(),
                    );
                });
            });
            ui.add_space(4.0);
        });
    }

    // ------------------------------------------------------------ main area

    fn mod_sheet_ui(&mut self, ctx: &egui::Context, anim: f32) {
        let pal = self.palette();
        let accent = self.accent();
        let dark = self.cfg().dark;
        let screen = ctx.screen_rect();
        let t = widgets::ease_out(anim);
        let interactive = self.mod_sheet_open && t > 0.6;
        let mut close = false;
        let mut open_settings = false;
        let mut open_downloads = false;
        let mut cfg = self.cfg();
        let mut changed = false;
        let mut new_lang: Option<Lang> = None;
        let card_bg = theme::mix(pal.card, pal.text, if dark { 0.06 } else { 0.04 });
        egui::Area::new(egui::Id::new("ym-mod-sheet"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let overlay_a = (170.0 * t).round() as u8;
                let (bg_rect, bg_resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    bg_rect,
                    CornerRadius::ZERO,
                    Color32::from_black_alpha(overlay_a),
                );
                if bg_resp.clicked() && interactive {
                    close = true;
                }
                let panel_w = 460.0_f32.min(screen.width() - 30.0);
                // Панель выезжает слева; при закрытии плавно уезжает обратно.
                let slide = (1.0 - t) * (panel_w + 24.0);
                let panel = egui::Rect::from_min_size(
                    egui::pos2(screen.min.x - slide, screen.min.y),
                    egui::vec2(panel_w, screen.height()),
                );
                ui.painter().rect_filled(
                    panel,
                    egui::CornerRadius {
                        nw: 0,
                        sw: 0,
                        ne: 16,
                        se: 16,
                    },
                    pal.card,
                );
                let _ = ui.interact(
                    panel,
                    egui::Id::new("ym-mod-sheet-panel"),
                    egui::Sense::click(),
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(panel.shrink2(egui::vec2(20.0, 16.0)))
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                );
                // Шапка
                child.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let (r, _) =
                        ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::hover());
                    self.icons.draw(ui.painter(), "logo", r, accent);
                    ui.label(
                        RichText::new("Yandex Music Mod")
                            .font(theme::font_bold(18.0))
                            .color(pal.text),
                    );
                    widgets::pill(ui, "Rust", theme::mix(pal.card, accent, 0.22), theme::lighten(accent, 0.15));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("×")
                                        .font(theme::font_regular(22.0))
                                        .color(pal.muted),
                                )
                                .frame(false),
                            )
                            .on_hover_text(i18n::t("Закрыть", "Close"))
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
                child.label(
                    RichText::new(i18n::t("Возможности мода", "Mod features"))
                        .font(theme::font_regular(13.0))
                        .color(pal.muted),
                );
                child.add_space(8.0);
                egui::ScrollArea::vertical()
                    .id_salt("mod-sheet-scroll")
                    .max_width(panel_w - 40.0)
                    .auto_shrink([false; 2])
                    .show(&mut child, |ui| {
                        ui.set_max_width(panel_w - 40.0);
                        let card = |ui: &mut egui::Ui, add: &mut dyn FnMut(&mut egui::Ui)| {
                            egui::Frame::NONE
                                .fill(card_bg)
                                .corner_radius(CornerRadius::same(14))
                                .inner_margin(Margin::symmetric(14, 12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    add(ui);
                                });
                            ui.add_space(8.0);
                        };
                        card(ui, &mut |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(i18n::t("Разблокировка Плюса", "Plus unlocked"))
                                        .font(theme::font_bold(15.0))
                                        .color(pal.text),
                                );
                                widgets::pill(
                                    ui,
                                    i18n::t("активна", "active"),
                                    theme::mix(card_bg, pal.success, 0.22),
                                    theme::lighten(pal.success, 0.25),
                                );
                            });
                            ui.label(
                                RichText::new(i18n::t(
                                    "Реклама, промо, донаты и «Промокод Upgrade» вырезаются; качество запрашивается через API десктопного клиента с HMAC-подписью.",
                                    "Ads, promos, donations and the “Promocode Upgrade” track are stripped; quality is requested via the desktop client API with an HMAC signature.",
                                ))
                                    .font(theme::font_regular(13.0))
                                    .color(pal.muted),
                            );
                        });
                        card(ui, &mut |ui| {
                            ui.label(
                                RichText::new(i18n::t("Качество звука", "Audio quality"))
                                    .font(theme::font_bold(15.0))
                                    .color(pal.text),
                            );
                            ui.add_space(2.0);
                            ui.horizontal_wrapped(|ui| {
                                for q in [Quality::Lossless, Quality::Nq, Quality::Lq] {
                                    let selected = cfg.quality_enum() == q;
                                    if widgets::chip(ui, q.label(), selected, accent, pal)
                                        .clicked()
                                        && !selected
                                    {
                                        cfg.quality = q.as_str().to_string();
                                        changed = true;
                                    }
                                }
                            });
                        });
                        card(ui, &mut |ui| {
                            ui.label(
                                RichText::new(i18n::t("Оформление", "Appearance"))
                                    .font(theme::font_bold(15.0))
                                    .color(pal.text),
                            );
                            ui.add_space(2.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(i18n::t("Язык:", "Language:"))
                                        .font(theme::font_regular(13.0))
                                        .color(pal.muted),
                                );
                                for lang in [Lang::Ru, Lang::En] {
                                    let selected = i18n::current() == lang;
                                    if widgets::chip(ui, lang.label(), selected, accent, pal)
                                        .clicked()
                                        && !selected
                                    {
                                        new_lang = Some(lang);
                                    }
                                }
                            });
                            if ui
                                .checkbox(&mut cfg.dark, i18n::t("Тёмная тема", "Dark theme"))
                                .changed()
                            {
                                changed = true;
                            }
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(i18n::t("Акцент:", "Accent:"))
                                        .font(theme::font_regular(13.0))
                                        .color(pal.muted),
                                );
                                for hex in ACCENT_PRESETS {
                                    let color = theme::parse_hex(hex).unwrap_or(accent);
                                    let selected = cfg.accent.eq_ignore_ascii_case(hex);
                                    if widgets::color_swatch(ui, color, selected, 26.0).clicked() {
                                        cfg.accent = hex.to_string();
                                        changed = true;
                                    }
                                }
                            });
                        });
                        card(ui, &mut |ui| {
                            ui.label(
                                RichText::new("Discord Rich Presence")
                                    .font(theme::font_bold(15.0))
                                    .color(pal.text),
                            );
                            if ui
                                .checkbox(
                                    &mut cfg.discord_enabled,
                                    i18n::t("Показывать статус в Discord", "Show status in Discord"),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                            if ui
                                .checkbox(
                                    &mut cfg.discord_mod_button,
                                    i18n::t(
                                        "Кнопка «Yandex Music Rust» в статусе",
                                        "Show “Yandex Music Rust” button in status",
                                    ),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                        });
                        card(ui, &mut |ui| {
                            ui.label(
                                RichText::new(i18n::t("Окно и трей", "Window & tray"))
                                    .font(theme::font_bold(15.0))
                                    .color(pal.text),
                            );
                            if ui
                                .checkbox(
                                    &mut cfg.close_to_tray,
                                    i18n::t(
                                        "Закрытие окна сворачивает в трей",
                                        "Closing the window minimizes to tray",
                                    ),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                            if ui
                                .checkbox(
                                    &mut cfg.minimize_to_tray,
                                    i18n::t(
                                        "Сворачивание окна в трей",
                                        "Minimizing the window goes to tray",
                                    ),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                        });
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            if widgets::primary_button(
                                ui,
                                i18n::t("Все настройки", "All settings"),
                                accent,
                            )
                            .clicked()
                            {
                                open_settings = true;
                                close = true;
                            }
                            if ui.button(i18n::t("Загрузки", "Downloads")).clicked() {
                                open_downloads = true;
                                close = true;
                            }
                        });
                        ui.add_space(8.0);
                    });
            });
        if let Some(lang) = new_lang {
            cfg.language = lang.code().to_string();
            changed = true;
        }
        if changed {
            self.cfg.lock().unwrap().clone_from(&cfg);
            self.save_cfg();
        }
        if let Some(lang) = new_lang {
            self.set_language(ctx, lang);
        }
        if open_settings {
            self.open_page(Page::Settings, true);
        }
        if open_downloads {
            self.open_page(Page::Downloads, true);
        }
        if close {
            self.mod_sheet_open = false;
        }
    }

    fn main_area(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // Мягкое появление страницы: лёгкий сдвиг вверх и fade (только во время перехода).
        let t = widgets::ease_out(self.page_anim);
        ui.add_space((1.0 - t) * 8.0);
        ui.set_opacity(0.22 + 0.78 * t);
        match self.page.clone() {
            Page::Home => self.page_home(ui),
            Page::Search => self.page_search(ui),
            Page::Wave => self.page_wave(ui),
            Page::Likes => self.page_likes(ui),
            Page::Chart => self.page_chart(ui),
            Page::Playlist(uuid) => self.page_playlist(ui, &uuid),
            Page::Album(id) => self.page_album(ui, &id),
            Page::Artist(id) => self.page_artist(ui, &id),
            Page::Downloads => self.page_downloads(ui),
            Page::Settings => self.page_settings(ui, ctx),
        }
    }

    fn load_error(&mut self, ui: &mut egui::Ui, msg: &str, retry: Cmd) {
        let pal = self.palette();
        let accent = self.accent();
        ui.vertical_centered(|ui| {
            ui.add_space(50.0);
            ui.label(
                RichText::new(i18n::t("Что-то пошло не так", "Something went wrong"))
                    .font(theme::font_headline(24.0))
                    .color(pal.text),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new(msg)
                    .font(theme::font_regular(14.0))
                    .color(pal.muted),
            );
            ui.add_space(10.0);
            if widgets::primary_button(ui, i18n::t("Повторить", "Retry"), accent).clicked() {
                let _ = self.cmd_tx.send(retry);
            }
        });
    }

    fn loading_ui(ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(70.0);
            ui.spinner();
        });
    }

    fn page_home(&mut self, ui: &mut egui::Ui) {
        let state = self.home.clone();
        match state {
            Load::Idle | Load::Loading => Self::loading_ui(ui),
            Load::Error(e) => self.load_error(ui, &e, Cmd::LoadHome),
            Load::Loaded(blocks) => {
                let pal = self.palette();
                egui::ScrollArea::vertical()
                    .id_salt("home-scroll")
                    .auto_shrink([false; 2])
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(greeting_text())
                                .font(theme::font_headline(34.0))
                                .color(pal.text),
                        );
                        ui.add_space(12.0);
                        for block in blocks.iter() {
                            widgets::section_title(ui, &block.title, &pal);
                            ui.add_space(4.0);
                            match &block.kind {
                                HomeBlockKind::Albums(albums) => self.album_cards(ui, albums),
                                HomeBlockKind::Playlists(pls) => self.playlist_cards(ui, pls),
                                HomeBlockKind::Tracks(tracks) => {
                                    self.track_list(ui, tracks.as_slice());
                                }
                                HomeBlockKind::Empty => {}
                            }
                            ui.add_space(22.0);
                        }
                    });
            }
        }
    }

    fn page_search(&mut self, ui: &mut egui::Ui) {
        let state = self.search.clone();
        match state {
            Load::Idle => {
                ui.vertical_centered(|ui| {
                    ui.add_space(50.0);
                    ui.label(
                        RichText::new(i18n::t(
                            "Введите запрос в строке сверху и нажмите Enter",
                            "Type a query in the search bar above and press Enter",
                        ))
                            .font(theme::font_headline(24.0))
                            .color(self.palette().text),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(i18n::t(
                            "Например: «Кино группа крови» или «Монеточка»",
                            "For example: “Kino Gruppa Krovi” or “Monetochka”",
                        ))
                            .font(theme::font_regular(14.0))
                            .color(self.palette().muted),
                    );
                });
            }
            Load::Loading => {
                Self::loading_ui(ui);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(if i18n::is_en() {
                            format!("Searching for “{}”…", self.search_query)
                        } else {
                            format!("Ищем «{}»…", self.search_query)
                        })
                            .color(self.palette().muted),
                    );
                });
            }
            Load::Error(e) => self.load_error(
                ui,
                &e,
                Cmd::Search(self.search_query.clone()),
            ),
            Load::Loaded(res) => {
                egui::ScrollArea::vertical()
                    .id_salt("search-scroll")
                    .auto_shrink([false; 2])
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(if i18n::is_en() {
                                format!("Results for “{}”", res.query)
                            } else {
                                format!("Результаты по запросу «{}»", res.query)
                            })
                                .size(13.0)
                                .color(self.palette().muted),
                        );
                        ui.add_space(4.0);
                        if !res.tracks.is_empty() {
                            widgets::section_title(ui, i18n::t("Треки", "Tracks"), &self.palette());
                            self.track_list(ui, &res.tracks);
                            ui.add_space(14.0);
                        }
                        if !res.albums.is_empty() {
                            widgets::section_title(ui, i18n::t("Альбомы", "Albums"), &self.palette());
                            self.album_cards(ui, &res.albums);
                            ui.add_space(14.0);
                        }
                        if !res.artists.is_empty() {
                            widgets::section_title(ui, i18n::t("Исполнители", "Artists"), &self.palette());
                            self.artist_cards(ui, &res.artists);
                            ui.add_space(14.0);
                        }
                        if !res.playlists.is_empty() {
                            widgets::section_title(ui, i18n::t("Плейлисты", "Playlists"), &self.palette());
                            self.playlist_cards(ui, &res.playlists);
                            ui.add_space(14.0);
                        }
                        if res.tracks.is_empty()
                            && res.albums.is_empty()
                            && res.artists.is_empty()
                            && res.playlists.is_empty()
                        {
                            ui.label(
                                RichText::new(i18n::t("Ничего не найдено", "Nothing found"))
                                    .color(self.palette().muted),
                            );
                        }
                    });
            }
        }
    }

    fn page_chart(&mut self, ui: &mut egui::Ui) {
        let state = self.chart.clone();
        match state {
            Load::Idle | Load::Loading => Self::loading_ui(ui),
            Load::Error(e) => self.load_error(ui, &e, Cmd::LoadChart),
            Load::Loaded(chart) => {
                let pal = self.palette();
                let accent = self.accent();
                let tracks = &chart.tracks;
                widgets::page_title(ui, &chart.title, &pal);
                ui.label(
                    RichText::new(&chart.description)
                        .font(theme::font_regular(14.0))
                        .color(pal.muted),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if widgets::icon_text_button(ui, &self.icons, "play", i18n::t("Слушать", "Play"), Some(accent), pal).clicked() && !tracks.is_empty() {
                        self.play_list(tracks.clone(), 0);
                    }
                    if widgets::icon_text_button(ui, &self.icons, "download", i18n::t("Скачать все", "Download all"), None, pal).clicked() {
                        self.download_tracks(tracks.clone());
                    }
                    ui.label(
                        RichText::new(tracks_count(tracks.len() as u64))
                            .size(12.5)
                            .color(pal.muted),
                    );
                });
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .id_salt("chart-scroll")
                    .auto_shrink([false; 2])
                    .show(ui, |ui| {
                        self.track_list(ui, tracks);
                    });
            }
        }
    }

    fn page_likes(&mut self, ui: &mut egui::Ui) {
        let state = self.likes.clone();
        let pal = self.palette();
        let accent = self.accent();
        match state {
            Load::Idle | Load::Loading => Self::loading_ui(ui),
            Load::Error(e) => {
                let uid = self.profile.as_ref().map(|p| p.uid).unwrap_or(0);
                self.load_error(ui, &e, Cmd::LoadLikes { uid });
            }
            Load::Loaded(page) => {
                let tracks = &page.tracks;
                widgets::page_title(ui, i18n::t("Мне нравится", "Likes"), &pal);
                ui.label(
                    RichText::new(if i18n::is_en() {
                        format!("{} in your collection", tracks_count(tracks.len() as u64))
                    } else {
                        format!("{} треков в вашей коллекции", tracks.len())
                    })
                        .font(theme::font_regular(14.0))
                        .color(pal.muted),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if widgets::icon_text_button(ui, &self.icons, "play", i18n::t("Слушать", "Play"), Some(accent), pal).clicked() && !tracks.is_empty() {
                        self.play_list(tracks.clone(), 0);
                    }
                    if widgets::icon_text_button(ui, &self.icons, "download", i18n::t("Скачать все", "Download all"), None, pal).clicked() {
                        self.download_tracks(tracks.clone());
                    }
                    if ui.button(i18n::t("Обновить", "Refresh")).clicked() {
                        if let Some(profile) = self.profile.clone() {
                            self.likes = Load::Loading;
                            let _ = self.cmd_tx.send(Cmd::LoadLikes { uid: profile.uid });
                        }
                    }
                });
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .id_salt("likes-scroll")
                    .auto_shrink([false; 2])
                    .show(ui, |ui| {
                        if tracks.is_empty() {
                            ui.label(
                                RichText::new(i18n::t(
                                    "Пока нет лайкнутых треков — поставьте ♥ на трек в плеере",
                                    "No liked tracks yet — tap ♥ on a track in the player",
                                ))
                                    .color(pal.muted),
                            );
                        } else {
                            self.track_list(ui, tracks);
                        }
                    });
            }
        }
    }

    fn page_playlist(&mut self, ui: &mut egui::Ui, uuid: &str) {
        let state = self.playlist.clone();
        match state {
            Load::Idle | Load::Loading => Self::loading_ui(ui),
            Load::Error(e) => self.load_error(ui, &e, Cmd::OpenPlaylist(uuid.to_string())),
            Load::Loaded(pl) => {
                let pal = self.palette();
                let accent = self.accent();
                let pl = pl.clone();
                ui.horizontal(|ui| {
                    self.cover(ui, pl.cover_uri.as_deref(), "400x400", 180.0, 12);
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(i18n::t("Плейлист", "Playlist")).font(theme::font_regular(13.0)).color(pal.muted));
                        widgets::page_title(ui, &pl.title, &pal);
                        if !pl.owner.is_empty() {
                            ui.label(RichText::new(&pl.owner).font(theme::font_regular(14.0)).color(pal.muted));
                        }
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(tracks_count(pl.tracks.len() as u64))
                                .size(12.5)
                                .color(pal.muted),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if widgets::icon_text_button(ui, &self.icons, "play", i18n::t("Слушать", "Play"), Some(accent), pal).clicked() && !pl.tracks.is_empty() {
                                self.play_list(pl.tracks.clone(), 0);
                            }
                            if widgets::icon_text_button(ui, &self.icons, "download", i18n::t("Скачать все", "Download all"), None, pal).clicked() {
                                self.download_tracks(pl.tracks.clone());
                            }
                            if widgets::icon_text_button(ui, &self.icons, "arrow_left", i18n::t("Назад", "Back"), None, pal).clicked() {
                                self.back();
                            }
                        });
                    });
                });
                ui.add_space(10.0);
                egui::ScrollArea::vertical()
                    .id_salt(("playlist-scroll", uuid))
                    .auto_shrink([false; 2])
                    .show(ui, |ui| {
                        self.track_list(ui, &pl.tracks);
                    });
            }
        }
    }

    fn page_album(&mut self, ui: &mut egui::Ui, id: &str) {
        let state = self.album.clone();
        match state {
            Load::Idle | Load::Loading => Self::loading_ui(ui),
            Load::Error(e) => self.load_error(ui, &e, Cmd::OpenAlbum(id.to_string())),
            Load::Loaded(album) => {
                let pal = self.palette();
                let accent = self.accent();
                let album = album.clone();
                ui.horizontal(|ui| {
                    self.cover(ui, album.cover_uri.as_deref(), "400x400", 180.0, 12);
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(i18n::t("Альбом", "Album")).font(theme::font_regular(13.0)).color(pal.muted));
                        widgets::page_title(ui, &album.title, &pal);
                        let artists: String = album
                            .artists
                            .iter()
                            .map(|a| a.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        if !artists.is_empty() {
                            ui.label(RichText::new(artists).font(theme::font_medium(15.0)).color(pal.text));
                        }
                        let mut meta: Vec<String> = Vec::new();
                        if let Some(y) = album.year {
                            meta.push(y.to_string());
                        }
                        if let Some(g) = &album.genre {
                            if !g.is_empty() {
                                meta.push(g.clone());
                            }
                        }
                        meta.push(tracks_count(album.tracks.len() as u64));
                        ui.label(RichText::new(meta.join(" · ")).font(theme::font_regular(13.0)).color(pal.muted));
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if widgets::icon_text_button(ui, &self.icons, "play", i18n::t("Слушать", "Play"), Some(accent), pal).clicked() && !album.tracks.is_empty() {
                                self.play_list(album.tracks.clone(), 0);
                            }
                            if widgets::icon_text_button(ui, &self.icons, "download", i18n::t("Скачать все", "Download all"), None, pal).clicked() {
                                self.download_tracks(album.tracks.clone());
                            }
                            if album.artists.len() == 1 {
                                let artist_id = album.artists[0].id.clone();
                                if widgets::icon_text_button(ui, &self.icons, "more", i18n::t("Об исполнителе", "About the artist"), None, pal).clicked() {
                                    self.go(Page::Artist(artist_id));
                                }
                            }
                            if widgets::icon_text_button(ui, &self.icons, "arrow_left", i18n::t("Назад", "Back"), None, pal).clicked() {
                                self.back();
                            }
                        });
                    });
                });
                ui.add_space(10.0);
                egui::ScrollArea::vertical()
                    .id_salt(("album-scroll", id))
                    .auto_shrink([false; 2])
                    .show(ui, |ui| {
                        self.track_list(ui, &album.tracks);
                    });
            }
        }
    }

    fn page_artist(&mut self, ui: &mut egui::Ui, id: &str) {
        let state = self.artist.clone();
        match state {
            Load::Idle | Load::Loading => Self::loading_ui(ui),
            Load::Error(e) => self.load_error(ui, &e, Cmd::OpenArtist(id.to_string())),
            Load::Loaded(artist) => {
                let pal = self.palette();
                let accent = self.accent();
                let artist = artist.clone();
                ui.horizontal(|ui| {
                    self.cover(ui, artist.cover_uri.as_deref(), "400x400", 160.0, 80);
                    ui.add_space(10.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(i18n::t("Исполнитель", "Artist")).font(theme::font_regular(13.0)).color(pal.muted));
                        widgets::page_title(ui, &artist.name, &pal);
                        ui.label(
                            RichText::new(tracks_count(artist.total))
                                .font(theme::font_regular(13.0))
                                .color(pal.muted),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if widgets::icon_text_button(ui, &self.icons, "play", i18n::t("Слушать", "Play"), Some(accent), pal).clicked() && !artist.tracks.is_empty() {
                                self.play_list(artist.tracks.clone(), 0);
                            }
                            if widgets::icon_text_button(ui, &self.icons, "download", i18n::t("Скачать все", "Download all"), None, pal).clicked() {
                                self.download_tracks(artist.tracks.clone());
                            }
                            if widgets::icon_text_button(ui, &self.icons, "arrow_left", i18n::t("Назад", "Back"), None, pal).clicked() {
                                self.back();
                            }
                        });
                    });
                });
                ui.add_space(10.0);
                egui::ScrollArea::vertical()
                    .id_salt(("artist-scroll", id))
                    .auto_shrink([false; 2])
                    .show(ui, |ui| {
                        self.track_list(ui, &artist.tracks);
                        let has_more = (artist.tracks.len() as u64) < artist.total;
                        if has_more {
                            ui.add_space(8.0);
                            ui.vertical_centered(|ui| {
                                if self.artist_loading_more {
                                    ui.spinner();
                                } else if ui.button(i18n::t("Показать ещё", "Show more")).clicked() {
                                    self.artist_loading_more = true;
                                    let _ = self.cmd_tx.send(Cmd::LoadArtistPage {
                                        id: artist.id.clone(),
                                        page: artist.page + 1,
                                    });
                                }
                            });
                        }
                        ui.add_space(12.0);
                    });
            }
        }
    }

    fn page_wave(&mut self, ui: &mut egui::Ui) {
        let pal = self.palette();
        let accent = self.accent();
        widgets::page_title(ui, i18n::t("Моя волна", "My Wave"), &pal);
        ui.label(
            RichText::new(i18n::t(
                "Бесконечный поток треков под вас. Реклама «Промокод Upgrade» вырезается из очереди.",
                "An endless stream of tracks tailored to you. The “Promocode Upgrade” promo is removed from the queue.",
            ))
                .font(theme::font_regular(14.0))
                .color(pal.muted),
        );
        ui.add_space(10.0);
        if self.wave_starting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(i18n::t("Запускаем волну…", "Starting the wave…"))
                        .font(theme::font_regular(14.0))
                        .color(pal.muted),
                );
            });
            return;
        }
        let Some(wave) = self.wave.clone() else {
            ui.add_space(14.0);
            if self.profile.is_some() {
                if widgets::icon_text_button(
                    ui,
                    &self.icons,
                    "wave",
                    i18n::t("Запустить «Мою волну»", "Start My Wave"),
                    Some(accent),
                    pal,
                )
                .clicked()
                {
                    self.start_wave();
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(i18n::t(
                        "Волна использует ваши лайки и историю прослушиваний в Яндекс Музыке.",
                        "The wave uses your likes and listening history in Yandex Music.",
                    ))
                        .font(theme::font_regular(13.0))
                        .color(pal.muted),
                );
            } else {
                ui.label(
                    RichText::new(i18n::t(
                        "Войдите в аккаунт, чтобы слушать «Мою волну».",
                        "Sign in to listen to My Wave.",
                    ))
                        .font(theme::font_regular(14.0))
                        .color(pal.muted),
                );
                ui.add_space(6.0);
                if widgets::primary_button(ui, i18n::t("Войти", "Sign in"), accent).clicked() {
                    self.guest = false;
                }
            }
            return;
        };
        let _ = wave;
        ui.horizontal(|ui| {
            if self.audio.shared.is_playing() {
                if widgets::icon_text_button(ui, &self.icons, "pause", i18n::t("Пауза", "Pause"), None, pal).clicked()
                {
                    let _ = self.cmd_tx.send(Cmd::Toggle);
                }
            } else if widgets::icon_text_button(
                ui,
                &self.icons,
                "play",
                i18n::t("Продолжить", "Resume"),
                Some(accent),
                pal,
            )
            .clicked()
            {
                let _ = self.cmd_tx.send(Cmd::Toggle);
            }
            if widgets::icon_text_button(ui, &self.icons, "next", i18n::t("Следующий", "Next"), None, pal).clicked()
            {
                self.next_track(true);
            }
            if ui.button(i18n::t("Остановить волну", "Stop the wave")).clicked() {
                self.stop_wave();
            }
            if self.wave_waiting {
                ui.spinner();
                ui.label(
                    RichText::new(i18n::t("Подбираем следующие треки…", "Picking the next tracks…"))
                        .font(theme::font_regular(14.0))
                        .color(pal.muted),
                );
            }
        });
        ui.add_space(8.0);
        let queue = self.queue.clone();
        egui::ScrollArea::vertical()
            .id_salt("wave-scroll")
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                self.track_list(ui, &queue);
            });
    }

    fn page_downloads(&mut self, ui: &mut egui::Ui) {
        let pal = self.palette();
        let cfg = self.cfg();
        widgets::page_title(ui, i18n::t("Загрузки", "Downloads"), &pal);
        ui.horizontal(|ui| {
            ui.label(RichText::new(i18n::t("Папка:", "Folder:")).color(pal.muted));
            ui.label(RichText::new(truncate_chars(&cfg.download_folder, 70)).color(pal.text));
            if ui.button(i18n::t("Открыть папку", "Open folder")).clicked() {
                backend::open_path(&cfg.download_folder);
            }
            if ui.button(i18n::t("Выбрать папку", "Choose folder")).clicked() {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_directory(&cfg.download_folder)
                    .pick_folder()
                {
                    self.cfg.lock().unwrap().download_folder = dir.to_string_lossy().to_string();
                    self.save_cfg();
                }
            }
            ui.label(
                RichText::new(format!(
                    "{}: {}",
                    i18n::t("Качество", "Quality"),
                    cfg.quality_enum().label()
                ))
                    .size(12.5)
                    .color(pal.muted),
            );
        });
        ui.add_space(6.0);
        if self.downloads.is_empty() {
            ui.add_space(20.0);
            ui.label(
                RichText::new(i18n::t(
                    "Пока ничего не скачивалось. Нажмите «Скачать» у трека, альбома, плейлиста или артиста.",
                    "Nothing has been downloaded yet. Press “Download” on a track, album, playlist or artist.",
                ))
                .color(pal.muted),
            );
            return;
        }
        let mut clear_done = false;
        egui::ScrollArea::vertical()
            .id_salt("downloads-scroll")
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                for item in self.downloads.iter().rev() {
                    egui::Frame::NONE
                        .fill(pal.card)
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(&item.title).color(pal.text).strong());
                                    ui.label(
                                        RichText::new(&item.subtitle)
                                            .size(12.0)
                                            .color(pal.muted),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| match &item.state {
                                        DownloadState::Queued => {
                                            ui.label(RichText::new(i18n::t("в очереди", "queued")).size(12.0).color(pal.muted));
                                        }
                                        DownloadState::Fetching => {
                                            ui.label(RichText::new(i18n::t("получаем ссылку…", "fetching link…")).size(12.0).color(pal.muted));
                                        }
                                        DownloadState::Downloading { percent } => {
                                            ui.label(
                                                RichText::new(format!("{percent:.0}%"))
                                                    .size(12.0)
                                                    .color(pal.text),
                                            );
                                        }
                                        DownloadState::Tagging => {
                                            ui.label(RichText::new(i18n::t("теги…", "tagging…")).size(12.0).color(pal.muted));
                                        }
                                        DownloadState::Done { .. } => {
                                            ui.label(
                                                RichText::new(i18n::t("готово", "done"))
                                                    .size(12.5)
                                                    .color(Color32::from_rgb(0x4A, 0xD6, 0x8A)),
                                            );
                                        }
                                        DownloadState::Failed { error } => {
                                            ui.label(
                                                RichText::new(truncate_chars(error, 60))
                                                    .size(12.0)
                                                    .color(Color32::from_rgb(0xFF, 0x6B, 0x6B)),
                                            );
                                        }
                                        DownloadState::Skipped { reason } => {
                                            ui.label(
                                                RichText::new(reason)
                                                    .size(12.0)
                                                    .color(pal.muted),
                                            );
                                        }
                                    },
                                );
                            });
                            if let DownloadState::Downloading { percent } = &item.state {
                                let frac = widgets::anim_value(
                                    ui.ctx(),
                                    egui::Id::new(("dl-progress", item.id)),
                                    (percent / 100.0).clamp(0.0, 1.0),
                                    0.25,
                                );
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(ui.available_width(), 5.0),
                                    egui::Sense::hover(),
                                );
                                let accent = self.accent();
                                ui.painter().rect_filled(
                                    rect,
                                    CornerRadius::same(3),
                                    theme::with_alpha(pal.muted, 60),
                                );
                                let mut fill = rect;
                                fill.set_width(rect.width() * frac);
                                ui.painter().rect_filled(fill, CornerRadius::same(3), accent);
                            }
                        });
                    ui.add_space(6.0);
                }
            });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button(i18n::t("Очистить завершённые", "Clear completed")).clicked() {
                clear_done = true;
            }
        });
        if clear_done {
            self.downloads.retain(|d| {
                !matches!(d.state, DownloadState::Done { .. } | DownloadState::Failed { .. } | DownloadState::Skipped { .. })
            });
        }
    }

    fn page_settings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let pal = self.palette();
        let accent = self.accent();
        let mut cfg = self.cfg();
        let mut changed = false;
        let mut new_lang: Option<Lang> = None;
        let mut logout = false;
        let mut clear_cache = false;
        let mut clear_covers = false;
        let mut volume_changed: Option<f32> = None;

        egui::ScrollArea::vertical()
            .id_salt("settings-scroll")
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                widgets::page_title(ui, i18n::t("Настройки", "Settings"), &pal);
                ui.add_space(8.0);

                // ---- Аккаунт
                self.settings_section(ui, i18n::t("Аккаунт", "Account"));
                match &self.profile {
                    Some(p) => {
                        ui.label(
                            RichText::new(format!("{} (@{}) · uid {}", p.name, p.login, p.uid))
                                .color(pal.text),
                        );
                    }
                    None => {
                        ui.label(
                            RichText::new(i18n::t(
                                "Гость (предпросмотр 30 секунд)",
                                "Guest (30-second preview)",
                            ))
                            .color(pal.text),
                        );
                    }
                }
                ui.horizontal(|ui| {
                    if self.profile.is_some() {
                        if ui.button(i18n::t("Выйти из аккаунта", "Sign out")).clicked() {
                            logout = true;
                        }
                    } else if ui.button(i18n::t("Войти", "Sign in")).clicked() {
                        self.guest = false;
                    }
                });
                ui.label(
                    RichText::new(i18n::t(
                        "Токен хранится локально в config.json и отправляется только api.music.yandex.net",
                        "The token is stored locally in config.json and sent only to api.music.yandex.net",
                    ))
                        .size(12.0)
                        .color(pal.muted),
                );
                ui.add_space(10.0);

                // ---- Качество
                self.settings_section(ui, i18n::t("Качество звука", "Audio quality"));
                for q in [Quality::Lossless, Quality::Nq, Quality::Lq] {
                    let selected = cfg.quality_enum() == q;
                    if ui.radio(selected, q.label()).clicked() && !selected {
                        cfg.quality = q.as_str().to_string();
                        changed = true;
                    }
                }
                ui.label(
                    RichText::new(i18n::t(
                        "Треки запрашиваются через API десктопного клиента с подписью — как в моде, без Плюса.",
                        "Tracks are requested through the signed desktop client API — just like the mod, without Plus.",
                    ))
                        .size(12.0)
                        .color(pal.muted),
                );
                ui.add_space(10.0);

                // ---- Загрузки
                self.settings_section(ui, i18n::t("Загрузки", "Downloads"));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(i18n::t("Папка:", "Folder:")).color(pal.muted));
                    ui.label(RichText::new(truncate_chars(&cfg.download_folder, 60)).color(pal.text));
                    if ui.button(i18n::t("Выбрать", "Choose")).clicked() {
                        if let Some(dir) = rfd::FileDialog::new()
                            .set_directory(&cfg.download_folder)
                            .pick_folder()
                        {
                            cfg.download_folder = dir.to_string_lossy().to_string();
                            changed = true;
                        }
                    }
                    if ui.button(i18n::t("Открыть", "Open")).clicked() {
                        backend::open_path(&cfg.download_folder);
                    }
                });
                if ui
                    .checkbox(
                        &mut cfg.save_cover_file,
                        i18n::t("Сохранять обложку рядом с треком (.jpg)", "Save cover next to the track (.jpg)"),
                    )
                    .changed()
                {
                    changed = true;
                }
                if ui
                    .checkbox(
                        &mut cfg.show_explicit,
                        i18n::t("Показывать значок E (explicit)", "Show explicit E badge"),
                    )
                    .changed()
                {
                    changed = true;
                }
                ui.add_space(10.0);

                // ---- Оформление
                self.settings_section(ui, i18n::t("Оформление", "Appearance"));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(i18n::t("Язык:", "Language:")).color(pal.muted));
                    for lang in [Lang::Ru, Lang::En] {
                        let selected = i18n::current() == lang;
                        if widgets::chip(ui, lang.label(), selected, accent, pal).clicked()
                            && !selected
                        {
                            new_lang = Some(lang);
                        }
                    }
                });
                if ui
                    .checkbox(&mut cfg.dark, i18n::t("Тёмная тема", "Dark theme"))
                    .changed()
                {
                    changed = true;
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new(i18n::t("Акцент:", "Accent:")).color(pal.muted));
                    for hex in ACCENT_PRESETS {
                        let color = theme::parse_hex(hex).unwrap_or(accent);
                        let selected = cfg.accent.eq_ignore_ascii_case(hex);
                        if widgets::color_swatch(ui, color, selected, 26.0).clicked() {
                            cfg.accent = hex.to_string();
                            self.accent_input = hex.to_string();
                            changed = true;
                        }
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.accent_input)
                            .desired_width(86.0)
                            .hint_text("#RRGGBB"),
                    );
                    if ui.button(i18n::t("Применить", "Apply")).clicked() {
                        if let Some(c) = theme::parse_hex(&self.accent_input) {
                            cfg.accent = theme::to_hex(c);
                            self.accent_input = cfg.accent.clone();
                            changed = true;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new(i18n::t("Масштаб:", "Scale:")).color(pal.muted));
                    let mut scale = cfg.scale;
                    if ui
                        .add(egui::Slider::new(&mut scale, 0.8..=1.4).step_by(0.05).show_value(true))
                        .changed()
                    {
                        cfg.scale = (scale * 100.0).round() / 100.0;
                        changed = true;
                    }
                    if ui.button(i18n::t("Сбросить", "Reset")).clicked() {
                        cfg.scale = 1.0;
                        changed = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new(i18n::t("Шрифт:", "Font:")).color(pal.muted));
                    let mut font = cfg.font.clone();
                    egui::ComboBox::from_id_salt("font-combo")
                        .selected_text(font_label(&font))
                        .width(220.0)
                        .show_ui(ui, |ui| {
                            for (id, label) in FONTS {
                                if ui
                                    .selectable_value(&mut font, id.to_string(), label)
                                    .changed()
                                {
                                    cfg.font = id.to_string();
                                    changed = true;
                                }
                            }
                        });
                });
                ui.add_space(10.0);

                // ---- Discord RPC
                self.settings_section(ui, "Discord Rich Presence");
                if ui
                    .checkbox(
                        &mut cfg.discord_enabled,
                        i18n::t("Показывать статус в Discord", "Show status in Discord"),
                    )
                    .changed()
                {
                    changed = true;
                }
                if ui
                    .checkbox(
                        &mut cfg.discord_mod_button,
                        i18n::t(
                            "Кнопка «Yandex Music Rust» в статусе",
                            "Show “Yandex Music Rust” button in status",
                        ),
                    )
                    .changed()
                {
                    changed = true;
                }
                ui.label(
                    RichText::new(i18n::t(
                        "Статус обновляется только при смене трека или паузе, без опроса каждые полсекунды.",
                        "Status updates only when the track changes or playback pauses — no polling every half-second.",
                    ))
                        .size(12.0)
                        .color(pal.muted),
                );
                ui.add_space(10.0);

                // ---- Звук и кэш
                self.settings_section(ui, i18n::t("Звук и кэш", "Sound & cache"));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(i18n::t("Громкость:", "Volume:")).color(pal.muted));
                    let mut vol = cfg.volume;
                    if ui
                        .add(
                            egui::Slider::new(&mut vol, 0.0..=1.0)
                                .show_value(false)
                                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                        )
                        .changed()
                    {
                        cfg.volume = vol;
                        volume_changed = Some(vol);
                        changed = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{}: {}",
                            i18n::t("Аудио-кэш", "Audio cache"),
                            self.cache_size_label
                        ))
                        .color(pal.muted),
                    );
                    if ui.button(i18n::t("Очистить кэш", "Clear cache")).clicked() {
                        clear_cache = true;
                    }
                    if ui.button(i18n::t("Сбросить обложки", "Clear covers")).clicked() {
                        clear_covers = true;
                    }
                });
                ui.add_space(10.0);

                // ---- Окно и трей
                self.settings_section(ui, i18n::t("Окно и трей", "Window & tray"));
                if ui
                    .checkbox(
                        &mut cfg.close_to_tray,
                        i18n::t(
                            "Закрытие окна сворачивает в трей",
                            "Closing the window minimizes to tray",
                        ),
                    )
                    .changed()
                {
                    changed = true;
                }
                if ui
                    .checkbox(
                        &mut cfg.minimize_to_tray,
                        i18n::t(
                            "Сворачивание окна в трей",
                            "Minimizing the window goes to tray",
                        ),
                    )
                    .changed()
                {
                    changed = true;
                }
                ui.label(
                    RichText::new(i18n::t(
                        "Значок в трее: левый клик — открыть окно, правый — меню (пауза, переключение треков, выход). Музыка продолжает играть в трее.",
                        "Tray icon: left click opens the window, right click opens the menu (pause, switch tracks, quit). Music keeps playing in the tray.",
                    ))
                    .size(12.0)
                    .color(pal.muted),
                );
                ui.add_space(10.0);

                // ---- О программе
                self.settings_section(ui, i18n::t("О программе", "About"));
                ui.label(
                    RichText::new(if i18n::is_en() {
                        format!(
                            "Yandex Music Rust v{} — a native Rust + egui (OpenGL) client.",
                            env!("CARGO_PKG_VERSION")
                        )
                    } else {
                        format!(
                            "Yandex Music Rust v{} — нативный клиент на Rust + egui (OpenGL).",
                            env!("CARGO_PKG_VERSION")
                        )
                    })
                    .color(pal.text),
                );
                ui.label(
                    RichText::new(i18n::t(
                        "Переосмысление YandexMusicBetaMod (Stephanzion) без Electron/React/Sentry/ffmpeg: \
                         API Яндекс Музыки, расшифровка AES-CTR, rodio + symphonia, lofty, Discord IPC.",
                        "A reimagining of YandexMusicBetaMod (Stephanzion) without Electron/React/Sentry/ffmpeg: \
                         Yandex Music API, AES-CTR decryption, rodio + symphonia, lofty, Discord IPC.",
                    ))
                    .size(12.5)
                    .color(pal.muted),
                );
                ui.add_space(20.0);
            });

        if let Some(lang) = new_lang {
            cfg.language = lang.code().to_string();
            changed = true;
        }
        if changed {
            self.cfg.lock().unwrap().clone_from(&cfg);
            self.save_cfg();
        }
        if let Some(lang) = new_lang {
            self.set_language(ctx, lang);
        }
        if let Some(v) = volume_changed {
            self.audio.shared.set_volume(v);
            let _ = self.cmd_tx.send(Cmd::SetVolume(v));
        }
        if logout {
            let _ = self.cmd_tx.send(Cmd::Logout);
        }
        if clear_cache {
            let dir = config::audio_cache_dir();
            let mut freed: u64 = 0;
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for e in entries.flatten() {
                    if let Ok(m) = e.metadata() {
                        if m.is_file() && std::fs::remove_file(e.path()).is_ok() {
                            freed += m.len();
                        }
                    }
                }
            }
            self.cache_size_label = format!("0 {}", i18n::t("КБ", "KB"));
            self.toast(
                ToastKind::Success,
                format!(
                    "{} ({})",
                    i18n::t("Кэш очищен", "Cache cleared"),
                    download::human_size(freed)
                ),
            );
        }
        if clear_covers {
            self.covers.clear();
            self.cover_order.clear();
            self.covers_requested.clear();
            self.toast(ToastKind::Info, i18n::t("Кэш обложек сброшен", "Cover cache cleared"));
        }
    }

    fn settings_section(&self, ui: &mut egui::Ui, title: &str) {
        let pal = self.palette();
        ui.add_space(8.0);
        ui.label(
            RichText::new(title)
                .font(theme::font_bold(18.0))
                .color(pal.text),
        );
        ui.add_space(2.0);
    }

    // ------------------------------------------------------------ lists & cards

    /// Плавно появляющаяся кнопка Play поверх обложки карточки при наведении.
    fn card_play_overlay(&self, ui: &egui::Ui, rect: egui::Rect, t: f32, accent: Color32) {
        if t <= 0.001 {
            return;
        }
        let painter = ui.painter();
        painter.rect_filled(
            rect,
            CornerRadius::same(12),
            Color32::from_black_alpha((64.0 * t) as u8),
        );
        let c = egui::pos2(
            rect.right() - 26.0,
            rect.bottom() - 26.0 + (1.0 - t) * 4.0,
        );
        let r = 19.0 * (0.78 + 0.22 * t);
        painter.circle_filled(c, r, theme::fade(accent, t));
        let irect = egui::Rect::from_center_size(c, egui::vec2(18.0, 18.0));
        self.icons
            .draw(painter, "play", irect, theme::fade(Color32::BLACK, t));
    }

    fn album_cards(&mut self, ui: &mut egui::Ui, albums: &[AlbumCard]) {
        let accent = self.accent();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(16.0, 16.0);
            for album in albums {
                let pal = self.palette();
                let card_w = 160.0;
                let mut clicked = false;
                ui.allocate_ui_with_layout(
                    egui::vec2(card_w, 222.0),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        let resp = self.cover(ui, album.cover_uri.as_deref(), "300x300", card_w, 12);
                        let hov = widgets::hover_t(ui, resp.id, resp.hovered());
                        self.card_play_overlay(ui, resp.rect, hov, accent);
                        clicked |= resp.clicked();
                        ui.add_space(2.0);
                        let t = ui.add(
                            egui::Label::new(
                                RichText::new(truncate_chars(&album.title, 22))
                                    .font(theme::font_medium(15.0))
                                    .color(pal.text),
                            )
                            .truncate()
                            .sense(egui::Sense::click()),
                        );
                        clicked |= t.clicked();
                        let sub = if !album.artists.is_empty() {
                            album.artists_names()
                        } else {
                            album.year.map(|y| y.to_string()).unwrap_or_default()
                        };
                        if !sub.is_empty() {
                            let s = ui.add(
                                egui::Label::new(
                                    RichText::new(truncate_chars(&sub, 24))
                                        .font(theme::font_regular(13.0))
                                        .color(pal.muted),
                                )
                                .truncate()
                                .sense(egui::Sense::click()),
                            );
                            clicked |= s.clicked();
                        }
                    },
                );
                if clicked {
                    self.go(Page::Album(album.id.clone()));
                }
            }
        });
    }

    fn playlist_cards(&mut self, ui: &mut egui::Ui, playlists: &[PlaylistCard]) {
        let accent = self.accent();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(16.0, 16.0);
            for pl in playlists {
                let pal = self.palette();
                let card_w = 160.0;
                let mut clicked = false;
                ui.allocate_ui_with_layout(
                    egui::vec2(card_w, 222.0),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        let resp = self.cover(ui, pl.cover_uri.as_deref(), "300x300", card_w, 12);
                        let hov = widgets::hover_t(ui, resp.id, resp.hovered());
                        self.card_play_overlay(ui, resp.rect, hov, accent);
                        clicked |= resp.clicked();
                        ui.add_space(2.0);
                        let t = ui.add(
                            egui::Label::new(
                                RichText::new(truncate_chars(&pl.title, 22))
                                    .font(theme::font_medium(15.0))
                                    .color(pal.text),
                            )
                            .truncate()
                            .sense(egui::Sense::click()),
                        );
                        clicked |= t.clicked();
                        if !pl.owner.is_empty() {
                            let s = ui.add(
                                egui::Label::new(
                                    RichText::new(truncate_chars(&pl.owner, 24))
                                        .font(theme::font_regular(13.0))
                                        .color(pal.muted),
                                )
                                .truncate()
                                .sense(egui::Sense::click()),
                            );
                            clicked |= s.clicked();
                        }
                    },
                );
                if clicked {
                    self.go(Page::Playlist(pl.uuid.clone()));
                }
            }
        });
    }

    fn artist_cards(&mut self, ui: &mut egui::Ui, artists: &[ArtistCard]) {
        let accent = self.accent();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(18.0, 14.0);
            for artist in artists {
                let pal = self.palette();
                let card_w = 124.0;
                let mut clicked = false;
                ui.allocate_ui_with_layout(
                    egui::vec2(card_w, 172.0),
                    egui::Layout::top_down(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        let resp = self.cover(ui, artist.cover_uri.as_deref(), "300x300", card_w, 62);
                        let hov = widgets::hover_t(ui, resp.id, resp.hovered());
                        if hov > 0.001 {
                            ui.painter().circle_stroke(
                                resp.rect.center(),
                                resp.rect.width() * 0.5 - 1.0,
                                Stroke::new(2.0_f32, theme::fade(accent, hov)),
                            );
                        }
                        clicked |= resp.clicked();
                        ui.add_space(2.0);
                        let t = ui.add(
                            egui::Label::new(
                                RichText::new(truncate_chars(&artist.name, 18))
                                    .font(theme::font_medium(14.0))
                                    .color(pal.text),
                            )
                            .truncate()
                            .sense(egui::Sense::click()),
                        );
                        clicked |= t.clicked();
                    },
                );
                if clicked {
                    self.go(Page::Artist(artist.id.clone()));
                }
            }
        });
    }

    fn track_list(&mut self, ui: &mut egui::Ui, tracks: &[Track]) {
        for (i, track) in tracks.iter().enumerate() {
            self.track_row(ui, track, i, tracks);
        }
    }

    fn track_row(&mut self, ui: &mut egui::Ui, track: &Track, index: usize, queue: &[Track]) {
        let pal = self.palette();
        let accent = self.accent();
        let show_explicit = self.cfg().show_explicit;
        let shared = self.audio.shared.clone();
        let is_current = self
            .current_track
            .as_ref()
            .map(|t| t.id == track.id)
            .unwrap_or(false);
        let is_loading = self.loading_track.as_deref() == Some(track.id.as_str());
        let is_playing = is_current && shared.is_playing();
        let liked = self.is_liked(&track.id);

        let width = ui.available_width().max(200.0);
        let row_h = 56.0;
        let (rect, _resp) = ui.allocate_exact_size(egui::vec2(width, row_h), egui::Sense::hover());
        let hovered = ui.rect_contains_pointer(rect);
        let row_id = ui.id().with(("track-row", track.id.as_str()));
        let hov = widgets::hover_t(ui, row_id, hovered);
        if hov > 0.001 {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), theme::fade(pal.btn, hov));
        }
        let inner = rect.shrink2(egui::vec2(10.0, 6.0));
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.spacing_mut().item_spacing.x = 12.0;

        // Кнопка play/pause
        let play_icon = if is_current && is_playing && !is_loading {
            "pause"
        } else {
            "play"
        };
        let play_color = if is_current { accent } else { pal.text };
        let play_btn = widgets::icon_button(
            &mut child,
            &self.icons,
            play_icon,
            32.0,
            18.0,
            play_color,
            pal.card_hover,
            if is_current && is_playing {
                i18n::t("Пауза", "Pause")
            } else {
                i18n::t("Слушать", "Play")
            },
        );
        let mut want_play = play_btn.clicked();

        // Обложка
        let cover_resp = self.cover(&mut child, track.cover_uri.as_deref(), "100x100", 42.0, 6);
        if cover_resp.clicked() {
            want_play = true;
        }

        // Название и исполнители
        let right_w = 136.0;
        let title_w = (inner.width() - (32.0 + 12.0 + 42.0 + 12.0 + right_w)).max(120.0);
        let mut title_clicked = false;
        child.allocate_ui_with_layout(
            egui::vec2(title_w, 44.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add_space(4.0);
                let t = ui.add(
                    egui::Label::new(
                        RichText::new(truncate_chars(&track.full_title(), 70))
                            .font(theme::font_medium(15.0))
                            .color(if is_current { accent } else { pal.text }),
                    )
                    .truncate()
                    .sense(egui::Sense::click()),
                );
                title_clicked = t.clicked();
                let s = ui.add(
                    egui::Label::new(
                        RichText::new(truncate_chars(&track.artists_names(), 60))
                            .font(theme::font_regular(13.0))
                            .color(pal.muted),
                    )
                    .truncate()
                    .sense(egui::Sense::click()),
                );
                if s.clicked() {
                    title_clicked = true;
                }
            },
        );
        if title_clicked {
            want_play = true;
        }

        // Правая часть: длительность, скачать, лайк, explicit
        let mut like_clicked = false;
        let mut dl_clicked = false;
        child.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.label(
                RichText::new(download::format_time(track.duration_ms as f64 / 1000.0))
                    .font(theme::font_regular(13.0))
                    .color(pal.muted),
            );
            ui.add_space(6.0);
            let dl = widgets::icon_button(
                ui,
                &self.icons,
                "download",
                30.0,
                18.0,
                pal.muted,
                pal.card_hover,
                i18n::t("Скачать трек", "Download track"),
            );
            dl_clicked = dl.clicked();
            let hb = widgets::icon_button(
                ui,
                &self.icons,
                if liked { "heart_filled_s" } else { "heart_s" },
                30.0,
                20.0,
                if liked { accent } else { pal.muted },
                pal.card_hover,
                if liked {
                    i18n::t("Убрать из «Мне нравится»", "Remove from Likes")
                } else {
                    i18n::t("Мне нравится", "Like")
                },
            );
            like_clicked = hb.clicked();
            if show_explicit && track.explicit {
                widgets::pill(ui, "E", pal.btn, pal.muted);
            }
        });

        if is_loading {
            ui.painter().circle_stroke(
                egui::pos2(inner.left() + 16.0, inner.center().y),
                10.0,
                Stroke::new(2.0_f32, accent),
            );
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }

        if want_play {
            if is_current && !is_loading && shared.has_track() {
                let _ = self.cmd_tx.send(Cmd::Toggle);
            } else if is_current && !shared.has_track() {
                self.play_index(index);
            } else if self.wave.is_some() && same_queue(&self.queue, queue) {
                // Клик по другому треку внутри очереди волны — просто переключаем
                // трек, не сбрасывая саму волну (как Next/Previous).
                self.play_index(index);
            } else {
                self.play_list(queue.to_vec(), index);
            }
        }
        if like_clicked {
            self.toggle_like(&track.id);
        }
        if dl_clicked {
            self.download_tracks(vec![track.clone()]);
        }
        ui.add_space(2.0);
    }

    // ------------------------------------------------------------ player bar

    fn player_bar(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context) {
        let pal = self.palette();
        let accent = self.accent();
        let dark = self.cfg().dark;
        let shared = self.audio.shared.clone();
        let Some(track) = self.current_track.clone() else {
            return;
        };
        let track_t = widgets::ease_out(self.track_anim);
        let duration = {
            let d = shared.duration();
            if d > 0.0 {
                d
            } else {
                track.duration_ms as f64 / 1000.0
            }
        };
        let playing = shared.is_playing();
        let loading = self.loading_track.as_deref() == Some(track.id.as_str());
        let pos = shared.position();
        let volume = shared.volume();

        let full = ui.max_rect();
        let cy = full.center().y;
        let x_left = full.left() + 18.0;
        let x_right = full.right() - 18.0;
        let width = full.width();

        // Разделитель сверху и фон панели
        ui.painter().rect_filled(full, CornerRadius::ZERO, pal.player);
        ui.painter().hline(
            full.x_range(),
            full.top() + 0.5,
            Stroke::new(1.0_f32, pal.border),
        );

        // Зоны: слева — информация о треке, справа — качество/скачивание/громкость,
        // между ними — управление и перемотка (центр вычисляется по середине промежутка).
        let left_w = (width * 0.27).clamp(250.0, 360.0);
        let right_w = (width * 0.25).clamp(250.0, 340.0);
        let center_l = x_left + left_w;
        let center_r = x_right - right_w;
        let cx = (center_l + center_r) * 0.5;

        let mut toggle_play = false;
        let mut toggle_shuffle = false;
        let mut toggle_repeat = false;
        let mut do_prev = false;
        let mut do_next = false;
        let mut like_clicked = false;
        let mut dl_clicked = false;
        let mut mute_clicked = false;
        let mut new_volume: Option<f32> = None;
        let mut new_seek: Option<f64> = None;
        let mut open_album: Option<String> = None;
        let mut open_artist: Option<String> = None;

        // ===================== Слева: обложка, название, исполнитель, лайк
        let cover_size = 56.0;
        let cover_rect = egui::Rect::from_min_size(
            egui::pos2(x_left, cy - cover_size * 0.5),
            egui::vec2(cover_size, cover_size),
        );
        let cover_tint = if track_t < 0.999 {
            theme::fade(Color32::WHITE, track_t)
        } else {
            Color32::WHITE
        };
        let cover_resp = if let Some(tex) = self.cover_tex(track.cover_uri.as_deref(), "100x100") {
            ui.put(
                cover_rect,
                egui::Image::new(egui::load::SizedTexture::new(
                    tex,
                    egui::vec2(cover_size, cover_size),
                ))
                .fit_to_exact_size(egui::vec2(cover_size, cover_size))
                .corner_radius(CornerRadius::same(8))
                .tint(cover_tint)
                .sense(egui::Sense::click()),
            )
        } else {
            ui.painter().rect_filled(cover_rect, CornerRadius::same(8), pal.btn);
            let (_, r, _) = (
                ui.painter().circle_filled(
                    cover_rect.center(),
                    13.0,
                    theme::mix(pal.btn, pal.muted, 0.35),
                ),
                (),
                (),
            );
            let _ = r;
            ui.interact(cover_rect, ui.id().with("pb-cover"), egui::Sense::click())
        };
        let cover_hov = widgets::hover_t(ui, cover_resp.id, cover_resp.hovered());
        if cover_hov > 0.001 {
            ui.painter().rect_stroke(
                cover_rect,
                CornerRadius::same(8),
                Stroke::new(
                    1.0_f32,
                    theme::fade(theme::with_alpha(pal.text, 80), cover_hov),
                ),
                egui::StrokeKind::Inside,
            );
        }
        if cover_resp.clicked() {
            if let Some(al) = track.album() {
                if !al.id.is_empty() {
                    open_album = Some(al.id.clone());
                }
            } else if let Some(a) = track.artists.first() {
                open_artist = Some(a.id.clone());
            }
        }

        let heart_center = egui::pos2(x_left + left_w - 16.0, cy);
        let liked = self.is_liked(&track.id);
        like_clicked = widgets::paint_icon_button(
            ui,
            &self.icons,
            ui.id().with("pb-like"),
            heart_center,
            32.0,
            20.0,
            if liked { "heart_filled_s" } else { "heart_s" },
            if liked { accent } else { pal.muted },
            pal.card_hover,
            if liked {
                i18n::t("Убрать из «Мне нравится»", "Remove from Likes")
            } else {
                i18n::t("Мне нравится", "Like")
            },
        )
        .clicked();

        let text_x = x_left + cover_size + 14.0;
        let text_max_w = (heart_center.x - 18.0 - text_x).max(60.0);
        let painter = ui.painter().clone();
        let title_txt = truncate_to_width(&painter, &track.full_title(), theme::font_bold(15.0), text_max_w);
        let artist_txt = truncate_to_width(&painter, &track.artists_names(), theme::font_regular(13.0), text_max_w);
        let title_col = theme::lerp(Color32::TRANSPARENT, pal.text, track_t);
        let artist_col = theme::lerp(Color32::TRANSPARENT, pal.muted, track_t);
        let text_dy = (1.0 - track_t) * 4.0;
        let t_galley = painter.layout_no_wrap(title_txt, theme::font_bold(15.0), title_col);
        let a_galley = painter.layout_no_wrap(artist_txt, theme::font_regular(13.0), artist_col);
        painter.galley(egui::pos2(text_x, cy - 21.0 + text_dy), t_galley, title_col);
        painter.galley(egui::pos2(text_x, cy + 1.0 + text_dy), a_galley, artist_col);

        // ===================== Центр: кнопки управления
        let ctrl_y = cy - 14.0;
        let step = 48.0;
        toggle_shuffle = widgets::paint_icon_button(
            ui,
            &self.icons,
            ui.id().with("pb-shuffle"),
            egui::pos2(cx - 2.0 * step, ctrl_y),
            34.0,
            19.0,
            "shuffle",
            if self.shuffle { accent } else { pal.muted },
            pal.card_hover,
            if self.shuffle {
                i18n::t("Перемешивание включено", "Shuffle is on")
            } else {
                i18n::t("Перемешать", "Shuffle")
            },
        )
        .clicked();
        do_prev = widgets::paint_icon_button(
            ui,
            &self.icons,
            ui.id().with("pb-prev"),
            egui::pos2(cx - step, ctrl_y),
            36.0,
            22.0,
            "prev",
            pal.text,
            pal.card_hover,
            i18n::t("Предыдущий", "Previous"),
        )
        .clicked();
        let play_rect = egui::Rect::from_center_size(egui::pos2(cx, ctrl_y), egui::vec2(46.0, 46.0));
        let play_id = ui.id().with("pb-play");
        let play_resp = ui.interact(play_rect, play_id, egui::Sense::click());
        let play_hov = widgets::hover_t(ui, play_id, play_resp.hovered());
        let play_press = widgets::anim_bool(
            ui.ctx(),
            play_id.with("ym-press"),
            play_resp.is_pointer_button_down_on(),
            0.08,
        );
        let play_fill = theme::lerp(accent, theme::lighten(accent, 0.16), play_hov);
        let play_r = 23.0 * (1.0 - play_press * 0.04);
        ui.painter().circle_filled(play_rect.center(), play_r, play_fill);
        if loading {
            let t = ui.input(|i| i.time) as f32;
            widgets::paint_spinner(ui.painter(), play_rect.center(), 9.0, Color32::BLACK, t);
            ui.ctx().request_repaint_after(Duration::from_millis(40));
        } else {
            let icon = if playing { "pause" } else { "play" };
            self.icons.draw(
                ui.painter(),
                icon,
                egui::Rect::from_center_size(play_rect.center(), egui::vec2(22.0, 22.0)),
                Color32::BLACK,
            );
        }
        toggle_play = play_resp
            .on_hover_text(if playing {
                i18n::t("Пауза", "Pause")
            } else {
                i18n::t("Слушать", "Play")
            })
            .clicked();
        do_next = widgets::paint_icon_button(
            ui,
            &self.icons,
            ui.id().with("pb-next"),
            egui::pos2(cx + step, ctrl_y),
            36.0,
            22.0,
            "next",
            pal.text,
            pal.card_hover,
            i18n::t("Следующий", "Next"),
        )
        .clicked();
        toggle_repeat = widgets::paint_icon_button(
            ui,
            &self.icons,
            ui.id().with("pb-repeat"),
            egui::pos2(cx + 2.0 * step, ctrl_y),
            34.0,
            19.0,
            "repeat",
            if self.repeat { accent } else { pal.muted },
            pal.card_hover,
            if self.repeat {
                i18n::t("Повтор очереди включён", "Queue repeat is on")
            } else {
                i18n::t("Повторять очередь", "Repeat queue")
            },
        )
        .clicked();

        // ===================== Центр: полоса перемотки и время
        let seek_y = cy + 23.0;
        let labels_w = 42.0;
        let seek_w = (center_r - center_l - 2.0 * (labels_w + 10.0)).clamp(120.0, 620.0);
        let seek_rect = egui::Rect::from_min_size(
            egui::pos2(cx - seek_w * 0.5, seek_y - 10.0),
            egui::vec2(seek_w, 20.0),
        );
        let seek_resp = ui.interact(seek_rect, ui.id().with("pb-seek"), egui::Sense::click_and_drag());
        let mut hover_frac: Option<f32> = None;
        if let Some(p) = ui.ctx().pointer_hover_pos() {
            if seek_rect.contains(p) && seek_rect.width() > 0.0 {
                hover_frac = Some(((p.x - seek_rect.left()) / seek_rect.width()).clamp(0.0, 1.0));
            }
        }
        if (seek_resp.dragged() || seek_resp.clicked()) && seek_rect.width() > 0.0 {
            if let Some(p) = seek_resp.interact_pointer_pos() {
                let f = ((p.x - seek_rect.left()) / seek_rect.width()).clamp(0.0, 1.0);
                self.dragging_seek = Some(f);
                hover_frac = Some(f);
            }
        }
        let base_frac = if duration > 0.0 {
            (pos / duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        if seek_resp.drag_stopped() || seek_resp.clicked() {
            let f = self.dragging_seek.take().unwrap_or(base_frac);
            new_seek = Some(f as f64 * duration);
        }
        let frac = self.dragging_seek.unwrap_or(base_frac).clamp(0.0, 1.0);
        let display_pos = if let Some(f) = self.dragging_seek {
            f as f64 * duration
        } else {
            pos
        };
        let fill_col = if dark {
            Color32::WHITE
        } else {
            Color32::from_rgb(0x11, 0x11, 0x11)
        };
        let track_col = theme::mix(pal.player, pal.text, 0.18);
        let track_rect = egui::Rect::from_min_max(
            egui::pos2(seek_rect.left(), seek_y - 2.0),
            egui::pos2(seek_rect.right(), seek_y + 2.0),
        );
        painter.rect_filled(track_rect, CornerRadius::same(2), track_col);
        let kx = seek_rect.left() + seek_rect.width() * frac;
        if frac > 0.0 {
            painter.rect_filled(
                egui::Rect::from_min_max(track_rect.min, egui::pos2(kx, track_rect.max.y)),
                CornerRadius::same(2),
                fill_col,
            );
        }
        let knob_target = if seek_resp.dragged() {
            7.0
        } else if seek_resp.hovered() {
            6.0
        } else {
            0.0
        };
        let knob_r = widgets::anim_value(
            ui.ctx(),
            ui.id().with("pb-seek-knob"),
            knob_target,
            0.12,
        );
        if knob_r > 0.05 {
            painter.circle_filled(egui::pos2(kx, seek_y), knob_r, fill_col);
        }
        let cg = painter.layout_no_wrap(download::format_time(display_pos), theme::font_regular(12.0), pal.muted);
        let dg = painter.layout_no_wrap(download::format_time(duration), theme::font_regular(12.0), pal.muted);
        painter.galley(
            egui::pos2(seek_rect.left() - 10.0 - cg.size().x, seek_y - cg.size().y * 0.5),
            cg,
            pal.muted,
        );
        painter.galley(
            egui::pos2(seek_rect.right() + 10.0, seek_y - dg.size().y * 0.5),
            dg,
            pal.muted,
        );
        // Всплывающая подсказка со временем под курсором/ползунком
        if seek_resp.hovered() || seek_resp.dragged() {
            if let Some(hf) = hover_frac {
                let secs = hf as f64 * duration.max(0.0);
                let tg = painter.layout_no_wrap(
                    download::format_time(secs),
                    theme::font_medium(11.5),
                    Color32::WHITE,
                );
                let pad = 8.0;
                let h = 20.0;
                let w = tg.size().x + pad * 2.0;
                let tx = (seek_rect.left() + seek_rect.width() * hf)
                    .clamp(seek_rect.left() + w * 0.5, seek_rect.right() - w * 0.5);
                let tr = egui::Rect::from_center_size(
                    egui::pos2(tx, seek_rect.top() - 8.0),
                    egui::vec2(w, h),
                );
                painter.rect_filled(tr, CornerRadius::same(6), theme::mix(pal.card, pal.text, 0.16));
                painter.galley(
                    egui::pos2(tr.left() + pad, tr.center().y - tg.size().y * 0.5),
                    tg,
                    Color32::WHITE,
                );
            }
        }

        // ===================== Справа: качество, скачать, громкость (справа налево)
        let mut cur = x_right;
        // Слайдер громкости
        let vol_w = 92.0;
        let vol_rect = egui::Rect::from_min_size(
            egui::pos2(cur - vol_w, cy - 10.0),
            egui::vec2(vol_w, 20.0),
        );
        let vol_resp = ui.interact(vol_rect, ui.id().with("pb-volume"), egui::Sense::click_and_drag());
        let mut vfrac = volume.clamp(0.0, 1.0);
        if vol_resp.dragged() || vol_resp.clicked() {
            if let Some(p) = vol_resp.interact_pointer_pos() {
                vfrac = ((p.x - vol_rect.left()) / vol_rect.width()).clamp(0.0, 1.0);
                new_volume = Some(vfrac);
            }
        }
        let vtrack = egui::Rect::from_min_max(
            egui::pos2(vol_rect.left(), cy - 2.0),
            egui::pos2(vol_rect.right(), cy + 2.0),
        );
        painter.rect_filled(vtrack, CornerRadius::same(2), track_col);
        let vx = vol_rect.left() + vol_rect.width() * vfrac;
        if vfrac > 0.0 {
            painter.rect_filled(
                egui::Rect::from_min_max(vtrack.min, egui::pos2(vx, vtrack.max.y)),
                CornerRadius::same(2),
                fill_col,
            );
        }
        let vr_target = if vol_resp.dragged() {
            6.5
        } else if vol_resp.hovered() {
            5.5
        } else {
            4.0
        };
        let vr = widgets::anim_value(
            ui.ctx(),
            ui.id().with("pb-vol-knob"),
            vr_target,
            0.12,
        );
        painter.circle_filled(egui::pos2(vx, cy), vr, fill_col);
        cur -= vol_w + 6.0;

        // Динамик (mute)
        let muted = volume <= 0.001;
        mute_clicked = widgets::paint_icon_button(
            ui,
            &self.icons,
            ui.id().with("pb-mute"),
            egui::pos2(cur - 16.0, cy),
            32.0,
            20.0,
            if muted { "volume_off" } else { "volume" },
            pal.text,
            pal.card_hover,
            if muted {
                i18n::t("Включить звук", "Unmute")
            } else {
                i18n::t("Выключить звук", "Mute")
            },
        )
        .clicked();
        cur -= 32.0 + 8.0;

        // Скачать трек
        dl_clicked = widgets::paint_icon_button(
            ui,
            &self.icons,
            ui.id().with("pb-download"),
            egui::pos2(cur - 16.0, cy),
            32.0,
            19.0,
            "download",
            pal.text,
            pal.card_hover,
            i18n::t("Скачать текущий трек", "Download current track"),
        )
        .clicked();
        cur -= 32.0 + 10.0;

        // Бейдж качества
        if let Some(q) = &self.track_quality {
            let label = if q.is_preview {
                "PREVIEW".to_string()
            } else {
                let codec = q.codec.to_ascii_lowercase();
                let base = if codec.contains("flac") {
                    "Lossless"
                } else if codec.contains("aac") {
                    "AAC"
                } else {
                    "MP3"
                };
                if q.bitrate > 0 && base != "Lossless" {
                    format!("{base} {}k", q.bitrate)
                } else {
                    base.to_string()
                }
            };
            let orange = Color32::from_rgb(0xFF, 0xA7, 0x26);
            let (bg, fg) = if q.is_preview {
                (
                    theme::mix(pal.player, orange, 0.22),
                    theme::lighten(orange, 0.2),
                )
            } else {
                (
                    theme::mix(pal.player, accent, 0.2),
                    theme::lighten(accent, 0.1),
                )
            };
            let galley = painter.layout_no_wrap(label, theme::font_medium(11.5), fg);
            let w = galley.size().x + 18.0;
            let h = 22.0;
            let prect = egui::Rect::from_min_size(egui::pos2(cur - w, cy - h * 0.5), egui::vec2(w, h));
            painter.rect_filled(prect, CornerRadius::same(7), bg);
            painter.galley(
                egui::pos2(prect.left() + 9.0, cy - galley.size().y * 0.5),
                galley,
                fg,
            );
            let _ = ui
                .interact(prect, ui.id().with("pb-quality"), egui::Sense::hover())
                .on_hover_text(format!(
                    "quality={} · codec={} · {} kbps",
                    q.quality, q.codec, q.bitrate
                ));
        }

        // ===================== Действия
        if toggle_shuffle {
            self.shuffle = !self.shuffle;
        }
        if toggle_repeat {
            self.repeat = !self.repeat;
        }
        if toggle_play {
            if loading {
                let _ = self.cmd_tx.send(Cmd::Toggle);
            } else if !shared.has_track() {
                self.play_index(self.queue_pos);
            } else {
                let _ = self.cmd_tx.send(Cmd::Toggle);
            }
        }
        if do_prev {
            self.prev_track();
        }
        if do_next {
            self.next_track(true);
        }
        if like_clicked {
            self.toggle_like(&track.id);
        }
        if dl_clicked {
            self.download_tracks(vec![track.clone()]);
        }
        if let Some(id) = open_album {
            self.open_page(Page::Album(id), true);
        }
        if let Some(id) = open_artist {
            self.open_page(Page::Artist(id), true);
        }
        if mute_clicked {
            let cur_v = shared.volume();
            let target = if cur_v > 0.001 {
                self.volume_before_mute = cur_v;
                0.0
            } else if self.volume_before_mute > 0.001 {
                self.volume_before_mute
            } else {
                0.5
            };
            shared.set_volume(target);
            self.cfg.lock().unwrap().volume = target;
            self.save_cfg();
            let _ = self.cmd_tx.send(Cmd::SetVolume(target));
        }
        if let Some(v) = new_volume {
            shared.set_volume(v);
            if v > 0.001 {
                self.volume_before_mute = v;
            }
            if let Ok(mut g) = self.cfg.lock() {
                g.volume = v;
                config::save(&g);
            }
            let _ = self.cmd_tx.send(Cmd::SetVolume(v));
        }
        if let Some(ms) = new_seek {
            let _ = self.cmd_tx.send(Cmd::Seek((ms * 1000.0) as u64));
        }
    }

    // ------------------------------------------------------------ toasts

    fn draw_toasts(&mut self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        let pal = self.palette();
        let offset_y = if self.current_track.is_some() && !self.is_login_screen() {
            -112.0
        } else {
            -18.0
        };
        egui::Area::new(egui::Id::new("ym-toasts"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-18.0, offset_y))
            .interactable(false)
            .show(ctx, |ui| {
                ui.set_max_width(380.0);
                for t in &self.toasts {
                    let age = t.created.elapsed().as_secs_f32();
                    let in_t = widgets::ease_out((age / 0.18).clamp(0.0, 1.0));
                    let out_t = widgets::ease_out(((4.0 - age) / 0.35).clamp(0.0, 1.0));
                    let alpha = in_t.min(out_t);
                    if age < 0.25 || age > 3.5 {
                        ctx.request_repaint_after(Duration::from_millis(16));
                    }
                    let border = match t.kind {
                        ToastKind::Info => pal.border,
                        ToastKind::Success => pal.success,
                        ToastKind::Error => pal.error,
                    };
                    ui.scope(|ui| {
                        ui.set_opacity(alpha);
                        egui::Frame::NONE
                            .fill(pal.card)
                            .stroke(Stroke::new(1.0_f32, border))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&t.text)
                                            .font(theme::font_regular(13.5))
                                            .color(pal.text),
                                    )
                                    .wrap(),
                                );
                            });
                    });
                    ui.add_space(6.0);
                }
            });
    }

}

fn greeting_for_hour(hour: u32, lang: Lang) -> &'static str {
    match hour {
        5..=11 => i18n::tlang(lang, "Доброе утро", "Good morning"),
        12..=17 => i18n::tlang(lang, "Добрый день", "Good afternoon"),
        18..=22 => i18n::tlang(lang, "Добрый вечер", "Good evening"),
        _ => i18n::tlang(lang, "Доброй ночи", "Good night"),
    }
}

fn greeting_text() -> &'static str {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // Москва UTC+3 — как в официальном клиенте
    let hour = ((secs / 3600 + 3) % 24) as u32;
    greeting_for_hour(hour, i18n::current())
}

/// «12 треков» / «12 tracks» для заголовков страниц.
fn tracks_count(n: u64) -> String {
    if i18n::is_en() {
        format!("{n} track{}", if n == 1 { "" } else { "s" })
    } else {
        format!("{n} треков")
    }
}

fn placeholder_cover(ui: &mut egui::Ui, px: f32, corner: u8, pal: Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(px, px), egui::Sense::click());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(corner), pal.card);
    let c = rect.center();
    let r = px * 0.17;
    painter.circle_filled(c, r, theme::with_alpha(pal.muted, 70));
    painter.circle_stroke(c, r * 0.55, Stroke::new(1.5_f32, theme::with_alpha(pal.muted, 160)));
    resp
}

fn font_label(id: &str) -> &'static str {
    FONTS
        .iter()
        .find(|(fid, _)| *fid == id)
        .map(|(_, label)| *label)
        .unwrap_or(FONTS[0].1)
}

impl eframe::App for YMusicApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));

        // Сначала реакция на закрытие/сворачивание окна, и только потом команды трея
        // и SMTC. Так `TrayMsg::Show` всегда перекрывает устаревший кадр с
        // `minimized=true` (иначе после клика по трею окно могло тут же спрятаться снова).
        if close_requested && !self.quitting {
            if self.cfg().close_to_tray {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.hide_to_tray(ctx, "закрытие окна");
            } else {
                self.quitting = true;
            }
        } else if minimized {
            if self.minimize_armed
                && !self.hidden_flag.load(Ordering::SeqCst)
                && !self.quitting
                && self.cfg().minimize_to_tray
            {
                self.hide_to_tray(ctx, "сворачивание");
                self.minimize_armed = false;
            }
        } else {
            self.minimize_armed = true;
        }

        // Команды из трея и медиа-кнопок SMTC.
        self.handle_remote_msgs(ctx);

        while let Ok(ev) = self.ev_rx.try_recv() {
            self.handle_event(ev, ctx);
        }
        self.toasts.retain(|t| t.created.elapsed() < Duration::from_secs(4));
        self.apply_appearance_if_needed(ctx);

        // Плавные переходы страниц и смена трека. Перерисовка запрашивается только
        // пока анимация активна; в покое дополнительных кадров нет. В трее анимации
        // не видны, поэтому там они сразу завершаются и кадры на них не тратятся.
        let hidden = self.hidden_flag.load(Ordering::SeqCst);
        let dt = ctx.input(|i| i.stable_dt).clamp(0.0, 0.05);
        let cur_track_id = self.current_track.as_ref().map(|t| t.id.clone());
        if cur_track_id != self.track_anim_id {
            self.track_anim_id = cur_track_id;
            self.track_anim = 0.0;
        }
        if hidden {
            self.page_anim = 1.0;
            self.track_anim = 1.0;
        } else {
            if self.page_anim < 1.0 {
                self.page_anim = (self.page_anim + dt / 0.18).min(1.0);
                ctx.request_repaint();
            }
            if self.track_anim < 1.0 {
                self.track_anim = (self.track_anim + dt / 0.24).min(1.0);
                ctx.request_repaint();
            }
        }

        if self.is_login_screen() {
            let bg = self.palette().bg;
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(bg))
                .show(ctx, |ui| self.login_ui(ui));
            self.draw_toasts(ctx);
            self.sync_tray();
            if !matches!(self.login_state, LoginState::Idle) || !self.toasts.is_empty() {
                ctx.request_repaint_after(Duration::from_millis(150));
            }
            return;
        }

        let pal = self.palette();
        egui::TopBottomPanel::top("ym-top")
            .exact_height(58.0)
            .frame(
                egui::Frame::NONE
                    .fill(pal.panel)
                    .inner_margin(Margin::symmetric(14, 8)),
            )
            .show(ctx, |ui| self.top_bar(ui, ctx));
        egui::SidePanel::left("ym-nav")
            .exact_width(212.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(pal.panel)
                    .inner_margin(Margin::symmetric(10, 12)),
            )
            .show(ctx, |ui| self.sidebar(ui, ctx));
        // Панель плеера плавно выезжает снизу при появлении трека.
        let player_target = if self.current_track.is_some() { 1.0 } else { 0.0 };
        let player_t = ctx.animate_value_with_time(
            egui::Id::new("ym-player-anim"),
            player_target,
            0.22,
        );
        let player_h = 92.0 * widgets::ease_out(player_t);
        if self.current_track.is_some() && player_h > 1.0 {
            egui::TopBottomPanel::bottom("ym-player")
                .exact_height(player_h)
                .frame(egui::Frame::NONE.fill(pal.player))
                .show(ctx, |ui| self.player_bar(ui, ctx));
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(pal.bg)
                    .inner_margin(Margin::symmetric(18, 14)),
            )
            .show(ctx, |ui| self.main_area(ui, ctx));
        self.draw_toasts(ctx);
        // Боковое меню мода выезжает слева и плавно уезжает при закрытии.
        let mod_t = widgets::anim_bool(
            ctx,
            egui::Id::new("ym-mod-sheet-anim"),
            self.mod_sheet_open,
            0.2,
        );
        if mod_t > 0.001 {
            self.mod_sheet_ui(ctx, mod_t);
        }
        self.update_discord();
        self.sync_tray();

        // Пока идут собственные анимации (появление страницы/трека), просим
        // следующий кадр. В покое кадры не запрашиваются.
        if !hidden && (self.page_anim < 1.0 || self.track_anim < 1.0) {
            ctx.request_repaint();
        }
        let shared = &self.audio.shared;
        if shared.has_track() && shared.is_playing() {
            // В трее прогресс-бар не виден, поэтому вместо 5 кадров/с достаточно
            // редкого «сердцебиения»: события трека и загрузок сами будят UI.
            ctx.request_repaint_after(Duration::from_millis(if hidden { 1000 } else { 200 }));
        } else if !self.toasts.is_empty() || self.loading_track.is_some() {
            ctx.request_repaint_after(Duration::from_millis(if hidden { 1000 } else { 150 }));
        }
        #[cfg(debug_assertions)]
        if let Some(dir) = std::env::var_os("YMUSIC_SCREENSHOT_DIR") {
            self.shot_frames += 1;
            if !self.shot_sent && self.shot_frames >= 8 {
                self.shot_sent = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            let shot = ctx.input(|i| {
                i.events.iter().find_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(image) = shot {
                let [w, h] = image.size;
                if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, image.as_raw().to_vec()) {
                    let path = std::path::PathBuf::from(&dir).join("ymusic-shot.png");
                    let _ = buf.save(&path);
                    crate::log_line(&format!("screenshot: {}", path.display()));
                }
                self.shot_done = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint();
            }
        }
        let _ = Ordering::Relaxed;
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Вызывается eframe перед разрушением окна. Без синхронной остановки
        // воркер SMTC не успевал отправить в Windows Closed/ClearAll, и после
        // перезапуска в системной медиа-панели оставался прошлый трек «на паузе».
        self.shutdown_media("on_exit");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_track(id: &str) -> Track {
        Track {
            id: id.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn wave_does_not_restart_while_active_or_starting() {
        assert!(!should_start_new_wave(true, false));
        assert!(!should_start_new_wave(false, true));
        assert!(!should_start_new_wave(true, true));
        assert!(should_start_new_wave(false, false));
    }

    #[test]
    fn same_queue_matches_only_same_buffer() {
        let a = vec![empty_track("1"), empty_track("2")];
        let b = a.clone();
        assert!(same_queue(&a, &a));
        assert!(!same_queue(&a, &b));
        assert!(!same_queue(&a, &a[..1]));
        let empty: Vec<Track> = Vec::new();
        assert!(same_queue(&empty, &empty));
        // При переходе со страницы волны очередь остаётся тем же Arc-буфером.
        let shared = Arc::new(a);
        assert!(same_queue(&shared, &shared));
    }

    #[test]
    fn greeting_is_localized() {
        assert_eq!(greeting_for_hour(9, Lang::Ru), "Доброе утро");
        assert_eq!(greeting_for_hour(9, Lang::En), "Good morning");
        assert_eq!(greeting_for_hour(14, Lang::En), "Good afternoon");
        assert_eq!(greeting_for_hour(19, Lang::En), "Good evening");
        assert_eq!(greeting_for_hour(2, Lang::En), "Good night");
        assert_eq!(greeting_for_hour(23, Lang::Ru), "Доброй ночи");
        assert_eq!(greeting_for_hour(5, Lang::Ru), "Доброе утро");
    }
}
