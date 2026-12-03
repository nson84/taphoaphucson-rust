use crate::{backup_crypto, backup_db};
use flate2::{bufread::GzDecoder, read::GzEncoder, Compression};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Cursor, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

const PREFIX_LEN: usize = 16;
const BUNDLE_MAGIC: &[u8; 8] = b"PSPACK01";
const BUNDLE_HEADER_LEN: u64 = 8 + 16 + 8 + 4;
const DATABASE_NAME: &str = "data.sqlite3";
const MAX_IMAGES: u32 = 100_000;
const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_NAME_BYTES: usize = 128;
type ResultBox<T> = Result<T, Box<dyn std::error::Error>>;

struct StagedDirectory(PathBuf);

struct PlainSnapshot(PathBuf);

impl Drop for PlainSnapshot {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Drop for StagedDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.payload());
        let _ = fs::remove_dir(&self.0);
    }
}

impl StagedDirectory {
    fn new(directory: &Path) -> io::Result<Self> {
        let path = directory.join(format!(".phuc-son-{}", Uuid::new_v4()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn payload(&self) -> PathBuf {
        self.0.join("payload")
    }
}

fn create_new(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

fn stage_error(message: &'static str) -> io::Error {
    io::Error::other(message)
}

fn valid_image_name(name: &str) -> bool {
    let Some((stem, suffix)) = name.rsplit_once('.') else {
        return false;
    };
    let stem_upper = stem.to_ascii_uppercase();
    let is_device = matches!(stem_upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem_upper.strip_prefix(prefix).is_some_and(|suffix| {
                suffix.len() == 1 && matches!(suffix.as_bytes()[0], b'1'..=b'9')
            })
        });
    name.len() <= MAX_NAME_BYTES
        && !stem.is_empty()
        && !is_device
        && stem
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        && matches!(
            suffix.to_ascii_lowercase().as_str(),
            "jpg" | "jpeg" | "png" | "webp"
        )
}

fn referenced_images(db: &Connection) -> ResultBox<BTreeSet<String>> {
    let mut stmt = db.prepare(
        "SELECT image_filename FROM products WHERE image_filename IS NOT NULL AND trim(image_filename) <> ''
         UNION
         SELECT image_filename FROM product_variants WHERE image_filename IS NOT NULL AND trim(image_filename) <> ''",
    )?;
    let mut rows = stmt.query([])?;
    let mut names = BTreeSet::new();
    let mut folded = BTreeSet::new();
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        if !valid_image_name(&name) || !folded.insert(name.to_ascii_lowercase()) {
            return Err(stage_error("Tên ảnh không an toàn hoặc trùng").into());
        }
        if names.len() >= MAX_IMAGES as usize {
            return Err(stage_error("Số lượng ảnh vượt giới hạn").into());
        }
        names.insert(name);
    }
    Ok(names)
}

fn verified_database(path: &Path, expected_schema: i64) -> ResultBox<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != expected_schema {
        return Err(stage_error("Phiên bản cơ sở dữ liệu không phù hợp").into());
    }
    backup_db::verify(&db)?;
    Ok(db)
}

fn copy_and_hash(
    mut input: impl Read,
    mut output: impl Write,
    mut remaining: u64,
) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    while remaining != 0 {
        let count = remaining.min(buf.len() as u64) as usize;
        input.read_exact(&mut buf[..count])?;
        hasher.update(&buf[..count]);
        output.write_all(&buf[..count])?;
        remaining -= count as u64;
    }
    Ok(hasher.finalize().into())
}

struct Member {
    path: PathBuf,
    name: String,
    length: u64,
    digest: [u8; 32],
}

impl Member {
    fn from_file(path: PathBuf, name: String, max: u64, remaining: &mut u64) -> io::Result<Self> {
        if !path.symlink_metadata()?.is_file() {
            return Err(stage_error("Tệp nguồn bản sao lưu không hợp lệ"));
        }
        let mut file = File::open(&path)?;
        let length = file.metadata()?.len();
        if length == 0 || length > max {
            return Err(stage_error("Kích thước tệp nguồn không hợp lệ"));
        }
        *remaining = remaining
            .checked_sub(length)
            .and_then(|remaining| remaining.checked_sub(2 + name.len() as u64 + 8 + 32))
            .ok_or_else(|| stage_error("Bản sao lưu vượt giới hạn"))?;
        let digest = copy_and_hash(&mut file, io::sink(), length)?;
        if file.read(&mut [0; 1])? != 0 {
            return Err(stage_error("Tệp nguồn đã thay đổi khi đọc"));
        }
        Ok(Self {
            path,
            name,
            length,
            digest,
        })
    }

    fn reader(self) -> io::Result<Box<dyn Read>> {
        let mut header = Vec::with_capacity(2 + self.name.len() + 8 + self.digest.len());
        header.extend_from_slice(&(self.name.len() as u16).to_be_bytes());
        header.extend_from_slice(self.name.as_bytes());
        header.extend_from_slice(&self.length.to_be_bytes());
        header.extend_from_slice(&self.digest);
        if !self.path.symlink_metadata()?.is_file() {
            return Err(stage_error("Tệp nguồn bản sao lưu không hợp lệ"));
        }
        let file = File::open(self.path)?;
        if file.metadata()?.len() != self.length {
            return Err(stage_error("Tệp nguồn đã thay đổi khi đọc"));
        }
        Ok(Box::new(Cursor::new(header).chain(file.take(self.length))))
    }
}

struct BundleReader {
    current: Box<dyn Read>,
    remaining: std::vec::IntoIter<Member>,
}

impl Read for BundleReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            let count = self.current.read(buffer)?;
            if count > 0 {
                return Ok(count);
            }
            let Some(member) = self.remaining.next() else {
                return Ok(0);
            };
            self.current = member.reader()?;
        }
    }
}

struct Profile {
    path: PathBuf,
    created_files: Vec<PathBuf>,
    retained: bool,
}

impl Profile {
    fn new(path: &Path) -> io::Result<Self> {
        fs::create_dir(path)?;
        let profile = Self {
            path: path.to_owned(),
            created_files: Vec::new(),
            retained: false,
        };
        fs::create_dir(profile.path.join("product-images"))?;
        Ok(profile)
    }

    fn write_member(
        &mut self,
        input: &mut impl Read,
        path: PathBuf,
        length: u64,
        expected: [u8; 32],
    ) -> io::Result<()> {
        let mut file = create_new(&path)?;
        self.created_files.push(path);
        if copy_and_hash(input, &mut file, length)? != expected {
            return Err(stage_error("Checksum tệp trong bản sao lưu không khớp"));
        }
        file.sync_all()
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        if !self.retained {
            for path in &self.created_files {
                let _ = fs::remove_file(path);
            }
            let _ = fs::remove_dir(self.path.join("product-images"));
            let _ = fs::remove_dir(&self.path);
        }
    }
}

fn extract_bundle(
    mut input: impl Read,
    profile: &mut Profile,
    store_id: Uuid,
    limit: u64,
    expected_schema: i64,
) -> ResultBox<()> {
    let mut marker = [0; BUNDLE_MAGIC.len()];
    input.read_exact(&mut marker)?;
    if &marker != BUNDLE_MAGIC {
        return Err(stage_error("Thiếu định dạng bản sao lưu kèm ảnh").into());
    }
    let mut store = [0; PREFIX_LEN];
    input.read_exact(&mut store)?;
    if &store != store_id.as_bytes() {
        return Err(stage_error("Bản sao lưu thuộc cửa hàng khác").into());
    }
    let mut created = [0; 8];
    input.read_exact(&mut created)?;
    let mut count = [0; 4];
    input.read_exact(&mut count)?;
    let count = u32::from_be_bytes(count);
    if !(1..=MAX_IMAGES + 1).contains(&count) {
        return Err(stage_error("Số tệp trong bản sao lưu không hợp lệ").into());
    }
    let db_path = profile.path.join(DATABASE_NAME);
    let mut expected_images = BTreeSet::new();
    for index in 0..count {
        let mut name_length = [0; 2];
        input.read_exact(&mut name_length)?;
        let name_length = u16::from_be_bytes(name_length) as usize;
        let mut name_buf = [0; MAX_NAME_BYTES];
        if name_length == 0 || name_length > name_buf.len() {
            return Err(stage_error("Tên tệp trong bản sao lưu không hợp lệ").into());
        }
        input.read_exact(&mut name_buf[..name_length])?;
        let name = std::str::from_utf8(&name_buf[..name_length])?;
        let mut length = [0; 8];
        input.read_exact(&mut length)?;
        let length = u64::from_be_bytes(length);
        let mut digest = [0; 32];
        input.read_exact(&mut digest)?;
        if length == 0 || length > limit || (index != 0 && length > MAX_IMAGE_BYTES) {
            return Err(stage_error("Kích thước tệp trong bản sao lưu không hợp lệ").into());
        }
        if index == 0 {
            if name != DATABASE_NAME {
                return Err(stage_error("Bản sao lưu thiếu cơ sở dữ liệu").into());
            }
            profile.write_member(&mut input, db_path.clone(), length, digest)?;
            expected_images = referenced_images(&verified_database(&db_path, expected_schema)?)?;
            if expected_images.len() + 1 != count as usize {
                return Err(stage_error("Danh sách ảnh không khớp cơ sở dữ liệu").into());
            }
        } else {
            if !valid_image_name(name) || !expected_images.remove(name) {
                return Err(stage_error("Ảnh thừa, trùng hoặc không an toàn").into());
            }
            profile.write_member(
                &mut input,
                profile.path.join("product-images").join(name),
                length,
                digest,
            )?;
        }
    }
    if !expected_images.is_empty() || input.read(&mut [0; 1])? != 0 {
        return Err(stage_error("Bản sao lưu thiếu ảnh hoặc có dữ liệu thừa").into());
    }
    Ok(())
}

/// Writes an authenticated database and image bundle. Use app-private scratch.
/// Product image writes must use immutable filenames (or be serialized by the caller).
pub(crate) fn create_bundle(
    db: &Connection,
    image_root: &Path,
    scratch: &Path,
    destination: &Path,
    store_id: Uuid,
    key: &[u8; 32],
    limit: u64,
    expected_schema: i64,
) -> ResultBox<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| stage_error("Thiếu thư mục sao lưu"))?;
    let snapshot_path = scratch.join(format!(".db-{}", Uuid::new_v4().simple()));
    backup_db::snapshot(db, &snapshot_path, Duration::from_secs(30))?;
    let snapshot = PlainSnapshot(snapshot_path);
    let names = referenced_images(&verified_database(&snapshot.0, expected_schema)?)?;
    let mut members = Vec::with_capacity(names.len() + 1);
    let mut remaining = limit
        .checked_sub(BUNDLE_HEADER_LEN)
        .ok_or_else(|| stage_error("Bản sao lưu vượt giới hạn"))?;
    members.push(Member::from_file(
        snapshot.0.clone(),
        DATABASE_NAME.into(),
        limit,
        &mut remaining,
    )?);
    if !names.is_empty() {
        let root = image_root.canonicalize()?;
        for name in names {
            let path = root.join(&name);
            if !path.symlink_metadata()?.is_file()
                || path.canonicalize()?.parent() != Some(root.as_path())
            {
                return Err(stage_error("Không tìm thấy ảnh an toàn trong thư mục dữ liệu").into());
            }
            members.push(Member::from_file(
                path,
                name,
                MAX_IMAGE_BYTES,
                &mut remaining,
            )?);
        }
    }
    let mut header = BUNDLE_MAGIC.to_vec();
    header.extend_from_slice(store_id.as_bytes());
    header.extend_from_slice(&chrono::Utc::now().timestamp().to_be_bytes());
    header.extend_from_slice(&(members.len() as u32).to_be_bytes());
    let reader = BundleReader {
        current: Box::new(Cursor::new(header)),
        remaining: members.into_iter(),
    };
    let archive = StagedDirectory::new(parent)?;
    {
        let mut file = create_new(&archive.payload())?;
        backup_crypto::encrypt(
            GzEncoder::new(reader, Compression::fast()),
            &mut file,
            key,
            limit,
        )?;
        file.sync_all()?;
    }
    let validation_path = scratch.join(format!(".bundle-check-{}", Uuid::new_v4().simple()));
    restore_bundle_inner(
        &archive.payload(),
        scratch,
        &validation_path,
        store_id,
        key,
        limit,
        expected_schema,
    )?;
    fs::hard_link(archive.payload(), destination)?;
    Ok(())
}

fn restore_bundle_inner(
    archive: &Path,
    scratch: &Path,
    new_stage: &Path,
    store_id: Uuid,
    key: &[u8; 32],
    limit: u64,
    expected_schema: i64,
) -> ResultBox<Profile> {
    let staging = StagedDirectory::new(scratch)?;
    {
        let mut plaintext = create_new(&staging.payload())?;
        backup_crypto::decrypt(File::open(archive)?, &mut plaintext, key, limit)?;
    }
    let mut profile = Profile::new(new_stage)?;
    let mut payload = BufReader::new(File::open(staging.payload())?);
    if payload.fill_buf()?.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = GzDecoder::new(payload);
        let mut bounded = (&mut decoder).take(limit.saturating_add(1));
        extract_bundle(&mut bounded, &mut profile, store_id, limit, expected_schema)?;
        if bounded.limit() == 0 || !decoder.into_inner().fill_buf()?.is_empty() {
            return Err(stage_error("Bản nén vượt giới hạn hoặc có dữ liệu thừa").into());
        }
    } else {
        extract_bundle(payload, &mut profile, store_id, limit, expected_schema)?;
    }
    Ok(profile)
}

/// Verifies the entire archive and restores only into a new, inactive profile.
pub(crate) fn restore_bundle(
    archive: &Path,
    scratch: &Path,
    new_stage: &Path,
    store_id: Uuid,
    key: &[u8; 32],
    limit: u64,
    expected_schema: i64,
) -> ResultBox<()> {
    restore_bundle_inner(
        archive,
        scratch,
        new_stage,
        store_id,
        key,
        limit,
        expected_schema,
    )?
    .retained = true;
    Ok(())
}

/// Creates a database-only archive. The scratch directory must be controlled by the app.
#[cfg(test)]
pub(crate) fn create(
    db: &Connection,
    scratch: &Path,
    destination: &Path,
    store_id: Uuid,
    key: &[u8; 32],
    limit: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let parent = destination
        .parent()
        .ok_or_else(|| stage_error("Thiếu thư mục sao lưu"))?;
    let snapshot_path = scratch.join(format!(".db-{}", Uuid::new_v4().simple()));
    backup_db::snapshot(db, &snapshot_path, Duration::from_secs(30))?;
    let snapshot = PlainSnapshot(snapshot_path);
    let encoded = StagedDirectory::new(parent)?;
    {
        let mut file = create_new(&encoded.payload())?;
        let input = Cursor::new(store_id.as_bytes()).chain(File::open(&snapshot.0)?);
        backup_crypto::encrypt(input, &mut file, key, limit)?;
        file.sync_all()?;
    }
    backup_crypto::decrypt(File::open(encoded.payload())?, io::sink(), key, limit)?;
    fs::hard_link(encoded.payload(), destination)?;
    Ok(())
}

#[cfg(test)]
struct DatabasePayload<'a> {
    expected_store: &'a [u8; PREFIX_LEN],
    checked: usize,
    database: File,
}

#[cfg(test)]
impl Write for DatabasePayload<'_> {
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        let input_len = bytes.len();
        let remaining = PREFIX_LEN - self.checked;
        let header_count = remaining.min(bytes.len());
        if bytes[..header_count] != self.expected_store[self.checked..self.checked + header_count] {
            return Err(stage_error("Bản sao lưu thuộc cửa hàng khác"));
        }
        self.checked += header_count;
        bytes = &bytes[header_count..];
        self.database.write_all(bytes)?;
        Ok(input_len)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.database.flush()
    }
}

/// Restores to a separate staged path with no replacement of an existing database.
#[cfg(test)]
pub(crate) fn restore(
    archive: &Path,
    destination: &Path,
    store_id: Uuid,
    key: &[u8; 32],
    limit: u64,
    expected_schema: i64,
) -> Result<(), Box<dyn std::error::Error>> {
    let parent = destination
        .parent()
        .ok_or_else(|| stage_error("Thiếu thư mục phục hồi"))?;
    let path = StagedDirectory::new(parent)?;
    {
        let mut payload = DatabasePayload {
            expected_store: store_id.as_bytes(),
            checked: 0,
            database: create_new(&path.payload())?,
        };
        let size = backup_crypto::decrypt(File::open(archive)?, &mut payload, key, limit)?;
        if size <= PREFIX_LEN as u64 {
            return Err(stage_error("Bản sao lưu thiếu cơ sở dữ liệu").into());
        }
        payload.database.sync_all()?;
    }
    {
        let db = Connection::open_with_flags(path.payload(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != expected_schema {
            return Err(stage_error("Phiên bản cơ sở dữ liệu không phù hợp").into());
        }
        backup_db::verify(&db)?;
    }
    fs::hard_link(path.payload(), destination)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [42; 32];
    const LIMIT: u64 = 4 * 1024 * 1024;

    fn setup_bundle() -> (PathBuf, Connection) {
        let directory =
            std::env::temp_dir().join(format!("pst-assets-{}", Uuid::new_v4().simple()));
        fs::create_dir(&directory).unwrap();
        fs::create_dir(directory.join("images")).unwrap();
        fs::write(directory.join("images/product-1.png"), b"fixture product").unwrap();
        fs::write(directory.join("images/variant-1.webp"), b"fixture variant").unwrap();
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO products (id,name,barcode,cost_price,sell_price,image_filename,created_at,updated_at)
             VALUES (1,'Hàng thử','01',0,50000,'product-1.png','2026-01-01','2026-01-01');
             INSERT INTO product_variants (id,product_id,name,image_filename)
             VALUES (2,1,'Đỏ','variant-1.webp');",
        )
        .unwrap();
        (directory, db)
    }

    fn clear_source_images(path: &Path) {
        for image in ["product-1.png", "variant-1.webp"] {
            let _ = fs::remove_file(path.join("images").join(image));
        }
        fs::remove_dir(path.join("images")).unwrap();
    }

    #[test]
    fn image_bundle_restores_exact_referenced_assets_and_requires_new_stage() {
        let (directory, db) = setup_bundle();
        let image_root = directory.join("images");
        let archive = directory.join("fixture.backup");
        let store = Uuid::new_v4();
        create_bundle(
            &db,
            &image_root,
            &directory,
            &archive,
            store,
            &KEY,
            LIMIT,
            3,
        )
        .unwrap();
        assert!(create_bundle(
            &db,
            &image_root,
            &directory,
            &archive,
            store,
            &KEY,
            LIMIT,
            3
        )
        .is_err());
        let stage = directory.join("restored");
        assert!(
            restore_bundle(&archive, &directory, &stage, Uuid::new_v4(), &KEY, LIMIT, 3).is_err()
        );
        assert!(restore_bundle(&archive, &directory, &stage, store, &[33; 32], LIMIT, 3).is_err());
        assert!(restore_bundle(&archive, &directory, &stage, store, &KEY, LIMIT, 99).is_err());
        assert!(!stage.exists());
        clear_source_images(&directory);
        restore_bundle(&archive, &directory, &stage, store, &KEY, LIMIT, 3).unwrap();
        assert!(restore_bundle(&archive, &directory, &stage, store, &KEY, LIMIT, 3).is_err());
        assert_eq!(
            fs::read(stage.join("product-images/product-1.png")).unwrap(),
            b"fixture product"
        );
        assert_eq!(
            fs::read(stage.join("product-images/variant-1.webp")).unwrap(),
            b"fixture variant"
        );
        let restored = verified_database(&stage.join(DATABASE_NAME), 3).unwrap();
        assert_eq!(referenced_images(&restored).unwrap().len(), 2);
        drop(restored);
        assert_eq!(directory.read_dir().unwrap().count(), 2);
        for path in [
            stage.join(DATABASE_NAME),
            stage.join("product-images/product-1.png"),
            stage.join("product-images/variant-1.webp"),
            archive,
        ] {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(stage.join("product-images")).unwrap();
        fs::remove_dir(stage).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn rejects_missing_or_unsafe_images_without_creating_an_archive() {
        let (directory, db) = setup_bundle();
        let image_root = directory.join("images");
        let archive = directory.join("fixture.backup");
        let store = Uuid::new_v4();
        fs::remove_file(image_root.join("variant-1.webp")).unwrap();
        assert!(create_bundle(
            &db,
            &image_root,
            &directory,
            &archive,
            store,
            &KEY,
            LIMIT,
            3
        )
        .is_err());
        for name in [
            "../outside.png",
            "C:\\file.jpg",
            "NUL.webp",
            "COM1.jpg",
            "PRODUCT-1.PNG",
        ] {
            db.execute("UPDATE product_variants SET image_filename=?1", [name])
                .unwrap();
            assert!(create_bundle(
                &db,
                &image_root,
                &directory,
                &archive,
                store,
                &KEY,
                LIMIT,
                3
            )
            .is_err());
        }
        assert!(!archive.exists());
        assert_eq!(directory.read_dir().unwrap().count(), 1);
        clear_source_images(&directory);
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn authenticated_archive_with_bad_inner_image_hash_is_rejected() {
        let (directory, db) = setup_bundle();
        let archive = directory.join("fixture.backup");
        let store = Uuid::new_v4();
        create_bundle(
            &db,
            &directory.join("images"),
            &directory,
            &archive,
            store,
            &KEY,
            LIMIT,
            3,
        )
        .unwrap();
        let mut payload = Vec::new();
        backup_crypto::decrypt(File::open(&archive).unwrap(), &mut payload, &KEY, LIMIT).unwrap();
        assert!(payload.starts_with(&[0x1f, 0x8b]));
        let mut decoded = Vec::new();
        GzDecoder::new(payload.as_slice())
            .read_to_end(&mut decoded)
            .unwrap();
        let stage = directory.join("restored");
        let small_limit = decoded.len() as u64 - 1;
        assert!((payload.len() as u64) < small_limit);
        assert!(restore_bundle(&archive, &directory, &stage, store, &KEY, small_limit, 3).is_err());
        assert!(!stage.exists());
        payload.push(0);
        let trailing = directory.join("trailing.backup");
        backup_crypto::encrypt(
            payload.as_slice(),
            File::create(&trailing).unwrap(),
            &KEY,
            LIMIT,
        )
        .unwrap();
        assert!(restore_bundle(&trailing, &directory, &stage, store, &KEY, LIMIT, 3).is_err());
        assert!(!stage.exists());
        fs::remove_file(trailing).unwrap();
        let legacy = directory.join("legacy.backup");
        backup_crypto::encrypt(
            decoded.as_slice(),
            File::create(&legacy).unwrap(),
            &KEY,
            LIMIT,
        )
        .unwrap();
        let legacy_stage = directory.join("old");
        drop(
            restore_bundle_inner(&legacy, &directory, &legacy_stage, store, &KEY, LIMIT, 3)
                .unwrap(),
        );
        assert!(!legacy_stage.exists());
        fs::remove_file(legacy).unwrap();
        let mut payload = decoded;
        // Alter the last member's bytes but leave its SHA-256 unchanged, then reseal the outer AEAD.
        *payload.last_mut().unwrap() ^= 1;
        let bad = directory.join("bad.backup");
        backup_crypto::encrypt(payload.as_slice(), File::create(&bad).unwrap(), &KEY, LIMIT)
            .unwrap();
        assert!(restore_bundle(&bad, &directory, &stage, store, &KEY, LIMIT, 3).is_err());
        assert!(!stage.exists());
        assert_eq!(directory.read_dir().unwrap().count(), 3);
        clear_source_images(&directory);
        fs::remove_file(archive).unwrap();
        fs::remove_file(bad).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn encrypted_snapshot_round_trip_isolated_and_versioned() {
        let directory = std::env::temp_dir().join(format!("pst-{}", Uuid::new_v4().simple()));
        fs::create_dir(&directory).unwrap();
        let archive = directory.join("fixture.backup");
        let restored = directory.join("restore.sqlite3");
        let mut source = Connection::open_in_memory().unwrap();
        crate::migrate(&mut source).unwrap();
        source.execute(
            "INSERT INTO customers (id,name,created_at,updated_at) VALUES (9,'Khách thử','2026-01-01','2026-01-01')",
            [],
        ).unwrap();
        let store = Uuid::new_v4();
        let key = [42; 32];
        let limit = 4 * 1024 * 1024;
        create(&source, &directory, &archive, store, &key, limit).unwrap();
        let raw = fs::read(&archive).unwrap();
        assert!(!raw.windows(15).any(|window| window == b"SQLite format 3"));
        assert!(restore(&archive, &restored, store, &[9; 32], limit, 3).is_err());
        assert!(restore(&archive, &restored, Uuid::new_v4(), &key, limit, 3).is_err());
        assert!(restore(&archive, &restored, store, &key, limit, 99).is_err());
        assert!(!restored.exists());
        restore(&archive, &restored, store, &key, limit, 3).unwrap();
        assert!(restore(&archive, &restored, store, &key, limit, 3).is_err());
        let db = Connection::open_with_flags(&restored, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let name: String = db
            .query_row("SELECT name FROM customers WHERE id=9", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(name, "Khách thử");
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
        drop(db);
        fs::remove_file(archive).unwrap();
        fs::remove_file(restored).unwrap();
        fs::remove_dir(directory).unwrap();
    }
}
