//! Аудиопоток: rodio + symphonia (MP3/FLAC/AAC/M4A/WAV), без ffmpeg и Electron.
//!
//! `OutputStream` в cpal не `Send`, поэтому поток вывода живёт в отдельном
//! OS-потоке, а UI и бэкенд общаются с ним командами и читают позицию из
//! атомиков `PlaybackShared` (ноль polling-запросов через каналы).

use crate::audio_decoder::SymphoniaSource;
use crate::bus::{UiBus, UiEvent};
use rodio::{OutputStream, Sink, Source};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

pub enum AudioCmd {
    Play {
        path: PathBuf,
        gen: u64,
        duration_ms: u64,
    },
    Pause,
    Resume,
    Toggle,
    Stop,
    Seek {
        ms: u64,
    },
    SetVolume(f32),
}

#[derive(Default)]
pub struct PlaybackShared {
    pub position_ms: AtomicU64,
    pub duration_ms: AtomicU64,
    pub playing: AtomicBool,
    pub has_track: AtomicBool,
    pub volume: AtomicU32,
    pub generation: AtomicU64,
}

impl PlaybackShared {
    pub fn new(volume: f32) -> Self {
        let s = Self::default();
        s.volume.store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        s
    }

    pub fn position(&self) -> f64 {
        self.position_ms.load(Ordering::Relaxed) as f64 / 1000.0
    }

    pub fn duration(&self) -> f64 {
        self.duration_ms.load(Ordering::Relaxed) as f64 / 1000.0
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }

    pub fn has_track(&self) -> bool {
        self.has_track.load(Ordering::Relaxed)
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    pub fn set_volume(&self, v: f32) {
        self.volume
            .store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
}

pub struct AudioHandle {
    pub tx: Sender<AudioCmd>,
    pub shared: Arc<PlaybackShared>,
}

pub fn spawn_audio(bus: UiBus, volume: f32) -> AudioHandle {
    let (tx, rx) = std::sync::mpsc::channel::<AudioCmd>();
    let shared = Arc::new(PlaybackShared::new(volume));
    let shared_thread = Arc::clone(&shared);
    let _ = std::thread::Builder::new()
        .name("ymusic-audio".to_string())
        .spawn(move || audio_thread(rx, shared_thread, bus));
    AudioHandle { tx, shared }
}

fn audio_thread(rx: Receiver<AudioCmd>, shared: Arc<PlaybackShared>, bus: UiBus) {
    let stream = match OutputStream::try_default() {
        Ok((s, h)) => Some((s, h)),
        Err(e) => {
            crate::log_line(&format!("audio: нет устройства вывода: {e}"));
            None
        }
    };

    let mut sink: Option<Sink> = None;
    let mut current_gen: u64 = 0;
    let mut ended_sent = true;

    loop {
        let cmd = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };

        match cmd {
            Some(AudioCmd::Play {
                path,
                gen,
                duration_ms,
            }) => {
                if let Some(old) = sink.take() {
                    old.stop();
                }
                current_gen = gen;
                ended_sent = false;
                shared.generation.store(gen, Ordering::SeqCst);
                shared.position_ms.store(0, Ordering::Relaxed);
                shared.duration_ms.store(duration_ms, Ordering::Relaxed);
                shared.playing.store(false, Ordering::Relaxed);

                let handle = match &stream {
                    Some((_, h)) => h,
                    None => {
                        ended_sent = true;
                        bus.send(UiEvent::AudioFailed {
                            gen,
                            message: crate::i18n::t(
                                "Аудиоустройство недоступно",
                                "Audio output device is unavailable",
                            )
                            .to_string(),
                        });
                        continue;
                    }
                };
                let decoder = match SymphoniaSource::open(&path) {
                    Ok(d) => d,
                    Err(e) => {
                        ended_sent = true;
                        bus.send(UiEvent::AudioFailed {
                            gen,
                            message: format!(
                                "{}: {e}",
                                crate::i18n::t("формат не поддерживается", "unsupported format")
                            ),
                        });
                        continue;
                    }
                };
                let real_dur = decoder
                    .total_duration()
                    .map(|d| d.as_millis() as u64)
                    .filter(|d| *d > 0)
                    .unwrap_or(duration_ms);
                shared.duration_ms.store(real_dur, Ordering::Relaxed);

                match Sink::try_new(handle) {
                    Ok(new_sink) => {
                        new_sink.set_volume(shared.volume());
                        new_sink.append(decoder);
                        new_sink.play();
                        sink = Some(new_sink);
                        shared.has_track.store(true, Ordering::Relaxed);
                        shared.playing.store(true, Ordering::Relaxed);
                        bus.send(UiEvent::AudioStarted {
                            gen,
                            track_id: String::new(),
                        });
                    }
                    Err(e) => {
                        ended_sent = true;
                        bus.send(UiEvent::AudioFailed {
                            gen,
                            message: format!(
                                "{}: {e}",
                                crate::i18n::t(
                                    "не удалось запустить воспроизведение",
                                    "failed to start playback"
                                )
                            ),
                        });
                        continue;
                    }
                }
            }
            Some(AudioCmd::Pause) => {
                if let Some(s) = &sink {
                    s.pause();
                }
                shared.playing.store(false, Ordering::Relaxed);
            }
            Some(AudioCmd::Resume) => {
                if let Some(s) = &sink {
                    s.play();
                    shared.playing.store(true, Ordering::Relaxed);
                }
            }
            Some(AudioCmd::Toggle) => {
                if let Some(s) = &sink {
                    if s.is_paused() {
                        s.play();
                        shared.playing.store(true, Ordering::Relaxed);
                    } else {
                        s.pause();
                        shared.playing.store(false, Ordering::Relaxed);
                    }
                }
            }
            Some(AudioCmd::Stop) => {
                if let Some(s) = sink.take() {
                    s.stop();
                }
                current_gen = 0;
                ended_sent = true;
                shared.playing.store(false, Ordering::Relaxed);
                shared.has_track.store(false, Ordering::Relaxed);
                shared.position_ms.store(0, Ordering::Relaxed);
                shared.duration_ms.store(0, Ordering::Relaxed);
                shared.generation.store(0, Ordering::Relaxed);
            }
            Some(AudioCmd::Seek { ms }) => {
                if let Some(s) = &sink {
                    if s.try_seek(Duration::from_millis(ms)).is_ok() {
                        shared.position_ms.store(ms, Ordering::Relaxed);
                    }
                }
            }
            Some(AudioCmd::SetVolume(v)) => {
                let v = v.clamp(0.0, 1.0);
                shared.set_volume(v);
                if let Some(s) = &sink {
                    s.set_volume(v);
                }
            }
            None => {}
        }

        // Периодическое обновление позиции/состояния (каждые ~100 мс).
        if let Some(s) = &sink {
            if s.empty() {
                if !ended_sent {
                    ended_sent = true;
                    shared.playing.store(false, Ordering::Relaxed);
                    shared.has_track.store(false, Ordering::Relaxed);
                    bus.send(UiEvent::TrackEnded { gen: current_gen });
                }
            } else {
                let pos = s.get_pos().as_millis() as u64;
                let paused = s.is_paused();
                shared.position_ms.store(pos, Ordering::Relaxed);
                shared.playing.store(!paused, Ordering::Relaxed);
            }
        }
    }
}
