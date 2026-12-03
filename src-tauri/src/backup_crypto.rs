use aes_gcm::{
    aead::{rand_core::RngCore, AeadInPlace, KeyInit, OsRng},
    Aes256Gcm, Nonce, Tag,
};
use hkdf::Hkdf;
use sha2::Sha256;
use std::io::{self, Read, Write};
use zeroize::Zeroizing;

const MAGIC: [u8; 8] = *b"PSBAK001";
const HEADER_SIZE: usize = MAGIC.len() + 32;
const CHUNK_SIZE: usize = 64 * 1024;
const TAG_SIZE: usize = 16;
const MAX_RECORDS: u64 = 1 << 24;

#[derive(Debug)]
pub(crate) enum CodecError {
    Io(io::Error),
    Format,
    Authentication,
    Limit,
    Random,
}

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Io(_) => "Không thể đọc hoặc ghi bản sao lưu",
            Self::Format => "Định dạng bản sao lưu không hợp lệ",
            Self::Authentication => "Không xác thực được bản sao lưu",
            Self::Limit => "Bản sao lưu vượt giới hạn",
            Self::Random => "Không tạo được dữ liệu ngẫu nhiên để mã hóa",
        })
    }
}

impl std::error::Error for CodecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for CodecError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn file_cipher(recovery_key: &[u8; 32], header: &[u8; HEADER_SIZE]) -> Aes256Gcm {
    // Independent random salt derives a unique subkey for each export.
    let kdf = Hkdf::<Sha256>::new(Some(&header[MAGIC.len()..]), recovery_key);
    let mut key = Zeroizing::new([0u8; 32]);
    kdf.expand(b"Phuc Son backup AES-256-GCM v1", key.as_mut())
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    Aes256Gcm::new((&*key).into())
}

fn record_context(
    header: &[u8; HEADER_SIZE],
    index: u64,
    length: [u8; 4],
) -> ([u8; 12], [u8; HEADER_SIZE + 12]) {
    let index = index.to_be_bytes();
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(&index);
    let mut aad = [0u8; HEADER_SIZE + 12];
    aad[..HEADER_SIZE].copy_from_slice(header);
    aad[HEADER_SIZE..HEADER_SIZE + 8].copy_from_slice(&index);
    aad[HEADER_SIZE + 8..].copy_from_slice(&length);
    (nonce, aad)
}

fn read_chunk(input: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut length = 0;
    while length < buffer.len() {
        match input.read(&mut buffer[length..]) {
            Ok(0) => break,
            Ok(read) => length += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(length)
}

fn checked_size(total: u64, length: usize, max: u64) -> Result<u64, CodecError> {
    total
        .checked_add(length as u64)
        .filter(|&sum| sum <= max)
        .ok_or(CodecError::Limit)
}

/// Streams data into a staged archive, starting with magic and a random salt.
/// Each record is a big-endian plaintext length, ciphertext and a 16-byte tag.
/// An authenticated zero-length record marks EOF.
pub(crate) fn encrypt(
    mut input: impl Read,
    mut output: impl Write,
    recovery_key: &[u8; 32],
    max_plaintext: u64,
) -> Result<u64, CodecError> {
    let mut header = [0u8; HEADER_SIZE];
    header[..MAGIC.len()].copy_from_slice(&MAGIC);
    OsRng
        .try_fill_bytes(&mut header[MAGIC.len()..])
        .map_err(|_| CodecError::Random)?;
    let cipher = file_cipher(recovery_key, &header);
    output.write_all(&header)?;

    let mut buffer = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
    let mut total = 0;
    for index in 0..MAX_RECORDS {
        let size = read_chunk(&mut input, buffer.as_mut_slice())?;
        total = checked_size(total, size, max_plaintext)?;
        let length = (size as u32).to_be_bytes();
        let (nonce, aad) = record_context(&header, index, length);
        let chunk = &mut buffer[..size];
        let tag = cipher
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), &aad, chunk)
            .map_err(|_| CodecError::Authentication)?;
        output.write_all(&length)?;
        output.write_all(chunk)?;
        output.write_all(&tag)?;
        if size == 0 {
            return Ok(total);
        }
    }
    Err(CodecError::Limit)
}

/// Writes verified chunks only. The caller must keep output private and discard
/// it on any error, including an invalid final record or trailing bytes.
pub(crate) fn decrypt(
    mut input: impl Read,
    mut output: impl Write,
    recovery_key: &[u8; 32],
    max_plaintext: u64,
) -> Result<u64, CodecError> {
    let mut header = [0u8; HEADER_SIZE];
    input.read_exact(&mut header)?;
    if header[..MAGIC.len()] != MAGIC {
        return Err(CodecError::Format);
    }
    let cipher = file_cipher(recovery_key, &header);
    let mut buffer = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
    let mut total = 0;
    for index in 0..MAX_RECORDS {
        let mut length = [0u8; 4];
        input.read_exact(&mut length)?;
        let size = u32::from_be_bytes(length) as usize;
        if size > CHUNK_SIZE {
            return Err(CodecError::Format);
        }
        total = checked_size(total, size, max_plaintext)?;
        let chunk = &mut buffer[..size];
        input.read_exact(chunk)?;
        let mut tag = [0u8; TAG_SIZE];
        input.read_exact(&mut tag)?;
        let (nonce, aad) = record_context(&header, index, length);
        cipher
            .decrypt_in_place_detached(
                Nonce::from_slice(&nonce),
                &aad,
                chunk,
                Tag::from_slice(&tag),
            )
            .map_err(|_| CodecError::Authentication)?;
        if size == 0 {
            if read_chunk(&mut input, &mut [0u8; 1])? == 0 {
                return Ok(total);
            }
            return Err(CodecError::Format);
        }
        output.write_all(chunk)?;
    }
    Err(CodecError::Limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEY: [u8; 32] = [0xa5; 32];
    const LIMIT: u64 = 1024 * 1024;

    fn archive(data: &[u8]) -> Vec<u8> {
        let mut result = Vec::new();
        assert_eq!(
            encrypt(data, &mut result, &TEST_KEY, LIMIT).unwrap(),
            data.len() as u64
        );
        result
    }

    #[test]
    fn roundtrip_empty_and_multiple_records_with_independent_salts() {
        let large: Vec<u8> = (0..CHUNK_SIZE * 2 + 37)
            .map(|index| (index % 251) as u8)
            .collect();
        for fixture in [&[][..], large.as_slice()] {
            let encrypted = archive(fixture);
            assert_ne!(
                &encrypted[MAGIC.len()..HEADER_SIZE],
                &archive(fixture)[MAGIC.len()..HEADER_SIZE]
            );
            let mut decrypted = Vec::new();
            assert_eq!(
                decrypt(encrypted.as_slice(), &mut decrypted, &TEST_KEY, LIMIT).unwrap(),
                fixture.len() as u64
            );
            assert_eq!(decrypted, fixture);
        }
    }

    #[test]
    fn rejects_altered_header_data_order_and_wrong_key() {
        let encrypted = archive(&vec![0xb7; CHUNK_SIZE + 2]);
        let verify = |archive: &[u8], key| decrypt(archive, io::sink(), key, LIMIT);
        assert!(matches!(
            verify(&encrypted, &[0u8; 32]),
            Err(CodecError::Authentication)
        ));
        for index in [MAGIC.len(), HEADER_SIZE + 4, encrypted.len() - 1] {
            let mut modified = encrypted.clone();
            modified[index] ^= 1;
            assert!(matches!(
                verify(&modified, &TEST_KEY),
                Err(CodecError::Authentication)
            ));
        }
        let split = HEADER_SIZE + 4 + CHUNK_SIZE + TAG_SIZE;
        let next = split + 4 + 2 + TAG_SIZE;
        let reordered = [
            &encrypted[..HEADER_SIZE],
            &encrypted[split..next],
            &encrypted[HEADER_SIZE..split],
            &encrypted[next..],
        ]
        .concat();
        assert!(matches!(
            verify(&reordered, &TEST_KEY),
            Err(CodecError::Authentication)
        ));
    }

    #[test]
    fn rejects_truncation_appended_data_and_excess_sizes() {
        let encrypted = archive(b"synthetic");
        let decode = |input: &[u8], max| decrypt(input, io::sink(), &TEST_KEY, max);
        assert!(decode(&encrypted[..encrypted.len() - 20], LIMIT).is_err());
        assert!(decode(&encrypted[..encrypted.len() - 1], LIMIT).is_err());
        let appended = [encrypted.as_slice(), b"extra"].concat();
        assert!(matches!(decode(&appended, LIMIT), Err(CodecError::Format)));
        assert!(matches!(decode(&encrypted, 2), Err(CodecError::Limit)));
        assert!(matches!(
            encrypt(&b"synthetic"[..], io::sink(), &TEST_KEY, 2),
            Err(CodecError::Limit)
        ));
        let mut too_large = encrypted;
        too_large[HEADER_SIZE..HEADER_SIZE + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(decode(&too_large, LIMIT), Err(CodecError::Format)));
    }
}
