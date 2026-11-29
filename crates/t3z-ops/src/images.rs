//! The image map: which local files went with what t3z sent, so the transcript can show them.
//!
//! `~/.cache/t3z/images.json`, shared with every earlier t3z (Python included):
//! - `by_text`: `sha1(thread + "\n" + trimmed message)` → `[local paths]` (threads on this machine);
//! - `by_remote`: remote `/tmp/t3z/…` path → local path (threads on linked machines).
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use t3z_model::text::take;
use t3z_model::Get;

use crate::files::suffix_lower;

/// The image map file.
#[derive(Clone, Debug)]
pub struct ImageMap {
    path: PathBuf,
}

/// Serializes read-modify-write cycles within this process.
static LOCK: Mutex<()> = Mutex::new(());

impl ImageMap {
    /// The map at `path`.
    pub fn new(path: impl Into<PathBuf>) -> ImageMap {
        ImageMap { path: path.into() }
    }

    /// The default one, `~/.cache/t3z/images.json`.
    pub fn default_path() -> PathBuf {
        t3z_mcp::paths::cache_dir().join("images.json")
    }

    /// Its file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The whole map (empty sections when the file is missing or broken).
    pub fn load(&self) -> Value {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(|v| v.is_object())
            .unwrap_or_else(|| json!({"by_text": {}, "by_remote": {}}))
    }

    /// Read, change and write the map (best effort).
    pub fn update(&self, f: impl FnOnce(&mut Value)) {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut m = self.load();
        f(&mut m);
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&self.path, m.to_string());
    }

    /// Remember the local images sent with `text` to thread `tid`.
    pub fn remember_sent(&self, tid: &str, text: &str, locals: &[String]) {
        let key = text_key(tid, text);
        self.update(|m| set_in(m, "by_text", &key, json!(locals)));
    }

    /// Remember that `remote` on a linked machine is a copy of `local`.
    pub fn remember_remote(&self, remote: &str, local: &str) {
        self.update(|m| set_in(m, "by_remote", remote, json!(local)));
    }
}

/// The local file a remote path was copied from, in a loaded map.
pub fn by_remote<'a>(map: &'a Value, remote: &str) -> Option<&'a str> {
    map.get("by_remote").and_then(|b| b.s(remote))
}

/// The local images that went with `text` to `tid`, in a loaded map; only those still there.
pub fn sent_with(map: &Value, tid: &str, text: &str) -> Vec<String> {
    let key = text_key(tid, text);
    let list = map.get("by_text").and_then(|b| b.get(&key)).and_then(|l| l.as_array()).cloned().unwrap_or_default();
    list.iter().filter_map(|l| l.as_str()).filter(|l| Path::new(l).is_file()).map(String::from).collect()
}

fn set_in(m: &mut Value, section: &str, key: &str, v: Value) {
    if !m.get(section).map(|s| s.is_object()).unwrap_or(false) {
        m[section] = json!({});
    }
    m[section][key] = v;
}

/// `sha1(tid + "\n" + text.trim())`, hex: the `by_text` key.
pub fn text_key(tid: &str, text: &str) -> String {
    sha1_smol::Sha1::from(format!("{tid}\n{}", text.trim())).digest().to_string()
}

/// Where a fetched copy of `remote` on `env_id` lives under `root` (`~/.cache/t3z/remote`).
pub fn remote_cache_path(root: &Path, env_id: &str, remote: &str) -> PathBuf {
    let digest = take(&sha1_smol::Sha1::from(format!("{env_id}:{remote}")).digest().to_string(), 16);
    root.join(format!("{digest}{}", suffix_lower(remote)))
}
