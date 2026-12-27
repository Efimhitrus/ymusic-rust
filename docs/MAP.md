# Карта порта

Цель: нативный клиент Яндекс Музыки на Rust + egui, функционально заменяющий
`YandexMusicBetaMod` и потребляющий меньше RAM/CPU, чем официальное Electron-приложение.
Решения: [DECISIONS.md](DECISIONS.md). Термины: [GLOSSARY.md](GLOSSARY.md).
Оригинал (справочно): `..\YandexMusicBetaMod-master`.

## Единицы

| Единица | Статус | Где в Rust | Проверка |
| --- | --- | --- | --- |
| Подпись `get-file-info` (HMAC-SHA256, base64 без `=`) | done | `crypto.rs`, `api.rs::get_file_info` | юнит-тест + live `--probe` (preview без токена, `flac-mp4`/`aac-mp4` с токеном) |
| AES-CTR расшифровка `encraw` (нулевой counter, потоково) | done | `crypto.rs::AudioDecryptor` | юнит-тесты (NIST-вектор, чанки) + live загрузка/воспроизведение |
| OAuth Device Flow + ручной токен + выход | done | `api.rs`, `backend.rs`, `cli.rs`, `ui.rs` | живой вход в тестовый аккаунт (2026-12-19), `--whoami` |
| Профиль `/account/about` | done | `api.rs::account_about` | live |
| Поиск `/search` | done | `api.rs::search`, `ui.rs::page_search` | live `--probe` |
| Треки `/tracks` (батчи по 50) | done | `api.rs::get_tracks` | live |
| Альбом `/albums/{id}/with-tracks` | done | `api.rs::album` | live-парсинг |
| Артист `brief-info` + `/artists/{id}/tracks` + догрузка | done | `api.rs::artist`, `artist_tracks` | live-парсинг |
| Плейлист `/playlist/{uuid}` | done | `api.rs::playlist` | live |
| Чарт `/landing3/chart` | done | `api.rs::chart` | live |
| Главная `/landing3` | done | `api.rs::home` | live-парсинг |
| Лайки: список, добавление, удаление | done | `api.rs::likes/like_add/like_remove` | live вход; кнопки в UI |
| «Моя волна»: сессия, следующая партия, feedback; сохранение активной волны при переключении вкладок (ADR-024) | done | `api.rs::wave_*`, `ui.rs` (`start_wave`/`should_start_new_wave`/`same_queue`/`track_row`), `backend.rs` | юнит-тесты `wave_does_not_restart_while_active_or_starting`, `same_queue_matches_only_same_buffer`; живой прогон — на машине пользователя |
| Очередь, автопереход, фильтр «Промокод Upgrade» | done | `ui.rs`, `models.rs::filter_wave_tracks` | юнит-тест фильтра |
| Плеер: rodio-поток + собственный symphonia-декодер (MP3/FLAC/AAC/FLAC-in-MP4/WAV), seek, громкость | done | `audio.rs`, `audio_decoder.rs` | `--decode` на aac-mp4 и flac-mp4 (44.1k/2ch, seek ok), юнит-тесты |
| Аудио-кэш + LRU-очистка | done | `download.rs`, `backend.rs::play_task` | live |
| Уникальные `.part` (гонка быстрых кликов) | done | `backend.rs`, `download.rs` | исправлено после живого отчёта |
| Скачивание + теги + обложка (lofty), имя файла | done | `download.rs` | live `.m4a` + `--download`, проверка тегов |
| Обложки: загрузка, декод, LRU-кэш текстур | done | `backend.rs::cover_task`, `ui.rs::cover` | live |
| Discord Rich Presence (IPC) | done (код) | `discord.rs`, `ui.rs::update_discord` | требует Discord на машине |
| Темы, акцент, масштаб, шрифты | done | `theme.rs`, `ui.rs::page_settings` | визуально |
| Страницы «Загрузки», «Настройки», тосты | done | `ui.rs` | визуально |
| Release-сборка LTO + замер RAM/CPU | done | `Cargo.toml`, `build.ps1` | release 10 МБ; 72 МБ WS / 0.07% CPU (играет трек); Electron-мод 333 МБ / 9.6% CPU |
| Собственный symphonia-декодер (MP4, вложенный fMP4 у flac-mp4) | done | `audio_decoder.rs` | `--decode`: aac-mp4 450x, flac-mp4 710x realtime, seek ok |
| Документация: README, ADR, глоссарий, карта | done | `README.md`, `docs/` | — |
| Запуск без окна консоли (GUI subsystem + AttachConsole для CLI) | done | `main.rs`, `console.rs`, `log.rs` | PE subsystem = 2; release запущен без консоли, `--version` с redirect работает |
| Сворачивание в трей: значок, меню, крестик/сворачивание → трей, подсказка с треком | done | `tray.rs`, `ui.rs`, `config.rs` | значок создан (available=true), использовался пользователем |
| Мгновенная остановка старого трека при переключении + игра из кэша без API | done | `backend.rs`, `audio.rs`, `download.rs` | сборка release, юнит-тесты 14/14 |
| Чёткий логотип в сайдбаре и на экране входа (assets/logo_text.png 320px вместо 64px тайла) | done | `widgets.rs`, `assets/logo_text.png` | release пересобран и запущен |
| Новая нижняя панель плеера (95px, спиннер, seek с подсказкой времени, свой volume-слайдер) | done | `ui.rs` (`player_bar`), `widgets.rs` | release запущен; игра из кэша подтверждена логом |
| Возврат окна из трея (сохранённый HWND + `SW_RESTORE`, topmost/AttachThreadInput для фокуса, Show поверх сворачивания) | done | `tray.rs`, `ui.rs`, `Cargo.toml` | release: сворачивание кнопкой и WM_CLOSE → клик по трею → окно видимо, не свёрнуто, в фокусе, остаётся видимым |
| Интерфейс в стиле официального приложения (токены, YS-шрифты, иконки sprite, layout, «Меню мода») | done | `theme.rs`, `widgets.rs`, `ui.rs`, `assets/ys*`, `assets/icons_sheet.png` | скриншоты окна и «Меню мода»; release 10,92 МБ запущен, ~69 МБ RAM, трей создан |
| Windows SMTC: метаданные, обложка, статус, таймлайн, Play/Pause/Next/Prev/Seek (для lyrics-overlay и медиа-панели) | done | `smtc.rs`, `ui.rs`, `tray.rs`, `main.rs` | `--smtc-probe` (debug + release): Playing, позиция растёт, `last_age` < 300 мс; `--smtc-press`: pause/play/seek/next работают |
| Иконка и сведения о версии в exe (Диспетчер задач/Проводник): `RT_ICON` 11 размеров, `RT_GROUP_ICON` ID 1, `RT_VERSION` | done | `build.rs`, `assets/app.ico` | release: `ExtractIconEx`/`PrivateExtractIconsW` (16…256 px), `FileVersionInfo` = «Яндекс Музыка»; в Диспетчере задач процесс с иконкой |
| Плавные анимации (hover/press, навигация, панель «Меню мода», карточки, строки, тосты, смена страницы/трека, выезд плеера) без постоянной перерисовки | done | `theme.rs` (`lerp`/`fade`), `widgets.rs` (`anim_bool`/`anim_value`/`hover_t`/`ease_out`), `ui.rs` (`page_anim`/`track_anim`) | release: простой 0–31 мс CPU за 3 с, в трее 16 мс за 5 с; визуально; тесты 17/17 |
| Скрытие в трей через DWM-клоакинг + `ITaskbarList::DeleteTab/AddTab` (вместо `Visible(false)`); исправлены 100% CPU и автопереходы в трее | done | `tray.rs`, `ui.rs`, `Cargo.toml` | release: `cloaked=1`, кнопка на панели задач скрыта и возвращена (скриншоты панели задач), простой в трее 109 мс за 42 с; debug: автопереход при `cloaked=1` |
| Меню трея: без «Свернуть в трей» в скрытом состоянии; клики и меню работают, когда значок в области переполнения | done | `tray.rs` (`menu_spec`/`build_menu`), `vendor/tray-icon` (+ `[patch.crates-io]`) | юнит-тесты меню; release: 7 пунктов в трее и 9 на видимом окне, восстановление после 42 с в трее (значок в overflow) |
| Быстрая загрузка аудио: проба зеркал (Range 0-0), один поток со сторожем скорости (4 с / 8 МиБ), переключение зеркал с докачкой через Range, эскалация остатка в параллельные куски 2 МиБ; `AudioDecryptor::new_at`; повтор в `play_task` и тайминги в логе | done | `download.rs` (`Policy`, `download_decrypted_with`), `crypto.rs`, `backend.rs::play_task` | release `--download`: 46,6 МБ за 3,0–3,1 с (15 МБ/с) против 4,7–7,0 с у параллельного варианта; `--decode` скачанного файла; `cargo test` 26/26 (обрыв/медленное зеркало, параллельный хвост с `from > 0`, Range-ignored, резюм) |
| Экран входа: центрированная колонка 560 px, `centered_row` для строк-групп, вертикальное центрирование с анимацией отступа, прокрутка на маленькой высоте, debug-стенд `YMUSIC_LOGIN_DEMO` | done | `widgets.rs` (`centered_row`, `text_width`), `ui.rs` (`login_ui`) | `cargo test` 37/37; скриншоты 1280×820 en/ru (idle/token/waiting) — блоки по центру, ожидание целиком в окне |
| Английский язык интерфейса (ru по умолчанию, `Config.language`, переключатель на входе/в «Меню мода»/настройках, локализация трея, заголовка, ошибок, единиц) | done | `i18n.rs`, `config.rs`, `main.rs`, `ui.rs`, `tray.rs`, `api.rs`, `backend.rs`, `download.rs`, `models.rs`, `audio.rs`, `smtc.rs`, `discord.rs` | `cargo test` 35/35 (`i18n::tests::*`, `config::tests::*`, `tray::imp::tests::menu_is_localized_in_english`, `quality_helpers_roundtrip`, `greeting_is_localized`) |
| Синхронное закрытие SMTC при выходе и очистка хвоста сессии при старте (лечит «старый трек на паузе» после перезахода) | done (код) | `smtc.rs` (`worker`, `shutdown`, `Drop`), `ui.rs` (`shutdown_media`, `on_exit`) | требует живого прогона закрытия/перезахода; `cargo test` 35/35 |

## Вне объёма v1

Тексты песен, подкасты, клипы, видео, Ynison-синхронизация, авто-лайкер, переключатель
экспериментов, автообновление приложения, macOS/Linux-релизы.

## Открытые вопросы

- Проверить «Мою волну» и Discord RPC вживую на машине пользователя (код готов, нужен прогон).
- Проверить воспроизведение flac-mp4 в GUI после исправления декодера (в консоли `--decode` работает).
- Убрать 15 предупреждений dead_code (неиспользуемые поля/варианты моделей) при следующей сборке.
- Подумать о добавлении авто-лайкера и переключателя экспериментов (вне объёма v1).
