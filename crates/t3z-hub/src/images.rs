//! Images in chats: the daemon's image map snapshot, and fetches of images on linked machines.
//!
//! The image map (`~/.cache/t3z/images.json`) is the daemon's file; it hands the hub a
//! snapshot ([`crate::InputKind::ImageMap`]) at startup and after it changes. Rendering an
//! item resolves its image lines against that snapshot:
//! 1. a remote path t3z itself copied there (`by_remote`) shows the local original;
//! 2. on this machine an image path shows as is (the hub can't check files; the chat skips
//!    images it can't draw);
//! 3. on a linked machine an image path shows its cache path at once (`remote_cache_dir` +
//!    `t3z_render::remote_cache_name`), and the hub asks for an [`crate::Op::FetchImage`];
//!    when it lands, every chat that showed it gets an `image` event.
//!
//! Images sent with a user message come from `by_text`.
use crate::calls::Call;
use crate::follow::Stored;
use crate::io::{ErrorInfo, Op};
use crate::Hub;
use chrono::TimeZone;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use t3z_follow::Phase;
use t3z_model::{Env, Get, ThreadKey};
use t3z_proto::event::Image;
use t3z_proto::Event;
use t3z_render::{is_image_path, remote_cache_name, render_md, rewrite_images, text_key, ImageResolver};

/// A remote image's fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Fetch {
    /// Asked for; these chats wait on it.
    Inflight(BTreeSet<ThreadKey>),
    /// On disk.
    Done,
}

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
            return Some(l.to_string()); // something t3z itself sent there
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
        for (env, remote, local, key) in std::mem::take(&mut self.images.wanted) {
            let id = (env.id.clone(), remote.clone());
            match self.images.fetches.get_mut(&id) {
                Some(Fetch::Done) => {}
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
        self.images.fetches.insert(id, Fetch::Done);
        for key in keys {
            if !self.follows.contains_key(&key) {
                continue;
            }
            let seq = self.seq(&key);
            self.push(&key, Stored::Ev(Event::Image(Image { key: key.clone(), seq, path: path.clone() })));
        }
    }
}
