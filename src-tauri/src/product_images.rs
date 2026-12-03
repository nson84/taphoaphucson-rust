use crate::preview_ipc::{shop_now, PreviewState};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Connection, OptionalExtension};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use tauri::State;
use uuid::Uuid;

pub(crate) struct ImageRoot(pub PathBuf);
const MAX_IMAGE: usize = 5 * 1024 * 1024;

struct Target {
    product_id: i64,
    variant_id: Option<i64>,
}

impl Target {
    fn parse(product_id: String, variant_id: Option<String>) -> Result<Self, String> {
        let parse = |value: String| {
            value
                .parse::<i64>()
                .ok()
                .filter(|id| *id > 0)
                .ok_or_else(missing)
        };
        Ok(Self {
            product_id: parse(product_id)?,
            variant_id: variant_id.map(parse).transpose()?,
        })
    }

    fn filename(&self, db: &Connection) -> Result<Option<String>, String> {
        let result = match self.variant_id {
            Some(id) => db
                .query_row(
                    "SELECT image_filename FROM product_variants WHERE product_id=?1 AND id=?2",
                    params![self.product_id, id],
                    |row| row.get(0),
                )
                .optional(),
            None => db
                .query_row(
                    "SELECT image_filename FROM products WHERE id=?1",
                    [self.product_id],
                    |row| row.get(0),
                )
                .optional(),
        };
        result.map_err(|_| failed())?.ok_or_else(missing)
    }

    fn set_filename(&self, db: &Connection, filename: Option<&str>) -> Result<(), String> {
        let time = shop_now().format("%Y-%m-%dT%H:%M:%S").to_string();
        let result = match self.variant_id {
            Some(id) => db.execute(
                "UPDATE product_variants SET image_filename=?1 WHERE product_id=?2 AND id=?3",
                params![filename, self.product_id, id],
            ),
            None => db.execute(
                "UPDATE products SET image_filename=?1, updated_at=?2 WHERE id=?3",
                params![filename, time, self.product_id],
            ),
        };
        if result.map_err(|_| failed())? == 1 {
            Ok(())
        } else {
            Err(missing())
        }
    }
}

fn missing() -> String {
    "Không tìm thấy hàng hóa hoặc biến thể".into()
}
fn failed() -> String {
    "Không thể xử lý ảnh hàng hóa".into()
}

fn image_kind(bytes: &[u8]) -> Result<(&'static str, &'static str), String> {
    if bytes.starts_with(b"\xFF\xD8\xFF") {
        Ok(("jpg", "image/jpeg"))
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Ok(("png", "image/png"))
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Ok(("webp", "image/webp"))
    } else {
        Err("Chỉ chấp nhận ảnh JPG, PNG hoặc WebP".into())
    }
}

fn safe_filename(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && stem
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "jpg" | "jpeg" | "png" | "webp"
        )
}

fn open_image(root: &Path, name: &str) -> Result<Vec<u8>, String> {
    if !safe_filename(name) {
        return Err(failed());
    }
    let root = root.canonicalize().map_err(|_| failed())?;
    let path = root.join(name).canonicalize().map_err(|_| failed())?;
    if path.parent() != Some(root.as_path()) {
        return Err(failed());
    }
    let file = fs::File::open(path).map_err(|_| failed())?;
    if !file.metadata().map_err(|_| failed())?.is_file() {
        return Err(failed());
    }
    let mut bytes = Vec::new();
    file.take((MAX_IMAGE + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| failed())?;
    if bytes.len() > MAX_IMAGE {
        return Err("Ảnh tối đa 5MB".into());
    }
    Ok(bytes)
}

fn save_image(db: &Connection, root: &Path, target: Target, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX_IMAGE {
        return Err("Ảnh tối đa 5MB".into());
    }
    let (extension, _) = image_kind(bytes)?;
    target.filename(db)?;
    fs::create_dir_all(root).map_err(|_| failed())?;
    let name = format!("asset-{}.{extension}", Uuid::new_v4());
    let path = root.join(&name);
    // A new immutable file is published through the database only after it is complete.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|_| failed())?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| failed());
    drop(file);
    let result = written.and_then(|()| target.set_filename(db, Some(&name)));
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

#[tauri::command]
pub(crate) async fn preview_product_image(
    state: State<'_, PreviewState>,
    root: State<'_, ImageRoot>,
    token: String,
    product_id: String,
    variant_id: Option<String>,
) -> Result<String, String> {
    let target = Target::parse(product_id, variant_id)?;
    state.with_session(&token, |db| {
        let name = target
            .filename(db)?
            .ok_or_else(|| "Hàng hóa chưa có ảnh".to_string())?;
        let bytes = open_image(&root.0, &name)?;
        let (_, mime) = image_kind(&bytes)?;
        Ok(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
    })
}

#[tauri::command]
pub(crate) async fn preview_save_product_image(
    state: State<'_, PreviewState>,
    root: State<'_, ImageRoot>,
    token: String,
    product_id: String,
    variant_id: Option<String>,
    content: String,
) -> Result<(), String> {
    let target = Target::parse(product_id, variant_id)?;
    state.with_session(&token, |db| {
        if content.len() > MAX_IMAGE.div_ceil(3) * 4 {
            return Err("Ảnh tối đa 5MB".into());
        }
        let bytes = STANDARD.decode(content).map_err(|_| failed())?;
        save_image(db, &root.0, target, &bytes)
    })
}

#[tauri::command]
pub(crate) async fn preview_delete_product_image(
    state: State<'_, PreviewState>,
    token: String,
    product_id: String,
    variant_id: Option<String>,
) -> Result<(), String> {
    let target = Target::parse(product_id, variant_id)?;
    state.with_session(&token, |db| target.set_filename(db, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn image_type_and_path_are_both_restricted() {
        assert_eq!(image_kind(b"\x89PNG\r\n\x1a\n").unwrap().1, "image/png");
        assert!(image_kind(b"<svg></svg>").is_err());
        for bad in [
            "../1.png",
            "x\\1.png",
            "e:1.png",
            ".png",
            "image.svg",
            "a.png:stream",
        ] {
            assert!(!safe_filename(bad), "{bad}");
        }
        assert!(safe_filename("31-v15.webp"));
    }
}
