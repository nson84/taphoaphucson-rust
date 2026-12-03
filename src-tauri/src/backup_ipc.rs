use crate::{
    backup_archive, backup_crypto, backup_key, backup_r2, preview_ipc::PreviewState, MIGRATIONS,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime},
};
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

const MAX_BUNDLE: u64 = 2 * 1024 * 1024 * 1024;
const STARTUP_DELAY: Duration = Duration::from_secs(30);
const BACKUP_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
const STARTUP_RECENT: Duration = Duration::from_secs(5 * 60);
const CLOUD_RETRY: Duration = Duration::from_secs(5 * 60);

#[derive(Default)]
pub(crate) struct ExitBackup {
    pub(crate) requested: AtomicBool,
}

#[tauri::command]
pub(crate) async fn preview_export_recovery_code(
    state: State<'_, PreviewState>,
    paths: State<'_, BackupPaths>,
    token: String,
    pin: String,
) -> Result<String, String> {
    let pin = zeroize::Zeroizing::new(pin);
    let store = state.with_verified_pin(&token, &pin, |db| store_id(db, false))?;
    let code = backup_key::export_code(&paths.root.join("backup-key.dpapi"), store)
        .map_err(|error| error.to_string())?;
    Ok(code.as_str().to_owned())
}

#[derive(Clone)]
pub(crate) struct BackupPaths {
    database: PathBuf,
    root: PathBuf,
    operation: Arc<Mutex<()>>,
    cloud_operation: Arc<Mutex<Option<String>>>,
}

impl BackupPaths {
    pub(crate) fn new(database: PathBuf, root: PathBuf) -> Self {
        Self {
            database,
            root,
            operation: Arc::new(Mutex::new(())),
            cloud_operation: Arc::new(Mutex::new(None)),
        }
    }

    fn folder(&self) -> PathBuf {
        self.root.join("backups")
    }

    pub(crate) fn start_schedule(&self) {
        let paths = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(STARTUP_DELAY);
            loop {
                match paths.scheduled_backup(true) {
                    Ok(true) => break,
                    Ok(false) => (),
                    Err(error) => paths.log_error(Err(error)),
                }
                std::thread::sleep(STARTUP_DELAY);
            }
            let mut next_backup = Instant::now() + BACKUP_INTERVAL;
            loop {
                if Instant::now() >= next_backup {
                    next_backup = Instant::now() + BACKUP_INTERVAL;
                    paths.log_error(paths.scheduled_backup(false).map(|_| ()));
                }
                paths.log_error(paths.sync_cloud(None));
                std::thread::sleep(
                    CLOUD_RETRY.min(next_backup.saturating_duration_since(Instant::now())),
                );
            }
        });
    }

    fn log_error(&self, result: Result<(), String>) {
        if let Err(error) = result {
            use std::io::Write;
            if let Ok(mut log) = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.root.join("backup-errors.log"))
            {
                let _ = writeln!(log, "{} {error}", crate::preview_ipc::shop_now());
            }
        }
    }

    fn scheduled_backup(&self, startup: bool) -> Result<bool, String> {
        if !has_account(self)? {
            return Ok(false);
        }
        if !startup || !recent_archive(&self.folder(), SystemTime::now())? {
            make_backup(self)?;
        }
        Ok(true)
    }

    fn sync_cloud(&self, filename: Option<&str>) -> Result<(), String> {
        let mut last_attempt = self
            .cloud_operation
            .try_lock()
            .map_err(|_| "Đang gửi bản sao lưu khác lên R2. Hãy thử lại.".to_string())?;
        let Some(config) = backup_r2::Config::load(&self.root)? else {
            return if filename.is_some() {
                Err("Đã sao lưu trên máy. Cần cấu hình R2 để gửi bản sao lưu.".into())
            } else {
                Ok(())
            };
        };
        let folder = self.folder();
        if filename.is_none()
            && !has_archive(&folder).or_else(|err| {
                if !folder.exists() {
                    Ok(false)
                } else {
                    Err(err)
                }
            })?
        {
            return Ok(());
        }
        let mut db = Connection::open_with_flags(&self.database, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| "Không thể đọc định danh để đồng bộ R2".to_string())?;
        db.busy_timeout(Duration::from_secs(5))
            .map_err(|error| error.to_string())?;
        let store = store_id(&mut db, false)?;
        drop(db);
        let name = if let Some(name) = filename {
            name.to_owned()
        } else {
            let entries =
                fs::read_dir(&folder).map_err(|_| "Không thể đọc thư mục sao lưu".to_string())?;
            let mut pending = Vec::new();
            for entry in entries {
                let entry = entry.map_err(|_| "Không thể đọc thư mục sao lưu".to_string())?;
                if let Ok(name) = entry.file_name().into_string() {
                    if backup_filename(&name) && !config.synced(&self.root, store, &name) {
                        pending.push(name);
                    }
                }
            }
            let Some(name) = next_pending(&pending, last_attempt.as_deref()) else {
                return Ok(());
            };
            // Advance even after failure so another pending archive gets a turn.
            *last_attempt = Some(name.to_owned());
            name.to_owned()
        };
        let archive = folder.join(name);
        if !fs::symlink_metadata(&archive)
            .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_BUNDLE)
        {
            return Err("File chờ đồng bộ R2 không hợp lệ".into());
        }
        let key = backup_key::load(&self.root.join("backup-key.dpapi"))
            .map_err(|error| error.to_string())?;
        let file =
            fs::File::open(&archive).map_err(|_| "Không thể mở file chờ đồng bộ R2".to_string())?;
        backup_crypto::decrypt(file, std::io::sink(), key.as_bytes(), MAX_BUNDLE)
            .map_err(|_| "Không thể xác thực file chờ đồng bộ R2".to_string())?;
        config.sync(&self.root, &archive, store)
    }
}

fn next_pending<'a>(pending: &'a [String], last_attempt: Option<&str>) -> Option<&'a str> {
    let names = pending.iter().map(String::as_str);
    match last_attempt {
        Some(last) => names
            .clone()
            .filter(|name| *name > last)
            .min()
            .or_else(|| names.min()),
        None => names.min(),
    }
}

fn has_account(paths: &BackupPaths) -> Result<bool, String> {
    let db = Connection::open_with_flags(&paths.database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "Không thể kiểm tra dữ liệu để sao lưu".to_string())?;
    db.busy_timeout(Duration::from_secs(5))
        .map_err(|error| error.to_string())?;
    db.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |row| row.get(0))
        .map_err(|_| "Không thể kiểm tra tài khoản để sao lưu".to_string())
}

fn recent_archive(folder: &Path, now: SystemTime) -> Result<bool, String> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err("Không thể đọc thư mục sao lưu".into()),
    };
    for entry in entries.flatten() {
        if !backup_filename(&entry.file_name().to_string_lossy()) {
            continue;
        }
        if fs::symlink_metadata(entry.path()).ok().is_some_and(|meta| {
            meta.is_file()
                && meta
                    .modified()
                    .ok()
                    .and_then(|time| now.duration_since(time).ok())
                    .is_some_and(|age| age < STARTUP_RECENT)
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[tauri::command]
pub(crate) async fn preview_exit(
    app: AppHandle,
    paths: State<'_, BackupPaths>,
    backup: Option<bool>,
) -> Result<(), String> {
    let exit = app.state::<ExitBackup>();
    if !exit.requested.swap(false, Ordering::AcqRel) {
        return Err("Chưa có yêu cầu đóng ứng dụng".into());
    }
    let Some(backup) = backup else {
        return Ok(());
    };
    let paths = paths.inner().clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let guard = paths
            .operation
            .try_lock()
            .map_err(|_| "Đang có tác vụ sao lưu. Hãy thử lại.".to_string())?;
        if backup && has_account(&paths)? {
            let output = make_backup_locked(&paths)?;
            drop(guard);
            paths.sync_cloud(Some(&output.filename))?;
        }
        Ok::<_, String>(())
    })
    .await
    .map_err(|_| "Không thể chạy tác vụ sao lưu".to_string())
    .and_then(|result| result);
    if result.is_ok() {
        app.exit(0);
    } else {
        exit.requested.store(true, Ordering::Release);
    }
    result
}

#[tauri::command]
pub(crate) fn preview_r2_configured(
    state: State<'_, PreviewState>,
    paths: State<'_, BackupPaths>,
    token: String,
) -> Result<bool, String> {
    state.with_session(&token, |_| Ok(()))?;
    Ok(backup_r2::Config::load(&paths.root)?.is_some())
}

#[tauri::command]
pub(crate) async fn preview_save_r2(
    state: State<'_, PreviewState>,
    paths: State<'_, BackupPaths>,
    token: String,
    pin: String,
    credentials: backup_r2::Credentials,
) -> Result<(), String> {
    let pin = zeroize::Zeroizing::new(pin);
    state.with_verified_pin(&token, &pin, |_| Ok(()))?;
    let _guard = paths
        .cloud_operation
        .try_lock()
        .map_err(|_| "Đang gửi bản sao lưu lên R2. Hãy thử lại.".to_string())?;
    backup_r2::Config::save(&paths.root, credentials)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackupOutput {
    folder: String,
    filename: String,
    cloud_error: Option<String>,
}

fn store_id(db: &mut Connection, may_create: bool) -> Result<Uuid, String> {
    const READ: &str =
        "SELECT setting_value FROM shop_settings WHERE setting_key = 'backup_store_uuid'";
    if let Some(id) = db
        .query_row(READ, [], |row| row.get::<_, String>(0))
        .optional()
        .map_err(|_| "Không thể đọc định danh sao lưu".to_string())?
    {
        return Uuid::parse_str(&id).map_err(|_| "Định danh cửa hàng không hợp lệ".into());
    }
    if !may_create {
        return Err("Thiếu định danh cửa hàng cho bản sao lưu hiện có".into());
    }
    let id = Uuid::new_v4();
    db.execute(
        "INSERT INTO shop_settings (setting_key, setting_value) VALUES ('backup_store_uuid', ?1)
         ON CONFLICT(setting_key) DO NOTHING",
        [id.to_string()],
    )
    .map_err(|_| "Không thể lưu định danh sao lưu".to_string())?;
    store_id(db, false)
}

fn has_archive(folder: &Path) -> Result<bool, String> {
    let entries = fs::read_dir(folder).map_err(|_| "Không thể đọc thư mục sao lưu".to_string())?;
    for entry in entries {
        let entry = entry.map_err(|_| "Không thể đọc thư mục sao lưu".to_string())?;
        if entry.file_name().to_string_lossy().ends_with(".psbak") {
            return Ok(true);
        }
    }
    Ok(false)
}

fn backup_filename(name: &str) -> bool {
    name.strip_prefix("phuc-son-")
        .and_then(|name| name.strip_suffix(".psbak"))
        .is_some_and(|stem| {
            !stem.is_empty()
                && stem.len() <= 80
                && stem
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        })
}

#[tauri::command]
pub(crate) fn preview_first_restore_folder(
    state: State<'_, PreviewState>,
    paths: State<'_, BackupPaths>,
) -> Result<String, String> {
    state.require_empty_profile()?;
    let folder = paths.folder();
    fs::create_dir_all(&folder).map_err(|_| "Không thể tạo thư mục sao lưu".to_string())?;
    Ok(folder.to_string_lossy().into_owned())
}

#[tauri::command]
pub(crate) async fn preview_first_restore(
    state: State<'_, PreviewState>,
    paths: State<'_, BackupPaths>,
    filename: String,
    recovery_code: String,
    r2_credentials: Option<backup_r2::Credentials>,
) -> Result<String, String> {
    let recovery_code = zeroize::Zeroizing::new(recovery_code);
    state.require_empty_profile()?;
    let (store, key) = backup_key::decode_code(recovery_code).map_err(|error| error.to_string())?;
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let profile = if let Some(credentials) = r2_credentials {
            stage_cloud_restore(
                &paths,
                &filename,
                store,
                &key,
                Some(credentials.into_config()?),
            )?
        } else {
            stage_restore(&paths, &filename, store, &key)?
        };
        backup_key::store_new(&Path::new(&profile).join("backup-key.dpapi"), &key)
            .map_err(|error| error.to_string())?;
        Ok(profile)
    })
    .await
    .map_err(|_| "Không thể chạy tác vụ phục hồi".to_string())?
}

#[tauri::command]
pub(crate) async fn preview_activate_first_restore(
    state: State<'_, PreviewState>,
    paths: State<'_, BackupPaths>,
    id: String,
) -> Result<(), String> {
    let _guard = paths
        .operation
        .try_lock()
        .map_err(|_| "Đang có tác vụ sao lưu hoặc phục hồi".to_string())?;
    state.activate_empty_profile(|| {
        crate::restore_profile::activate(&paths.root, &id)
            .map_err(|_| "Không thể kích hoạt hồ sơ phục hồi".to_string())
    })
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackupListEntry {
    filename: String,
    r2_status: &'static str,
}

#[tauri::command]
pub(crate) fn preview_list_backups(
    state: State<'_, PreviewState>,
    paths: State<'_, BackupPaths>,
    token: String,
) -> Result<Vec<BackupListEntry>, String> {
    state.with_session(&token, |db| {
        let entries = match fs::read_dir(paths.folder()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err("Không thể đọc thư mục sao lưu".into()),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| "Không thể đọc thư mục sao lưu".to_string())?;
            if entry
                .file_type()
                .map_err(|_| "Không thể đọc file sao lưu".to_string())?
                .is_file()
            {
                if let Ok(name) = entry.file_name().into_string() {
                    if backup_filename(&name) {
                        names.push(name);
                    }
                }
            }
        }
        names.sort_unstable_by(|a, b| b.cmp(a));
        let config = backup_r2::Config::load(&paths.root);
        let store = store_id(db, false).ok();
        Ok(names
            .into_iter()
            .map(|filename| {
                let r2_status = match (&config, store) {
                    (Ok(Some(config)), Some(store))
                        if config.synced(&paths.root, store, &filename) =>
                    {
                        "verified"
                    }
                    (Ok(Some(_)), Some(_)) => "pending",
                    (Ok(None), _) => "unconfigured",
                    _ => "unavailable",
                };
                BackupListEntry {
                    filename,
                    r2_status,
                }
            })
            .collect())
    })
}

#[tauri::command]
pub(crate) async fn preview_stage_restore(
    state: State<'_, PreviewState>,
    paths: State<'_, BackupPaths>,
    token: String,
    filename: String,
    recovery_code: Option<String>,
    from_r2: Option<bool>,
) -> Result<String, String> {
    let recovery_code = recovery_code.map(zeroize::Zeroizing::new);
    let credentials = state.with_session(&token, |db| match recovery_code {
        Some(code) => backup_key::decode_code(code).map_err(|error| error.to_string()),
        None => {
            let store = store_id(db, false)?;
            let key = backup_key::load(&paths.root.join("backup-key.dpapi"))
                .map_err(|error| error.to_string())?;
            Ok((store, key))
        }
    })?;
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        if from_r2.unwrap_or(false) {
            stage_cloud_restore(&paths, &filename, credentials.0, &credentials.1, None)
        } else {
            stage_restore(&paths, &filename, credentials.0, &credentials.1)
        }
    })
    .await
    .map_err(|_| "Không thể chạy tác vụ phục hồi".to_string())?
}

fn stage_restore(
    paths: &BackupPaths,
    filename: &str,
    store: Uuid,
    key: &backup_key::RecoveryKey,
) -> Result<String, String> {
    if !backup_filename(filename) {
        return Err("Tên bản sao lưu không hợp lệ".into());
    }
    let _guard = paths
        .operation
        .try_lock()
        .map_err(|_| "Đang có tác vụ sao lưu hoặc phục hồi".to_string())?;
    let folder = paths
        .folder()
        .canonicalize()
        .map_err(|_| "Không tìm thấy thư mục sao lưu".to_string())?;
    let archive = folder.join(filename);
    if !archive
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
        || archive
            .canonicalize()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .as_deref()
            != Some(&folder)
    {
        return Err("Không tìm thấy file sao lưu hợp lệ".into());
    }
    restore_archive(paths, &archive, store, key)
}

fn stage_cloud_restore(
    paths: &BackupPaths,
    filename: &str,
    store: Uuid,
    key: &backup_key::RecoveryKey,
    config: Option<backup_r2::Config>,
) -> Result<String, String> {
    if !backup_filename(filename) {
        return Err("Tên bản sao lưu không hợp lệ".into());
    }
    let _operation = paths
        .operation
        .try_lock()
        .map_err(|_| "Đang có tác vụ sao lưu hoặc phục hồi".to_string())?;
    let cloud = paths
        .cloud_operation
        .try_lock()
        .map_err(|_| "Đang có tác vụ R2. Hãy thử lại.".to_string())?;
    let config = match config {
        Some(config) => config,
        None => backup_r2::Config::load(&paths.root)?.ok_or("Chưa cấu hình R2")?,
    };
    let scratch = paths.root.join("backup-work");
    fs::create_dir_all(&scratch).map_err(|_| "Không thể tạo thư mục phục hồi".to_string())?;
    let archive = scratch.join(format!("r2-{}.part", Uuid::new_v4().simple()));
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&archive)
        .map_err(|_| "Không thể tạo file tải tạm".to_string())?;
    let download = config.download(store, filename, file, MAX_BUNDLE);
    drop(cloud);
    let result = download.and_then(|()| restore_archive(paths, &archive, store, key));
    let cleanup = fs::remove_file(&archive);
    if cleanup.is_err() {
        paths.log_error(Err("Không thể dọn bản tải R2 tạm đã mã hóa".into()));
    }
    result
}

fn restore_archive(
    paths: &BackupPaths,
    archive: &Path,
    store: Uuid,
    key: &backup_key::RecoveryKey,
) -> Result<String, String> {
    let scratch = paths.root.join("backup-work");
    let profile = paths
        .root
        .join(format!("restore-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&scratch).map_err(|_| "Không thể tạo thư mục phục hồi".to_string())?;
    backup_archive::restore_bundle(
        archive,
        &scratch,
        &profile,
        store,
        key.as_bytes(),
        MAX_BUNDLE,
        MIGRATIONS.len() as i64,
    )
    .map_err(|error| error.to_string())?;
    Ok(profile.to_string_lossy().into_owned())
}

#[tauri::command]
pub(crate) fn preview_backup_folder(
    state: State<'_, PreviewState>,
    paths: State<'_, BackupPaths>,
    token: String,
) -> Result<String, String> {
    state.with_session(&token, |_| {
        Ok(paths.folder().to_string_lossy().into_owned())
    })
}

#[tauri::command]
pub(crate) async fn preview_make_backup(
    state: State<'_, PreviewState>,
    paths: State<'_, BackupPaths>,
    token: String,
) -> Result<BackupOutput, String> {
    state.with_session(&token, |_| Ok(()))?;
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut output = make_backup(&paths)?;
        output.cloud_error = paths.sync_cloud(Some(&output.filename)).err();
        Ok(output)
    })
    .await
    .map_err(|_| "Không thể chạy tác vụ sao lưu".to_string())?
}

fn make_backup(paths: &BackupPaths) -> Result<BackupOutput, String> {
    let _guard = paths
        .operation
        .try_lock()
        .map_err(|_| "Đang có tác vụ sao lưu".to_string())?;
    make_backup_locked(paths)
}

fn make_backup_locked(paths: &BackupPaths) -> Result<BackupOutput, String> {
    let folder = paths.folder();
    let scratch = paths.root.join("backup-work");
    for dir in [&folder, &scratch] {
        fs::create_dir_all(dir).map_err(|_| "Không thể tạo thư mục sao lưu".to_string())?;
    }
    let key_path = paths.root.join("backup-key.dpapi");
    let existing = has_archive(&folder)?;
    let has_key = key_path
        .try_exists()
        .map_err(|_| "Không thể kiểm tra file khóa".to_string())?;
    let mut db = Connection::open_with_flags(&paths.database, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|_| "Không thể mở dữ liệu để sao lưu".to_string())?;
    db.busy_timeout(Duration::from_secs(5))
        .map_err(|_| "Cơ sở dữ liệu đang bận".to_string())?;
    let id = store_id(&mut db, !existing && !has_key)?;
    let key = if has_key || existing {
        backup_key::load(&key_path)
    } else {
        backup_key::create(&key_path)
    }
    .map_err(|error| error.to_string())?;
    let time = crate::preview_ipc::shop_now().format("%Y%m%d-%H%M%S");
    let filename = format!("phuc-son-{time}-{}.psbak", Uuid::new_v4().simple());
    let image_root = paths.root.join("product-images");
    backup_archive::create_bundle(
        &db,
        &image_root,
        &scratch,
        &folder.join(&filename),
        id,
        key.as_bytes(),
        MAX_BUNDLE,
        MIGRATIONS.len() as i64,
    )
    .map_err(|error| error.to_string())?;
    Ok(BackupOutput {
        folder: folder.to_string_lossy().into_owned(),
        filename,
        cloud_error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_r2_uploads_advance_past_a_failure_and_wrap_for_retry() {
        let pending =
            ["phuc-son-c.psbak", "phuc-son-a.psbak", "phuc-son-b.psbak"].map(String::from);
        let first = next_pending(&pending, None).unwrap();
        assert_eq!(first, "phuc-son-a.psbak");
        let second = next_pending(&pending, Some(first)).unwrap();
        assert_eq!(second, "phuc-son-b.psbak");
        let third = next_pending(&pending, Some(second)).unwrap();
        assert_eq!(third, "phuc-son-c.psbak");
        assert_eq!(next_pending(&pending, Some(third)), Some(first));
        assert_eq!(next_pending(&[], Some(third)), None);
    }

    #[test]
    fn scheduled_backups_skip_empty_profiles_and_recent_startup_backups() {
        let root = std::env::temp_dir().join(format!("ps-schedule-{}", Uuid::new_v4().simple()));
        fs::create_dir(&root).unwrap();
        let paths = BackupPaths::new(root.join("fixture.db"), root.clone());
        let mut db = Connection::open(&paths.database).unwrap();
        crate::migrate(&mut db).unwrap();
        assert!(!paths.scheduled_backup(true).unwrap());
        assert!(!paths.folder().exists());
        db.execute(
            "INSERT INTO users (username,password_hash,created_at) VALUES ('fixture','test-hash','2026-01-01')",
            [],
        ).unwrap();
        assert!(paths.scheduled_backup(true).unwrap());
        assert!(paths.scheduled_backup(true).unwrap());
        assert_eq!(fs::read_dir(paths.folder()).unwrap().count(), 1);
        paths.scheduled_backup(false).unwrap();
        assert_eq!(fs::read_dir(paths.folder()).unwrap().count(), 2);
        drop(db);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn store_identity_is_stable_and_a_missing_existing_id_is_not_recreated() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        assert!(store_id(&mut db, false).is_err());
        let first = store_id(&mut db, true).unwrap();
        assert_eq!(store_id(&mut db, false).unwrap(), first);
        assert_eq!(store_id(&mut db, true).unwrap(), first);
    }

    #[test]
    fn app_backup_uses_dpapi_and_stages_without_switching_the_live_database() {
        let root = std::env::temp_dir().join(format!("ps-{}", Uuid::new_v4().simple()));
        fs::create_dir(&root).unwrap();
        let live_path = root.join("fixture.db");
        let mut live = Connection::open(&live_path).unwrap();
        crate::migrate(&mut live).unwrap();
        live.execute(
            "INSERT INTO customers (id, name, created_at, updated_at)
             VALUES (4, 'Khách thử', '2026-01-01', '2026-01-01')",
            [],
        )
        .unwrap();
        let paths = BackupPaths::new(live_path.clone(), root.clone());
        let backup = make_backup(&paths).unwrap();
        live.execute("UPDATE customers SET name='Tên sau sao lưu' WHERE id=4", [])
            .unwrap();
        let store = store_id(&mut live, false).unwrap();
        let key_path = root.join("backup-key.dpapi");
        let code = backup_key::export_code(&key_path, store).unwrap();
        let (code_store, key) =
            backup_key::decode_code(zeroize::Zeroizing::new(code.as_str().to_owned())).unwrap();
        fs::remove_file(&key_path).unwrap();
        assert!(stage_restore(&paths, "../fixture.psbak", code_store, &key).is_err());
        assert_eq!(
            stage_cloud_restore(&paths, "../fixture.psbak", code_store, &key, None).unwrap_err(),
            "Tên bản sao lưu không hợp lệ"
        );
        assert_eq!(
            stage_cloud_restore(&paths, &backup.filename, code_store, &key, None).unwrap_err(),
            "Chưa cấu hình R2"
        );
        assert!(fs::read_dir(paths.root.join("backup-work"))
            .unwrap()
            .next()
            .is_none());
        let stage =
            PathBuf::from(stage_restore(&paths, &backup.filename, code_store, &key).unwrap());
        assert!(!key_path.exists());
        let staged = Connection::open_with_flags(
            stage.join("data.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let name = |db: &Connection| {
            db.query_row("SELECT name FROM customers WHERE id=4", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
        };
        assert_eq!(name(&staged), "Khách thử");
        assert_eq!(name(&live), "Tên sau sao lưu");
        drop(staged);
        drop(live);
        fs::remove_file(stage.join("data.sqlite3")).unwrap();
        fs::remove_dir(stage.join("product-images")).unwrap();
        fs::remove_dir(stage).unwrap();
        fs::remove_file(live_path).unwrap();
        fs::remove_file(paths.folder().join(backup.filename)).unwrap();
        fs::remove_dir(paths.folder()).unwrap();
        fs::remove_dir(root.join("backup-work")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
