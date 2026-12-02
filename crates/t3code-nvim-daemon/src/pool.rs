//! T3 calls: per-environment worker pools, one queue per lane, each worker with its own
//! [`T3`] client (a `T3` serializes its calls, so parallelism needs several).
//!
//! The Poll lane (list polls, tails, follower polls) and the Interactive lane (users'
//! requests) have separate queues and workers, so a send never waits behind a slow relay poll.
//! Every job carries its deadline: one that waited in the queue past it is answered "timed
//! out" without calling T3, and the call itself gets the time left. The runtime's watchdog
//! answers calls that overrun anyway (see `runtime`).
use crate::runtime::Msg;
use crate::Factory;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use t3code_nvim_hub::{Corr, ErrorInfo, Lane};
use t3code_nvim_mcp::{T3Api, T3Error, T3};
use t3code_nvim_model::Obj;
use t3code_nvim_proto::ErrorKind;

/// One T3 call to make.
pub(crate) struct Job {
    pub corr: Corr,
    pub tool: String,
    pub args: Value,
    pub deadline: Instant,
}

/// A T3 failure as the hub wants it.
pub fn error_info(e: &T3Error) -> ErrorInfo {
    ErrorInfo {
        kind: e.kind(),
        tool: e.tool().map(String::from),
        message: e.msg().to_string(),
        mismatch: matches!(e, T3Error::VersionMismatch { .. }),
    }
}

/// The "timed out" failure.
pub fn timed_out(what: &str) -> ErrorInfo {
    ErrorInfo::new(ErrorKind::Transport, format!("{what}: timed out"))
}

/// A lane unused this long is stopped (its workers exit); the next call starts it again.
pub const LANE_IDLE: Duration = Duration::from_secs(600);

/// The lane key for an environment the list doesn't name: they share one pool, so a client
/// naming made-up environments can't make the daemon start threads without end.
const UNKNOWN: &str = "?";

struct LaneQ {
    tx: Sender<Job>,
    used: Instant,
}

/// Every environment's lanes, started on first use.
pub(crate) struct Pools {
    factory: Arc<Factory>,
    results: Sender<Msg>,
    workers: HashMap<Lane, usize>,
    lanes: HashMap<(String, Lane), LaneQ>,
    known: HashSet<String>,
}

impl Pools {
    pub fn new(factory: Arc<Factory>, results: Sender<Msg>, poll_workers: usize, interactive_workers: usize) -> Pools {
        let workers =
            HashMap::from([(Lane::Poll, poll_workers.max(1)), (Lane::Interactive, interactive_workers.max(1))]);
        Pools { factory, results, workers, lanes: HashMap::new(), known: HashSet::new() }
    }

    /// The environments in the loaded list (each gets its own lanes).
    pub fn set_known(&mut self, envs: impl IntoIterator<Item = String>) {
        self.known = envs.into_iter().collect();
    }

    /// Queue a call on `env`'s `lane`.
    pub fn submit(&mut self, env: &str, lane: Lane, job: Job) {
        let name = if self.known.contains(env) { env } else { UNKNOWN };
        let key = (name.to_string(), lane);
        let mut job = job;
        for _ in 0..2 {
            if !self.lanes.contains_key(&key) {
                let tx = self.start_lane(name, lane);
                self.lanes.insert(key.clone(), LaneQ { tx, used: Instant::now() });
            }
            let q = self.lanes.get_mut(&key).expect("inserted above");
            q.used = Instant::now();
            match q.tx.send(job) {
                Ok(()) => return,
                Err(e) => {
                    // every worker of the lane died (a panic): start it again
                    job = e.0;
                    self.lanes.remove(&key);
                }
            }
        }
        let _ = self
            .results
            .send(Msg::T3Result { corr: job.corr, result: Err(ErrorInfo::new(ErrorKind::Transport, "no T3 worker")) });
    }

    /// Stop lanes idle for [`LANE_IDLE`]: their workers finish what is queued, then exit.
    pub fn reap(&mut self) {
        self.lanes.retain(|_, q| q.used.elapsed() < LANE_IDLE);
    }

    fn start_lane(&self, env: &str, lane: Lane) -> Sender<Job> {
        let (tx, rx) = channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let n = self.workers[&lane];
        for i in 0..n {
            let (rx, factory, results) = (rx.clone(), self.factory.clone(), self.results.clone());
            let name = format!(
                "t3code-nvim-{}-{}-{i}",
                if lane == Lane::Poll { "poll" } else { "ui" },
                t3code_nvim_model::text::take(env, 8)
            );
            let spawned = std::thread::Builder::new().name(name).spawn(move || worker(&rx, &factory, &results));
            if let Err(e) = spawned {
                crate::log!("could not start a T3 worker: {e}");
            }
        }
        tx
    }
}

/// One worker: take jobs until the lane's queue is dropped or the runtime is gone.
fn worker(rx: &Mutex<Receiver<Job>>, factory: &Factory, results: &Sender<Msg>) {
    let mut client: Option<T3> = None;
    loop {
        let job = {
            let rx = rx.lock().unwrap_or_else(|p| p.into_inner());
            match rx.recv() {
                Ok(j) => j,
                Err(_) => return,
            }
        };
        let result = run(&mut client, factory, &job);
        if results.send(Msg::T3Result { corr: job.corr, result }).is_err() {
            return;
        }
    }
}

fn run(client: &mut Option<T3>, factory: &Factory, job: &Job) -> Result<Obj, ErrorInfo> {
    let left = job.deadline.saturating_duration_since(Instant::now());
    if left < Duration::from_millis(50) {
        return Err(timed_out(&job.tool));
    }
    // a new sign-in replaces the client; so does a transport failure (T3 may have moved port)
    let token = factory.token();
    if client.as_ref().is_some_and(|c| c.token != token) {
        *client = None;
    }
    if client.is_none() {
        *client = Some(factory.client_with(token).map_err(|e| error_info(&e))?);
    }
    let c = client.as_ref().expect("set above");
    let res = c.call(&job.tool, job.args.clone(), left);
    if matches!(res, Err(T3Error::Transport(_))) {
        *client = None;
    }
    res.map_err(|e| error_info(&e))
}
