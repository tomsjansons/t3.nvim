//! Files the daemon reads and writes: the persisted baseline and journal, the image map and
//! T3's settings.
use serde_json::Value;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::SystemTime;
use t3code_nvim_lifecycle::ActionJournal;
use t3code_nvim_signals::Baseline;

/// Write `data` to `path` atomically: a temp file in the same directory, fsynced, renamed
/// over the target. Mode 600.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let res = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Write a value as JSON, atomically.
pub fn save_json<T: serde::Serialize>(path: &Path, v: &T) -> std::io::Result<()> {
    let data = serde_json::to_vec(v).map_err(std::io::Error::other)?;
    write_atomic(path, &data)
}

/// Read JSON, or the default when the file is missing or broken (a broken one is logged).
pub fn load_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    let Ok(raw) = std::fs::read(path) else { return T::default() };
    match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(e) => {
            crate::log!("ignoring {}: {e}", path.display());
            T::default()
        }
    }
}

/// The persisted baseline and journal (empty when missing).
pub fn restore(baseline: &Path, journal: &Path) -> (Baseline, ActionJournal) {
    (load_json(baseline), load_json(journal))
}

/// The image map as the hub wants it: `by_text` entries keep only files that still exist
/// (entries left with none are dropped).
pub fn image_map(path: &Path) -> Value {
    let mut m = t3code_nvim_ops::ImageMap::new(path).load();
    if let Some(bt) = m.get_mut("by_text").and_then(|b| b.as_object_mut()) {
        bt.retain(|_, v| match v.as_array_mut() {
            Some(a) => {
                a.retain(|p| p.as_str().is_some_and(|p| Path::new(p).is_file()));
                !a.is_empty()
            }
            None => false,
        });
    }
    m
}

/// T3's settings object (`{}` when missing or broken).
pub fn settings(path: &Path) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| Value::Object(Default::default()))
}

/// A file's identity for change detection: mtime and length (`None` when missing).
pub fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}
