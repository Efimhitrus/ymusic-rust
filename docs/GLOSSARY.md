# Глоссарий

| Термин оригинала | Значение | В Rust |
| --- | --- | --- |
| Мод (`src/mod`) | Рантайм-модификации, встраиваемые в Electron-приложение | заменены функциями `ymusic` |
| Патчер (`src/patcher`) | Скачивает и патчит официальный установщик, собирает свой | не нужен (ADR-001) |
| Plus-unlocker | Подмена ответов API: `hasPlus`, удаление промо/донатов/концертов, обход рекламы | естественное поведение клиента: реклама не запрашивается и вырезается |
| `getTrackUrl` | Подписанный запрос `/get-file-info` | `api::Api::get_file_info` |
| `QualityEnum` (`lossless`/`nq`/`lq`) | Уровни качества | `api::Quality` |
| `decryptYandexAudio` | AES-CTR-128, ключ из `downloadInfo.key`, нулевой counter | `crypto::AudioDecryptor` |
| `downloadTrack` | Скачивание + расшифровка + ffmpeg (копия потока, теги, обложка) | `download::save_track_file` (без ffmpeg) + `download::write_tags` |
| `downloadInfo` | Ответ `/get-file-info`: `quality`, `codec`, `bitrate`, `transport`, `key`, `urls` | `models::DownloadInfo` |
| `encraw` | Зашифрованный транспорт аудио | `DownloadInfo.transport` / `AudioDecryptor` |
| «Промокод Upgrade» | Рекламная вставка в очереди волны | `DownloadInfo::is_ad_track` |
| «Моя волна» | Персональное радио (`rotor`) | `Page::Wave`, `Cmd::Wave*`, `api::wave_*` |
| Rotor session | Сессия радио: `radioSessionId`, `batchId`, `sequence`, события | `models::WaveBatch`, `WaveCtx`, `api::wave_feedback` |
| Seed (`user:onyourwave`) | Сид станции/волны | `api::wave_new(&["user:onyourwave"])` |
| Лайк | «Мне нравится»: список и добавление/удаление трека | `api::likes/like_add/like_remove`, `liked_ids` |
| `mod_settings.json` | Настройки мода в `userData` | `%APPDATA%\YandexMusicRust\config.json` (`config::Config`) |
| Discord RPC (`discordRPC.js`) | Статус в Discord через `@xhayper/discord-rpc` | `discord.rs` (свой IPC-клиент) |
| Кастомные темы / accent | CSS-переменные палитры по акцентному цвету | `theme.rs` + настройки `accent`/`dark` |
| Scale changer / font changer | Масштаб интерфейса и шрифты | `Config.scale`, `Config.font`, `theme::apply_fonts` |
| Auto best quality | Принудительно максимальное качество | выбор качества в настройках + подписанный `get-file-info` |
| Sentry (`settings/exeptionsCaptureEnabled`) | Телеметрия ошибок мода | удалена (ADR-001) |
