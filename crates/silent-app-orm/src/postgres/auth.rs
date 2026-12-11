use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use ring::digest;
use ring::hmac;

use crate::postgres::error::PgError;

const MAX_SCRAM_ITERATIONS: u32 = 1_000_000;

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn md5_password(user: &str, password: &str, salt: [u8; 4]) -> String {
    let mut inner = Vec::with_capacity(user.len() + password.len());
    inner.extend_from_slice(password.as_bytes());
    inner.extend_from_slice(user.as_bytes());
    let inner = hex_encode(&md5(&inner));
    let mut outer = Vec::with_capacity(inner.len() + salt.len());
    outer.extend_from_slice(inner.as_bytes());
    outer.extend_from_slice(&salt);
    format!("md5{}", hex_encode(&md5(&outer)))
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    output
}

pub(crate) struct ScramClient {
    password: Vec<u8>,
    client_first_bare: String,
    expected_signature: Vec<u8>,
}

impl ScramClient {
    pub(crate) fn start(password: &str) -> Result<(Self, Vec<u8>), PgError> {
        let nonce = generate_nonce()?;
        let client_first_bare = format!("n=,r={nonce}");
        let initial = format!("n,,{client_first_bare}").into_bytes();
        Ok((
            Self {
                password: password.as_bytes().to_vec(),
                client_first_bare,
                expected_signature: Vec::new(),
            },
            initial,
        ))
    }

    pub(crate) fn finish(&mut self, server_first: &[u8]) -> Result<Vec<u8>, PgError> {
        let server_first = std::str::from_utf8(server_first)
            .map_err(|_| PgError::Authentication("SCRAM: сервер прислал не UTF-8".to_owned()))?;
        let nonce = attribute(server_first, 'r')
            .ok_or_else(|| PgError::Authentication("SCRAM: нет nonce сервера".to_owned()))?;
        let salt = attribute(server_first, 's')
            .ok_or_else(|| PgError::Authentication("SCRAM: нет соли".to_owned()))?;
        let iterations = attribute(server_first, 'i')
            .ok_or_else(|| PgError::Authentication("SCRAM: нет числа итераций".to_owned()))?;

        let client_nonce = self
            .client_first_bare
            .strip_prefix("n=,r=")
            .ok_or_else(|| PgError::Authentication("SCRAM: повреждён client-first".to_owned()))?;
        if !nonce.starts_with(client_nonce) || nonce.len() <= client_nonce.len() {
            return Err(PgError::Authentication(
                "SCRAM: nonce сервера не продолжает клиентский".to_owned(),
            ));
        }

        let salt = BASE64
            .decode(salt)
            .map_err(|_| PgError::Authentication("SCRAM: соль не является base64".to_owned()))?;
        let iterations = iterations
            .parse::<u32>()
            .map_err(|_| PgError::Authentication("SCRAM: неверное число итераций".to_owned()))?;
        if !(1..=MAX_SCRAM_ITERATIONS).contains(&iterations) {
            return Err(PgError::Authentication(
                "SCRAM: число итераций вне допустимого диапазона".to_owned(),
            ));
        }

        let salted = pbkdf2_sha256(&self.password, &salt, iterations);
        let client_key = hmac_sha256(&salted, b"Client Key");
        let stored_key = sha256(&client_key);
        let client_final_without_proof = format!("c=biws,r={nonce}");
        let auth_message = format!(
            "{},{},{}",
            self.client_first_bare, server_first, client_final_without_proof
        );
        let client_signature = hmac_sha256(&stored_key, auth_message.as_bytes());
        let mut proof = Vec::with_capacity(client_key.len());
        for (key, signature) in client_key.iter().zip(client_signature.iter()) {
            proof.push(key ^ signature);
        }
        let server_key = hmac_sha256(&salted, b"Server Key");
        self.expected_signature = hmac_sha256(&server_key, auth_message.as_bytes());
        Ok(format!("{client_final_without_proof},p={}", BASE64.encode(proof)).into_bytes())
    }

    pub(crate) fn verify(&self, server_final: &[u8]) -> Result<(), PgError> {
        let server_final = std::str::from_utf8(server_final)
            .map_err(|_| PgError::Authentication("SCRAM: сервер прислал не UTF-8".to_owned()))?;
        if let Some(error) = attribute(server_final, 'e') {
            return Err(PgError::Authentication(format!("SCRAM: {error}")));
        }
        let signature = attribute(server_final, 'v')
            .ok_or_else(|| PgError::Authentication("SCRAM: нет подписи сервера".to_owned()))?;
        let signature = BASE64.decode(signature).map_err(|_| {
            PgError::Authentication("SCRAM: подпись сервера не является base64".to_owned())
        })?;
        if signature != self.expected_signature {
            return Err(PgError::Authentication(
                "SCRAM: подпись сервера не совпала".to_owned(),
            ));
        }
        Ok(())
    }
}

fn attribute(input: &str, key: char) -> Option<&str> {
    input.split(',').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        (name.len() == 1 && name.starts_with(key)).then_some(value)
    })
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data)
        .as_ref()
        .to_vec()
}

fn sha256(data: &[u8]) -> Vec<u8> {
    digest::digest(&digest::SHA256, data).as_ref().to_vec()
}

fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> Vec<u8> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, password);
    let mut input = Vec::with_capacity(salt.len() + 4);
    input.extend_from_slice(salt);
    input.extend_from_slice(&1i32.to_be_bytes());
    let mut current = hmac::sign(&key, &input).as_ref().to_vec();
    let mut result = current.clone();
    for _ in 1..iterations {
        current = hmac::sign(&key, &current).as_ref().to_vec();
        for (slot, value) in result.iter_mut().zip(current.iter()) {
            *slot ^= value;
        }
    }
    result
}

fn generate_nonce() -> Result<String, PgError> {
    let mut hasher = RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| PgError::Authentication("SCRAM: системное время до эпохи".to_owned()))?
        .as_nanos();
    hasher.write_u128(nanos);
    hasher.write_u32(std::process::id());
    hasher.write_u64(NONCE_COUNTER.fetch_add(1, Ordering::Relaxed));
    let random = hasher.finish();
    let mut seed = Vec::with_capacity(16);
    seed.extend_from_slice(&nanos.to_le_bytes());
    seed.extend_from_slice(&random.to_le_bytes());
    Ok(BASE64.encode(sha256(&seed)).chars().take(24).collect())
}

pub(crate) fn md5(input: &[u8]) -> [u8; 16] {
    const SHIFTS: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const TABLE: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut message = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_le_bytes());

    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];

    let (chunks, _) = message.as_chunks::<64>();
    for chunk in chunks {
        let mut words = [0u32; 16];
        for (index, word) in words.iter_mut().enumerate() {
            let offset = index * 4;
            *word = u32::from_le_bytes([
                chunk[offset],
                chunk[offset + 1],
                chunk[offset + 2],
                chunk[offset + 3],
            ]);
        }
        let [mut a, mut b, mut c, mut d] = state;
        for index in 0..64 {
            let (function, word_index) = match index {
                0..=15 => ((b & c) | (!b & d), index),
                16..=31 => ((d & b) | (!d & c), (5 * index + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * index + 5) % 16),
                _ => (c ^ (b | !d), (7 * index) % 16),
            };
            let next = a
                .wrapping_add(function)
                .wrapping_add(TABLE[index])
                .wrapping_add(words[word_index]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(next.rotate_left(SHIFTS[index]));
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
    }

    let mut output = [0u8; 16];
    for (index, word) in state.iter().enumerate() {
        output[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_known_vectors() {
        assert_eq!(hex_encode(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex_encode(&md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hex_encode(&md5(b"The quick brown fox jumps over the lazy dog")),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
    }

    #[test]
    fn md5_password_matches_postgres_format() {
        let value = md5_password("postgres", "secret", [1, 2, 3, 4]);
        assert!(value.starts_with("md5"));
        assert_eq!(value.len(), 35);
    }

    #[test]
    fn scram_round_trip_with_reference_server() {
        let password = "secret";
        let (mut client, initial) = ScramClient::start(password).unwrap();
        let initial = std::str::from_utf8(&initial).unwrap();
        let nonce = attribute(initial, 'r').unwrap();

        let salt = b"0123456789abcdef";
        let server_first = format!("r={nonce}server,s={},i=4096", BASE64.encode(salt));
        let final_message = client.finish(server_first.as_bytes()).unwrap();
        let final_message = std::str::from_utf8(&final_message).unwrap();
        assert!(final_message.starts_with("c=biws,r="));
        assert!(final_message.contains(",p="));

        let salted = pbkdf2_sha256(password.as_bytes(), salt, 4096);
        let client_key = hmac_sha256(&salted, b"Client Key");
        let stored_key = sha256(&client_key);
        let client_final_without_proof = final_message
            .rsplit_once(",p=")
            .map(|(prefix, _)| prefix)
            .unwrap();
        let client_first_bare = initial.strip_prefix("n,,").unwrap();
        let auth_message =
            format!("{client_first_bare},{server_first},{client_final_without_proof}");
        let client_signature = hmac_sha256(&stored_key, auth_message.as_bytes());
        let proof = BASE64
            .decode(final_message.rsplit_once(",p=").unwrap().1)
            .unwrap();
        let recovered: Vec<u8> = proof
            .iter()
            .zip(client_signature.iter())
            .map(|(a, b)| a ^ b)
            .collect();
        assert_eq!(recovered, client_key);

        let server_key = hmac_sha256(&salted, b"Server Key");
        let signature = hmac_sha256(&server_key, auth_message.as_bytes());
        let server_final = format!("v={}", BASE64.encode(signature));
        assert!(client.verify(server_final.as_bytes()).is_ok());
    }
}
