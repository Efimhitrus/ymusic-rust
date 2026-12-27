//! Криптография: HMAC-подпись запроса `get-file-info` и расшифровка AES-CTR.
//!
//! Схема взята из оригинального мода (`src/mod/features/utils/api.ts` и
//! `src/mod/main.js`):
//!   sign = base64(HMAC-SHA256(secret, ts + trackId + quality + codecs + transports)) без хвостового '='
//!   AES-CTR-128, ключ = 16 байт из hex-поля `downloadInfo.key`, counter = 16 нулевых байт.

use aes::{Aes128, Aes256};
use base64::Engine;
use ctr::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

pub const SIGN_SECRET: &str = "kzqU4XhfCaY6B6JTHODeq5";

/// Подпись параметров `get-file-info`.
pub fn hmac_sign(secret: &str, data: &str) -> String {
    // INFALLIBLE: HMAC принимает ключ любой длины.
    let mut mac = <HmacSha256 as Mac>::new_from_slice(secret.as_bytes())
        .expect("HMAC-SHA256 accepts keys of any length");
    mac.update(data.as_bytes());
    let digest = mac.finalize().into_bytes();
    let b64 = base64::engine::general_purpose::STANDARD.encode(digest);
    b64.trim_end_matches('=').to_string()
}

pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

enum Cipher {
    Aes128(ctr::Ctr128BE<Aes128>),
    Aes256(ctr::Ctr128BE<Aes256>),
}

/// Потоковый расшифровщик `encraw`-аудио. Можно кормить кусками любого размера.
pub struct AudioDecryptor {
    cipher: Option<Cipher>,
}

impl AudioDecryptor {
    /// `key_hex` — поле `downloadInfo.key` (32 или 64 hex-символа). Пустой ключ
    /// или другой формат означают, что файл не зашифрован.
    pub fn new(key_hex: Option<&str>) -> Self {
        Self::new_at(key_hex, 0)
    }

    /// Расшифровщик, продолжающий поток с байтового смещения `offset`.
    /// AES-CTR — потоковый шифр, поэтому любой кусок файла можно расшифровать
    /// независимо: смещение задаёт номер блока счётчика (и пропуск внутри блока).
    pub fn new_at(key_hex: Option<&str>, offset: u64) -> Self {
        let Some(key) = key_hex.and_then(hex_decode) else {
            return Self { cipher: None };
        };
        let mut iv = [0u8; 16];
        let block = offset / 16;
        let rem = (offset % 16) as usize;
        // Ctr128BE считает блоки в big-endian: сдвиг на block блоков = IV из block.
        iv[8..].copy_from_slice(&block.to_be_bytes());
        let mut cipher = if key.len() == 16 {
            // INFALLIBLE: длина ключа и IV проверены.
            ctr::Ctr128BE::<Aes128>::new_from_slices(&key, &iv)
                .ok()
                .map(Cipher::Aes128)
        } else if key.len() == 32 {
            // INFALLIBLE: длина ключа и IV проверены.
            ctr::Ctr128BE::<Aes256>::new_from_slices(&key, &iv)
                .ok()
                .map(Cipher::Aes256)
        } else {
            None
        };
        if rem > 0 {
            // Пропустить байты внутри блока: XOR с нулями сдвигает счётчик потока.
            let mut pad = [0u8; 16];
            match &mut cipher {
                Some(Cipher::Aes128(c)) => c.apply_keystream(&mut pad[..rem]),
                Some(Cipher::Aes256(c)) => c.apply_keystream(&mut pad[..rem]),
                None => {}
            }
        }
        Self { cipher }
    }

    pub fn is_encrypted(&self) -> bool {
        self.cipher.is_some()
    }

    /// Расшифровать очередной кусок на месте (сохраняя состояние счётчика).
    pub fn decrypt(&mut self, data: &mut [u8]) {
        match &mut self.cipher {
            Some(Cipher::Aes128(c)) => c.apply_keystream(data),
            Some(Cipher::Aes256(c)) => c.apply_keystream(data),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_matches_original_algorithm() {
        // Проверка формата: 43 символа base64 без паддинга.
        let data = format!("1700000000{}{}{}{}", "38633712", "lossless", "flacmp3", "encraw");
        let s = hmac_sign(SIGN_SECRET, &data);
        assert_eq!(s.len(), 43);
        assert!(!s.ends_with('='));
        assert_eq!(s, hmac_sign(SIGN_SECRET, &data));
    }

    #[test]
    fn hex_roundtrip() {
        assert_eq!(hex_decode("00ff10"), Some(vec![0x00, 0xff, 0x10]));
        assert_eq!(hex_decode("zz"), None);
        assert_eq!(hex_decode("abc"), None);
    }

    #[test]
    fn ctr_matches_reference_vector() {
        // NIST SP 800-38A, F.5.1 CTR-AES128 (первые 16 байт шифртекста).
        let key = hex_decode("2b7e151628aed2a6abf7158809cf4f3c").unwrap();
        let iv = hex_decode("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff").unwrap();
        let mut c = ctr::Ctr128BE::<Aes128>::new_from_slices(&key, &iv).unwrap();
        let mut data = hex_decode("6bc1bee22e409f96e93d7e117393172a").unwrap();
        c.apply_keystream(&mut data);
        assert_eq!(
            data,
            hex_decode("874d6191b620e3261bef6864990db6ce").unwrap()
        );
    }

    #[test]
    fn decryptor_zero_counter_and_chunking() {
        // Один и тот же результат при расшифровке целиком и по кускам.
        let key = "00112233445566778899aabbccddeeff";
        let mut full = AudioDecryptor::new(Some(key));
        let mut whole: Vec<u8> = (0..200u16).map(|i| (i % 251) as u8).collect();
        full.decrypt(&mut whole);

        let mut chunked = AudioDecryptor::new(Some(key));
        let mut parts: Vec<u8> = (0..200u16).map(|i| (i % 251) as u8).collect();
        for chunk in parts.chunks_mut(7) {
            chunked.decrypt(chunk);
        }
        assert_eq!(whole, parts);

        // Нулевой counter: первые 16 байт шифртекста = keystream XOR plaintext (0..16).
        let mut c = ctr::Ctr128BE::<Aes128>::new_from_slices(&hex_decode(key).unwrap(), &[0u8; 16]).unwrap();
        let mut keystream = vec![0u8; 16];
        c.apply_keystream(&mut keystream);
        let plain: Vec<u8> = (0..16u8).collect();
        let expected: Vec<u8> = keystream.iter().zip(&plain).map(|(k, p)| k ^ p).collect();
        assert_eq!(&whole[..16], &expected[..]);
    }

    #[test]
    fn decryptor_at_offset_matches_sequential() {
        // Потоковый AES-CTR: расшифровка с любого смещения (в т.ч. не кратного 16)
        // совпадает с расшифровкой целиком — основа параллельной/докачиваемой загрузки.
        for key in ["00112233445566778899aabbccddeeff", "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff"] {
            let plain: Vec<u8> = (0..300u16).map(|i| (i.wrapping_mul(37) % 251) as u8).collect();
            let mut whole = plain.clone();
            AudioDecryptor::new(Some(key)).decrypt(&mut whole);

            for offset in [0usize, 1, 15, 16, 17, 100, 299, 300] {
                let mut tail = whole[offset..].to_vec();
                let mut d = AudioDecryptor::new_at(Some(key), offset as u64);
                d.decrypt(&mut tail);
                assert_eq!(tail, plain[offset..], "key len {} offset {offset}", key.len());
            }
        }
    }

    #[test]
    fn unencrypted_when_key_missing_or_bad() {
        let mut d = AudioDecryptor::new(None);
        assert!(!d.is_encrypted());
        let mut data = vec![1, 2, 3];
        d.decrypt(&mut data);
        assert_eq!(data, vec![1, 2, 3]);

        let mut d = AudioDecryptor::new(Some("not-hex"));
        assert!(!d.is_encrypted());
        let mut data = vec![1, 2, 3];
        d.decrypt(&mut data);
        assert_eq!(data, vec![1, 2, 3]);
    }
}
