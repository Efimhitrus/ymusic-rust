//! Интеграция с Windows SMTC (System Media Transport Controls).
//!
//! Windows показывает текущий трек в системной медиа-панели (Win+G, экран блокировки,
//! всплывающее окно медиа-клавиш), а сторонние приложения — например, `lyrics-overlay` —
//! читают его через `GlobalSystemMediaTransportControlsSessionManager`. ymusic публикует
//! название, исполнителя, альбом, обложку, статус воспроизведения, длительность и позицию,
//! а также принимает команды Play/Pause/Next/Previous/Seek.
//!
//! Позиция и статус обновляются в отдельном потоке (раз в 300 мс), поэтому интеграция
//! продолжает работать, когда окно свёрнуто в трей и UI не рисует кадры.
//!
//! На не-Windows платформах — пустая заглушка.

use crate::models::{cover_url, Track};

/// Метаданные трека, которые попадают в системную медиа-панель.
#[derive(Clone, Debug, PartialEq)]
pub struct SmtcTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub cover_url: Option<String>,
}

impl SmtcTrack {
    /// Собрать метаданные из трека. Название — без версии/ремикса, чтобы
    /// lyrics-overlay точнее находил текст; исполнитель — через запятую.
    pub fn from_track(track: &Track) -> Self {
        let title = if track.title.trim().is_empty() {
            crate::i18n::t("Без названия", "Untitled").to_string()
        } else {
            track.title.clone()
        };
        Self {
            title,
            artist: track.artists_names(),
            album: track
                .album()
                .map(|a| a.title.clone())
                .unwrap_or_default(),
            duration_ms: track.duration_ms,
            cover_url: track
                .cover_uri
                .as_deref()
                .filter(|u| !u.is_empty())
                .map(|u| cover_url(u, "400x400")),
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::SmtcTrack;
    use crate::audio::PlaybackShared;
    use crate::backend::Cmd;
    use crate::tray::TrayMsg;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::mpsc::UnboundedSender;
    use windows::core::{factory, HSTRING};
    use windows::Foundation::{TimeSpan, TypedEventHandler};
    use windows::Media::{
        MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
        SystemMediaTransportControls, SystemMediaTransportControlsButton,
        SystemMediaTransportControlsButtonPressedEventArgs,
        SystemMediaTransportControlsDisplayUpdater,
        SystemMediaTransportControlsTimelineProperties,
    };
    use windows::Storage::Streams::RandomAccessStreamReference;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::WinRT::{
        ISystemMediaTransportControlsInterop, RoInitialize, RO_INIT_MULTITHREADED,
    };

    enum SmtcCmd {
        Track(Option<SmtcTrack>),
        Shutdown,
    }

    /// Ручка к фоновому потоку SMTC. Все методы дешёвые и потокобезопасные.
    pub struct Smtc {
        tx: Option<Sender<SmtcCmd>>,
        /// Поток воркера — храним, чтобы при выходе дождаться очистки сессии.
        worker: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    }

    impl Smtc {
        /// Создать сессию SMTC для главного окна. Вызывать из главного потока
        /// (объект `GetForWindow` создаётся там же, где создано окно).
        pub fn new(
            hwnd: Option<isize>,
            cmd_tx: UnboundedSender<Cmd>,
            shared: Arc<PlaybackShared>,
            hidden: Arc<AtomicBool>,
            remote_tx: Sender<TrayMsg>,
            ctx: egui::Context,
        ) -> Self {
            let disabled = || Self {
                tx: None,
                worker: std::sync::Mutex::new(None),
            };
            let Some(hwnd) = hwnd else {
                crate::log_line("smtc: HWND окна не получен — интеграция отключена");
                return disabled();
            };

            let controls = match create_controls(hwnd) {
                Ok(c) => c,
                Err(e) => {
                    crate::log_line(&format!("smtc: не удалось создать сессию: {e}"));
                    return disabled();
                }
            };

            let (tx, rx) = channel::<SmtcCmd>();
            let spawn = std::thread::Builder::new()
                .name("ymusic-smtc".to_string())
                .spawn(move || {
                    worker(controls, rx, cmd_tx, remote_tx, shared, hidden, ctx);
                });
            match spawn {
                Ok(handle) => {
                    crate::log_line("smtc: интеграция с Windows SMTC включена");
                    Self {
                        tx: Some(tx),
                        worker: std::sync::Mutex::new(Some(handle)),
                    }
                }
                Err(e) => {
                    crate::log_line(&format!("smtc: не удалось запустить поток: {e}"));
                    disabled()
                }
            }
        }

        /// Установить текущий трек (или `None`, чтобы очистить медиа-панель).
        /// Вызывать только при реальной смене трека/остановке.
        pub fn set_track(&self, track: Option<SmtcTrack>) {
            if let Some(tx) = &self.tx {
                let _ = tx.send(SmtcCmd::Track(track));
            }
        }

        pub fn clear(&self) {
            self.set_track(None);
        }

        /// Синхронно остановить воркер и убрать сессию из системы (Closed +
        /// ClearAll + SetIsEnabled(false)). Идемпотентно; в отличие от старого
        /// `Drop`, который лишь отправлял команду без ожидания, гарантирует, что
        /// Windows не оставит после выхода «старый трек на паузе».
        pub fn shutdown(&self) {
            if let Some(tx) = &self.tx {
                let _ = tx.send(SmtcCmd::Shutdown);
            }
            let handle = self.worker.lock().ok().and_then(|mut g| g.take());
            if let Some(handle) = handle {
                let _ = handle.join();
                crate::log_line("smtc: сессия закрыта, воркер остановлен");
            }
        }
    }

    impl Drop for Smtc {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    fn create_controls(hwnd: isize) -> windows::core::Result<SystemMediaTransportControls> {
        let interop: ISystemMediaTransportControlsInterop =
            factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
        // SAFETY: HWND получен из живого окна eframe на главном потоке.
        unsafe { interop.GetForWindow(HWND(hwnd as *mut core::ffi::c_void)) }
    }

    fn worker(
        controls: SystemMediaTransportControls,
        rx: Receiver<SmtcCmd>,
        cmd_tx: UnboundedSender<Cmd>,
        remote_tx: Sender<TrayMsg>,
        shared: Arc<PlaybackShared>,
        hidden: Arc<AtomicBool>,
        ctx: egui::Context,
    ) {
        // Поток SMTC должен быть инициализирован как MTA для WinRT-вызовов.
        // SAFETY: инициализация COM в собственном потоке; повторный вызов допустим.
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        }

        let updater = match controls.DisplayUpdater() {
            Ok(u) => u,
            Err(e) => {
                crate::log_line(&format!("smtc: DisplayUpdater недоступен: {e}"));
                return;
            }
        };
        let timeline = match SystemMediaTransportControlsTimelineProperties::new() {
            Ok(t) => t,
            Err(e) => {
                crate::log_line(&format!("smtc: TimelineProperties недоступны: {e}"));
                return;
            }
        };

        // Перед первым треком гасим возможный «хвост» прошлого запуска: если
        // предыдущий процесс завершился аварийно, Windows может сохранить его
        // SMTC-сессию со старым треком на паузе. Новая сессия должна стартовать чистой.
        let _ = controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        let _ = updater.ClearAll();
        let _ = updater.Update();
        let _ = controls.SetIsEnabled(false);

        // Сессия включается в системе только когда есть трек (см. `enable`):
        // простаивающий ymusic не занимает «текущую сессию» Windows.

        // --- Кнопки медиа-клавиш/системной панели.
        {
            let cmd = cmd_tx.clone();
            let remote = remote_tx.clone();
            let hidden = Arc::clone(&hidden);
            let shared = Arc::clone(&shared);
            let ctx = ctx.clone();
            let controls_h = controls.clone();
            let handler = TypedEventHandler::new(
                move |_,
                      args: windows::core::Ref<
                    '_,
                    SystemMediaTransportControlsButtonPressedEventArgs,
                >| {
                    let args = args.ok()?;
                    let button = args.Button()?;
                    match button {
                        SystemMediaTransportControlsButton::Play => {
                            if shared.has_track() {
                                let _ = cmd.send(Cmd::Resume);
                                let _ = controls_h.SetPlaybackStatus(MediaPlaybackStatus::Playing);
                            } else {
                                // Очередь живёт в UI — просим его запустить текущий трек.
                                if hidden.load(Ordering::SeqCst) {
                                    crate::tray::show_main_window();
                                }
                                let _ = remote.send(TrayMsg::PlayPause);
                                ctx.request_repaint();
                            }
                        }
                        SystemMediaTransportControlsButton::Pause => {
                            let _ = cmd.send(Cmd::Pause);
                            let _ = controls_h.SetPlaybackStatus(MediaPlaybackStatus::Paused);
                        }
                        SystemMediaTransportControlsButton::Next => {
                            if hidden.load(Ordering::SeqCst) {
                                crate::tray::show_main_window();
                            }
                            let _ = remote.send(TrayMsg::Next);
                            ctx.request_repaint();
                        }
                        SystemMediaTransportControlsButton::Previous => {
                            if hidden.load(Ordering::SeqCst) {
                                crate::tray::show_main_window();
                            }
                            let _ = remote.send(TrayMsg::Prev);
                            ctx.request_repaint();
                        }
                        _ => {}
                    }
                    Ok(())
                },
            );
            let _ = controls.ButtonPressed(&handler);
        }

        // --- Перемотка из системной панели.
        {
            let cmd = cmd_tx.clone();
            let controls_h = controls.clone();
            let timeline_h = timeline.clone();
            let handler = TypedEventHandler::new(
                move |_,
                      args: windows::core::Ref<'_, PlaybackPositionChangeRequestedEventArgs>| {
                    let args = args.ok()?;
                    let pos = Duration::from(args.RequestedPlaybackPosition()?);
                    let ms = pos.as_millis().min(u64::MAX as u128) as u64;
                    let _ = timeline_h.SetPosition(TimeSpan::from(pos));
                    let _ = controls_h.UpdateTimelineProperties(&timeline_h);
                    let _ = cmd.send(Cmd::Seek(ms));
                    Ok(())
                },
            );
            let _ = controls.PlaybackPositionChangeRequested(&handler);
        }

        let mut track: Option<SmtcTrack> = None;
        let mut started = false;
        let mut last_status: Option<MediaPlaybackStatus> = None;
        let mut last_pos = u64::MAX;
        let mut last_dur = u64::MAX;

        loop {
            let cmd = if track.is_some() {
                match rx.recv_timeout(Duration::from_millis(300)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                // Без трека нечего обновлять — спим до следующей команды.
                match rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => break,
                }
            };

            match cmd {
                Some(SmtcCmd::Track(Some(t))) => {
                    // Новый трек (даже с теми же метаданными — повтор): заново
                    // публикуем метаданные и сбрасываем статус на «Загрузка».
                    enable(&controls, &updater);
                    apply_metadata(&controls, &updater, &timeline, &t, &shared);
                    track = Some(t);
                    started = false;
                    last_status = None;
                    last_pos = u64::MAX;
                    last_dur = u64::MAX;
                }
                Some(SmtcCmd::Track(None)) => {
                    clear(&controls, &updater, &timeline);
                    let _ = controls.SetIsEnabled(false);
                    track = None;
                    started = false;
                    last_status = None;
                }
                Some(SmtcCmd::Shutdown) => break,
                None => {}
            }

            if let Some(t) = &track {
                tick(
                    &controls,
                    &timeline,
                    t,
                    &shared,
                    &mut started,
                    &mut last_status,
                    &mut last_pos,
                    &mut last_dur,
                );
            }
        }

        // Завершение: убрать сессию из системы.
        let _ = controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        let _ = updater.ClearAll();
        let _ = updater.Update();
        let _ = controls.SetIsEnabled(false);
    }

    /// Включить сессию в системе и настроить поддерживаемые кнопки.
    fn enable(
        controls: &SystemMediaTransportControls,
        updater: &SystemMediaTransportControlsDisplayUpdater,
    ) {
        let _ = controls.SetIsEnabled(true);
        let _ = controls.SetIsPlayEnabled(true);
        let _ = controls.SetIsPauseEnabled(true);
        let _ = controls.SetIsStopEnabled(false);
        let _ = controls.SetIsNextEnabled(true);
        let _ = controls.SetIsPreviousEnabled(true);
        let _ = controls.SetIsFastForwardEnabled(false);
        let _ = controls.SetIsRewindEnabled(false);
        let _ = updater.SetType(MediaPlaybackType::Music);
    }

    fn apply_metadata(
        controls: &SystemMediaTransportControls,
        updater: &SystemMediaTransportControlsDisplayUpdater,
        timeline: &SystemMediaTransportControlsTimelineProperties,
        t: &SmtcTrack,
        shared: &PlaybackShared,
    ) {
        // ClearAll сбрасывает остатки предыдущего трека (включая обложку).
        let _ = updater.ClearAll();
        let _ = updater.SetType(MediaPlaybackType::Music);
        if let Ok(props) = updater.MusicProperties() {
            let _ = props.SetTitle(&HSTRING::from(t.title.as_str()));
            let _ = props.SetArtist(&HSTRING::from(t.artist.as_str()));
            let _ = props.SetAlbumArtist(&HSTRING::from(t.artist.as_str()));
            if !t.album.is_empty() {
                let _ = props.SetAlbumTitle(&HSTRING::from(t.album.as_str()));
            }
        }
        if let Some(url) = &t.cover_url {
            if let Ok(uri) = windows::Foundation::Uri::CreateUri(&HSTRING::from(url.as_str())) {
                if let Ok(stream) = RandomAccessStreamReference::CreateFromUri(&uri) {
                    let _ = updater.SetThumbnail(&stream);
                }
            }
        }
        let _ = updater.Update();

        let dur = if t.duration_ms > 0 {
            t.duration_ms
        } else {
            shared.duration_ms.load(Ordering::Relaxed)
        };
        let end = TimeSpan::from(Duration::from_millis(dur));
        let _ = timeline.SetStartTime(TimeSpan::default());
        let _ = timeline.SetMinSeekTime(TimeSpan::default());
        let _ = timeline.SetEndTime(end);
        let _ = timeline.SetMaxSeekTime(end);
        let _ = timeline.SetPosition(TimeSpan::default());
        let _ = controls.UpdateTimelineProperties(timeline);
        let _ = controls.SetPlaybackStatus(MediaPlaybackStatus::Changing);
    }

    #[allow(clippy::too_many_arguments)]
    fn tick(
        controls: &SystemMediaTransportControls,
        timeline: &SystemMediaTransportControlsTimelineProperties,
        t: &SmtcTrack,
        shared: &PlaybackShared,
        started: &mut bool,
        last_status: &mut Option<MediaPlaybackStatus>,
        last_pos: &mut u64,
        last_dur: &mut u64,
    ) {
        let has = shared.has_track();
        let playing = shared.is_playing();
        let pos = shared.position_ms.load(Ordering::Relaxed);
        let dur = {
            let d = shared.duration_ms.load(Ordering::Relaxed);
            if d > 0 {
                d
            } else {
                t.duration_ms
            }
        };
        if has && playing {
            *started = true;
        }

        // Пока файл загружается/буферизуется — Changing; после первого старта и
        // остановки — Stopped (а не вечное «загружается»).
        let status = if playing {
            MediaPlaybackStatus::Playing
        } else if has {
            MediaPlaybackStatus::Paused
        } else if *started {
            MediaPlaybackStatus::Stopped
        } else {
            MediaPlaybackStatus::Changing
        };
        let status_changed = *last_status != Some(status);
        if status_changed {
            let _ = controls.SetPlaybackStatus(status);
            *last_status = Some(status);
        }

        // Пока играет — обновляем каждый тик, чтобы LastUpdatedTime был свежим
        // (lyrics-overlay считает позицию по нему). На паузе/остановке — только
        // при реальном изменении позиции/длительности.
        if playing || pos != *last_pos || dur != *last_dur || status_changed {
            let clamped = if dur > 0 { pos.min(dur) } else { pos };
            let end = TimeSpan::from(Duration::from_millis(dur));
            let _ = timeline.SetEndTime(end);
            let _ = timeline.SetMaxSeekTime(end);
            let _ = timeline.SetPosition(TimeSpan::from(Duration::from_millis(clamped)));
            let _ = controls.UpdateTimelineProperties(timeline);
            *last_pos = pos;
            *last_dur = dur;
        }
    }

    fn clear(
        controls: &SystemMediaTransportControls,
        updater: &SystemMediaTransportControlsDisplayUpdater,
        timeline: &SystemMediaTransportControlsTimelineProperties,
    ) {
        let _ = controls.SetPlaybackStatus(MediaPlaybackStatus::Stopped);
        let _ = updater.ClearAll();
        let _ = updater.SetType(MediaPlaybackType::Music);
        let _ = updater.Update();
        let _ = timeline.SetStartTime(TimeSpan::default());
        let _ = timeline.SetMinSeekTime(TimeSpan::default());
        let _ = timeline.SetEndTime(TimeSpan::default());
        let _ = timeline.SetMaxSeekTime(TimeSpan::default());
        let _ = timeline.SetPosition(TimeSpan::default());
        let _ = controls.UpdateTimelineProperties(timeline);
    }
}

#[cfg(not(windows))]
mod imp {
    use super::SmtcTrack;
    use crate::audio::PlaybackShared;
    use crate::backend::Cmd;
    use crate::tray::TrayMsg;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::Sender;
    use std::sync::Arc;
    use tokio::sync::mpsc::UnboundedSender;

    pub struct Smtc;

    impl Smtc {
        pub fn new(
            _hwnd: Option<isize>,
            _cmd_tx: UnboundedSender<Cmd>,
            _shared: Arc<PlaybackShared>,
            _hidden: Arc<AtomicBool>,
            _remote_tx: Sender<TrayMsg>,
            _ctx: egui::Context,
        ) -> Self {
            Self
        }

        pub fn set_track(&self, _track: Option<SmtcTrack>) {}

        pub fn clear(&self) {}

        pub fn shutdown(&self) {}
    }
}

pub use imp::Smtc;

/// Диагностика интеграции: прочитать сессии Windows SMTC так же, как это делает
/// `lyrics-overlay` (`GlobalSystemMediaTransportControlsSessionManager`), и
/// напечатать их состояние. `seconds` — сколько секунд опрашивать; `filter` —
/// необязательная подстрока AUMID (например, `yandex`), чтобы показать только
/// нужные сессии.
#[cfg(windows)]
pub fn probe(seconds: u64, filter: Option<&str>) -> i32 {
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSession as Session,
        GlobalSystemMediaTransportControlsSessionManager as Manager,
    };
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

    /// Windows FILETIME эпоха (1601-01-01) в 100-нс тиках до UNIX эпохи.
    const EPOCH_DIFF_TICKS: i64 = 116_444_736_000_000_000;

    // SAFETY: инициализация WinRT в собственном потоке CLI-команды.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let mgr = match Manager::RequestAsync().and_then(|op| op.get()) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("SMTC: менеджер сессий недоступен: {e}");
            return 1;
        }
    };
    println!(
        "SMTC probe: опрашиваю {} с (как lyrics-overlay, каждые 300 мс)…{}",
        seconds.max(1),
        filter
            .map(|f| format!(" фильтр AUMID: {f:?}"))
            .unwrap_or_default()
    );
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds.max(1));
    let mut samples = 0u32;
    while Instant::now() < deadline {
        let mut sessions: Vec<Session> = Vec::new();
        if let Ok(list) = mgr.GetSessions() {
            let n = list.Size().unwrap_or(0);
            for i in 0..n {
                if let Ok(s) = list.GetAt(i) {
                    sessions.push(s);
                }
            }
        }
        // Эвристика lyrics-overlay: первая сессия со статусом Playing/Changing,
        // иначе — текущая сессия системы.
        let chosen_playing: Option<usize> = sessions.iter().position(is_playing);
        let current = mgr.GetCurrentSession().ok();
        let current_aumid = current
            .as_ref()
            .and_then(|s| s.SourceAppUserModelId().ok())
            .map(|h| h.to_string());
        let mut chosen_aumid: Option<String> = None;
        if let Some(i) = chosen_playing {
            chosen_aumid = sessions
                .get(i)
                .and_then(|s| s.SourceAppUserModelId().ok())
                .map(|h| h.to_string());
        } else if current_aumid.is_some() {
            chosen_aumid = current_aumid.clone();
        }
        let t = start.elapsed().as_secs_f64();
        if sessions.is_empty() {
            println!("[t={t:>4.1}s] сессий нет");
        }
        for s in &sessions {
            let aumid = s
                .SourceAppUserModelId()
                .map(|h| h.to_string())
                .unwrap_or_else(|_| "?".into());
            if let Some(f) = filter {
                if !aumid.to_lowercase().contains(&f.to_lowercase()) {
                    continue;
                }
            }
            let status = s
                .GetPlaybackInfo()
                .ok()
                .and_then(|p| p.PlaybackStatus().ok());
            let (title, artist, album) = match s
                .TryGetMediaPropertiesAsync()
                .and_then(|op| op.get())
            {
                Ok(p) => (
                    p.Title().map(|h| h.to_string()).unwrap_or_default(),
                    p.Artist().map(|h| h.to_string()).unwrap_or_default(),
                    p.AlbumTitle().map(|h| h.to_string()).unwrap_or_default(),
                ),
                Err(e) => (
                    format!("<нет свойств: {e}>"),
                    String::new(),
                    String::new(),
                ),
            };
            let (start_t, end_t, pos, last) = match s.GetTimelineProperties() {
                Ok(tl) => (
                    tl.StartTime().map(|t| t.Duration).unwrap_or(0),
                    tl.EndTime().map(|t| t.Duration).unwrap_or(0),
                    tl.Position().map(|t| t.Duration).unwrap_or(0),
                    tl.LastUpdatedTime().map(|d| d.UniversalTime).unwrap_or(0),
                ),
                Err(_) => (0, 0, 0, 0),
            };
            let now_ticks = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as i64 / 100 + EPOCH_DIFF_TICKS)
                .unwrap_or(last);
            let age_ms = (now_ticks - last) / 10_000;
            let is_chosen = chosen_aumid.as_deref() == Some(aumid.as_str());
            println!(
                "[t={t:>4.1}s] {}aumid={:?} status={} title={:?} artist={:?} album={:?} pos={}ms dur={}ms last_age={}ms",
                if is_chosen { "* " } else { "  " },
                aumid,
                status_name(status),
                title,
                artist,
                album,
                (pos - start_t) / 10_000,
                (end_t - start_t) / 10_000,
                age_ms,
            );
        }
        samples += 1;
        std::thread::sleep(Duration::from_millis(300));
    }
    println!("SMTC probe: выборок {samples}");
    0
}

/// Диагностика: отправить команду в SMTC-сессию, чей AUMID содержит `filter`
/// (без учёта регистра). Действия: `play`, `pause`, `toggle`, `next`, `prev`,
/// `seek:<мс>`. Возвращает 0, если Windows приняла команду.
#[cfg(windows)]
pub fn press(filter: &str, action: &str) -> i32 {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as Manager;
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

    // SAFETY: инициализация WinRT в собственном потоке CLI-команды.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let mgr = match Manager::RequestAsync().and_then(|op| op.get()) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("SMTC: менеджер сессий недоступен: {e}");
            return 1;
        }
    };
    let mut target = None;
    if let Ok(list) = mgr.GetSessions() {
        let needle = filter.to_lowercase();
        for i in 0..list.Size().unwrap_or(0) {
            if let Ok(s) = list.GetAt(i) {
                let aumid = s
                    .SourceAppUserModelId()
                    .map(|h| h.to_string())
                    .unwrap_or_default();
                if aumid.to_lowercase().contains(&needle) {
                    target = Some((aumid, s));
                    break;
                }
            }
        }
    }
    let Some((aumid, session)) = target else {
        eprintln!("SMTC: сессия с AUMID, содержащим {filter:?}, не найдена");
        return 1;
    };
    let op = match action {
        "play" => session.TryPlayAsync(),
        "pause" => session.TryPauseAsync(),
        "toggle" | "playpause" => session.TryTogglePlayPauseAsync(),
        "next" => session.TrySkipNextAsync(),
        "prev" => session.TrySkipPreviousAsync(),
        other => match other.strip_prefix("seek:") {
            Some(ms) => match ms.parse::<i64>() {
                Ok(ms) => session.TryChangePlaybackPositionAsync(ms * 10_000),
                Err(_) => {
                    eprintln!("SMTC: некорректная позиция в {other:?}");
                    return 2;
                }
            },
            None => {
                eprintln!("SMTC: неизвестное действие {other:?}");
                return 2;
            }
        },
    };
    match op.and_then(|o| o.get()) {
        Ok(accepted) => {
            println!("SMTC {aumid}: {action} → принято={accepted}");
            0
        }
        Err(e) => {
            eprintln!("SMTC {aumid}: {action} → ошибка: {e}");
            1
        }
    }
}

#[cfg(not(windows))]
pub fn press(_filter: &str, _action: &str) -> i32 {
    eprintln!("SMTC доступен только в Windows");
    1
}

#[cfg(windows)]
fn is_playing(s: &windows::Media::Control::GlobalSystemMediaTransportControlsSession) -> bool {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status;
    matches!(
        s.GetPlaybackInfo().ok().and_then(|p| p.PlaybackStatus().ok()),
        Some(Status::Playing | Status::Changing)
    )
}

#[cfg(windows)]
fn status_name(
    s: Option<windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackStatus>,
) -> &'static str {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status;
    match s {
        Some(Status::Closed) => "Closed",
        Some(Status::Opened) => "Opened",
        Some(Status::Changing) => "Changing",
        Some(Status::Stopped) => "Stopped",
        Some(Status::Playing) => "Playing",
        Some(Status::Paused) => "Paused",
        _ => "None",
    }
}

#[cfg(not(windows))]
pub fn probe(_seconds: u64, _filter: Option<&str>) -> i32 {
    eprintln!("SMTC доступен только в Windows");
    1
}
