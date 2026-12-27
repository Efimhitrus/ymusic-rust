//! Загрузка и сохранение треков: потоковая расшифровка `encraw`, обложки, теги.
//!
//! В отличие от оригинала здесь не нужен ffmpeg: файл пишется сразу
//! расшифрованным, теги и обложка встраиваются через `lofty`.

use crate::api::Quality;
use crate::config;
use crate::crypto::AudioDecryptor;
use crate::models::{cover_url, DownloadInfo, Track};
use anyhow::{anyhow, bail, Context, Result};
use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::*;
use lofty::tag::{ItemKey, Tag, TagType};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::task::JoinSet;

/// Безопасное имя файла (как `sanitize-filename` в моде, но без внешней библиотеки).
pub fn sanitize_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        let illegal = matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            || (ch as u32) < 0x20;
        if illegal {
            // sanitize-filename по умолчанию удаляет запрещённые символы.
            continue;
        }
        out.push(ch);
    }
    let cleaned: String = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    let limited: String = trimmed.chars().take(200).collect();
    let limited = limited.trim().trim_end_matches(['.', ' ']).to_string();
    if limited.is_empty() {
        "track".to_string()
    } else {
        limited
    }
}

/// `Исполнители - Название (версия)` — как в оригинальном моде.
pub fn track_file_stem(track: &Track) -> String {
    let version = track
        .version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| format!(" {v}"))
        .unwrap_or_default();
    sanitize_filename(&format!(
        "{} - {}{}",
        track.artists_names(),
        track.title,
        version
    ))
}

pub fn format_time(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "0:00".to_string();
    }
    let total = seconds.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn human_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let (mb, kb) = if crate::i18n::is_en() {
        ("MB", "KB")
    } else {
        ("МБ", "КБ")
    };
    if bytes as f64 >= MB {
        format!("{:.1} {mb}", bytes as f64 / MB)
    } else {
        format!("{:.0} {kb}", bytes as f64 / 1024.0)
    }
}

fn safe_id(track_id: &str) -> String {
    track_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

/// Имя файла аудио-кэша: `<track>_<quality>_<codec>.<ext>` (кодек в имени позволяет
/// играть уже скачанный трек без запроса к API и показывать бейдж качества).
pub fn cache_file_path(track_id: &str, quality: Quality, codec: &str, ext: &str) -> PathBuf {
    config::audio_cache_dir().join(format!(
        "{}_{}_{}.{}",
        safe_id(track_id),
        quality.as_str(),
        safe_id(codec),
        ext
    ))
}

/// Найти готовый файл трека в аудио-кэше: (путь, кодек, расширение).
pub fn find_cached_audio(track_id: &str, quality: Quality) -> Option<(PathBuf, String, String)> {
    let prefix = format!("{}_{}_", safe_id(track_id), quality.as_str());
    let entries = fs::read_dir(config::audio_cache_dir()).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(rest) = name.strip_prefix(&prefix) else {
            continue;
        };
        let Some((codec, ext)) = rest.rsplit_once('.') else {
            continue;
        };
        if !matches!(ext, "flac" | "mp3" | "m4a" | "aac") || codec.is_empty() || codec.ends_with(".part") {
            continue;
        }
        let ok = entry
            .metadata()
            .map(|m| m.is_file() && m.len() > 0)
            .unwrap_or(false);
        if ok {
            return Some((entry.path(), codec.to_string(), ext.to_string()));
        }
    }
    None
}

// ------------------------------- параметры и таймауты загрузки -------------------------------

// Параллельная загрузка/докачка остатка: кусок 2 МиБ (кратен 16 — AES-CTR можно
// расшифровывать с любого смещения), до 6 соединений. Таймауты подобраны так,
// чтобы зависшее зеркало отбрасывалось за секунды, а не висело до общего таймаута.
const PARALLEL_CHUNK: u64 = 2 * 1024 * 1024;
const PARALLEL_MAX_WORKERS: usize = 6;
const PARALLEL_HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const PARALLEL_STALL_TIMEOUT: Duration = Duration::from_secs(7);
const PARALLEL_UNIT_BUDGET: Duration = Duration::from_secs(10);
const PARALLEL_UNIT_DEADLINE: Duration = Duration::from_secs(18);
const PARALLEL_START_GRACE: Duration = Duration::from_secs(12);
const PARALLEL_MIN_START_BYTES: u64 = 256 * 1024;

// Проба зеркал (Range 0-0) и однопоточный быстрый путь. Сторож скорости: если
// за окно 4 с получено меньше 8 МиБ (< 2 МБ/с) и файл ещё не кончился — поток
// прерывается, пробуем другое зеркало с позиции `have`.
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const PROBE_BUDGET: Duration = Duration::from_secs(5);
const SINGLE_HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const SINGLE_STALL_TIMEOUT: Duration = Duration::from_secs(6);
const SINGLE_SLOW_WINDOW: Duration = Duration::from_secs(4);
const SINGLE_SLOW_MIN_BYTES: u64 = 8 * 1024 * 1024;

/// Таймауты и размеры кусков. Структура нужна, чтобы тесты могли подставить
/// короткие окна вместо реальных секунд.
#[derive(Clone, Copy, Debug)]
struct Policy {
    probe_timeout: Duration,
    probe_budget: Duration,
    header_timeout: Duration,
    stall_timeout: Duration,
    slow_window: Duration,
    slow_min_bytes: u64,
    p_header_timeout: Duration,
    p_stall_timeout: Duration,
    p_unit_budget: Duration,
    p_unit_deadline: Duration,
    p_start_grace: Duration,
    p_min_start_bytes: u64,
    p_chunk: u64,
    p_max_workers: usize,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            probe_timeout: PROBE_TIMEOUT,
            probe_budget: PROBE_BUDGET,
            header_timeout: SINGLE_HEADER_TIMEOUT,
            stall_timeout: SINGLE_STALL_TIMEOUT,
            slow_window: SINGLE_SLOW_WINDOW,
            slow_min_bytes: SINGLE_SLOW_MIN_BYTES,
            p_header_timeout: PARALLEL_HEADER_TIMEOUT,
            p_stall_timeout: PARALLEL_STALL_TIMEOUT,
            p_unit_budget: PARALLEL_UNIT_BUDGET,
            p_unit_deadline: PARALLEL_UNIT_DEADLINE,
            p_start_grace: PARALLEL_START_GRACE,
            p_min_start_bytes: PARALLEL_MIN_START_BYTES,
            p_chunk: PARALLEL_CHUNK,
            p_max_workers: PARALLEL_MAX_WORKERS,
        }
    }
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn mib_per_sec(bytes: u64, elapsed: Duration) -> f64 {
    mib(bytes) / elapsed.as_secs_f64().max(0.001)
}

fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    rest.split('/').next().unwrap_or(rest)
}

fn unique_urls(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in raw {
        let u = u.trim();
        if !u.is_empty() && !out.iter().any(|x| x == u) {
            out.push(u.to_string());
        }
    }
    out
}

/// Порядок зеркал, начиная с самого быстрого по пробе.
fn ordered_indices(n: usize, preferred: usize) -> Vec<usize> {
    (0..n).map(|k| (preferred + k) % n).collect()
}

/// Хвост `Content-Range`: `bytes 0-0/48880374` или `bytes */48880374` → размер файла.
fn parse_content_range_total(v: &str) -> Option<u64> {
    let (_, total) = v.trim().rsplit_once('/')?;
    let total = total.trim();
    if total == "*" {
        return None;
    }
    total.parse::<u64>().ok().filter(|t| *t > 0)
}

/// Начало диапазона из `Content-Range: bytes start-end/total`.
fn parse_content_range_start(v: &str) -> Option<u64> {
    let rest = v.trim().strip_prefix("bytes")?.trim_start();
    let (range, _) = rest.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    start.trim().parse::<u64>().ok()
}

/// Позиционная запись без изменения общего файлового указателя (безопасна для
/// нескольких задач, пишущих в разные участки одного файла).
#[cfg(windows)]
fn write_at(file: &fs::File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_write(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                crate::i18n::t("запись 0 байт", "wrote 0 bytes"),
            ));
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_at(file: &fs::File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        let n = file.write_at(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                crate::i18n::t("запись 0 байт", "wrote 0 bytes"),
            ));
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

struct Probe {
    url_idx: usize,
    total: u64,
    range: bool,
}

/// Пробный GET `Range: bytes=0-0`: размер файла, поддержка Range и скорость ответа.
async fn probe_url(http: &reqwest::Client, url: &str, pol: &Policy) -> Result<(u64, bool), String> {
    let rb = http
        .get(url)
        .header(reqwest::header::RANGE, "bytes=0-0")
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .timeout(Duration::from_secs(20));
    let resp = tokio::time::timeout(pol.probe_timeout, rb.send())
        .await
        .map_err(|_| crate::i18n::t("таймаут пробы", "probe timed out").to_string())?
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    if status == reqwest::StatusCode::PARTIAL_CONTENT {
        let total = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range_total)
            .ok_or_else(|| {
                crate::i18n::t(
                    "нет размера в Content-Range",
                    "no total size in Content-Range",
                )
                .to_string()
            })?;
        // Дочитать 1 байт, чтобы соединение вернулось в пул.
        let _ = tokio::time::timeout(Duration::from_secs(1), resp.bytes()).await;
        Ok((total, true))
    } else if status.is_success() {
        let total = resp
            .content_length()
            .ok_or_else(|| {
                crate::i18n::t("сервер не сообщил размер", "server did not report size").to_string()
            })?;
        Ok((total, false))
    } else {
        Err(format!("HTTP {}", status.as_u16()))
    }
}

/// Параллельно опросить все зеркала и взять первое ответившее.
async fn probe_sources(http: &reqwest::Client, urls: &[String], pol: &Policy) -> Option<Probe> {
    let pol = *pol;
    let mut set = JoinSet::new();
    for (i, u) in urls.iter().cloned().enumerate() {
        let http = http.clone();
        set.spawn(async move { (i, probe_url(&http, &u, &pol).await) });
    }
    let deadline = tokio::time::Instant::now() + pol.probe_budget;
    let mut found = None;
    loop {
        let joined = match tokio::time::timeout_at(deadline, set.join_next()).await {
            Ok(Some(j)) => j,
            _ => break,
        };
        if let Ok((i, Ok((total, range)))) = joined {
            found = Some(Probe {
                url_idx: i,
                total,
                range,
            });
            break;
        }
    }
    set.abort_all();
    while set.join_next().await.is_some() {}
    found
}

/// Скачать диапазон `[start, end]` (включительно) в позицию `start` файла и
/// расшифровать его независимо от остальных кусков.
#[allow(clippy::too_many_arguments)]
async fn fetch_range_to_file(
    http: &reqwest::Client,
    url: &str,
    start: u64,
    end: u64,
    key: Option<&str>,
    file: &fs::File,
    pol: &Policy,
) -> Result<u64, String> {
    let wanted = end - start + 1;
    let rb = http
        .get(url)
        .header(reqwest::header::RANGE, format!("bytes={start}-{end}"))
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .timeout(Duration::from_secs(120));
    let mut resp = tokio::time::timeout(pol.p_header_timeout, rb.send())
        .await
        .map_err(|_| {
            if crate::i18n::is_en() {
                format!("no response ({:.1} s)", pol.p_header_timeout.as_secs_f32())
            } else {
                format!("нет ответа {:.1} с", pol.p_header_timeout.as_secs_f32())
            }
        })?
        .map_err(|e| format!("{}: {e}", crate::i18n::t("сеть", "network")))?;
    let status = resp.status();
    if status == reqwest::StatusCode::PARTIAL_CONTENT {
        if let Some(v) = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
        {
            if let Some(s) = parse_content_range_start(v) {
                if s != start {
                    return Err(if crate::i18n::is_en() {
                        format!("server returned range starting at {s} instead of {start}")
                    } else {
                        format!("сервер отдал диапазон с {s} вместо {start}")
                    });
                }
            }
        }
    } else if status == reqwest::StatusCode::OK {
        return Err(crate::i18n::t("источник игнорирует Range", "source ignores Range").to_string());
    } else {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    let mut decryptor = AudioDecryptor::new_at(key, start);
    let mut written: u64 = 0;
    loop {
        let next = match tokio::time::timeout(pol.p_stall_timeout, resp.chunk()).await {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                return Err(format!(
                    "{}: {e}",
                    crate::i18n::t("обрыв чтения", "read interrupted")
                ))
            }
            Err(_) => {
                return Err(if crate::i18n::is_en() {
                    format!("no data for {:.1} s", pol.p_stall_timeout.as_secs_f32())
                } else {
                    format!("нет данных {:.1} с", pol.p_stall_timeout.as_secs_f32())
                })
            }
        };
        let Some(chunk) = next else { break };
        let mut buf = chunk.to_vec();
        decryptor.decrypt(&mut buf);
        if written + buf.len() as u64 > wanted {
            return Err(crate::i18n::t(
                "ответ длиннее запрошенного диапазона",
                "response is longer than the requested range",
            )
            .to_string());
        }
        write_at(file, &buf, start + written)
            .map_err(|e| format!("{}: {e}", crate::i18n::t("запись", "write")))?;
        written += buf.len() as u64;
    }
    if written != wanted {
        return Err(if crate::i18n::is_en() {
            format!("received {written} of {wanted} bytes")
        } else {
            format!("получено {written} из {wanted} байт")
        });
    }
    Ok(written)
}

struct Worker {
    http: reqwest::Client,
    urls: Vec<String>,
    preferred: usize,
    from: u64,
    total: u64,
    file: Arc<fs::File>,
    next_unit: Arc<AtomicU64>,
    done: Arc<AtomicU64>,
    abort: Arc<AtomicBool>,
    retries: Arc<AtomicU64>,
    key: Option<String>,
}

async fn parallel_worker(w: Worker, pol: Policy) -> Result<(), String> {
    let units = (w.total - w.from).div_ceil(pol.p_chunk);
    let n = w.urls.len();
    loop {
        if w.abort.load(Ordering::Relaxed) {
            return Ok(());
        }
        let u = w.next_unit.fetch_add(1, Ordering::Relaxed);
        if u >= units {
            return Ok(());
        }
        let start = w.from + u * pol.p_chunk;
        let end = (start + pol.p_chunk).min(w.total) - 1;
        let deadline = Instant::now() + pol.p_unit_deadline;
        let mut last_err = String::new();
        let mut ok = false;
        // Каждое зеркало пробуется по разу; если оно одно — две попытки.
        let attempts = if n == 1 { 2 } else { n };
        for attempt in 0..attempts {
            if w.abort.load(Ordering::Relaxed) {
                return Ok(());
            }
            if attempt > 0 && Instant::now() >= deadline {
                break;
            }
            let idx = (w.preferred + (u as usize) + attempt) % n;
            if attempt > 0 {
                w.retries.fetch_add(1, Ordering::Relaxed);
            }
            let fut = fetch_range_to_file(
                &w.http,
                &w.urls[idx],
                start,
                end,
                w.key.as_deref(),
                &w.file,
                &pol,
            );
            match tokio::time::timeout(pol.p_unit_budget, fut).await {
                Ok(Ok(got)) => {
                    w.done.fetch_add(got, Ordering::Relaxed);
                    ok = true;
                    break;
                }
                Ok(Err(e)) => last_err = format!("{}: {e}", host_of(&w.urls[idx])),
                Err(_) => {
                    last_err = if crate::i18n::is_en() {
                        format!(
                            "{}: timeout {:.1}s per chunk",
                            host_of(&w.urls[idx]),
                            pol.p_unit_budget.as_secs_f32()
                        )
                    } else {
                        format!(
                            "{}: таймаут {:.1} с на фрагмент",
                            host_of(&w.urls[idx]),
                            pol.p_unit_budget.as_secs_f32()
                        )
                    }
                }
            }
            if attempt == 0 {
                crate::log_line(&format!("аудио: {last_err} — пробую другое зеркало"));
            }
        }
        if !ok {
            w.abort.store(true, Ordering::Relaxed);
            return Err(format!("фрагмент {start}–{end}: {last_err}"));
        }
    }
}

/// Параллельная загрузка диапазона `[from, total)` по кускам: до `p_max_workers`
/// задач пишут каждый кусок в свою позицию файла (AES-CTR расшифровывается с
/// любого смещения). Уже скачанный непрерывный префикс `[0, from)` не трогается;
/// при ошибке файл обрезается обратно до `from`. Возвращает (всего байт в файле,
/// потоков, повторов).
#[allow(clippy::too_many_arguments)]
async fn download_parallel<F>(
    http: &reqwest::Client,
    info: &DownloadInfo,
    urls: &[String],
    preferred: usize,
    total: u64,
    from: u64,
    dest: &Path,
    pol: &Policy,
    on_progress: &mut F,
) -> Result<(u64, usize, u64)>
where
    F: FnMut(u64, Option<u64>),
{
    if from >= total {
        return Ok((total, 0, 0));
    }
    let remaining = total - from;
    let units = remaining.div_ceil(pol.p_chunk);
    let workers = (units as usize).min(pol.p_max_workers).max(1);
    let file = if from == 0 {
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(dest)
            .with_context(|| {
                format!(
                    "{} {}",
                    crate::i18n::t("создание файла", "creating file"),
                    dest.display()
                )
            })?
    } else {
        let f = fs::OpenOptions::new()
            .write(true)
            .open(dest)
            .with_context(|| {
                format!(
                    "{} {}",
                    crate::i18n::t("открытие файла", "opening file"),
                    dest.display()
                )
            })?;
        f.set_len(from)
            .with_context(|| {
                format!(
                    "{} {}",
                    crate::i18n::t("подготовка файла", "preparing file"),
                    dest.display()
                )
            })?;
        f
    };
    file.set_len(total)
        .with_context(|| {
            format!(
                "{} {}",
                crate::i18n::t("резервирование места", "reserving space"),
                dest.display()
            )
        })?;
    let truncate_handle = file.try_clone().ok();
    let file = Arc::new(file);
    let next_unit = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicU64::new(0));
    let abort = Arc::new(AtomicBool::new(false));
    let retries = Arc::new(AtomicU64::new(0));
    let mut set = JoinSet::new();
    for _ in 0..workers {
        set.spawn(parallel_worker(
            Worker {
                http: http.clone(),
                urls: urls.to_vec(),
                preferred,
                from,
                total,
                file: file.clone(),
                next_unit: next_unit.clone(),
                done: done.clone(),
                abort: abort.clone(),
                retries: retries.clone(),
                key: info.key.clone(),
            },
            *pol,
        ));
    }

    let started = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut failure: Option<String> = None;
    let mut last_report = 0u64;
    on_progress(from, Some(total));
    loop {
        tokio::select! {
            joined = set.join_next() => {
                match joined {
                    None => break,
                    Some(Ok(Ok(()))) => {}
                    Some(Ok(Err(e))) => {
                        if failure.is_none() { failure = Some(e); }
                        abort.store(true, Ordering::Relaxed);
                        set.abort_all();
                    }
                    Some(Err(e)) if !e.is_cancelled() => {
                        if failure.is_none() {
                            failure = Some(format!(
                                "{}: {e}",
                                crate::i18n::t("поток загрузки", "download task")
                            ));
                        }
                        abort.store(true, Ordering::Relaxed);
                        set.abort_all();
                    }
                    Some(Err(_)) => {}
                }
            }
            _ = tick.tick() => {
                let d = done.load(Ordering::Relaxed).min(remaining);
                if d != last_report {
                    last_report = d;
                    on_progress(from + d, Some(total));
                }
                if failure.is_none()
                    && d < pol.p_min_start_bytes
                    && started.elapsed() >= pol.p_start_grace
                {
                    failure = Some(if crate::i18n::is_en() {
                        format!(
                            "started too slowly: {:.0} KB in {:.1} s",
                            d as f64 / 1024.0,
                            started.elapsed().as_secs_f32()
                        )
                    } else {
                        format!(
                            "слишком медленный старт: {:.0} КБ за {:.1} с",
                            d as f64 / 1024.0,
                            started.elapsed().as_secs_f32()
                        )
                    });
                    abort.store(true, Ordering::Relaxed);
                    set.abort_all();
                }
            }
        }
    }
    // Дожидаемся отмены всех задач, чтобы ни одна не писала в файл после возврата.
    while set.join_next().await.is_some() {}
    let got = done.load(Ordering::Relaxed);
    if failure.is_none() && got != remaining {
        failure = Some(if crate::i18n::is_en() {
            format!("downloaded {got} of {remaining} bytes")
        } else {
            format!("скачано {got} из {remaining} байт")
        });
    }
    if let Some(e) = failure {
        // Возвращаем файл к состоянию «есть только непрерывный префикс [0, from)».
        if let Some(f) = truncate_handle {
            let _ = f.set_len(from);
        }
        drop(file);
        return Err(anyhow!("{e}"));
    }
    drop(file);
    on_progress(total, Some(total));
    Ok((total, workers, retries.load(Ordering::Relaxed)))
}

enum StreamErr {
    /// Ошибка до чтения тела (сеть/HTTP-статус/локальный диск): прогресс не изменился.
    Failed(String),
    /// Чтение прервалось после `have` байт — можно продолжить с этого места.
    Partial {
        have: u64,
        total: Option<u64>,
        msg: String,
    },
}

/// Один запрос аудиопотока: с `have > 0` просит `Range: bytes=have-` и дописывает
/// файл (если сервер игнорирует Range и отвечает 200 — начинает файл заново).
/// `may_abort_slow` разрешает прервать слишком медленный поток (меньше
/// `pol.slow_min_bytes` за окно `pol.slow_window`), чтобы перейти на другое
/// зеркало или на параллельную докачку.
#[allow(clippy::too_many_arguments)]
async fn stream_from<F>(
    http: &reqwest::Client,
    url: &str,
    key: Option<&str>,
    dest: &Path,
    have: u64,
    known_total: Option<u64>,
    may_abort_slow: bool,
    pol: &Policy,
    on_progress: &mut F,
) -> Result<u64, StreamErr>
where
    F: FnMut(u64, Option<u64>),
{
    use std::io::Write as _;
    let resume = have > 0;
    let mut rb = http
        .get(url)
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        // Общего таймаута на тело нет: зависание ловим по паузам между кусками.
        .timeout(Duration::from_secs(3600));
    if resume {
        rb = rb.header(reqwest::header::RANGE, format!("bytes={have}-"));
    }
    let mut resp = match tokio::time::timeout(pol.header_timeout, rb.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            return Err(StreamErr::Failed(format!(
                "{}: {e}",
                crate::i18n::t("сеть", "network")
            )))
        }
        Err(_) => {
            return Err(StreamErr::Failed(if crate::i18n::is_en() {
                format!(
                    "no response for {:.1} s",
                    pol.header_timeout.as_secs_f32()
                )
            } else {
                format!(
                    "нет ответа {:.1} с",
                    pol.header_timeout.as_secs_f32()
                )
            }))
        }
    };
    let status = resp.status();
    if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && resume {
        let t = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range_total);
        if let Some(t) = t {
            if have >= t {
                return Ok(have);
            }
        }
        return Err(StreamErr::Failed(if crate::i18n::is_en() {
            format!("HTTP 416 (resume from {have})")
        } else {
            format!("HTTP 416 (докачка с {have})")
        }));
    }
    let (mut offset, total, mut file) =
        if status == reqwest::StatusCode::PARTIAL_CONTENT && resume {
            let cr = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .map(String::from);
            if let Some(s) = cr.as_deref().and_then(parse_content_range_start) {
                if s != have {
                    return Err(StreamErr::Failed(if crate::i18n::is_en() {
                        format!("server returned range starting at {s} instead of {have}")
                    } else {
                        format!("сервер отдал диапазон с {s} вместо {have}")
                    }));
                }
            }
            let total = cr
                .as_deref()
                .and_then(parse_content_range_total)
                .or(known_total)
                .or_else(|| resp.content_length().map(|l| have + l));
            let file = fs::OpenOptions::new()
                .append(true)
                .open(dest)
                .map_err(|e| {
                    StreamErr::Failed(format!(
                        "{} {}: {e}",
                        crate::i18n::t("открытие", "opening"),
                        dest.display()
                    ))
                })?;
            (have, total, file)
        } else if status.is_success() {
            // 200 (или Range не запрашивали): качаем файл с начала.
            let total = resp.content_length().or(known_total);
            let file = fs::File::create(dest)
                .map_err(|e| {
                    StreamErr::Failed(format!(
                        "{} {}: {e}",
                        crate::i18n::t("создание", "creating"),
                        dest.display()
                    ))
                })?;
            (0u64, total, file)
        } else {
            return Err(StreamErr::Failed(format!("HTTP {}", status.as_u16())));
        };

    let mut decryptor = AudioDecryptor::new_at(key, offset);
    let mut win_started = Instant::now();
    let mut win_offset = offset;
    on_progress(offset, total);
    loop {
        let next = match tokio::time::timeout(pol.stall_timeout, resp.chunk()).await {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                return Err(StreamErr::Partial {
                    have: offset,
                    total,
                    msg: format!(
                        "{}: {e}",
                        crate::i18n::t("обрыв чтения", "read interrupted")
                    ),
                })
            }
            Err(_) => {
                return Err(StreamErr::Partial {
                    have: offset,
                    total,
                    msg: if crate::i18n::is_en() {
                        format!("no data for {:.1} s", pol.stall_timeout.as_secs_f32())
                    } else {
                        format!("нет данных {:.1} с", pol.stall_timeout.as_secs_f32())
                    },
                })
            }
        };
        let Some(chunk) = next else { break };
        let mut buf = chunk.to_vec();
        decryptor.decrypt(&mut buf);
        if let Err(e) = file.write_all(&buf) {
            return Err(StreamErr::Failed(format!(
                "{} {}: {e}",
                crate::i18n::t("запись", "writing"),
                dest.display()
            )));
        }
        offset += buf.len() as u64;
        on_progress(offset, total);
        if may_abort_slow && win_started.elapsed() >= pol.slow_window {
            let gained = offset - win_offset;
            // Прерываем только если впереди ещё много данных: маленький хвост
            // быстрее докачать, чем заново искать зеркало.
            let big_tail = total
                .map(|t| t.saturating_sub(offset) >= pol.slow_min_bytes)
                .unwrap_or(true);
            if gained < pol.slow_min_bytes && big_tail {
                let _ = file.flush();
                return Err(StreamErr::Partial {
                    have: offset,
                    total,
                    msg: if crate::i18n::is_en() {
                        format!(
                            "too slow: {} KB in {:.1} s",
                            gained / 1024,
                            win_started.elapsed().as_secs_f32()
                        )
                    } else {
                        format!(
                            "слишком медленно: {} КБ за {:.1} с",
                            gained / 1024,
                            win_started.elapsed().as_secs_f32()
                        )
                    },
                });
            }
            win_started = Instant::now();
            win_offset = offset;
        }
    }
    let _ = file.flush();
    drop(file);
    if let Some(t) = total {
        if offset < t {
            return Err(StreamErr::Partial {
                have: offset,
                total,
                msg: if crate::i18n::is_en() {
                    format!("stream broke at {offset} of {t} bytes")
                } else {
                    format!("поток оборвался: {offset} из {t} байт")
                },
            });
        }
        if offset > t {
            return Err(StreamErr::Failed(if crate::i18n::is_en() {
                format!("received more than file size: {offset} > {t}")
            } else {
                format!("получено больше размера файла: {offset} > {t}")
            }));
        }
    }
    if offset == 0 {
        return Err(StreamErr::Failed(
            crate::i18n::t("получен пустой аудиофайл", "received an empty audio file").into(),
        ));
    }
    Ok(offset)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlowAbort {
    None,
    ExceptLast,
    All,
}

/// Один круг по зеркалам `order`: качаем одним потоком с докачкой через Range.
/// При обрыве/зависании/слишком медленном потоке переходим к следующему зеркалу
/// с позиции `have` (уже скачанные байты не теряются). Возвращает `true`, если
/// файл скачан полностью.
#[allow(clippy::too_many_arguments)]
async fn run_single_pass<F>(
    http: &reqwest::Client,
    urls: &[String],
    order: &[usize],
    key: Option<&str>,
    dest: &Path,
    have: &mut u64,
    known_total: &mut Option<u64>,
    slow_abort: SlowAbort,
    pol: &Policy,
    on_progress: &mut F,
    errors: &mut Vec<String>,
    used: &mut usize,
) -> bool
where
    F: FnMut(u64, Option<u64>),
{
    for (pos, &idx) in order.iter().enumerate() {
        if let Some(t) = *known_total {
            if t > 0 && *have >= t {
                return true;
            }
        }
        *used = idx;
        let url = &urls[idx];
        let may_abort_slow = match slow_abort {
            SlowAbort::All => true,
            SlowAbort::ExceptLast => pos + 1 < order.len(),
            SlowAbort::None => false,
        };
        match stream_from(
            http,
            url,
            key,
            dest,
            *have,
            *known_total,
            may_abort_slow,
            pol,
            on_progress,
        )
        .await
        {
            Ok(n) => {
                *have = n;
                return true;
            }
            Err(StreamErr::Partial {
                have: h,
                total: t,
                msg,
            }) => {
                let msg = format!("{}: {msg}", host_of(url));
                crate::log_line(&format!("аудио: {msg}"));
                errors.push(msg);
                *have = h;
                if t.is_some() {
                    *known_total = t;
                }
            }
            Err(StreamErr::Failed(msg)) => {
                let msg = format!("{}: {msg}", host_of(url));
                crate::log_line(&format!("аудио: {msg}"));
                errors.push(msg);
            }
        }
        if let Some(t) = *known_total {
            if t > 0 && *have >= t {
                return true;
            }
        }
    }
    false
}

/// Однопоточная загрузка с докачкой: до двух кругов по зеркалам. Второй круг —
/// только если за первый удалось продвинуться.
#[allow(clippy::too_many_arguments)]
async fn download_sequential<F>(
    http: &reqwest::Client,
    urls: &[String],
    order: &[usize],
    key: Option<&str>,
    dest: &Path,
    pol: &Policy,
    on_progress: &mut F,
    errors: &mut Vec<String>,
    used: &mut usize,
) -> Result<u64>
where
    F: FnMut(u64, Option<u64>),
{
    let mut have: u64 = 0;
    let mut total: Option<u64> = None;
    for round in 0..2 {
        let pass_start = have;
        let slow_abort = if round == 0 {
            SlowAbort::ExceptLast
        } else {
            SlowAbort::None
        };
        let complete = run_single_pass(
            http,
            urls,
            order,
            key,
            dest,
            &mut have,
            &mut total,
            slow_abort,
            pol,
            on_progress,
            errors,
            used,
        )
        .await;
        if complete {
            return Ok(have);
        }
        if have == pass_start {
            break;
        }
    }
    if let Some(t) = total {
        if t > 0 && have >= t {
            return Ok(have);
        }
    }
    bail!(
        "{}: {}",
        crate::i18n::t("не удалось скачать аудио", "failed to download audio"),
        errors
            .last()
            .cloned()
            .unwrap_or_else(|| crate::i18n::t("нет источников", "no sources").to_string())
    )
}

/// Диагностический переключатель: `YMUSIC_DL_MODE=single` отключает пробу и
/// параллельную докачку (только один поток) — для сравнения на замерах.
fn single_mode_forced() -> bool {
    std::env::var("YMUSIC_DL_MODE")
        .map(|v| v.trim().eq_ignore_ascii_case("single"))
        .unwrap_or(false)
}

fn log_audio_single(
    track_id: &str,
    bytes: u64,
    started: Instant,
    url: &str,
    switches: usize,
    note: &str,
) {
    let elapsed = started.elapsed();
    let sw = if switches > 0 {
        format!(", переключений {switches}")
    } else {
        String::new()
    };
    crate::log_line(&format!(
        "аудио {track_id}: {:.1} МБ за {:.2} с ({:.1} МБ/с), один поток, зеркало {}{sw}{note}",
        mib(bytes),
        elapsed.as_secs_f64(),
        mib_per_sec(bytes, elapsed),
        host_of(url)
    ));
}

/// Скачать аудио и расшифровать на лету в `dest` (`.part`-файл).
pub async fn download_decrypted<F>(
    http: &reqwest::Client,
    info: &DownloadInfo,
    dest: &Path,
    on_progress: F,
) -> Result<u64>
where
    F: FnMut(u64, Option<u64>),
{
    download_decrypted_with(http, info, dest, &Policy::default(), on_progress).await
}

async fn download_decrypted_with<F>(
    http: &reqwest::Client,
    info: &DownloadInfo,
    dest: &Path,
    pol: &Policy,
    mut on_progress: F,
) -> Result<u64>
where
    F: FnMut(u64, Option<u64>),
{
    let urls = unique_urls(&info.urls);
    if urls.is_empty() {
        bail!(
            "{}",
            crate::i18n::t("нет ссылки на аудиофайл", "no audio file URL")
        );
    }
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await.ok();
    }
    let key = info.key.as_deref();
    let track_id = if info.track_id.is_empty() {
        "?"
    } else {
        info.track_id.as_str()
    };
    let started = Instant::now();
    let forced_single = single_mode_forced();

    // 1. Проба зеркал наперегонки (Range 0-0): размер файла, поддержка Range и
    //    самое отзывчивое зеркало. Занимает ~0.1-0.2 с.
    let probe = if forced_single {
        None
    } else {
        probe_sources(http, &urls, pol).await
    };
    let preferred = probe.as_ref().map(|p| p.url_idx).unwrap_or(0);
    let order = ordered_indices(urls.len(), preferred);

    // 2. Быстрый путь: зеркала умеют Range. Качаем одним потоком с лучшего
    //    зеркала (одно соединение отдаёт максимальную скорость), сторож следит
    //    за обрывами и падением скорости; если все зеркала медленные — остаток
    //    докачивается параллельно кусками по Range.
    if let Some(p) = probe.as_ref().filter(|p| p.range && p.total > 0) {
        let ptotal = p.total;
        let mut have: u64 = 0;
        let mut known = Some(ptotal);
        let mut errors: Vec<String> = Vec::new();
        let mut used = preferred;
        let complete = run_single_pass(
            http,
            &urls,
            &order,
            key,
            dest,
            &mut have,
            &mut known,
            SlowAbort::All,
            pol,
            &mut on_progress,
            &mut errors,
            &mut used,
        )
        .await;
        if complete {
            log_audio_single(track_id, have, started, &urls[used], errors.len(), "");
            return Ok(have);
        }
        let mut reason = format!(
            "один поток остановился на {:.1} из {:.1} МБ",
            mib(have),
            mib(ptotal)
        );
        crate::log_line(&format!("аудио {track_id}: {reason}"));
        if have > 0 && ptotal.saturating_sub(have) > pol.p_chunk {
            match download_parallel(
                http,
                info,
                &urls,
                preferred,
                ptotal,
                have,
                dest,
                pol,
                &mut on_progress,
            )
            .await
            {
                Ok((bytes, workers, retries)) => {
                    let elapsed = started.elapsed();
                    crate::log_line(&format!(
                        "аудио {track_id}: {:.1} МБ за {:.2} с ({:.1} МБ/с), докачка остатка {:.1} МБ {workers} потоками, зеркало {}, повторов {retries}",
                        mib(bytes),
                        elapsed.as_secs_f64(),
                        mib_per_sec(bytes, elapsed),
                        mib(have),
                        host_of(&urls[preferred])
                    ));
                    return Ok(bytes);
                }
                Err(e) => {
                    crate::log_line(&format!(
                        "аудио {track_id}: параллельная докачка не удалась ({e}), продолжаю одним потоком"
                    ));
                    reason = format!("{reason}; параллельная докачка: {e}");
                }
            }
        }
        // Последний шанс: ещё один круг одним потоком, без обрыва по скорости.
        let complete = run_single_pass(
            http,
            &urls,
            &order,
            key,
            dest,
            &mut have,
            &mut known,
            SlowAbort::None,
            pol,
            &mut on_progress,
            &mut errors,
            &mut used,
        )
        .await;
        if complete {
            log_audio_single(track_id, have, started, &urls[used], errors.len(), "");
            return Ok(have);
        }
        let last = errors.last().cloned().unwrap_or(reason);
        bail!(
            "{}: {last}",
            crate::i18n::t("не удалось скачать аудио", "failed to download audio")
        );
    }

    // 3. Резервный путь: проба не удалась, сервер не поддерживает Range или
    //    включён диагностический режим single. Один поток, до двух кругов по
    //    зеркалам с докачкой через Range.
    let mut errors: Vec<String> = Vec::new();
    let mut used = preferred;
    let bytes = download_sequential(
        http,
        &urls,
        &order,
        key,
        dest,
        pol,
        &mut on_progress,
        &mut errors,
        &mut used,
    )
    .await?;
    let note = if forced_single {
        "; режим single (YMUSIC_DL_MODE)"
    } else if probe.is_none() {
        "; резервный режим: зеркала не ответили на пробу"
    } else {
        "; резервный режим: сервер не поддерживает Range"
    };
    log_audio_single(track_id, bytes, started, &urls[used], errors.len(), note);
    Ok(bytes)
}

/// Скачать байты по URL (обложка и т.п.).
pub async fn fetch_bytes(http: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let resp = http
        .get(url)
        .timeout(Duration::from_secs(25))
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        bail!("HTTP {}: {url}", resp.status().as_u16());
    }
    let bytes = resp.bytes().await?.to_vec();
    if bytes.is_empty() {
        bail!(
            "{}: {url}",
            crate::i18n::t("пустой ответ", "empty response")
        );
    }
    Ok(bytes)
}

pub fn mime_of(bytes: &[u8]) -> MimeType {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        MimeType::Jpeg
    } else if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        MimeType::Png
    } else if bytes.starts_with(b"GIF8") {
        MimeType::Gif
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        MimeType::Unknown("image/webp".to_string())
    } else {
        MimeType::Jpeg
    }
}

/// Встроить теги и обложку в готовый файл (MP3 -> ID3v2, FLAC -> Vorbis, M4A -> MP4 ilst).
pub fn write_tags(path: &Path, ext: &str, track: &Track, cover: Option<&[u8]>) -> Result<()> {
    let tag_type = match ext {
        "flac" => TagType::VorbisComments,
        "m4a" => TagType::Mp4Ilst,
        "aac" => return Ok(()), // у сырого ADTS нет стандартных тегов
        _ => TagType::Id3v2,
    };
    let mut tag = Tag::new(tag_type);
    if !track.title.is_empty() {
        tag.set_title(track.title.clone());
    }
    if !track.artists.is_empty() {
        tag.set_artist(track.artists_names());
    }
    if let Some(album) = track.album() {
        if !album.title.is_empty() {
            tag.set_album(album.title.clone());
        }
        if let Some(year) = album.year {
            if year > 0 {
                tag.set_year(year as u32);
            }
        }
        if let Some(genre) = &album.genre {
            if !genre.is_empty() {
                tag.set_genre(genre.clone());
            }
        }
        if let Some(pos) = album.track_position {
            if pos > 0 {
                tag.set_track(pos);
            }
        }
        if let Some(rd) = &album.release_date {
            tag.insert_text(ItemKey::ReleaseDate, rd.clone());
        }
    }
    if let Some(version) = &track.version {
        if !version.is_empty() {
            tag.insert_text(ItemKey::TrackSubtitle, version.clone());
        }
    }
    tag.insert_text(ItemKey::EncodedBy, "yandexMusicRust".to_string());
    if let Some(bytes) = cover {
        if !bytes.is_empty() {
            let picture = Picture::new_unchecked(
                PictureType::CoverFront,
                Some(mime_of(bytes)),
                None,
                bytes.to_vec(),
            );
            tag.push_picture(picture);
        }
    }
    tag.save_to_path(path, WriteOptions::default())
        .with_context(|| {
            format!(
                "{} {}",
                crate::i18n::t("запись тегов в", "writing tags to"),
                path.display()
            )
        })?;
    Ok(())
}

/// Полный цикл сохранения трека в папку загрузок.
/// Возвращает путь к итоговому файлу.
pub async fn save_track_file<F>(
    http: &reqwest::Client,
    info: &DownloadInfo,
    track: &Track,
    folder: &Path,
    save_cover_file: bool,
    on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(u64, Option<u64>),
{
    tokio::fs::create_dir_all(folder).await.ok();
    let ext = info.extension();
    let stem = track_file_stem(track);
    let final_path = folder.join(format!("{stem}.{ext}"));
    // Уникальное имя временного файла: параллельные загрузки одного трека не мешают друг другу.
    let tmp_path = folder.join(format!("{stem}.{ext}.{:08x}.part", rand::random::<u32>()));
    if tmp_path.exists() {
        let _ = fs::remove_file(&tmp_path);
    }
    if let Err(e) = download_decrypted(http, info, &tmp_path, on_progress).await {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    if let Err(e) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(anyhow!(
            "{}: {e}",
            crate::i18n::t("не удалось переименовать файл", "failed to rename file")
        ));
    }

    // Обложка и теги — необязательный шаг: аудио уже сохранено.
    let cover = match &track.cover_uri {
        Some(uri) => match fetch_bytes(http, &cover_url(uri, "orig")).await {
            Ok(bytes) => Some(bytes),
            Err(e) => {
                crate::log_line(&format!("download: обложка не загружена: {e}"));
                None
            }
        },
        None => None,
    };
    if let Some(bytes) = &cover {
        if save_cover_file {
            let cover_path = folder.join(format!("{stem}.jpg"));
            let _ = fs::write(cover_path, bytes);
        }
    }
    let path_for_tags = final_path.clone();
    let ext_owned = ext.to_string();
    let track_owned = track.clone();
    let cover_owned = cover;
    let tag_result = tokio::task::spawn_blocking(move || {
        write_tags(&path_for_tags, &ext_owned, &track_owned, cover_owned.as_deref())
    })
    .await;
    match tag_result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => crate::log_line(&format!("download: теги не записаны: {e}")),
        Err(e) => crate::log_line(&format!("download: ошибка потока тегов: {e}")),
    }
    Ok(final_path)
}

/// Ограничить размер аудио-кэша (удаляем самые старые файлы).
pub fn cleanup_audio_cache(limit_mb: u64) {
    let dir = config::audio_cache_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        total += meta.len();
        files.push((modified, meta.len(), path));
    }
    let limit = limit_mb.saturating_mul(1024 * 1024);
    if total <= limit {
        return;
    }
    files.sort_by_key(|(t, _, _)| *t);
    let target = limit.saturating_mul(8) / 10;
    for (_, len, path) in files {
        if total <= target {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

pub fn audio_cache_size_bytes() -> u64 {
    let Ok(entries) = fs::read_dir(config::audio_cache_dir()) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ArtistRef;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::AtomicUsize;

    // ------------------------------------------------------------ тестовый HTTP-сервер
    // Отдаёт заранее заданные байты; умеет 206 по Range, игнорировать Range,
    // ломать Range со смещением > 0, обрывать первый полный ответ, задерживать
    // ответ на пробу и медленно отдавать полный поток (без Range).

    #[derive(Default)]
    struct ServerOpts {
        range_ok: bool,
        fail_nonzero_range: bool,
        truncate_first_full: Option<usize>,
        /// Задержка ответа на пробный `Range: bytes=0-0` (мс): позволяет
        /// детерминированно выбрать «предпочитаемое» зеркало в тесте.
        probe_delay_ms: u64,
        /// Медленная отдача полного ответа (200 без Range): (байт за запись, пауза мс).
        slow_full: Option<(usize, u64)>,
    }

    struct ServerState {
        wire: Vec<u8>,
        opts: ServerOpts,
        requests: Arc<AtomicUsize>,
        range_requests: Arc<AtomicUsize>,
        resume_seen: Arc<AtomicBool>,
        truncated: AtomicBool,
    }

    struct TestServer {
        base: String,
        range_requests: Arc<AtomicUsize>,
        resume_seen: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
    }

    impl TestServer {
        fn start(wire: Vec<u8>, opts: ServerOpts) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let addr = listener.local_addr().unwrap();
            let range_requests = Arc::new(AtomicUsize::new(0));
            let resume_seen = Arc::new(AtomicBool::new(false));
            let stop = Arc::new(AtomicBool::new(false));
            let state = Arc::new(ServerState {
                wire,
                opts,
                requests: Arc::new(AtomicUsize::new(0)),
                range_requests: range_requests.clone(),
                resume_seen: resume_seen.clone(),
                truncated: AtomicBool::new(false),
            });
            let stop_thread = stop.clone();
            std::thread::spawn(move || {
                while !stop_thread.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            // На Windows accepted-сокет может унаследовать nonblocking
                            // от слушающего: тогда read_line сразу падает WouldBlock.
                            let _ = stream.set_nonblocking(false);
                            let st = state.clone();
                            std::thread::spawn(move || {
                                let _ = serve_conn(stream, &st);
                            });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                base: format!("http://{addr}/audio"),
                range_requests,
                resume_seen,
                stop,
            }
        }

        fn url(&self) -> String {
            self.base.clone()
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    fn serve_conn(stream: TcpStream, st: &ServerState) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let mut range: Option<(u64, Option<u64>)> = None;
        loop {
            let mut h = String::new();
            let n = reader.read_line(&mut h)?;
            if n == 0 || h == "\r\n" || h == "\n" {
                break;
            }
            let lower = h.to_ascii_lowercase();
            if let Some(rest) = lower.strip_prefix("range:") {
                if let Some(spec) = rest.trim().strip_prefix("bytes=") {
                    let mut it = spec.split('-');
                    let a = it.next().and_then(|s| s.trim().parse::<u64>().ok());
                    let b = it.next().and_then(|s| {
                        let s = s.trim();
                        if s.is_empty() {
                            None
                        } else {
                            s.parse::<u64>().ok()
                        }
                    });
                    if let Some(a) = a {
                        range = Some((a, b));
                    }
                }
            }
        }
        st.requests.fetch_add(1, Ordering::Relaxed);
        let total = st.wire.len() as u64;
        let mut stream = stream;
        // Проба Range 0-0 может быть намеренно задержана (выбор preferred в тесте).
        if let Some((0, Some(0))) = range {
            if st.opts.probe_delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(st.opts.probe_delay_ms));
            }
        }
        if let Some((a, b)) = range {
            st.range_requests.fetch_add(1, Ordering::Relaxed);
            if a > 0 {
                st.resume_seen.store(true, Ordering::Relaxed);
            }
            if st.opts.range_ok {
                if st.opts.fail_nonzero_range && a > 0 {
                    let _ = stream.write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    return Ok(());
                }
                let start = a.min(total - 1);
                let end = b.unwrap_or(total - 1).min(total - 1);
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    end - start + 1
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&st.wire[start as usize..=end as usize]);
                return Ok(());
            }
            // range_ok == false: Range игнорируется, ниже отдаётся 200 целиком.
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: none\r\nConnection: close\r\n\r\n"
        );
        let _ = stream.write_all(head.as_bytes());
        if let Some(n) = st.opts.truncate_first_full {
            if !st.truncated.swap(true, Ordering::Relaxed) {
                let n = n.min(st.wire.len());
                let _ = stream.write_all(&st.wire[..n]);
                return Ok(());
            }
        }
        if let Some((chunk, delay)) = st.opts.slow_full {
            if range.is_none() {
                for part in st.wire.chunks(chunk.max(1)) {
                    if stream.write_all(part).is_err() {
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(delay));
                }
                return Ok(());
            }
        }
        let _ = stream.write_all(&st.wire);
        Ok(())
    }

    fn test_payload(len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| ((i * 31 + i / 257 + 7) % 256) as u8)
            .collect()
    }

    fn enc_payload(plain: &[u8], key: Option<&str>) -> Vec<u8> {
        let mut v = plain.to_vec();
        AudioDecryptor::new(key).decrypt(&mut v);
        v
    }

    fn temp_dest(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ymusic-dl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn content_range_parsing() {
        assert_eq!(parse_content_range_total("bytes 0-0/48880374"), Some(48880374));
        assert_eq!(parse_content_range_total("bytes */12345"), Some(12345));
        assert_eq!(parse_content_range_total("bytes 0-0/*"), None);
        assert_eq!(parse_content_range_start("bytes 2097152-4194303/48880374"), Some(2097152));
        assert_eq!(parse_content_range_start("bytes */123"), None);
        assert_eq!(ordered_indices(4, 2), vec![2, 3, 0, 1]);
        assert_eq!(ordered_indices(1, 0), vec![0]);
        let urls = vec![
            " https://a/x ".to_string(),
            "https://a/x".to_string(),
            "".to_string(),
            "https://b/y".to_string(),
        ];
        assert_eq!(unique_urls(&urls), vec!["https://a/x", "https://b/y"]);
        assert_eq!(host_of("https://ext-strm.example.net/path?x=1"), "ext-strm.example.net");
    }

    #[tokio::test]
    async fn download_switches_from_broken_stream_to_mirror() {
        let plain = test_payload(1024 * 1024 + 500_000);
        let key = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
        let wire = enc_payload(&plain, Some(key));
        let cut = 300_001usize; // не кратно 16 — проверяем и смещение внутри блока AES-CTR
        // Зеркало A первым отвечает на пробу, но обрывает полный поток; B отвечает
        // на пробу с задержкой, зато отдаёт остаток по Range.
        let a = TestServer::start(
            wire.clone(),
            ServerOpts {
                range_ok: true,
                truncate_first_full: Some(cut),
                ..Default::default()
            },
        );
        let b = TestServer::start(
            wire,
            ServerOpts {
                range_ok: true,
                probe_delay_ms: 300,
                ..Default::default()
            },
        );
        let http = reqwest::Client::new();
        let info = DownloadInfo {
            track_id: "t1".into(),
            codec: "flac-mp4".into(),
            key: Some(key.into()),
            urls: vec![a.url(), b.url()],
            ..Default::default()
        };
        let dest = temp_dest("switch.part");
        let mut progress = Vec::new();
        let n = download_decrypted(&http, &info, &dest, |d, t| progress.push((d, t)))
            .await
            .unwrap();
        assert_eq!(n as usize, plain.len());
        assert_eq!(std::fs::read(&dest).unwrap(), plain);
        // A получил только пробу (Range) и один полный запрос; B — докачку через Range.
        assert_eq!(a.range_requests.load(Ordering::Relaxed), 1);
        assert!(b.resume_seen.load(Ordering::Relaxed), "B должен продолжить с позиции обрыва");
        assert!(progress.iter().any(|(d, _)| *d == n));
        let _ = std::fs::remove_file(&dest);
    }

    #[tokio::test]
    async fn parallel_tail_switches_broken_mirror() {
        let plain = test_payload(1024 * 1024 + 300_000);
        let key = "00112233445566778899aabbccddeeff";
        let wire = enc_payload(&plain, Some(key));
        let from = 200_003u64; // не кратно 16 — проверяем расшифровку хвоста со смещения
        let a = TestServer::start(
            wire.clone(),
            ServerOpts {
                range_ok: true,
                fail_nonzero_range: true,
                ..Default::default()
            },
        );
        let b = TestServer::start(
            wire,
            ServerOpts {
                range_ok: true,
                ..Default::default()
            },
        );
        let http = reqwest::Client::new();
        let info = DownloadInfo {
            track_id: "t1".into(),
            codec: "flac-mp4".into(),
            key: Some(key.into()),
            urls: vec![a.url(), b.url()],
            ..Default::default()
        };
        // Уже есть непрерывный префикс [0, from) — как после медленного/оборванного потока.
        let dest = temp_dest("tail.part");
        std::fs::write(&dest, &plain[..from as usize]).unwrap();
        let pol = Policy {
            p_chunk: 64 * 1024,
            p_max_workers: 4,
            ..Policy::default()
        };
        let mut progress = Vec::new();
        let mut cb = |d: u64, t: Option<u64>| progress.push((d, t));
        let (total, workers, retries) = download_parallel(
            &http,
            &info,
            &info.urls,
            0,
            plain.len() as u64,
            from,
            &dest,
            &pol,
            &mut cb,
        )
        .await
        .unwrap();
        assert_eq!(total as usize, plain.len());
        assert_eq!(workers, 4);
        assert!(retries > 0, "куски, попавшие на зеркало A, должны повториться на B");
        assert_eq!(std::fs::read(&dest).unwrap(), plain);
        assert!(b.range_requests.load(Ordering::Relaxed) >= 2, "B должен отдать куски хвоста");
        assert!(progress.iter().any(|(d, _)| *d == total));
        let _ = std::fs::remove_file(&dest);
    }

    #[tokio::test]
    async fn download_slow_mirror_switches_to_fast_mirror() {
        let plain = test_payload(1024 * 1024 + 33_333);
        let key = "00112233445566778899aabbccddeeff";
        let wire = enc_payload(&plain, Some(key));
        // A первым отвечает на пробу, но полный поток отдаёт медленно (~200 КБ/с);
        // B отвечает на пробу с задержкой, зато Range-докачку отдаёт сразу.
        let a = TestServer::start(
            wire.clone(),
            ServerOpts {
                range_ok: true,
                slow_full: Some((8 * 1024, 40)),
                ..Default::default()
            },
        );
        let b = TestServer::start(
            wire,
            ServerOpts {
                range_ok: true,
                probe_delay_ms: 300,
                ..Default::default()
            },
        );
        let http = reqwest::Client::new();
        let info = DownloadInfo {
            track_id: "t1".into(),
            codec: "flac-mp4".into(),
            key: Some(key.into()),
            urls: vec![a.url(), b.url()],
            ..Default::default()
        };
        let pol = Policy {
            slow_window: Duration::from_millis(150),
            slow_min_bytes: 128 * 1024,
            ..Policy::default()
        };
        let dest = temp_dest("slow.part");
        let n = download_decrypted_with(&http, &info, &dest, &pol, |_, _| {})
            .await
            .unwrap();
        assert_eq!(n as usize, plain.len());
        assert_eq!(std::fs::read(&dest).unwrap(), plain);
        // A не получил ни одного Range-запроса, кроме пробы; B докачал остаток.
        assert_eq!(a.range_requests.load(Ordering::Relaxed), 1);
        assert!(b.resume_seen.load(Ordering::Relaxed), "B должен докачать с позиции сторожа скорости");
        let _ = std::fs::remove_file(&dest);
    }

    #[tokio::test]
    async fn download_slow_single_stream_escalates_to_parallel_tail() {
        let plain = test_payload(1024 * 1024 + 77_777);
        let key = "00112233445566778899aabbccddeeff";
        let wire = enc_payload(&plain, Some(key));
        // Полный поток (без Range) отдаётся медленно (~320 КБ/с), а Range-куски —
        // сразу: после срабатывания сторожа остаток качается параллельно.
        let srv = TestServer::start(
            wire,
            ServerOpts {
                range_ok: true,
                slow_full: Some((8 * 1024, 25)),
                ..Default::default()
            },
        );
        let http = reqwest::Client::new();
        let info = DownloadInfo {
            track_id: "t5".into(),
            codec: "flac-mp4".into(),
            key: Some(key.into()),
            urls: vec![srv.url()],
            ..Default::default()
        };
        let pol = Policy {
            slow_window: Duration::from_millis(150),
            slow_min_bytes: 128 * 1024,
            p_chunk: 64 * 1024,
            p_max_workers: 4,
            ..Policy::default()
        };
        let dest = temp_dest("slowtail.part");
        let mut progress = Vec::new();
        let n = download_decrypted_with(&http, &info, &dest, &pol, |d, t| progress.push((d, t)))
            .await
            .unwrap();
        assert_eq!(n as usize, plain.len());
        assert_eq!(std::fs::read(&dest).unwrap(), plain);
        // Range: проба (0-0) + куски параллельной докачки остатка.
        assert!(srv.resume_seen.load(Ordering::Relaxed), "докачка должна идти через Range");
        assert!(srv.range_requests.load(Ordering::Relaxed) >= 2);
        assert!(progress.iter().any(|(d, _)| *d == n));
        let _ = std::fs::remove_file(&dest);
    }

    #[tokio::test]
    async fn download_falls_back_when_range_ignored() {
        let plain = test_payload(2 * 1024 * 1024 + 500_000);
        let srv = TestServer::start(
            plain.clone(),
            ServerOpts {
                range_ok: false,
                ..Default::default()
            },
        );
        let http = reqwest::Client::new();
        let info = DownloadInfo {
            track_id: "t2".into(),
            codec: "aac-mp4".into(),
            urls: vec![srv.url()],
            ..Default::default()
        };
        let dest = temp_dest("norange.part");
        let n = download_decrypted(&http, &info, &dest, |_, _| {}).await.unwrap();
        assert_eq!(n as usize, plain.len());
        assert_eq!(std::fs::read(&dest).unwrap(), plain);
        // Range был только у пробы; сам файл скачан одним потоком без Range.
        assert_eq!(srv.range_requests.load(Ordering::Relaxed), 1);
        let _ = std::fs::remove_file(&dest);
    }

    #[tokio::test]
    async fn download_skips_dead_mirror() {
        let dead = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = l.local_addr().unwrap();
            drop(l);
            format!("http://{addr}/audio")
        };
        let plain = test_payload(2 * 1024 * 1024 + 600_000);
        let key = "00112233445566778899aabbccddeeff";
        let wire = enc_payload(&plain, Some(key));
        let live = TestServer::start(
            wire,
            ServerOpts {
                range_ok: true,
                ..Default::default()
            },
        );
        let http = reqwest::Client::new();
        let info = DownloadInfo {
            track_id: "t3".into(),
            codec: "flac-mp4".into(),
            key: Some(key.into()),
            urls: vec![dead, live.url()],
            ..Default::default()
        };
        let dest = temp_dest("dead.part");
        let n = download_decrypted(&http, &info, &dest, |_, _| {}).await.unwrap();
        assert_eq!(n as usize, plain.len());
        assert_eq!(std::fs::read(&dest).unwrap(), plain);
        let _ = std::fs::remove_file(&dest);
    }

    #[tokio::test]
    async fn download_resumes_after_stream_break() {
        let plain = test_payload(1024 * 1024 + 123_456);
        let key = "00112233445566778899aabbccddeeff";
        let wire = enc_payload(&plain, Some(key));
        let cut = 300_001usize; // не кратно 16 — проверяем и смещение внутри блока AES-CTR
        let srv = TestServer::start(
            wire,
            ServerOpts {
                range_ok: true,
                truncate_first_full: Some(cut),
                ..Default::default()
            },
        );
        let http = reqwest::Client::new();
        let info = DownloadInfo {
            track_id: "t4".into(),
            codec: "aac-mp4".into(),
            key: Some(key.into()),
            urls: vec![srv.url()],
            ..Default::default()
        };
        let dest = temp_dest("resume.part");
        // Остаток меньше куска параллельной докачки — после обрыва файл
        // докачивается вторым заходом одним потоком через Range.
        let n = download_decrypted(&http, &info, &dest, |_, _| {}).await.unwrap();
        assert_eq!(n as usize, plain.len());
        assert_eq!(std::fs::read(&dest).unwrap(), plain);
        assert!(srv.resume_seen.load(Ordering::Relaxed), "докачка должна запросить Range со смещения");
        let _ = std::fs::remove_file(&dest);
    }

    #[test]
    fn sanitize_like_mod() {
        assert_eq!(sanitize_filename("КИНО - Группа крови"), "КИНО - Группа крови");
        assert_eq!(sanitize_filename("a/b:c*d?e\"f<g>h|i\\j"), "abcdefghij");
        assert_eq!(sanitize_filename("  many   spaces  "), "many spaces");
        assert_eq!(sanitize_filename("trailing dots..."), "trailing dots");
        assert_eq!(sanitize_filename("..."), "track");
        assert_eq!(sanitize_filename(""), "track");
    }

    #[test]
    fn track_stem_matches_mod_format() {
        let t = Track {
            id: "1".into(),
            title: "Группа крови".into(),
            version: Some("Remaster".into()),
            artists: vec![ArtistRef {
                id: "1".into(),
                name: "КИНО".into(),
            }],
            ..Default::default()
        };
        assert_eq!(track_file_stem(&t), "КИНО - Группа крови Remaster");
        let mut t2 = t.clone();
        t2.version = None;
        assert_eq!(track_file_stem(&t2), "КИНО - Группа крови");
    }

    #[test]
    fn time_format() {
        assert_eq!(format_time(0.0), "0:00");
        assert_eq!(format_time(65.4), "1:05");
        assert_eq!(format_time(3725.0), "1:02:05");
        assert_eq!(format_time(f64::NAN), "0:00");
    }

    #[test]
    fn extension_by_codec() {
        let mk = |codec: &str| DownloadInfo {
            codec: codec.into(),
            ..Default::default()
        };
        assert_eq!(mk("flac").extension(), "flac");
        assert_eq!(mk("mp3").extension(), "mp3");
        assert_eq!(mk("aac").extension(), "aac");
        assert_eq!(mk("aac-mp4").extension(), "m4a");
        assert_eq!(mk("he-aac").extension(), "aac");
        assert_eq!(mk("flac-mp4").extension(), "m4a");
    }
}
