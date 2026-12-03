use crate::{preview_ipc::PreviewState, product_read};
use phuc_son_domain::barcode::is_valid_gtin;
use serde_json::Value;
use std::{
    collections::HashMap,
    io::Read,
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use tauri::State;

const SOURCES: [(&str, &str); 3] = [
    ("Open Food Facts", "world.openfoodfacts.org"),
    ("Open Beauty Facts", "world.openbeautyfacts.org"),
    ("Open Products Facts", "world.openproductsfacts.org"),
];
const MAX_RESPONSE: u64 = 64 * 1024;
const MAX_CACHED_CODES: usize = 256;
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const MISS_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, serde::Serialize)]
pub(crate) struct Suggestion {
    code: String,
    found: bool,
    name: Option<String>,
    brands: Option<String>,
    quantity: Option<String>,
    source: Option<String>,
    message: Option<String>,
}

#[derive(Default)]
struct LookupCache(Mutex<HashMap<String, (Instant, Option<Suggestion>)>>);

impl LookupCache {
    fn lookup(&self, code: &str, fetch: impl FnOnce() -> Option<Suggestion>) -> Option<Suggestion> {
        if let Ok(entries) = self.0.lock() {
            if let Some((expires, hit)) = entries.get(code) {
                if Instant::now() < *expires {
                    return hit.clone();
                }
            }
        }
        let hit = fetch();
        if let Ok(mut entries) = self.0.lock() {
            let now = Instant::now();
            entries.retain(|_, (expires, _)| *expires > now);
            if entries.len() >= MAX_CACHED_CODES {
                if let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, (expires, _))| *expires)
                    .map(|(key, _)| key.clone())
                {
                    entries.remove(&oldest);
                }
            }
            let ttl = if hit.is_some() { CACHE_TTL } else { MISS_TTL };
            entries.insert(code.to_owned(), (now + ttl, hit.clone()));
        }
        hit
    }
}

fn parse(code: &str, source: &str, bytes: &[u8]) -> Option<Suggestion> {
    let root: Value = serde_json::from_slice(bytes).ok()?;
    let status = &root["status"];
    if status.as_u64() != Some(1) && status.as_str() != Some("1") {
        return None;
    }
    let product = &root["product"];
    let first = |fields: &[&str]| {
        fields
            .iter()
            .filter_map(|field| product[*field].as_str())
            .map(str::trim)
            .find(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let name = first(&["product_name_vi", "product_name", "product_name_en"])?;
    Some(Suggestion {
        code: code.to_owned(),
        found: true,
        name: Some(name),
        brands: first(&["brands"]),
        quantity: first(&["quantity"]),
        source: Some(source.to_owned()),
        message: None,
    })
}

fn fetch(host: &str, code: &str) -> Option<Vec<u8>> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let mut command = Command::new(
            std::path::PathBuf::from(root)
                .join("System32")
                .join("curl.exe"),
        );
        command.creation_flags(0x08000000);
        command
    };
    #[cfg(not(windows))]
    let mut command = Command::new("curl");
    let url = format!("https://{host}/api/v2/product/{code}.json?fields=code,product_name,product_name_vi,product_name_en,brands,quantity");
    let mut child = command
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--proto",
            "=https",
            "--connect-timeout",
            "5",
            "--max-time",
            "8",
            "--max-filesize",
            "65536",
            "--user-agent",
            "TaphoaPhucSon/1.0 (https://github.com/nson84/taphoaphucson)",
            "--url",
            &url,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut response = Vec::new();
    let read = child
        .stdout
        .take()
        .map(|stream| stream.take(MAX_RESPONSE + 1).read_to_end(&mut response));
    if !read.is_some_and(|result| result.is_ok_and(|size| size as u64 <= MAX_RESPONSE)) {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    child.wait().ok()?.success().then_some(response)
}

fn suggest(
    barcode: &str,
    alternate: &[String],
    cache: &LookupCache,
    mut lookup: impl FnMut(&str, &str) -> Option<Vec<u8>>,
) -> Suggestion {
    let mut codes = Vec::new();
    for code in std::iter::once(barcode).chain(alternate.iter().map(String::as_str)) {
        if code.bytes().all(|byte| byte.is_ascii_digit())
            && is_valid_gtin(Some(code))
            && !codes.contains(&code)
        {
            codes.push(code);
        }
    }
    for code in &codes {
        if let Some(hit) = cache.lookup(code, || {
            SOURCES.into_iter().find_map(|(source, host)| {
                lookup(host, code).and_then(|bytes| parse(code, source, &bytes))
            })
        }) {
            return hit;
        }
    }
    let message = if codes.is_empty() {
        "Mã nội bộ / mã ảo, không tra được trên web. Hãy quét mã vạch thật trên bao bì."
    } else {
        "Mã hợp lệ nhưng chưa tìm thấy tên trên Open Facts."
    };
    Suggestion {
        code: codes.first().copied().unwrap_or(barcode).to_owned(),
        found: false,
        name: None,
        brands: None,
        quantity: None,
        source: None,
        message: Some(message.into()),
    }
}

#[tauri::command]
pub(crate) async fn preview_product_name_suggestion(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
) -> Result<Suggestion, String> {
    let (barcode, alternates) = state.with_session(&token, |db| {
        let id = id
            .parse()
            .map_err(|_| "Mã hàng hóa không hợp lệ".to_string())?;
        let product = product_read::get(db, id)
            .map_err(|_| "Không thể đọc hàng hóa".to_string())?
            .ok_or_else(|| "Không tìm thấy hàng hóa".to_string())?;
        Ok((product.barcode, product.barcodes))
    })?;
    static CACHE: OnceLock<LookupCache> = OnceLock::new();
    tauri::async_runtime::spawn_blocking(move || {
        suggest(
            &barcode,
            &alternates,
            CACHE.get_or_init(LookupCache::default),
            fetch,
        )
    })
    .await
    .map_err(|_| "Không thể tra tên hàng".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn skips_internal_codes_and_prefers_vietnamese_from_a_valid_alternate() {
        let cache = LookupCache::default();
        let ignored = suggest("INTERNAL", &[], &cache, |_, _| {
            panic!("internal code must stay local")
        });
        assert!(!ignored.found);
        let result = suggest(
            "INTERNAL",
            &["036000291452".into()],
            &cache,
            |host, code| {
                assert_eq!(code, "036000291452");
                (host == "world.openbeautyfacts.org").then(|| r#"{"status":1,"product":{"product_name_vi":" Tên Việt ","product_name":"Fallback","quantity":"50 g"}}"#.as_bytes().to_vec())
            },
        );
        assert_eq!(result.name.as_deref(), Some("Tên Việt"));
        assert_eq!(result.source.as_deref(), Some("Open Beauty Facts"));
        let repeat = suggest("036000291452", &[], &cache, |_, _| {
            panic!("repeat should use cache")
        });
        assert_eq!(repeat.name, result.name);
        assert!(!suggest("3017620422003", &[], &cache, |_, _| None).found);
        assert!(
            !suggest("3017620422003", &[], &cache, |_, _| panic!(
                "repeat miss should use cache"
            ))
            .found
        );
    }
}
