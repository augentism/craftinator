//! Parallel Monte Carlo runner (rayon).
//!
//! Runs are split into fixed-size chunks, and each chunk seeds its own RNG
//! from `(seed, chunk index)`. Results for a given seed are therefore
//! identical regardless of thread count.

use craft_engine::cond::CCond;
use craft_engine::action::{Action, N_ACTIONS};
use craft_engine::currency::{self, Currency};
use craft_engine::item::Item;
use craft_engine::pool::Pool;
use craft_engine::rng::Rng;
use craft_engine::strategy::{RunEnd, RunResult, Strategy};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const CHUNK: u64 = 1024;
/// Above this many runs, per-run costs are not stored (no percentiles).
pub const MAX_STORED_COSTS: u64 = 50_000_000;

fn chunk_rng(seed: u64, chunk: u64) -> Rng {
    Rng::seed(seed ^ chunk.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17))
}

/// How many finished items to keep per outcome (like Craft of Exile's "# stored").
pub const SAMPLES_KEPT: usize = 24;

#[derive(Clone, Debug)]
pub struct EndStats {
    pub count: u64,
    pub cost_sum: f64,
    pub used: [u64; N_ACTIONS],
    pub steps: u64,
    /// Total `@restart`s (each one consumes a fresh base).
    pub restarts: u64,
    pub costs: Vec<f32>,
    /// Cheapest and costliest run.
    pub cost_lo: f64,
    pub cost_hi: f64,
    /// Up to `SAMPLES_KEPT` finished items.
    pub samples: Vec<Item>,
    /// How many finished items had each pool mod (index into `Pool::mods`).
    pub mod_counts: Vec<u64>,
}

impl EndStats {
    fn new(n_mods: usize) -> Self {
        EndStats {
            count: 0,
            cost_sum: 0.0,
            used: [0; N_ACTIONS],
            steps: 0,
            restarts: 0,
            costs: Vec::new(),
            cost_lo: f64::INFINITY,
            cost_hi: f64::NEG_INFINITY,
            samples: Vec::new(),
            mod_counts: vec![0; n_mods],
        }
    }

    fn add(&mut self, r: &RunResult, cost: f64, keep_costs: bool) {
        self.count += 1;
        self.cost_sum += cost;
        self.cost_lo = self.cost_lo.min(cost);
        self.cost_hi = self.cost_hi.max(cost);
        for (a, &b) in self.used.iter_mut().zip(&r.used) {
            *a += b as u64;
        }
        self.steps += r.steps as u64;
        self.restarts += r.restarts as u64;
        if keep_costs {
            self.costs.push(cost as f32);
        }
        if self.samples.len() < SAMPLES_KEPT {
            self.samples.push(r.item);
        }
        for m in r.item.mods() {
            self.mod_counts[m.pm as usize] += 1;
        }
    }

    fn merge(&mut self, o: EndStats) {
        self.count += o.count;
        self.cost_sum += o.cost_sum;
        self.cost_lo = self.cost_lo.min(o.cost_lo);
        self.cost_hi = self.cost_hi.max(o.cost_hi);
        for (a, b) in self.used.iter_mut().zip(o.used) {
            *a += b;
        }
        self.steps += o.steps;
        self.restarts += o.restarts;
        self.costs.extend(o.costs);
        let room = SAMPLES_KEPT.saturating_sub(self.samples.len());
        self.samples.extend(o.samples.into_iter().take(room));
        for (a, b) in self.mod_counts.iter_mut().zip(o.mod_counts) {
            *a += b;
        }
    }

    /// Cheapest and costliest run.
    pub fn cost_range(&self) -> Option<(f64, f64)> {
        (self.count > 0).then_some((self.cost_lo, self.cost_hi))
    }

    pub fn mean_cost(&self) -> f64 {
        self.cost_sum / self.count.max(1) as f64
    }

    pub fn mean_used(&self, c: Action) -> f64 {
        self.used[c.index()] as f64 / self.count.max(1) as f64
    }

    /// Quantile of per-run cost (requires `costs` to be sorted; `simulate` sorts them).
    pub fn quantile(&self, q: f64) -> Option<f64> {
        if self.costs.is_empty() {
            return None;
        }
        let i = ((self.costs.len() - 1) as f64 * q).round() as usize;
        Some(self.costs[i] as f64)
    }
}

#[derive(Default)]
struct Acc {
    ends: BTreeMap<RunEnd, EndStats>,
    /// Times each transition fired (see `Strategy::edge_layout`).
    edges: Vec<u64>,
}

impl Acc {
    fn merge(mut self, o: Acc) -> Acc {
        if self.edges.len() < o.edges.len() {
            self.edges.resize(o.edges.len(), 0);
        }
        for (a, b) in self.edges.iter_mut().zip(&o.edges) {
            *a += b;
        }
        for (k, v) in o.ends {
            match self.ends.get_mut(&k) {
                Some(e) => e.merge(v),
                None => {
                    self.ends.insert(k, v);
                }
            }
        }
        self
    }
}

pub struct SimReport {
    pub runs: u64,
    pub seed: u64,
    pub elapsed: Duration,
    pub ends: BTreeMap<RunEnd, EndStats>,
    pub total_cost: f64,
    /// Times each transition fired, indexed as in `Strategy::edge_layout`.
    pub edges: Vec<u64>,
    /// Set when the simulation stopped before `runs` were done (cancelled or auto-stopped).
    pub stopped: Option<String>,
}

impl SimReport {
    /// Total spend across all runs divided by the number of runs ending in `end`.
    /// For a success outcome, this is the expected cost per success.
    pub fn cost_per(&self, end: &RunEnd) -> Option<f64> {
        let n = self.ends.get(end)?.count;
        (n > 0).then(|| self.total_cost / n as f64)
    }
}

/// Shared with a running simulation: cancel it, and watch its progress.
#[derive(Default)]
pub struct Control {
    /// Set to stop early; the report then covers the runs finished so far.
    pub cancel: AtomicBool,
    /// Runs finished so far.
    pub done: AtomicU64,
    /// Of those, runs that hit the strategy's `max_steps`.
    pub step_limited: AtomicU64,
    /// Why the simulation stopped early (set by `simulate_with`).
    pub stopped: Mutex<Option<String>>,
}

/// Stop on our own once this many runs are in and most of them hit the step limit:
/// the rest would almost all run to `max_steps` too.
const STEP_LIMIT_CHECK_AFTER: u64 = 200;

impl Control {
    fn stop(&self, why: String) {
        let mut s = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        if s.is_none() {
            *s = Some(why);
        }
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub fn simulate(s: &Strategy, runs: u64, seed: u64) -> SimReport {
    simulate_with(s, runs, seed, &Control::default(), false)
}

/// `simulate`, cancellable through `ctl`. With `auto_stop`, it also stops by itself when
/// most runs end at the step limit. The report covers the runs actually finished.
pub fn simulate_with(s: &Strategy, runs: u64, seed: u64, ctl: &Control, auto_stop: bool) -> SimReport {
    let t0 = Instant::now();
    let keep = runs <= MAX_STORED_COSTS;
    let n_chunks = runs.div_ceil(CHUNK);
    let mut acc = (0..n_chunks)
        .into_par_iter()
        .fold(Acc::default, |mut acc, c| {
            let mut rng = chunk_rng(seed, c);
            let n = CHUNK.min(runs - c * CHUNK);
            // Progress goes to the shared counter in batches: 32 threads bumping one atomic
            // after every short run costs real time.
            let mut unreported = 0u64;
            for _ in 0..n {
                // Only written when stopping, so reading it every run is cheap.
                if ctl.cancel.load(Ordering::Relaxed) {
                    break;
                }
                if unreported >= 64 {
                    ctl.done.fetch_add(unreported, Ordering::Relaxed);
                    unreported = 0;
                }
                if acc.edges.is_empty() {
                    acc.edges = vec![0; s.n_edges()];
                }
                let r = s.run_counted(&mut rng, Some(&mut acc.edges));
                let cost = s.cost(&r);
                let limited = r.end == RunEnd::StepLimit;
                acc.ends.entry(r.end).or_insert_with(|| EndStats::new(s.pool.mods.len())).add(&r, cost, keep);
                unreported += 1;
                if limited {
                    let done = ctl.done.fetch_add(unreported, Ordering::Relaxed) + unreported;
                    unreported = 0;
                    let lim = ctl.step_limited.fetch_add(1, Ordering::Relaxed) + 1;
                    if auto_stop && done >= STEP_LIMIT_CHECK_AFTER && lim * 2 > done {
                        ctl.stop(format!(
                            "stopped early: {lim} of the first {done} runs hit the step limit ({} steps) without \
                             reaching an outcome. Check the routes, or raise max steps if the target is just rare",
                            s.max_steps()
                        ));
                    }
                }
            }
            ctl.done.fetch_add(unreported, Ordering::Relaxed);
            acc
        })
        .reduce(Acc::default, Acc::merge);
    for e in acc.ends.values_mut() {
        e.costs.par_sort_unstable_by(|a, b| a.total_cmp(b));
    }
    let total_cost = acc.ends.values().map(|e| e.cost_sum).sum();
    let mut edges = acc.edges;
    edges.resize(s.n_edges(), 0);
    let done: u64 = acc.ends.values().map(|e| e.count).sum();
    if done < runs && ctl.stopped.lock().map(|s| s.is_none()).unwrap_or(false) {
        ctl.stop(format!("stopped after {done} of {runs} runs"));
    }
    let stopped = ctl.stopped.lock().ok().and_then(|s| s.clone());
    SimReport { runs: done, seed, elapsed: t0.elapsed(), ends: acc.ends, total_cost, edges, stopped }
}

/// Monte Carlo estimate of P(cond) after applying `cur` once to `item`.
/// Used to cross-check `calc`. Returns (hits, trials).
pub fn estimate_action(pool: &Pool, item: &Item, cur: Currency, cond: &CCond, trials: u64, seed: u64) -> (u64, u64) {
    let n_chunks = trials.div_ceil(CHUNK);
    let hits = (0..n_chunks)
        .into_par_iter()
        .map(|c| {
            let mut rng = chunk_rng(seed, c);
            let n = CHUNK.min(trials - c * CHUNK);
            let mut h = 0u64;
            for _ in 0..n {
                let mut it = *item;
                if currency::apply(cur, pool, &mut it, &mut rng).is_ok() && cond.eval(pool, &it) {
                    h += 1;
                }
            }
            h
        })
        .sum();
    (hits, trials)
}
