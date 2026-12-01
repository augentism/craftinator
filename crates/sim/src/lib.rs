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
}

impl SimReport {
    /// Total spend across all runs divided by the number of runs ending in `end`.
    /// For a success outcome, this is the expected cost per success.
    pub fn cost_per(&self, end: &RunEnd) -> Option<f64> {
        let n = self.ends.get(end)?.count;
        (n > 0).then(|| self.total_cost / n as f64)
    }
}

pub fn simulate(s: &Strategy, runs: u64, seed: u64) -> SimReport {
    let t0 = Instant::now();
    let keep = runs <= MAX_STORED_COSTS;
    let n_chunks = runs.div_ceil(CHUNK);
    let mut acc = (0..n_chunks)
        .into_par_iter()
        .fold(Acc::default, |mut acc, c| {
            let mut rng = chunk_rng(seed, c);
            let n = CHUNK.min(runs - c * CHUNK);
            for _ in 0..n {
                if acc.edges.is_empty() {
                    acc.edges = vec![0; s.n_edges()];
                }
                let r = s.run_counted(&mut rng, Some(&mut acc.edges));
                let cost = s.cost(&r);
                acc.ends.entry(r.end).or_insert_with(|| EndStats::new(s.pool.mods.len())).add(&r, cost, keep);
            }
            acc
        })
        .reduce(Acc::default, Acc::merge);
    for e in acc.ends.values_mut() {
        e.costs.par_sort_unstable_by(|a, b| a.total_cmp(b));
    }
    let total_cost = acc.ends.values().map(|e| e.cost_sum).sum();
    let mut edges = acc.edges;
    edges.resize(s.n_edges(), 0);
    SimReport { runs, seed, elapsed: t0.elapsed(), ends: acc.ends, total_cost, edges }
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
