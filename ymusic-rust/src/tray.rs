//! Значок в системном трее и его меню.
//!
//! Реализация для Windows — через `tray-icon` + `muda` (нативные Win32-меню).
//! Левый клик по значку открывает окно, правый — показывает меню
//! («Открыть», «Пауза/Продолжить», «Предыдущий/Следующий трек», «Свернуть в трей»,
//! «Выход»). Когда окно уже скрыто в трее, пункт «Свернуть в трей» из меню убирается.
//!
//! Скрытие в трей сделано через DWM-клоакинг (`DWMWA_CLOAK`) + удаление кнопки с
//! панели задач (`ITaskbarList::DeleteTab`): окно исчезает с экрана, панели задач и
//! Alt+Tab, но остаётся «видимым» для Windows, поэтому eframe продолжает получать
//! кадры (автопереход треков, SMTC, команды трея работают и в трее), а не крутит
//! 100% CPU из-за потерянных `request_redraw` у по-настоящему скрытого окна. Пока
//! окно в трее, UI запрашивает кадры редко (раз в секунду при воспроизведении и
//! только по событиям в покое). Если клоакинг недоступен, UI откатывается на
//! `ViewportCommand::Visible(false)`, а командам трея, которым нужно окно, приходится
//! сначала показывать его на уровне Win32 (`ShowWindow` + `SetForegroundWindow`).
//!
//! Тот же канал команд используется интеграцией со SMTC (`smtc.rs`): медиа-клавиши
//! и кнопки в системной медиа-панели приходят в UI как `TrayMsg`.

/// Сообщение удалённого управления (меню трея, клик по значку, SMTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMsg {
    Show,
    Hide,
    PlayPause,
    Prev,
    Next,
    Quit,
}

#[cfg(windows)]
mod imp {
    use super::TrayMsg;
    use crate::backend::Cmd;
    use crate::i18n::{self, Lang};
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::Arc;
    use tokio::sync::mpsc::UnboundedSender;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    /// HWND главного окна, сохранённый при создании `YMusicApp`.
    /// Искать окно перебором `EnumWindows` ненадёжно: кроме главного окна у процесса
    /// есть служебные (`tray_icon_app` с большим прямоугольником по умолчанию,
    /// `IME`, `NVOpenGLPbuffer`), а свёрнутое окно имеет координаты -32000.
    static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

    /// Запомнить HWND главного окна (вызывается из `YMusicApp::new`).
    pub(crate) fn set_main_window(hwnd: isize) {
        MAIN_HWND.store(hwnd, Ordering::SeqCst);
    }

    /// Окно сейчас скрыто в трей (DWM-клоакинг + кнопка на панели задач убрана).
    static MAIN_CLOAKED: AtomicBool = AtomicBool::new(false);

    /// Найти главное окно процесса: сохранённый HWND, либо (fallback) перебор
    /// окон процесса без служебных классов с учётом нормального размера свёрнутого окна.
    fn find_main_window() -> windows_sys::Win32::Foundation::HWND {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowPlacement, GetWindowThreadProcessId, IsWindow,
            WINDOWPLACEMENT,
        };

        let saved = MAIN_HWND.load(Ordering::SeqCst);
        if saved != 0 {
            let hwnd = saved as HWND;
            // SAFETY: hwnd — дескриптор, полученный от winit; IsWindow проверяет его валидность.
            if unsafe { IsWindow(hwnd) } != 0 {
                return hwnd;
            }
        }

        struct Ctx {
            pid: u32,
            best: HWND,
            best_area: i64,
        }
        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: isize) -> i32 {
            // SAFETY: lparam — указатель на Ctx, переданный из find_main_window и живой на время EnumWindows.
            let ctx = &mut *(lparam as *mut Ctx);
            let mut pid: u32 = 0;
            // SAFETY: hwnd — валидный дескриптор окна, полученный от EnumWindows.
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != ctx.pid {
                return 1;
            }
            // Отсекаем служебные окна (трей, IME, скрытые окна winit/OpenGL).
            let mut class_buf = [0u16; 128];
            // SAFETY: буфер и его длина корректны.
            let len = GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32);
            let class = if len > 0 {
                String::from_utf16_lossy(&class_buf[..len as usize])
            } else {
                String::new()
            };
            if matches!(
                class.as_str(),
                "tray_icon_app"
                    | "IME"
                    | "MSCTFIME UI"
                    | "NVOpenGLPbuffer"
                    | "Winit Thread Event Target"
            ) {
                return 1;
            }
            // Нормальный прямоугольник окна (для свёрнутого окна GetWindowRect даёт -32000).
            let mut wp = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..unsafe { std::mem::zeroed() }
            };
            // SAFETY: wp — валидный указатель на WINDOWPLACEMENT с заполненным length.
            if GetWindowPlacement(hwnd, &mut wp) != 0 {
                let r = wp.rcNormalPosition;
                let area = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
                if area > ctx.best_area {
                    ctx.best_area = area;
                    ctx.best = hwnd;
                }
            }
            1
        }
        let mut ctx = Ctx {
            pid: std::process::id(),
            best: std::ptr::null_mut(),
            best_area: 0,
        };
        // SAFETY: enum_cb соответствует WNDENUMPROC; указатель на ctx валиден на время вызова.
        unsafe {
            EnumWindows(Some(enum_cb), &mut ctx as *mut Ctx as isize);
        }
        ctx.best
    }

    /// Включить/выключить DWM-клоакинг главного окна.
    ///
    /// Клоакинг убирает окно с экрана, панели задач и Alt+Tab, но окно остаётся
    /// «видимым» для Windows: eframe продолжает получать кадры (работают
    /// автопереход треков, SMTC, меню трея), а не уходит в 100% CPU из-за
    /// `request_redraw` у по-настоящему скрытого окна.
    fn set_main_window_cloaked(cloak: bool) -> bool {
        use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
        let hwnd = find_main_window();
        if hwnd.is_null() {
            return false;
        }
        let value: i32 = i32::from(cloak);
        // SAFETY: hwnd — главное окно нашего процесса, value живёт на время вызова.
        let hr = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_CLOAK as u32,
                &value as *const i32 as *const core::ffi::c_void,
                std::mem::size_of::<i32>() as u32,
            )
        };
        if hr < 0 {
            crate::log_line(&format!(
                "tray: DwmSetWindowAttribute(CLOAK={cloak}) не удался: 0x{:08X}",
                hr as u32
            ));
            return false;
        }
        true
    }

    /// Убрать/вернуть кнопку приложения на панели задач через `ITaskbarList`.
    /// Нужно вместе с клоакингом: сам по себе DWM-клоакинг кнопку не убирает.
    fn set_taskbar_button(show: bool) -> bool {
        use windows::Win32::Foundation::HWND as WinHwnd;
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{ITaskbarList, TaskbarList};
        let hwnd = find_main_window();
        if hwnd.is_null() {
            return false;
        }
        static COM_INIT: std::sync::Once = std::sync::Once::new();
        COM_INIT.call_once(|| {
            // SAFETY: инициализация COM в главном потоке; повторный вызов безопасен,
            // результат (S_FALSE / RPC_E_CHANGED_MODE) не важен.
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
        });
        // SAFETY: hwnd — валидное главное окно процесса; COM-объект создаётся и
        // освобождается в этом же вызове.
        unsafe {
            let Ok(list) = CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
            else {
                return false;
            };
            if list.HrInit().is_err() {
                return false;
            }
            let h = WinHwnd(hwnd as *mut core::ffi::c_void);
            let res = if show { list.AddTab(h) } else { list.DeleteTab(h) };
            res.is_ok()
        }
    }

    /// Скрыть главное окно в трей через DWM-клоакинг + убрать кнопку с панели задач.
    /// Возвращает false, если скрыть не удалось (тогда UI прячет окно через ViewportCommand).
    pub(crate) fn hide_main_window() -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IsIconic, ShowWindow, SW_RESTORE, SW_SHOWNOACTIVATE,
        };
        if !set_main_window_cloaked(true) {
            return false;
        }
        MAIN_CLOAKED.store(true, Ordering::SeqCst);
        if !set_taskbar_button(false) {
            crate::log_line("tray: не удалось убрать кнопку с панели задач");
        }
        let hwnd = find_main_window();
        if !hwnd.is_null() {
            // SAFETY: hwnd — валидное главное окно процесса.
            unsafe {
                // Свёрнутое окно не получает WM_PAINT, и eframe снова начал бы
                // крутить цикл сообщений вхолостую. Возвращаем окно в обычное
                // состояние, не активируя его (оно всё равно скрыто клоакингом).
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
            }
        }
        true
    }

    /// Окно скрыто в трей именно через клоакинг (кадры egui продолжают идти).
    fn is_main_cloaked() -> bool {
        MAIN_CLOAKED.load(Ordering::SeqCst)
    }

    /// Снять клоакинг и вернуть кнопку на панель задач (если окно было скрыто).
    pub(crate) fn uncloak_main_window() {
        if !MAIN_CLOAKED.swap(false, Ordering::SeqCst) {
            return;
        }
        let _ = set_main_window_cloaked(false);
        if !set_taskbar_button(true) {
            crate::log_line("tray: не удалось вернуть кнопку на панель задач");
        }
    }

    /// Показать главное окно процесса (скрытое/свёрнутое) и вывести его на передний план.
    pub(crate) fn show_main_window() {
        use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
            SetForegroundWindow, SetWindowPos, ShowWindow, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE,
            SWP_NOSIZE, SWP_SHOWWINDOW, SW_RESTORE, SW_SHOW,
        };
        let hwnd = find_main_window();
        if hwnd.is_null() {
            crate::log_line("tray: главное окно процесса не найдено");
            return;
        }
        // Сначала снимаем клоакинг и возвращаем кнопку на панель задач.
        uncloak_main_window();
        // SAFETY: hwnd — главное окно нашего процесса; вызовы Win32 безопасны.
        unsafe {
            // SW_RESTORE показывает скрытое окно и снимает свёрнутое состояние (если оно было).
            ShowWindow(hwnd, SW_RESTORE);
            if IsWindowVisible(hwnd) == 0 {
                ShowWindow(hwnd, SW_SHOW);
            }
            // Обход foreground lock: при клике по трею Windows не всегда разрешает
            // SetForegroundWindow нашему процессу. Кратковременный HWND_TOPMOST поднимает
            // окно поверх остальных, HWND_NOTOPMOST возвращает его в обычный z-order,
            // но уже наверху.
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            // Активация: присоединяем очередь ввода нашего потока к потоку текущего
            // foreground-окна, тогда SetForegroundWindow гарантированно срабатывает.
            let fg = GetForegroundWindow();
            let mut fg_pid: u32 = 0;
            let fg_tid = if fg.is_null() {
                0
            } else {
                GetWindowThreadProcessId(fg, &mut fg_pid)
            };
            let cur_tid = GetCurrentThreadId();
            let attached = fg_tid != 0
                && fg_tid != cur_tid
                && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
            if attached {
                AttachThreadInput(cur_tid, fg_tid, 0);
            }
        }
        crate::log_line(&format!("tray: окно показано (hwnd=0x{:X})", hwnd as usize));
    }

    pub struct TrayState {
        tray: TrayIcon,
        play_pause_item: MenuItem,
        last_tooltip: String,
        last_playing: Option<bool>,
        last_hidden: Option<bool>,
        lang: Lang,
    }

    /// Пункт меню трея: разделитель или команда (id, подпись).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum MenuSpec {
        Sep,
        Item(&'static str, &'static str),
    }

    /// Подпись «Пауза»/«Продолжить» для меню трея на заданном языке.
    fn play_pause_label(playing: bool, lang: Lang) -> &'static str {
        if playing {
            i18n::tlang(lang, "Пауза", "Pause")
        } else {
            i18n::tlang(lang, "Продолжить", "Resume")
        }
    }

    /// Состав меню трея. Когда окно уже скрыто в трее, пункт «Свернуть в трей»
    /// не добавляется — он не нужен.
    fn menu_spec(playing: bool, hidden: bool, lang: Lang) -> Vec<MenuSpec> {
        let mut items = vec![
            MenuSpec::Item(
                "ymusic-show",
                i18n::tlang(lang, "Открыть Яндекс Музыку", "Open Yandex Music"),
            ),
            MenuSpec::Sep,
            MenuSpec::Item("ymusic-play-pause", play_pause_label(playing, lang)),
            MenuSpec::Item(
                "ymusic-prev",
                i18n::tlang(lang, "Предыдущий трек", "Previous track"),
            ),
            MenuSpec::Item(
                "ymusic-next",
                i18n::tlang(lang, "Следующий трек", "Next track"),
            ),
            MenuSpec::Sep,
        ];
        if !hidden {
            items.push(MenuSpec::Item(
                "ymusic-hide",
                i18n::tlang(lang, "Свернуть в трей", "Minimize to tray"),
            ));
            items.push(MenuSpec::Sep);
        }
        items.push(MenuSpec::Item(
            "ymusic-quit",
            i18n::tlang(lang, "Выход", "Quit"),
        ));
        items
    }

    /// Собрать нативное меню трея по `menu_spec`.
    fn build_menu(playing: bool, hidden: bool, lang: Lang) -> Option<(Menu, MenuItem)> {
        use tray_icon::menu::IsMenuItem;

        let menu = Menu::new();
        let mut items: Vec<MenuItem> = Vec::new();
        let mut seps: Vec<PredefinedMenuItem> = Vec::new();
        let mut order: Vec<(bool, usize)> = Vec::new();
        for spec in menu_spec(playing, hidden, lang) {
            match spec {
                MenuSpec::Sep => {
                    order.push((true, seps.len()));
                    seps.push(PredefinedMenuItem::separator());
                }
                MenuSpec::Item(id, label) => {
                    order.push((false, items.len()));
                    items.push(MenuItem::with_id(id, label, true, None));
                }
            }
        }
        let refs: Vec<&dyn IsMenuItem> = order
            .iter()
            .map(|&(is_sep, idx)| -> &dyn IsMenuItem {
                if is_sep {
                    &seps[idx]
                } else {
                    &items[idx]
                }
            })
            .collect();
        menu.append_items(&refs).ok()?;
        let play_item = items
            .iter()
            .find(|i| i.id().0 == "ymusic-play-pause")?
            .clone();
        Some((menu, play_item))
    }

    #[cfg(test)]
    mod tests {
        use super::{menu_spec, MenuSpec};
        use crate::i18n::Lang;

        fn ids(playing: bool, hidden: bool, lang: Lang) -> Vec<&'static str> {
            menu_spec(playing, hidden, lang)
                .into_iter()
                .filter_map(|s| match s {
                    MenuSpec::Item(id, _) => Some(id),
                    MenuSpec::Sep => None,
                })
                .collect()
        }

        fn label(playing: bool, hidden: bool, lang: Lang, id: &str) -> Option<&'static str> {
            menu_spec(playing, hidden, lang).into_iter().find_map(|s| match s {
                MenuSpec::Item(i, l) if i == id => Some(l),
                _ => None,
            })
        }

        #[test]
        fn hidden_menu_has_no_hide_item() {
            let visible = ids(false, false, Lang::Ru);
            assert!(visible.contains(&"ymusic-hide"));
            let hidden = ids(false, true, Lang::Ru);
            assert!(!hidden.contains(&"ymusic-hide"));
            assert_eq!(
                hidden,
                vec![
                    "ymusic-show",
                    "ymusic-play-pause",
                    "ymusic-prev",
                    "ymusic-next",
                    "ymusic-quit"
                ]
            );
        }

        #[test]
        fn play_pause_label_follows_state() {
            assert_eq!(
                label(true, true, Lang::Ru, "ymusic-play-pause"),
                Some("Пауза")
            );
            assert_eq!(
                label(false, false, Lang::Ru, "ymusic-play-pause"),
                Some("Продолжить")
            );
            assert_eq!(
                label(true, false, Lang::Ru, "ymusic-play-pause"),
                Some("Пауза")
            );
            assert_eq!(
                label(false, true, Lang::Ru, "ymusic-play-pause"),
                Some("Продолжить")
            );
        }

        #[test]
        fn menu_is_localized_in_english() {
            assert_eq!(
                label(false, false, Lang::En, "ymusic-show"),
                Some("Open Yandex Music")
            );
            assert_eq!(
                label(true, true, Lang::En, "ymusic-play-pause"),
                Some("Pause")
            );
            assert_eq!(
                label(false, true, Lang::En, "ymusic-play-pause"),
                Some("Resume")
            );
            assert_eq!(
                label(false, true, Lang::En, "ymusic-prev"),
                Some("Previous track")
            );
            assert_eq!(
                label(false, true, Lang::En, "ymusic-next"),
                Some("Next track")
            );
            assert_eq!(label(false, true, Lang::En, "ymusic-quit"), Some("Quit"));
            assert_eq!(
                label(false, false, Lang::En, "ymusic-hide"),
                Some("Minimize to tray")
            );
            assert_eq!(ids(false, false, Lang::En).len(), 6);
        }

        #[test]
        fn menu_never_has_trailing_or_double_separators() {
            for hidden in [false, true] {
                for lang in [Lang::Ru, Lang::En] {
                    let spec = menu_spec(false, hidden, lang);
                    assert!(matches!(
                        spec.first(),
                        Some(MenuSpec::Item("ymusic-show", _))
                    ));
                    assert!(matches!(spec.last(), Some(MenuSpec::Item("ymusic-quit", _))));
                    for w in spec.windows(2) {
                        assert!(!matches!((&w[0], &w[1]), (MenuSpec::Sep, MenuSpec::Sep)));
                    }
                }
            }
        }
    }

    impl TrayState {
        /// Создать значок и меню. Вызывать в главном потоке (внутри цикла событий).
        ///
        /// `tx` — общий канал команд удалённого управления: сообщения из меню трея
        /// обрабатывает UI в `update`, а сообщения из SMTC (медиа-клавиши) идут туда же.
        pub fn new(
            ctx: egui::Context,
            cmd_tx: UnboundedSender<Cmd>,
            hidden: Arc<AtomicBool>,
            tx: Sender<TrayMsg>,
        ) -> Option<Self> {
            let ctx_menu = ctx.clone();
            let tx_menu = tx.clone();
            let hidden_menu = Arc::clone(&hidden);
            let cmd_menu = cmd_tx;
            MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
                let is_hidden = hidden_menu.load(Ordering::SeqCst);
                match event.id.0.as_str() {
                    "ymusic-show" => {
                        show_main_window();
                        let _ = tx_menu.send(TrayMsg::Show);
                        ctx_menu.request_repaint();
                    }
                    "ymusic-hide" => {
                        if !is_hidden {
                            let _ = tx_menu.send(TrayMsg::Hide);
                            ctx_menu.request_repaint();
                        }
                    }
                    "ymusic-quit" => {
                        // Показываем окно, чтобы цикл кадров возобновился и UI штатно завершился
                        // (с удалением значка трея и остановкой бэкенда).
                        show_main_window();
                        let _ = tx_menu.send(TrayMsg::Quit);
                        ctx_menu.request_repaint();
                    }
                    "ymusic-play-pause" => {
                        if is_hidden {
                            // В трее кадры редкие — переключаем звук напрямую, без ожидания UI.
                            let _ = cmd_menu.send(Cmd::Toggle);
                        } else {
                            let _ = tx_menu.send(TrayMsg::PlayPause);
                            ctx_menu.request_repaint();
                        }
                    }
                    "ymusic-prev" => {
                        // При клоакинге кадры egui идут и в трее, поэтому переключаем трек,
                        // не показывая окно. Если клоакинг не сработал (окно по-настоящему
                        // скрыто) — сначала показываем его, иначе UI не получит кадр.
                        if is_hidden && !is_main_cloaked() {
                            show_main_window();
                            let _ = tx_menu.send(TrayMsg::Show);
                        }
                        let _ = tx_menu.send(TrayMsg::Prev);
                        ctx_menu.request_repaint();
                    }
                    "ymusic-next" => {
                        if is_hidden && !is_main_cloaked() {
                            show_main_window();
                            let _ = tx_menu.send(TrayMsg::Show);
                        }
                        let _ = tx_menu.send(TrayMsg::Next);
                        ctx_menu.request_repaint();
                    }
                    _ => {}
                }
            })));

            let ctx_tray = ctx.clone();
            let tx_tray = tx;
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
                match &event {
                    TrayIconEvent::Click {
                        button,
                        button_state,
                        ..
                    } => crate::log_line(&format!("tray: клик {button:?} {button_state:?}")),
                    TrayIconEvent::DoubleClick { button, .. } => {
                        crate::log_line(&format!("tray: двойной клик {button:?}"))
                    }
                    _ => {}
                }
                let show = matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } | TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    }
                );
                if show {
                    show_main_window();
                    let _ = tx_tray.send(TrayMsg::Show);
                    ctx_tray.request_repaint();
                }
            }));

            let lang = i18n::current();
            let (menu, play_item) = build_menu(false, false, lang)?;

            let icon = load_tray_icon()?;
            let tray = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip(i18n::app_title())
                .with_icon(icon)
                .with_menu_on_left_click(false)
                .build()
                .ok()?;

            Some(Self {
                tray,
                play_pause_item: play_item,
                last_tooltip: String::new(),
                last_playing: None,
                last_hidden: Some(false),
                lang,
            })
        }

        pub fn is_available(&self) -> bool {
            true
        }

        /// Пересобрать меню при сворачивании/восстановлении окна: в свёрнутом
        /// состоянии пункт «Свернуть в трей» не показывается.
        pub fn set_hidden(&mut self, hidden: bool) {
            if self.last_hidden == Some(hidden) {
                return;
            }
            self.last_hidden = Some(hidden);
            if let Some((menu, play_item)) =
                build_menu(self.last_playing.unwrap_or(false), hidden, self.lang)
            {
                self.play_pause_item = play_item;
                self.tray.set_menu(Some(Box::new(menu)));
                crate::log_line(&format!("tray: меню обновлено (hidden={hidden})"));
            }
        }

        /// Обновить надпись «Пауза»/«Продолжить» в меню (только при изменении).
        pub fn set_playing(&mut self, playing: bool) {
            if self.last_playing != Some(playing) {
                self.last_playing = Some(playing);
                self.play_pause_item
                    .set_text(play_pause_label(playing, self.lang));
            }
        }

        /// Сменить язык меню трея (пункт «Свернуть в трей» остаётся по состоянию).
        pub fn set_language(&mut self, lang: Lang) {
            if self.lang == lang {
                return;
            }
            self.lang = lang;
            let hidden = self.last_hidden.unwrap_or(false);
            if let Some((menu, play_item)) =
                build_menu(self.last_playing.unwrap_or(false), hidden, lang)
            {
                self.play_pause_item = play_item;
                self.tray.set_menu(Some(Box::new(menu)));
                crate::log_line(&format!("tray: язык меню изменён ({})", lang.code()));
            }
        }

        /// Обновить всплывающую подсказку значка (только при изменении).
        pub fn set_tooltip(&mut self, text: &str) {
            if self.last_tooltip != text {
                self.last_tooltip = text.to_string();
                let _ = self.tray.set_tooltip(Some(text));
            }
        }
    }

    fn load_tray_icon() -> Option<Icon> {
        let bytes: &[u8] = include_bytes!("../assets/icon.png");
        let img = image::load_from_memory(bytes).ok()?;
        let rgba = img.to_rgba8();
        // Стандартный размер значка трея Windows — 32x32.
        let small = image::imageops::resize(&rgba, 32, 32, image::imageops::FilterType::Lanczos3);
        Icon::from_rgba(small.into_raw(), 32, 32).ok()
    }
}

#[cfg(not(windows))]
mod imp {
    use super::TrayMsg;
    use crate::backend::Cmd;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::Sender;
    use std::sync::Arc;
    use tokio::sync::mpsc::UnboundedSender;

    pub struct TrayState;

    impl TrayState {
        pub fn new(
            _ctx: egui::Context,
            _cmd_tx: UnboundedSender<Cmd>,
            _hidden: Arc<AtomicBool>,
            _tx: Sender<TrayMsg>,
        ) -> Option<Self> {
            None
        }

        pub fn is_available(&self) -> bool {
            false
        }

        pub fn set_hidden(&mut self, _hidden: bool) {}

        pub fn set_playing(&mut self, _playing: bool) {}

        pub fn set_language(&mut self, _lang: crate::i18n::Lang) {}

        pub fn set_tooltip(&mut self, _text: &str) {}
    }

    pub(crate) fn set_main_window(_hwnd: isize) {}

    pub(crate) fn hide_main_window() -> bool {
        false
    }

    pub(crate) fn uncloak_main_window() {}
}

pub use imp::TrayState;

#[cfg(windows)]
pub(crate) use imp::{hide_main_window, set_main_window, show_main_window, uncloak_main_window};
