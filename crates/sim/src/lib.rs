//! Parallel Monte Carlo runner (rayon).
//!
//! Runs are split into chunks whose size depends only on the run count. Each chunk
//! seeds its own RNG from `(seed, chunk index)`, and chunk results are merged in
//! order, so results for a given seed (sample items included) are identical
//! regardless of thread count.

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
    /// Runs finished so far (reported in batches, so it trails a little).
    pub done: AtomicU64,
    /// Of those, runs that hit the strategy's `max_steps`.
    pub step_limited: AtomicU64,
    /// Why the simulation stopped early (set by `simulate_with`).
    pub stopped: Mutex<Option<String>>,
    /// (done, step-limited) as reported together, so the pair is always consistent.
    tally: Mutex<(u64, u64)>,
}

/// Auto-stop looks at no fewer runs than this.
const STEP_LIMIT_MIN_RUNS: u64 = 200;
/// Workers report progress after this many runs or this many steps, whichever comes first.
const REPORT_RUNS: u64 = 64;
const REPORT_STEPS: u64 = 20_000;

impl Control {
    fn stop(&self, why: String) {
        let mut s = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        if s.is_none() {
            *s = Some(why);
        }
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Add a worker's batch; returns the new (done, step-limited) totals.
    fn report(&self, runs: u64, limited: u64) -> (u64, u64) {
        let mut t = self.tally.lock().unwrap_or_else(|e| e.into_inner());
        t.0 += runs;
        t.1 += limited;
        self.done.store(t.0, Ordering::Relaxed);
        self.step_limited.store(t.1, Ordering::Relaxed);
        *t
    }
}

/// Whether "most runs hit the step limit" is clear from `lim` of `done` runs: the share is
/// above one half by three standard errors (so a strategy at 45% doesn't trip it by chance)
/// after at least `STEP_LIMIT_MIN_RUNS` runs. A strategy where every run is step-limited
/// stops right at the minimum.
fn mostly_step_limited(done: u64, lim: u64) -> bool {
    done >= STEP_LIMIT_MIN_RUNS && lim as f64 / done as f64 > 0.5 + 1.5 / (done as f64).sqrt()
}

/// Runs per chunk. It depends only on `runs`, so a seed gives the same results on any
/// number of threads, and gives about a thousand chunks so every core stays busy.
fn chunk_size(runs: u64) -> u64 {
    (runs / 1024).max(16)
}

pub fn simulate(s: &Strategy, runs: u64, seed: u64) -> SimReport {
    simulate_with(s, runs, seed, &Control::default(), false)
}

/// `simulate`, cancellable through `ctl`. With `auto_stop`, it also stops by itself when
/// most runs end at the step limit. The report covers the runs actually finished; chunks
/// are merged in order, so a seed gives identical results (samples included) on any
/// number of threads.
pub fn simulate_with(s: &Strategy, runs: u64, seed: u64, ctl: &Control, auto_stop: bool) -> SimReport {
    let t0 = Instant::now();
    let keep = runs <= MAX_STORED_COSTS;
    let chunk = chunk_size(runs);
    let n_chunks = runs.div_ceil(chunk);
    let accs: Vec<Acc> = (0..n_chunks)
        .into_par_iter()
        .map(|c| {
            let mut acc = Acc { ends: BTreeMap::new(), edges: vec![0; s.n_edges()] };
            let mut rng = chunk_rng(seed, c);
            let n = chunk.min(runs - c * chunk);
            let (mut un_runs, mut un_lim, mut un_steps) = (0u64, 0u64, 0u64);
            let flush = |un_runs: &mut u64, un_lim: &mut u64, un_steps: &mut u64| {
                if *un_runs == 0 {
                    return;
                }
                let (done, lim) = ctl.report(*un_runs, *un_lim);
                (*un_runs, *un_lim, *un_steps) = (0, 0, 0);
                if auto_stop && mostly_step_limited(done, lim) {
                    ctl.stop(format!(
                        "stopped early: {lim} of the first {done} runs hit the step limit ({} steps) without \
                         reaching an outcome. Check the routes, or raise max steps if the target is just rare",
                        s.max_steps()
                    ));
                }
            };
            for _ in 0..n {
                // Only written when stopping, so reading it every run is cheap.
                if ctl.cancel.load(Ordering::Relaxed) {
                    break;
                }
                let r = s.run_counted(&mut rng, Some(&mut acc.edges));
                let cost = s.cost(&r);
                un_runs += 1;
                un_steps += r.steps as u64;
                un_lim += (r.end == RunEnd::StepLimit) as u64;
                acc.ends.entry(r.end).or_insert_with(|| EndStats::new(s.pool.mods.len())).add(&r, cost, keep);
                if un_runs >= REPORT_RUNS || un_steps >= REPORT_STEPS {
                    flush(&mut un_runs, &mut un_lim, &mut un_steps);
                }
            }
            flush(&mut un_runs, &mut un_lim, &mut un_steps);
            acc
        })
        .collect();
    // Merge in chunk order: sample items and float sums don't depend on scheduling.
    let mut acc = Acc::default();
    for a in accs {
        acc = acc.merge(a);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_stop_rule() {
        for n in (STEP_LIMIT_MIN_RUNS..200_000).step_by(97) {
            // At or below half the runs: never.
            assert!(!mostly_step_limited(n, n * 45 / 100), "45% at {n}");
            assert!(!mostly_step_limited(n, n / 2), "50% at {n}");
            // Clearly most: yes, from the minimum on.
            assert!(mostly_step_limited(n, n * 65 / 100), "65% at {n}");
            assert!(mostly_step_limited(n, n), "100% at {n}");
        }
        assert!(!mostly_step_limited(STEP_LIMIT_MIN_RUNS - 1, STEP_LIMIT_MIN_RUNS - 1));
        // Chunk size depends only on the run count.
        assert_eq!(chunk_size(1_000), 16);
        assert_eq!(chunk_size(1_024_000), 1000);
    }
}
