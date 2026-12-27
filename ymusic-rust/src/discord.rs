//! Discord Rich Presence через локальный IPC (named pipe / unix socket).
//!
//! Реализовано напрямую по протоколу Discord IPC (op 0 — handshake,
//! op 1 — frame), без внешних крейтов. События отправляются только при
//! смене состояния (трек/пауза/настройки), без опроса каждые 500 мс как в моде.

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const CLIENT_ID: &str = "1283109459463377011";
const MOD_URL: &str = "https://github.com/Stephanzion/YandexMusicBetaMod";

#[derive(Clone, Debug)]
pub struct Activity {
    pub details: String,
    pub state: String,
    pub large_image: Option<String>,
    pub start_ms: u64,
    pub end_ms: u64,
    pub track_url: String,
    pub show_mod_button: bool,
}

pub enum DiscordCmd {
    Update(Option<Activity>),
}

pub fn spawn_discord() -> Sender<DiscordCmd> {
    let (tx, rx) = std::sync::mpsc::channel::<DiscordCmd>();
    let _ = std::thread::Builder::new()
        .name("ymusic-discord".to_string())
        .spawn(move || worker(rx));
    tx
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

struct Ipc {
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
}

impl Ipc {
    fn write_frame(&mut self, op: u32, payload: &Value) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(payload).unwrap_or_default();
        self.writer.write_all(&op.to_le_bytes())?;
        self.writer.write_all(&(bytes.len() as u32).to_le_bytes())?;
        self.writer.write_all(&bytes)?;
        self.writer.flush()
    }

    fn read_frame(&mut self) -> std::io::Result<Value> {
        let mut header = [0u8; 8];
        self.reader.read_exact(&mut header)?;
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        if len > 1024 * 1024 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "discord frame too large",
            ));
        }
        let mut buf = vec![0u8; len];
        self.reader.read_exact(&mut buf)?;
        Ok(serde_json::from_slice(&buf).unwrap_or(Value::Null))
    }
}

#[cfg(windows)]
fn open_pipe(index: u32) -> std::io::Result<Ipc> {
    let path = format!(r"\\.\pipe\discord-ipc-{index}");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let reader = file.try_clone()?;
    Ok(Ipc {
        reader: Box::new(reader),
        writer: Box::new(file),
    })
}

#[cfg(unix)]
fn open_pipe(index: u32) -> std::io::Result<Ipc> {
    use std::os::unix::net::UnixStream;
    let base = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| std::env::var("TMPDIR"))
        .unwrap_or_else(|_| "/tmp".to_string());
    let path = format!("{base}/discord-ipc-{index}");
    let stream = UnixStream::connect(path)?;
    let reader = stream.try_clone()?;
    Ok(Ipc {
        reader: Box::new(reader),
        writer: Box::new(stream),
    })
}

fn connect() -> Option<Ipc> {
    for index in 0..10 {
        let Ok(mut ipc) = open_pipe(index) else {
            continue;
        };
        let handshake = json!({ "v": 1, "client_id": CLIENT_ID });
        if ipc.write_frame(0, &handshake).is_err() {
            continue;
        }
        // Ждём READY (Discord присылает его сразу после handshake).
        let mut ready = false;
        for _ in 0..8 {
            match ipc.read_frame() {
                Ok(v) => {
                    if v.get("evt").and_then(Value::as_str) == Some("READY") {
                        ready = true;
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if ready {
            return Some(ipc);
        }
    }
    None
}

fn build_activity(act: &Activity) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("type".into(), json!(2)); // Listening
    obj.insert("details".into(), json!(truncate(&act.details, 120)));
    obj.insert(
        "state".into(),
        json!(truncate(&act.state, 120)),
    );
    obj.insert(
        "timestamps".into(),
        json!({ "start": act.start_ms, "end": act.end_ms }),
    );
    if let Some(img) = &act.large_image {
        obj.insert(
            "assets".into(),
            json!({
                "large_image": img,
                "large_text": crate::i18n::t("Яндекс Музыка", "Yandex Music"),
            }),
        );
    }
    let mut buttons = vec![json!({
        "label": crate::i18n::t("Слушать в Яндекс Музыке", "Listen on Yandex Music"),
        "url": act.track_url,
    })];
    if act.show_mod_button {
        buttons.push(json!({
            "label": "Yandex Music Rust",
            "url": MOD_URL,
        }));
    }
    obj.insert("buttons".into(), Value::Array(buttons));
    obj.insert("instance".into(), json!(false));
    Value::Object(obj)
}

fn worker(rx: Receiver<DiscordCmd>) {
    let mut conn: Option<Ipc> = None;
    let mut desired: Option<Activity> = None;
    let mut applied = true;
    let mut last_attempt: Option<Instant> = None;
    let mut nonce: u64 = 0;

    loop {
        let cmd = match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if let Some(DiscordCmd::Update(a)) = cmd {
            desired = a;
            applied = false;
        }

        if conn.is_none() {
            if desired.is_some()
                && last_attempt
                    .map(|t| t.elapsed() >= Duration::from_secs(8))
                    .unwrap_or(true)
            {
                last_attempt = Some(Instant::now());
                if let Some(c) = connect() {
                    conn = Some(c);
                    applied = false;
                }
            }
            if conn.is_none() {
                continue;
            }
        }

        if !applied {
            if let Some(ipc) = conn.as_mut() {
                nonce += 1;
                let activity = desired.as_ref().map(build_activity);
                let payload = json!({
                    "cmd": "SET_ACTIVITY",
                    "args": { "pid": std::process::id(), "activity": activity },
                    "nonce": format!("ymusic-{nonce}"),
                });
                let ok = ipc.write_frame(1, &payload).is_ok() && ipc.read_frame().is_ok();
                if ok {
                    applied = true;
                    crate::log_line(if desired.is_some() {
                        "discord: активность обновлена"
                    } else {
                        "discord: активность очищена"
                    });
                } else {
                    conn = None;
                }
            }
        }
    }
    let _ = now_ms;
}
