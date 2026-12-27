//! Собственный декодер на symphonia, совместимый с `rodio::Source`.
//!
//! Причины, по которым не используется `rodio::Decoder` из rodio 0.20.1:
//!   1. rodio заворачивает файл в `ReadSeekSource`, у которого `byte_len() == None`,
//!      а демуксер `isomp4` в symphonia 0.5.5 требует длину потока и возвращает
//!      SeekError, после чего rodio паникует в
//!      `unreachable!("Seek errors should not occur during initialization")`.
//!   2. «lossless»-треки Яндекс Музыки (`flac-mp4`) приходят как внешний MP4
//!      с метаданными, внутри `mdat` которого лежит полноценный fragmented MP4
//!      (`ftyp + moov + sidx + moof/mdat` с кадрами FLAC). Внешние таблицы
//!      сэмплов указывают на старую раскладку, поэтому читаем вложенный fMP4.
//!
//! Здесь `std::fs::File` (и `RangeFile` для вложенного потока) передаётся в
//! symphonia напрямую — у них есть корректный `byte_len()`.

use rodio::source::SeekError;
use rodio::Source;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

/// Файл, ограниченный диапазоном `[start, start + len)` — для вложенного fMP4.
struct RangeFile {
    file: File,
    start: u64,
    len: u64,
    pos: u64,
}

impl RangeFile {
    fn new(mut file: File, start: u64) -> std::io::Result<Self> {
        let total = file.metadata()?.len();
        let len = total.saturating_sub(start);
        file.seek(SeekFrom::Start(start))?;
        Ok(Self {
            file,
            start,
            len,
            pos: 0,
        })
    }
}

impl Read for RangeFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.len {
            return Ok(0);
        }
        let max = buf.len().min((self.len - self.pos) as usize);
        let n = self.file.read(&mut buf[..max])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for RangeFile {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        let target: i128 = match from {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if target < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        let new_pos = (target as u64).min(self.len);
        self.file.seek(SeekFrom::Start(self.start + new_pos))?;
        self.pos = new_pos;
        Ok(new_pos)
    }
}

impl MediaSource for RangeFile {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

/// Найти вложенный MP4 внутри `mdat` верхнего уровня (случай `flac-mp4`).
fn find_nested_mp4(path: &Path) -> Option<u64> {
    let mut f = File::open(path).ok()?;
    let total = f.metadata().ok()?.len();
    let mut off: u64 = 0;
    for _ in 0..64 {
        if off + 8 > total {
            break;
        }
        f.seek(SeekFrom::Start(off)).ok()?;
        let mut hdr = [0u8; 16];
        f.read_exact(&mut hdr[..8]).ok()?;
        let mut size = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let typ = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let mut header_len = 8u64;
        if size == 1 {
            f.read_exact(&mut hdr[8..16]).ok()?;
            size = u64::from_be_bytes(hdr[8..16].try_into().ok()?);
            header_len = 16;
        } else if size == 0 {
            size = total - off;
        }
        if size < header_len {
            break;
        }
        if &typ == b"mdat" {
            let payload = off + header_len;
            f.seek(SeekFrom::Start(payload)).ok()?;
            let mut peek = [0u8; 8];
            if f.read_exact(&mut peek).is_ok() && &peek[4..8] == b"ftyp" {
                return Some(payload);
            }
            break;
        }
        off = off.checked_add(size)?;
    }
    None
}

pub struct SymphoniaSource {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    sample_rate: u32,
    channels: u16,
    total_duration: Option<Duration>,
    sample_buf: Option<SampleBuffer<f32>>,
    samples: Vec<f32>,
    pos: usize,
    eof: bool,
}

impl SymphoniaSource {
    pub fn open(path: &Path) -> Result<Self, String> {
        match Self::build(path, None) {
            Ok(source) => Ok(source),
            Err(first_err) => {
                if let Some(offset) = find_nested_mp4(path) {
                    match Self::build(path, Some(offset)) {
                        Ok(source) => {
                            crate::log_line(&format!(
                                "audio: открыт вложенный fMP4 (offset {offset}) в {}",
                                path.display()
                            ));
                            Ok(source)
                        }
                        Err(e) => Err(format!("{first_err}; вложенный MP4: {e}")),
                    }
                } else {
                    Err(first_err)
                }
            }
        }
    }

    fn build(path: &Path, nested_offset: Option<u64>) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("не удалось открыть файл: {e}"))?;
        let source: Box<dyn MediaSource> = match nested_offset {
            Some(offset) => Box::new(
                RangeFile::new(file, offset)
                    .map_err(|e| format!("не удалось открыть вложенный поток: {e}"))?,
            ),
            None => Box::new(file),
        };
        let mss = MediaSourceStream::new(source, MediaSourceStreamOptions::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let format_opts = FormatOptions {
            enable_gapless: true,
            ..Default::default()
        };
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &format_opts, &MetadataOptions::default())
            .map_err(|e| format!("формат не распознан: {e}"))?;
        let format = probed.format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| "нет поддерживаемой аудиодорожки".to_string())?;
        let track_id = track.id;
        let total_duration = track
            .codec_params
            .time_base
            .zip(track.codec_params.n_frames)
            .map(|(tb, frames)| {
                let t = tb.calc_time(frames);
                Duration::from_secs_f64(t.seconds as f64 + t.frac)
            });
        let sample_rate = track.codec_params.sample_rate.unwrap_or(44_100);
        let channels = track
            .codec_params
            .channels
            .map(|c| c.count() as u16)
            .unwrap_or(2);
        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())
            .map_err(|e| format!("кодек не поддерживается: {e}"))?;

        let mut source = Self {
            format,
            decoder,
            track_id,
            sample_rate,
            channels,
            total_duration,
            sample_buf: None,
            samples: Vec::new(),
            pos: 0,
            eof: false,
        };
        if !source.fill_buffer() {
            return Err("не удалось декодировать первый пакет аудио".to_string());
        }
        Ok(source)
    }

    fn fill_buffer(&mut self) -> bool {
        if self.eof {
            return false;
        }
        let mut errors = 0usize;
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymphoniaError::IoError(_)) => {
                    self.eof = true;
                    return false;
                }
                Err(SymphoniaError::ResetRequired) => continue,
                Err(_) => {
                    self.eof = true;
                    return false;
                }
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let spec = *decoded.spec();
                    let cap = decoded.capacity() as u64;
                    let need_new = match &self.sample_buf {
                        Some(b) => {
                            b.capacity() < cap as usize
                                || self.sample_rate != spec.rate
                                || self.channels != spec.channels.count() as u16
                        }
                        None => true,
                    };
                    if need_new {
                        self.sample_buf = Some(SampleBuffer::<f32>::new(cap, spec));
                        self.sample_rate = spec.rate;
                        self.channels = spec.channels.count() as u16;
                    }
                    if let Some(buf) = self.sample_buf.as_mut() {
                        buf.copy_interleaved_ref(decoded);
                        self.samples.clear();
                        self.samples.extend_from_slice(buf.samples());
                    }
                    self.pos = 0;
                    if self.samples.is_empty() {
                        continue;
                    }
                    return true;
                }
                Err(SymphoniaError::DecodeError(msg)) => {
                    errors += 1;
                    if errors == 1 {
                        crate::log_line(&format!(
                            "audio: ошибка декодирования пакета (track={}): {msg}",
                            self.track_id
                        ));
                    }
                    if errors > 8 {
                        self.eof = true;
                        return false;
                    }
                    continue;
                }
                Err(_) => {
                    self.eof = true;
                    return false;
                }
            }
        }
    }
}

impl Iterator for SymphoniaSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        loop {
            if self.pos < self.samples.len() {
                let s = self.samples[self.pos];
                self.pos += 1;
                return Some(s);
            }
            if !self.fill_buffer() {
                return None;
            }
        }
    }
}

impl Source for SymphoniaSource {
    fn current_frame_len(&self) -> Option<usize> {
        Some(self.samples.len().saturating_sub(self.pos))
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let time = Time {
            seconds: pos.as_secs(),
            frac: pos.subsec_nanos() as f64 / 1_000_000_000.0,
        };
        let to = SeekTo::Time {
            time,
            track_id: Some(self.track_id),
        };
        match self.format.seek(SeekMode::Accurate, to) {
            Ok(_) => {
                self.decoder.reset();
                self.samples.clear();
                self.pos = 0;
                self.eof = false;
                let _ = self.fill_buffer();
                Ok(())
            }
            Err(e) => Err(SeekError::Other(Box::new(e))),
        }
    }
}
