//! Advisory analysis. Only a successful settlement can publish a turn.
use crate::database::{Database, Error};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    sync::mpsc,
    thread,
};

pub const MODEL: &str = "sentence-transformers/all-MiniLM-L6-v2@c9745ed";
pub const HISTORY: usize = 8;
const MAX_NODES: usize = 128;
const TEXT_BYTES: usize = 4096;
pub const DEFAULT_THRESHOLD: f64 = 0.70;

#[derive(Default)]
pub struct Text {
    data: String,
    oversized: bool,
}
impl Text {
    pub(crate) fn incomplete(&mut self) {
        self.oversized = true;
        self.data.clear();
    }
    pub fn push(&mut self, s: &str) {
        if self.oversized {
            return;
        }
        if s.len() > TEXT_BYTES - self.data.len() {
            self.data.clear();
            self.oversized = true;
        } else {
            self.data.push_str(s)
        }
    }
    pub(crate) fn visible(&self) -> Result<&str, &'static str> {
        if self.oversized {
            Err("truncated or oversized text")
        } else if self.data.trim().is_empty() {
            Err("empty or tool-only")
        } else {
            Ok(self.data.trim())
        }
    }
}
#[derive(Clone, Copy)]
pub struct Config {
    pub threshold: f64,
    pub streak: usize,
}
impl Config {
    pub fn validate(self) -> Result<Self, Error> {
        if !(-1.0..=1.0).contains(&self.threshold) || !(1..=HISTORY).contains(&self.streak) {
            return Err("semantic threshold must be in [-1,1] and streak in 1..=8".into());
        }
        Ok(self)
    }
}
impl Default for Config {
    fn default() -> Self {
        Self {
            threshold: DEFAULT_THRESHOLD,
            streak: 2,
        }
    }
}

pub trait Embedder: Send {
    fn model(&self) -> &str;
    /// None means the full input exceeds the model context.
    fn deterministic(&self) -> bool {
        false
    }
    fn embed(&mut self, text: &str) -> Result<Option<Vec<f64>>, Error>;
}
mod local;
pub use local::Local;
#[derive(Debug, Serialize, Deserialize)]
pub struct Warning {
    pub session: String,
    pub node: String,
    pub model: String,
    pub score: f64,
    pub threshold: f64,
    pub pairs: Vec<(u64, u64)>,
}
#[derive(Default)]
struct History {
    cached: Option<([u8; 32], Vec<f64>)>,
    recent: VecDeque<(u64, Vec<f64>)>,
    matches: Vec<(u64, u64)>,
    warned: bool,
    last: Option<u64>,
}
struct Turn {
    session: String,
    node: String,
    id: u64,
    previous: Option<u64>,
    text: Text,
}
#[derive(Clone)]
pub struct Sender(mpsc::SyncSender<Turn>);
impl Sender {
    pub(crate) fn offer(
        &self,
        session: &str,
        node: &str,
        id: u64,
        previous: Option<u64>,
        text: Text,
    ) -> Result<(), &'static str> {
        crate::profile::stamp("offer", id);
        self.0
            .try_send(Turn {
                session: session.into(),
                node: node.into(),
                id,
                previous,
                text,
            })
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => "queue full",
                mpsc::TrySendError::Disconnected(_) => "worker unavailable",
            })
    }
}
impl History {
    fn compare(
        &mut self,
        id: u64,
        mut vector: Vec<f64>,
        config: Config,
    ) -> Result<(Vec<(u64, f64)>, bool), Error> {
        let norm = vector.iter().map(|v| v * v).sum::<f64>().sqrt();
        if !(norm.is_finite() && norm > 0.0)
            || self
                .recent
                .back()
                .is_some_and(|(_, v)| v.len() != vector.len())
        {
            return Err("invalid embedding vector".into());
        }
        for v in &mut vector {
            *v /= norm;
        }
        let scores: Vec<_> = self
            .recent
            .iter()
            .map(|(prev, v)| {
                (
                    *prev,
                    v.iter()
                        .zip(&vector)
                        .map(|(a, b)| a * b)
                        .sum::<f64>()
                        .clamp(-1.0, 1.0),
                )
            })
            .collect();
        let best = scores.iter().max_by(|a, b| a.1.total_cmp(&b.1));
        let mut warn = false;
        if let Some(&(prev, _)) = best.filter(|s| s.1 >= config.threshold) {
            if !self.warned {
                self.matches.push((prev, id));
                if self.matches.len() == config.streak {
                    self.warned = true;
                    warn = true;
                }
            }
        } else {
            self.warned = false;
            self.matches.clear();
        }
        if self.recent.len() == HISTORY {
            self.recent.pop_front();
        }
        self.recent.push_back((id, vector));
        self.last = Some(id);
        Ok((scores, warn))
    }
}
pub type Worker = thread::JoinHandle<Result<(), Error>>;
pub fn start(
    db: Database,
    config: Config,
    load: impl FnOnce() -> Result<Box<dyn Embedder>, Error> + Send + 'static,
    verbose: bool,
) -> Result<(Sender, Worker), Error> {
    let config = config.validate()?;
    let (tx, rx) = mpsc::sync_channel::<Turn>(32);
    let worker = thread::Builder::new()
        .name("scram-semantic".into())
        .spawn(move || {
            let analyze = || -> Result<(), Error> {
                let mut model = load()?;
                db.semantic_status(&format!("active {}", model.model()))?;
                let mut histories = HashMap::<(String, String), History>::new();
                for t in &rx {
                    crate::profile::stamp("dequeue", t.id);
                    let key = (t.session.clone(), t.node.clone());
                    if histories.len() >= MAX_NODES && !histories.contains_key(&key) {
                        let oldest = histories
                            .iter()
                            .min_by_key(|(_, h)| h.last)
                            .map(|(k, _)| k.clone())
                            .unwrap();
                        histories.remove(&oldest);
                    }
                    let h = histories.entry(key).or_default();
                    if h.last != t.previous {
                        *h = History::default();
                    }
                    let result = match t.text.visible() {
                        Ok(text) => {
                            use sha2::{Digest, Sha256};
                            // Only deterministic backends opt in. Keep one raw vector
                            // per bounded history so normalization is bit-identical.
                            let digest = model
                                .deterministic()
                                .then(|| <[u8; 32]>::from(Sha256::digest(text)));
                            if let Some((_, v)) =
                                h.cached.as_ref().filter(|(hash, _)| Some(*hash) == digest)
                            {
                                crate::profile::stamp("hit", t.id);
                                Ok(v.clone())
                            } else {
                                match model.embed(text) {
                                    Ok(Some(v)) => {
                                        h.cached = digest.map(|hash| (hash, v.clone()));
                                        Ok(v)
                                    }
                                    Ok(None) => Err("model token limit"),
                                    Err(e) => {
                                        db.semantic_skip(&t.session, "worker unavailable")?;
                                        return Err(e);
                                    }
                                }
                            }
                        }
                        Err(reason) => Err(reason),
                    };
                    let v = match result {
                        Ok(v) => v,
                        Err(reason) => {
                            db.semantic_skip(&t.session, reason)?;
                            *h = History::default();
                            continue;
                        }
                    };
                    let compare = crate::profile::span("compare");
                    let (scores, warn) = h.compare(t.id, v, config)?;
                    drop(compare);
                    crate::profile::stamp("analyzed", t.id);
                    if verbose {
                        println!(
                            "scenario={} call={} scores={}",
                            t.session,
                            t.id,
                            scores
                                .iter()
                                .map(|(id, s)| format!("{id}:{s:.4}"))
                                .collect::<Vec<_>>()
                                .join(",")
                        );
                    }
                    if warn {
                        let warning = Warning {
                            session: t.session,
                            node: t.node,
                            model: model.model().into(),
                            score: scores.iter().map(|s| s.1).fold(-1., f64::max),
                            threshold: config.threshold,
                            pairs: h.matches.clone(),
                        };
                        if verbose {
                            println!("warning {}", serde_json::to_string(&warning)?);
                        }
                        db.semantic_warn(warning)?;
                        crate::profile::stamp("visible", t.id);
                    }
                }
                Ok(())
            };
            let result = analyze();
            if let Err(e) = &result {
                db.semantic_status(&format!("unavailable ({e})"))?;
                eprintln!("semantic unavailable: {e}");
                for t in rx {
                    db.semantic_skip(&t.session, "worker unavailable")?;
                }
            }
            result
        })?;
    Ok((Sender(tx), worker))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inclusive_threshold_streak_reset_and_history_eviction() {
        let cfg = Config {
            threshold: 1.,
            streak: 2,
        };
        let mut h = History::default();
        let mut check = |id, x, y| h.compare(id, vec![x, y], cfg).unwrap().1;
        assert!(!check(1, 1., 0.));
        assert!(!check(2, 1., 0.));
        assert!(!check(3, 0., 1.)); // nonmatch resets
        assert!(!check(4, 0., 1.));
        assert!(check(5, 0., 1.));
        for id in 6..20 {
            assert!(!check(id, 0., 1.));
        }
        assert!(!check(20, 1., 0.)); // original axis is outside the history
        assert!(!h.warned);
        assert_eq!(h.recent.len(), HISTORY);
    }
    #[test]
    fn oversized_text_cannot_match_on_a_prefix() {
        let mut t = Text::default();
        t.push(&"a".repeat(TEXT_BYTES));
        assert!(t.visible().is_ok());
        t.push("b");
        assert!(t.visible().is_err());
        t.push("x");
        assert!(t.visible().is_err());
    }
}
