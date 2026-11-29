//! Images in chats: the daemon's image map snapshot, and fetches of images on linked machines.
//!
//! The image map (`~/.cache/t3code-nvim/images.json`) is the daemon's file; it hands the hub a
//! snapshot ([`crate::InputKind::ImageMap`]) at startup and after it changes. Rendering an
//! item resolves its image lines against that snapshot:
//! 1. a remote path t3code-nvim itself copied there (`by_remote`) shows the local original;
//! 2. on this machine an image path shows as is (the hub can't check files; the chat skips
//!    images it can't draw);
//! 3. on a linked machine an image path shows its cache path at once (`remote_cache_dir` +
//!    `t3code_nvim_render::remote_cache_name`), and the hub asks for an [`crate::Op::FetchImage`];
//!    when it lands, every chat that showed it gets an `image` event.
//!
//! Images sent with a user message come from `by_text`.
use crate::calls::Call;
use crate::follow::Stored;
use crate::io::{ErrorInfo, Op};
use crate::Hub;
use chrono::TimeZone;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use t3code_nvim_follow::Phase;
use t3code_nvim_model::{Env, Get, ThreadKey};
use t3code_nvim_proto::event::Image;
use t3code_nvim_proto::Event;
use t3code_nvim_render::{is_image_path, remote_cache_name, render_md, rewrite_images, text_key, ImageResolver};

/// A remote image's fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Fetch {
    /// Asked for; these chats wait on it.
    Inflight(BTreeSet<ThreadKey>),
    /// On disk since then.
    Done(chrono::DateTime<chrono::Utc>),
}

/// How long a fetched image counts as on disk before a chat that shows it asks again.
const FETCHED_FOR: chrono::Duration = chrono::Duration::minutes(10);

/// The image state the hub keeps.
#[derive(Debug)]
pub(crate) struct Images {
    /// The daemon's snapshot of the image map.
    pub map: Value,
    cache_dir: String,
    /// (env, remote path) → its fetch.
    fetches: HashMap<(String, String), Fetch>,
    /// Images rendering asked for since the last flush: (env, remote, local, key).
    wanted: Vec<(Env, String, String, ThreadKey)>,
}

impl Images {
    pub fn new(cache_dir: String) -> Images {
        Images { map: json!({"by_text": {}, "by_remote": {}}), cache_dir, fetches: HashMap::new(), wanted: vec![] }
    }

    /// An item's chat lines at this verbosity, `None` when it shows nothing.
    pub fn render(&mut self, env: &Env, key: &ThreadKey, item: &Value, phase: Phase, verbose: bool) -> Option<Vec<String>> {
        let text = match phase {
            Phase::AnsweredAsk => "  ◆ answered".to_string(),
            Phase::Ask | Phase::Final => {
                let md = render_md(item, verbose)?;
                let mut r = Resolve { images: self, env, key };
                rewrite_images(md, item, &mut r)
            }
        };
        if text.trim().is_empty() {
            return None;
        }
        let mut lines: Vec<String> = text.split('\n').map(String::from).collect();
        lines.push(String::new());
        Some(lines)
    }
}

struct Resolve<'a> {
    images: &'a mut Images,
    env: &'a Env,
    key: &'a ThreadKey,
}

impl ImageResolver for Resolve<'_> {
    fn resolve(&mut self, path: &str) -> Option<String> {
        if let Some(l) = self.images.map.get("by_remote").and_then(|b| b.s(path)) {
            return Some(l.to_string()); // something t3code-nvim itself sent there
        }
        if !is_image_path(path) {
            return None;
        }
        if self.env.local {
            return Some(path.to_string());
        }
        let dir = self.images.cache_dir.trim_end_matches('/');
        let local = format!("{dir}/{}", remote_cache_name(&self.env.id, path));
        self.images.wanted.push((self.env.clone(), path.to_string(), local.clone(), self.key.clone()));
        Some(local)
    }

    fn sent_with(&mut self, text: &str) -> Vec<String> {
        let k = text_key(self.key.thread(), text);
        let list = self.images.map.get("by_text").and_then(|b| b.get(&k)).and_then(|l| l.as_array());
        list.map(|l| l.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
    }
}

impl<Tz: TimeZone> Hub<Tz> {
    /// Ask for the images rendering wanted that aren't on their way yet.
    pub(crate) fn flush_fetches(&mut self) {
        let now = self.now;
        for (env, remote, local, key) in std::mem::take(&mut self.images.wanted) {
            let id = (env.id.clone(), remote.clone());
            if matches!(self.images.fetches.get(&id), Some(Fetch::Done(at)) if *at + FETCHED_FOR <= now) {
                self.images.fetches.remove(&id);
            }
            match self.images.fetches.get_mut(&id) {
                Some(Fetch::Done(_)) => {}
                Some(Fetch::Inflight(keys)) => {
                    keys.insert(key);
                }
                None => {
                    self.images.fetches.insert(id, Fetch::Inflight(BTreeSet::from([key])));
                    let call = Call::Fetch { env: env.id.clone(), remote: remote.clone() };
                    self.op(Op::FetchImage { env, remote, local }, call);
                }
            }
        }
    }

    /// A fetch finished: tell the chats that show it, or forget it so a later render retries.
    pub(crate) fn fetch_done(&mut self, env: &str, remote: &str, result: Result<String, ErrorInfo>) {
        let id = (env.to_string(), remote.to_string());
        let Some(Fetch::Inflight(keys)) = self.images.fetches.remove(&id) else { return };
        let Ok(path) = result else { return };
        self.images.fetches.insert(id, Fetch::Done(self.now));
        for key in keys {
            if !self.follows.contains_key(&key) {
                continue;
            }
            let seq = self.seq(&key);
            self.push(&key, Stored::Ev(Event::Image(Image { key: key.clone(), seq, path: path.clone() })));
        }
    }
}

/// The string entries of one section of an image map.
fn section(map: &Value, name: &str) -> HashMap<String, Value> {
    map.get(name).and_then(|s| s.as_object()).map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default()
}

/// Keys whose value differs between two maps (added, changed or removed).
fn changed(a: &HashMap<String, Value>, b: &HashMap<String, Value>) -> HashSet<String> {
    a.keys().chain(b.keys()).filter(|k| a.get(*k) != b.get(*k)).cloned().collect()
}

impl<Tz: TimeZone> Hub<Tz> {
    /// A new image map from the daemon. Chat lines rendered against the old one that it
    /// changes are rendered again the next time they are sent (a replay, a reopen).
    pub(crate) fn set_image_map(&mut self, map: Value) {
        let texts = changed(&section(&self.images.map, "by_text"), &section(&map, "by_text"));
        let remotes = changed(&section(&self.images.map, "by_remote"), &section(&map, "by_remote"));
        self.images.map = map;
        self.invalidate_renders(&texts, &remotes);
    }

    /// Forget the rendered lines of items whose images these map entries describe.
    fn invalidate_renders(&mut self, texts: &HashSet<String>, remotes: &HashSet<String>) {
        if texts.is_empty() && remotes.is_empty() {
            return;
        }
        for (key, fl) in self.follows.iter_mut() {
            for st in fl.backlog.iter_mut() {
                let Stored::Item { item, cache, .. } = st else { continue };
                let text = item.st("text");
                let by_text = item.st("type") == "user_message" && texts.contains(&text_key(key.thread(), text));
                let by_remote = remotes.iter().any(|r| text.contains(r.as_str()));
                if by_text || by_remote {
                    *cache = [None, None];
                }
            }
        }
    }

    /// Remember the local images sent with a message (what the daemon's image map will say
    /// once it has written it), so the chat shows them as soon as the message comes back.
    /// Threads on linked machines get theirs through `by_remote`, from the daemon.
    pub(crate) fn remember_sent(&mut self, key: &ThreadKey, text: &str, files: &[String]) {
        if !self.env_of(key.env()).local {
            return;
        }
        let imgs: Vec<Value> = files.iter().filter(|f| is_image_path(f)).map(|f| Value::from(f.as_str())).collect();
        if imgs.is_empty() {
            return;
        }
        let k = text_key(key.thread(), text);
        if !self.images.map.get("by_text").is_some_and(|b| b.is_object()) {
            self.images.map["by_text"] = json!({});
        }
        self.images.map["by_text"][&k] = Value::Array(imgs);
        self.invalidate_renders(&HashSet::from([k]), &HashSet::new());
    }
}
