use aes_gcm::aead::{rand_core::RngCore, OsRng};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    slice,
};
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    },
};
use zeroize::{Zeroize, Zeroizing};

const KEY_MAGIC: &[u8; 8] = b"PSKEY001";
const KEY_SIZE: usize = 32;
const PAYLOAD_SIZE: usize = KEY_MAGIC.len() + KEY_SIZE + 32;
const MAX_BLOB_SIZE: u64 = 8192;
const CODE_VERSION: &str = "PSRK1";
const ENCODED_KEY_SIZE: usize = 43;
const CHECKSUM_SIZE: usize = 16;
const CODE_SIZE: usize = CODE_VERSION.len() + 32 + ENCODED_KEY_SIZE + CHECKSUM_SIZE + 3;

/// Intentionally does not implement Debug or Serialize.
pub(crate) struct RecoveryKey(Zeroizing<[u8; KEY_SIZE]>);

impl RecoveryKey {
    pub(crate) fn as_bytes(&self) -> &[u8; KEY_SIZE] {
        &self.0
    }
}

/// A plaintext secret for explicit offline export only. No Debug or Serialize.
pub(crate) struct RecoveryCode(Zeroizing<String>);

impl RecoveryCode {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug)]
pub(crate) enum KeyError {
    Io(io::Error),
    InvalidFile,
    InvalidCode,
    StoreMismatch,
    Dpapi(io::Error),
    Random,
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Io(_) => "Không thể đọc hoặc ghi file khóa khôi phục",
            Self::InvalidFile => "File khóa khôi phục không hợp lệ",
            Self::InvalidCode => "Mã khôi phục không hợp lệ",
            Self::StoreMismatch => "Mã khôi phục thuộc cửa hàng khác",
            Self::Dpapi(_) => "Windows không thể bảo vệ hoặc mở khóa khôi phục",
            Self::Random => "Không thể tạo khóa khôi phục ngẫu nhiên",
        })
    }
}

impl std::error::Error for KeyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) | Self::Dpapi(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for KeyError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

struct LocalBlob {
    raw: CRYPT_INTEGER_BLOB,
    plaintext: bool,
}

impl LocalBlob {
    fn empty(plaintext: bool) -> Self {
        Self {
            raw: CRYPT_INTEGER_BLOB {
                cbData: 0,
                pbData: null_mut(),
            },
            plaintext,
        }
    }

    fn as_bytes(&self) -> Result<&[u8], KeyError> {
        if self.raw.pbData.is_null() || self.raw.cbData == 0 {
            return Err(KeyError::InvalidFile);
        }
        // SAFETY: an allocated DPAPI output remains owned by this LocalBlob.
        Ok(unsafe { slice::from_raw_parts(self.raw.pbData, self.raw.cbData as usize) })
    }
}

impl Drop for LocalBlob {
    fn drop(&mut self) {
        if !self.raw.pbData.is_null() {
            // SAFETY: the DPAPI APIs return LocalFree allocations and provide their length.
            unsafe {
                if self.plaintext && self.raw.cbData != 0 {
                    slice::from_raw_parts_mut(self.raw.pbData, self.raw.cbData as usize).zeroize();
                }
                LocalFree(self.raw.pbData.cast());
            }
        }
    }
}

fn protect(key: &RecoveryKey) -> Result<LocalBlob, KeyError> {
    let mut payload = Zeroizing::new([0u8; PAYLOAD_SIZE]);
    let key_end = KEY_MAGIC.len() + KEY_SIZE;
    payload[..KEY_MAGIC.len()].copy_from_slice(KEY_MAGIC);
    payload[KEY_MAGIC.len()..key_end].copy_from_slice(key.as_bytes());
    payload[key_end..].copy_from_slice(&Sha256::digest(key.as_bytes()));
    protect_blob(payload.as_mut_slice())
}

fn protect_blob(payload: &mut [u8]) -> Result<LocalBlob, KeyError> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(payload.len()).map_err(|_| KeyError::InvalidFile)?,
        pbData: payload.as_mut_ptr(),
    };
    let mut output = LocalBlob::empty(false);
    // SAFETY: input/output are live blobs; optional arguments are null as documented.
    let ok = unsafe {
        CryptProtectData(
            &input,
            null(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output.raw,
        )
    };
    if ok == 0 {
        return Err(KeyError::Dpapi(io::Error::last_os_error()));
    }
    Ok(output)
}

fn unprotect_blob(input_bytes: &mut [u8]) -> Result<LocalBlob, KeyError> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input_bytes.len()).map_err(|_| KeyError::InvalidFile)?,
        pbData: input_bytes.as_mut_ptr(),
    };
    let mut output = LocalBlob::empty(true);
    // SAFETY: input/output are live blobs; optional arguments are null as documented.
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            null_mut(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output.raw,
        )
    };
    if ok == 0 {
        return Err(KeyError::Dpapi(io::Error::last_os_error()));
    }
    Ok(output)
}

pub(crate) fn protect_configuration(payload: &mut [u8]) -> Result<Vec<u8>, KeyError> {
    Ok(protect_blob(payload)?.as_bytes()?.to_vec())
}

pub(crate) fn unprotect_configuration(payload: &mut [u8]) -> Result<Zeroizing<Vec<u8>>, KeyError> {
    Ok(Zeroizing::new(
        unprotect_blob(payload)?.as_bytes()?.to_vec(),
    ))
}

fn unprotect(input_bytes: &mut [u8]) -> Result<RecoveryKey, KeyError> {
    let output = unprotect_blob(input_bytes)?;
    let plaintext = output.as_bytes()?;
    if plaintext.len() != PAYLOAD_SIZE || !plaintext.starts_with(KEY_MAGIC) {
        return Err(KeyError::InvalidFile);
    }
    let key_end = KEY_MAGIC.len() + KEY_SIZE;
    let digest = Sha256::digest(&plaintext[KEY_MAGIC.len()..key_end]);
    if plaintext[key_end..] != digest[..] {
        return Err(KeyError::InvalidFile);
    }
    let mut key = RecoveryKey(Zeroizing::new([0u8; KEY_SIZE]));
    key.0.copy_from_slice(&plaintext[KEY_MAGIC.len()..key_end]);
    Ok(key)
}

struct TemporaryFile(PathBuf);

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Explicit first-time creation only. Place the key in the app's user-private
/// local data directory, separate from the archives. Never call on load failure.
pub(crate) fn create(path: &Path) -> Result<RecoveryKey, KeyError> {
    require_new_file(path)?;
    let mut key = RecoveryKey(Zeroizing::new([0u8; KEY_SIZE]));
    OsRng
        .try_fill_bytes(key.0.as_mut())
        .map_err(|_| KeyError::Random)?;
    store_new(path, &key)?;
    Ok(key)
}

fn require_new_file(path: &Path) -> Result<(), KeyError> {
    match path.symlink_metadata() {
        Ok(_) => Err(io::Error::from(io::ErrorKind::AlreadyExists).into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn store_new(path: &Path, key: &RecoveryKey) -> Result<(), KeyError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or(KeyError::InvalidFile)?;
    let blob = protect(key)?;
    let ciphertext = blob.as_bytes()?;
    if ciphertext.len() as u64 > MAX_BLOB_SIZE {
        return Err(KeyError::InvalidFile);
    }
    let temp_path = parent.join(format!(".recovery-key-{}.part", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)?;
    let temp = TemporaryFile(temp_path);
    let write_result = file.write_all(ciphertext).and_then(|()| file.sync_all());
    drop(file);
    write_result?;
    // The same-volume hard link atomically publishes without replacing a concurrent key.
    fs::hard_link(&temp.0, path)?;
    Ok(())
}

/// Loads an existing key. Missing, unreadable and damaged files are errors.
pub(crate) fn load(path: &Path) -> Result<RecoveryKey, KeyError> {
    if !path.symlink_metadata()?.is_file() {
        return Err(KeyError::InvalidFile);
    }
    let mut ciphertext = Vec::new();
    File::open(path)?
        .take(MAX_BLOB_SIZE + 1)
        .read_to_end(&mut ciphertext)?;
    if ciphertext.is_empty() || ciphertext.len() as u64 > MAX_BLOB_SIZE {
        return Err(KeyError::InvalidFile);
    }
    unprotect(&mut ciphertext)
}

fn checksum(store_id: Uuid, key: &RecoveryKey) -> Zeroizing<[u8; CHECKSUM_SIZE]> {
    // A typo check, not authentication. Archive AEAD verifies the key on restore.
    let mut hasher = Sha256::new();
    hasher.update(b"Phuc Son portable recovery key PSRK1");
    hasher.update(store_id.as_bytes());
    hasher.update(key.as_bytes());
    let mut digest = hasher.finalize();
    let hex = b"0123456789abcdef";
    let mut output = Zeroizing::new([0; CHECKSUM_SIZE]);
    for (input, pair) in digest.iter().zip(output.chunks_exact_mut(2)) {
        pair[0] = hex[(input >> 4) as usize];
        pair[1] = hex[(input & 0xf) as usize];
    }
    let digest_bytes: &mut [u8] = digest.as_mut();
    digest_bytes.zeroize();
    output
}

/// Returns a portable recovery code. The caller must treat it as plaintext key
/// material and keep it separate from any backup archive.
pub(crate) fn export_code(path: &Path, store_id: Uuid) -> Result<RecoveryCode, KeyError> {
    if store_id.is_nil() {
        return Err(KeyError::InvalidCode);
    }
    let key = load(path)?;
    let mut encoded = Zeroizing::new([0; ENCODED_KEY_SIZE]);
    URL_SAFE_NO_PAD
        .encode_slice(key.as_bytes(), encoded.as_mut())
        .map_err(|_| KeyError::InvalidCode)?;
    let checksum = checksum(store_id, &key);
    let mut code = Zeroizing::new(String::with_capacity(CODE_SIZE));
    code.push_str(CODE_VERSION);
    code.push('.');
    code.push_str(&store_id.simple().to_string());
    code.push('.');
    code.push_str(std::str::from_utf8(encoded.as_ref()).map_err(|_| KeyError::InvalidCode)?);
    code.push('.');
    code.push_str(std::str::from_utf8(checksum.as_ref()).map_err(|_| KeyError::InvalidCode)?);
    Ok(RecoveryCode(code))
}

/// Imports into a new DPAPI file. The expected ID comes from trusted profile
/// metadata. The caller should pass ownership of the entire secret input.
#[cfg(test)]
pub(crate) fn import_code(
    path: &Path,
    expected_store: Uuid,
    input: Zeroizing<String>,
) -> Result<(), KeyError> {
    require_new_file(path)?;
    let (store_id, key) = decode_code(input)?;
    if store_id != expected_store {
        return Err(KeyError::StoreMismatch);
    }
    store_new(path, &key)
}

pub(crate) fn decode_code(input: Zeroizing<String>) -> Result<(Uuid, RecoveryKey), KeyError> {
    if input.len() > CODE_SIZE + 16 {
        return Err(KeyError::InvalidCode);
    }
    let code = input.trim_ascii();
    if code.len() != CODE_SIZE {
        return Err(KeyError::InvalidCode);
    }
    let mut parts = code.split('.');
    let (Some(version), Some(store), Some(encoded), Some(supplied_checksum), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(KeyError::InvalidCode);
    };
    if version != CODE_VERSION
        || store.len() != 32
        || encoded.len() != ENCODED_KEY_SIZE
        || supplied_checksum.len() != CHECKSUM_SIZE
    {
        return Err(KeyError::InvalidCode);
    }
    let store_id = Uuid::parse_str(store).map_err(|_| KeyError::InvalidCode)?;
    if store_id.is_nil() {
        return Err(KeyError::InvalidCode);
    }
    let mut key = RecoveryKey(Zeroizing::new([0u8; KEY_SIZE]));
    let len = URL_SAFE_NO_PAD
        .decode_slice(encoded, key.0.as_mut())
        .map_err(|_| KeyError::InvalidCode)?;
    if len != KEY_SIZE || supplied_checksum.as_bytes() != checksum(store_id, &key).as_ref() {
        return Err(KeyError::InvalidCode);
    }
    Ok((store_id, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!("phuc-son-key-{}", Uuid::new_v4()));
            fs::create_dir(&directory).unwrap();
            Self(directory)
        }

        fn path(&self) -> PathBuf {
            self.0.join("fixture.dpapi")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.path());
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn dpapi_key_roundtrips_and_existing_key_is_preserved() {
        let fixture = Fixture::new();
        let path = fixture.path();
        let key = create(&path).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert!(!bytes
            .windows(KEY_SIZE)
            .any(|window| window == key.as_bytes()));
        assert!(load(&path).unwrap().as_bytes() == key.as_bytes());
        assert!(
            matches!(create(&path), Err(KeyError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists)
        );
        assert!(bytes == fs::read(&path).unwrap());
        assert_eq!(fixture.0.read_dir().unwrap().count(), 1);
    }

    #[test]
    fn missing_corrupt_and_oversized_files_do_not_regenerate_keys() {
        let fixture = Fixture::new();
        let path = fixture.path();
        assert!(
            matches!(load(&path), Err(KeyError::Io(error)) if error.kind() == io::ErrorKind::NotFound)
        );
        assert!(!path.exists());
        fs::write(&path, b"damaged fixture").unwrap();
        assert!(load(&path).is_err());
        assert!(create(&path).is_err());
        assert!(fs::read(&path).unwrap() == b"damaged fixture");
        fs::write(&path, vec![0; MAX_BLOB_SIZE as usize + 1]).unwrap();
        assert!(matches!(load(&path), Err(KeyError::InvalidFile)));
    }

    #[test]
    fn portable_code_round_trips_into_new_dpapi_file_only() {
        let source = Fixture::new();
        let target = Fixture::new();
        let store = Uuid::new_v4();
        let key = create(&source.path()).unwrap();
        let code = export_code(&source.path(), store).unwrap();
        assert_eq!(code.as_str().len(), CODE_SIZE);
        import_code(
            &target.path(),
            store,
            Zeroizing::new(code.as_str().to_owned()),
        )
        .unwrap();
        assert!(load(&target.path()).unwrap().as_bytes() == key.as_bytes());
        let original = fs::read(target.path()).unwrap();
        assert!(matches!(
            import_code(&target.path(), store, Zeroizing::new(code.as_str().to_owned())),
            Err(KeyError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists
        ));
        assert!(fs::read(target.path()).unwrap() == original);
        assert_eq!(target.0.read_dir().unwrap().count(), 1);
    }

    #[test]
    fn portable_code_rejects_wrong_store_checksum_and_length_without_writing() {
        let source = Fixture::new();
        let target = Fixture::new();
        let store = Uuid::new_v4();
        create(&source.path()).unwrap();
        let code = export_code(&source.path(), store).unwrap();
        assert!(matches!(
            import_code(
                &target.path(),
                Uuid::new_v4(),
                Zeroizing::new(code.as_str().to_owned())
            ),
            Err(KeyError::StoreMismatch)
        ));
        let mut invalid = Zeroizing::new(code.as_str().to_owned());
        let last = invalid.pop().unwrap();
        invalid.push(if last == '0' { '1' } else { '0' });
        assert!(matches!(
            import_code(&target.path(), store, invalid),
            Err(KeyError::InvalidCode)
        ));
        let mut short = Zeroizing::new(code.as_str().to_owned());
        short.pop();
        assert!(matches!(
            import_code(&target.path(), store, short),
            Err(KeyError::InvalidCode)
        ));
        assert!(matches!(
            import_code(
                &target.path(),
                store,
                Zeroizing::new("x".repeat(CODE_SIZE + 17))
            ),
            Err(KeyError::InvalidCode)
        ));
        assert_eq!(target.0.read_dir().unwrap().count(), 0);
    }
}
