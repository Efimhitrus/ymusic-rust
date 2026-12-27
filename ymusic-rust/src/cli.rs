//! Консольные команды: `--login` (Device Flow без GUI), `--whoami`, `--probe`,
//! `--download` — удобно для проверки API и загрузки без запуска окна.

use crate::api::{device_poll, device_request_code, Api, PollOutcome, Quality};
use crate::config::{self, Config};
use crate::download::{cleanup_audio_cache, save_track_file};
use std::time::{Duration, Instant};

pub fn print_help() {
    println!(
        "ymusic {} — лёгкий нативный клиент Яндекс Музыки (Rust + egui)\n\n\
         Использование:\n  \
           ymusic                      запустить приложение\n  \
           ymusic --login              войти по коду (OAuth Device Flow) в консоли и сохранить токен\n  \
           ymusic --logout             удалить сохранённый токен\n  \
           ymusic --whoami             показать данные аккаунта\n  \
           ymusic --probe <запрос>     проверить поиск и вывод API в консоли\n  \
           ymusic --smtc-probe [сек] [фильтр]\n                              \
                                       что видят Windows SMTC / lyrics-overlay\n  \
           ymusic --smtc-press <AUMID> <play|pause|toggle|next|prev|seek:мс>\n                              \
                                       отправить команду в SMTC-сессию\n  \
           ymusic --download <trackId> [lossless|nq|lq] [папка]\n                              \
                                       скачать трек с тегами и обложкой\n  \
           ymusic --version            версия\n\n\
         Настройки: {}\n",
        env!("CARGO_PKG_VERSION"),
        config::config_path().display()
    );
}

pub fn run(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("--help") | Some("-h") => {
            print_help();
            0
        }
        Some("--version") | Some("-V") => {
            println!("ymusic {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("--login") => run_async(login_cmd()),
        Some("--logout") => {
            let mut cfg = config::load();
            cfg.token = None;
            config::save(&cfg);
            println!("Токен удалён. Вы вышли из аккаунта.");
            0
        }
        Some("--whoami") => run_async(whoami_cmd()),
        Some("--probe") => {
            let query = args[1..].join(" ");
            if query.trim().is_empty() {
                eprintln!("Укажите запрос: ymusic --probe \"кино группа крови\"");
                return 2;
            }
            run_async(probe_cmd(query))
        }
        Some("--smtc-probe") => {
            let secs = args
                .get(1)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(6);
            let filter = args.get(2).map(String::as_str);
            crate::smtc::probe(secs, filter)
        }
        Some("--smtc-press") => match (args.get(1), args.get(2)) {
            (Some(filter), Some(action)) => crate::smtc::press(filter, action),
            _ => {
                eprintln!(
                    "Использование: ymusic --smtc-press <часть AUMID> <play|pause|toggle|next|prev|seek:мс>"
                );
                2
            }
        },
        Some("--decode") => match args.get(1) {
            Some(path) => decode_cmd(path),
            None => {
                eprintln!("Укажите файл: ymusic --decode <path>");
                2
            }
        },
        Some("--download") => {
            if args.len() < 2 {
                eprintln!("Укажите id трека: ymusic --download 38633712 lossless");
                return 2;
            }
            let quality = args
                .get(2)
                .map(|q| Quality::from_str(q))
                .unwrap_or_else(|| config::load().quality_enum());
            let folder = args
                .get(3)
                .cloned()
                .unwrap_or_else(|| config::load().download_folder);
            run_async(download_cmd(args[1].clone(), quality, folder))
        }
        Some(other) => {
            eprintln!("Неизвестный аргумент: {other}\n");
            print_help();
            2
        }
        None => 0,
    }
}

fn run_async<F: std::future::Future<Output = i32>>(fut: F) -> i32 {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(fut),
        Err(e) => {
            eprintln!("Не удалось создать tokio runtime: {e}");
            1
        }
    }
}

fn api_from_config() -> Result<(Api, Config), i32> {
    let cfg = config::load();
    let token = cfg.token.clone().filter(|t| !t.is_empty());
    match Api::new(token) {
        Ok(api) => Ok((api, cfg)),
        Err(e) => {
            eprintln!("HTTP-клиент: {e}");
            Err(1)
        }
    }
}

async fn login_cmd() -> i32 {
    let http = match crate::api::http_client() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let info = match device_request_code(&http).await {
        Ok(i) => i,
        Err(e) => {
            eprintln!("Не удалось получить код: {e}");
            return 1;
        }
    };
    println!("Откройте {} и введите код:", info.verification_url);
    println!("\n    {}\n", info.user_code);
    println!("Ожидаем подтверждение (до {} сек)…", info.expires_in);
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let deadline = Instant::now() + Duration::from_secs(info.expires_in);
    loop {
        if Instant::now() >= deadline {
            eprintln!("Код истёк. Попробуйте снова.");
            return 1;
        }
        tokio::time::sleep(Duration::from_secs(info.interval)).await;
        match device_poll(&http, &info.device_code).await {
            PollOutcome::Pending => continue,
            PollOutcome::Error(e) => {
                eprintln!("Ошибка входа: {e}");
                return 1;
            }
            PollOutcome::Token { access_token } => {
                let token = Config::clean_token(&access_token);
                let api = match Api::new(Some(token.clone())) {
                    Ok(a) => a,
                    Err(e) => {
                        eprintln!("{e}");
                        return 1;
                    }
                };
                match api.account_about().await {
                    Ok(profile) => {
                        let mut cfg = config::load();
                        cfg.token = Some(token);
                        config::save(&cfg);
                        println!(
                            "Готово! Вы вошли как {} (@{}), uid {}.",
                            profile.name, profile.login, profile.uid
                        );
                        println!("Токен сохранён в {}", config::config_path().display());
                        return 0;
                    }
                    Err(e) => {
                        eprintln!("Токен получен, но профиль не загрузился: {e}");
                        return 1;
                    }
                }
            }
        }
    }
}

async fn whoami_cmd() -> i32 {
    let (api, _cfg) = match api_from_config() {
        Ok(x) => x,
        Err(code) => return code,
    };
    if !api.has_token() {
        eprintln!("Нет сохранённого токена. Запустите: ymusic --login");
        return 1;
    }
    match api.account_about().await {
        Ok(p) => {
            println!("Имя:    {}", p.name);
            println!("Логин:  @{}", p.login);
            println!("UID:    {}", p.uid);
            println!("Plus:   {}", if p.has_plus { "да" } else { "нет" });
            0
        }
        Err(e) => {
            eprintln!("Ошибка: {e}");
            1
        }
    }
}

async fn probe_cmd(query: String) -> i32 {
    let (api, _cfg) = match api_from_config() {
        Ok(x) => x,
        Err(code) => return code,
    };
    println!("Поиск: {query}");
    match api.search(&query, 0).await {
        Ok(res) => {
            println!(
                "Найдено: треков {}, альбомов {}, исполнителей {}, плейлистов {}",
                res.tracks.len(),
                res.albums.len(),
                res.artists.len(),
                res.playlists.len()
            );
            for t in res.tracks.iter().take(8) {
                println!(
                    "  [track] {} — {} ({}:{})",
                    t.artists_names(),
                    t.full_title(),
                    t.id,
                    download_time(t.duration_ms)
                );
            }
            for a in res.albums.iter().take(5) {
                println!("  [album] {} — {} ({})", a.artists_names(), a.title, a.id);
            }
            for a in res.artists.iter().take(5) {
                println!("  [artist] {} ({})", a.name, a.id);
            }
            for p in res.playlists.iter().take(5) {
                println!("  [playlist] {} — {} ({})", p.owner, p.title, p.uuid);
            }
            if let Some(t) = res.tracks.first() {
                match api.get_file_info(&t.id, Quality::Lossless).await {
                    Ok(info) => println!(
                        "get-file-info {}: quality={} codec={} bitrate={} key={} urls={} preview={}",
                        t.id,
                        info.quality,
                        info.codec,
                        info.bitrate,
                        info.key.is_some(),
                        info.urls.len(),
                        info.is_preview()
                    ),
                    Err(e) => println!("get-file-info ошибка: {e}"),
                }
            }
            0
        }
        Err(e) => {
            eprintln!("Ошибка поиска: {e}");
            1
        }
    }
}

fn decode_cmd(path: &str) -> i32 {
    use rodio::Source;
    let p = std::path::Path::new(path);
    let mut dec = match crate::audio_decoder::SymphoniaSource::open(p) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("Декодер не принял файл: {e}");
            return 1;
        }
    };
    let channels = dec.channels();
    let sample_rate = dec.sample_rate();
    println!(
        "channels={} sample_rate={} total_duration={:?}",
        channels,
        sample_rate,
        dec.total_duration()
    );
    let mut samples: u64 = 0;
    let t0 = Instant::now();
    // Декодируем до ~20 секунд стерео-звука на 44.1 кГц, чтобы измерить скорость.
    let limit = sample_rate as u64 * channels as u64 * 20;
    while let Some(sample) = dec.next() {
        let _ = sample;
        samples += 1;
        if samples >= limit {
            break;
        }
    }
    let secs = samples as f64 / (channels as f64 * sample_rate as f64);
    println!(
        "decoded {samples} samples (~{secs:.2} s) in {:?} ({:.0}x realtime)",
        t0.elapsed(),
        secs / t0.elapsed().as_secs_f64().max(1e-6)
    );
    match dec.try_seek(Duration::from_secs(1)) {
        Ok(()) => {
            let mut after = 0usize;
            for _ in dec.by_ref().take(channels as usize * 100) {
                after += 1;
            }
            println!("try_seek(1s): ok, прочитано {after} сэмплов после перемотки");
        }
        Err(e) => println!("try_seek(1s): ошибка: {e}"),
    }
    0
}

fn download_time(ms: u64) -> String {
    crate::download::format_time(ms as f64 / 1000.0)
}

async fn download_cmd(track_id: String, quality: Quality, folder: String) -> i32 {
    let (api, cfg) = match api_from_config() {
        Ok(x) => x,
        Err(code) => return code,
    };
    let tracks = match api.get_tracks(std::slice::from_ref(&track_id)).await {
        Ok(t) if !t.is_empty() => t,
        Ok(_) => {
            eprintln!("Трек {track_id} не найден");
            return 1;
        }
        Err(e) => {
            eprintln!("Не удалось получить трек: {e}");
            return 1;
        }
    };
    let track = &tracks[0];
    println!(
        "Трек: {} — {} ({} мс)",
        track.artists_names(),
        track.full_title(),
        track.duration_ms
    );
    let info = match api.get_file_info(&track.id, quality).await {
        Ok(i) => i,
        Err(e) => {
            eprintln!("get-file-info: {e}");
            return 1;
        }
    };
    println!(
        "downloadInfo: quality={} codec={} bitrate={} transport={} key={} urls={}",
        info.quality,
        info.codec,
        info.bitrate,
        info.transport,
        info.key.as_deref().map(|k| format!("{}…", &k[..k.len().min(6)])).unwrap_or_else(|| "нет".into()),
        info.urls.len()
    );
    if info.is_preview() {
        println!("Внимание: сервер отдал preview (30 сек) — вероятно, нет входа в аккаунт.");
    }
    let folder_path = std::path::PathBuf::from(&folder);
    let mut last = -1i32;
    let res = save_track_file(
        api.http(),
        &info,
        track,
        &folder_path,
        cfg.save_cover_file,
        |done, total| {
            let pct = total
                .filter(|t| *t > 0)
                .map(|t| (done as f64 / t as f64 * 100.0) as i32)
                .unwrap_or(0);
            if pct / 10 != last {
                last = pct / 10;
                println!("  загрузка: {pct}%");
            }
        },
    )
    .await;
    match res {
        Ok(path) => {
            println!("Сохранено: {}", path.display());
            // Показать встроенные теги (проверка lofty).
            match lofty::read_from_path(&path) {
                Ok(tagged) => {
                    use lofty::prelude::*;
                    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
                        println!(
                            "Теги: title={:?} artist={:?} album={:?} pictures={}",
                            tag.title().map(|s| s.to_string()),
                            tag.artist().map(|s| s.to_string()),
                            tag.album().map(|s| s.to_string()),
                            tag.pictures().len()
                        );
                    } else {
                        println!("Теги: нет");
                    }
                }
                Err(e) => println!("Проверка тегов: {e}"),
            }
            cleanup_audio_cache(cfg.cache_limit_mb);
            0
        }
        Err(e) => {
            eprintln!("Ошибка загрузки: {e}");
            1
        }
    }
}
